use crate::counting::CountOptions;
use crate::mbtiles::{
    HistogramBucket, InspectOptions, LayerSummary, MbtilesReport, MbtilesZoomStats, PruneStats,
    TileCoord, TileListOptions, TileSort, TileSummary, TopTile, ZoomHistogram,
    prune_recording_layers, simplify_tile_payload,
};
use crate::pmtiles::{
    LayerAccum, StatAccum,
    algo::{
        build_header, decode_directory, encode_directory, histogram_bucket_index_pmtiles,
        splitmix64, tile_id_from_xyz, tile_id_to_xyz,
    },
    build_header_with_metadata, progress_for_phase,
    types::{Entry, HEADER_SIZE, Header, MAGIC, ProgressTracker, VERSION},
};
use anyhow::{Context, Result};
use brotli::{CompressorWriter, Decompressor};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use rayon::prelude::*;
use rusqlite::Connection;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub fn include_sample(index: u64, total: u64, sample: Option<&crate::mbtiles::SampleSpec>) -> bool {
    match sample {
        None => true,
        Some(crate::mbtiles::SampleSpec::Count(count)) => index <= *count,
        Some(crate::mbtiles::SampleSpec::Ratio(ratio)) => {
            if *ratio >= 1.0 {
                return true;
            }
            if *ratio <= 0.0 {
                return false;
            }
            let threshold = (ratio * u64::MAX as f64) as u64;
            let hash = splitmix64(index ^ total);
            hash <= threshold
        }
    }
}

pub fn read_u8(input: &mut &[u8]) -> Result<u8> {
    if input.is_empty() {
        anyhow::bail!("unexpected EOF");
    }
    let value = input[0];
    *input = &input[1..];
    Ok(value)
}

pub fn read_header(mut x: &File) -> Result<Header> {
    let mut buf = [0u8; HEADER_SIZE];
    x.read_exact(&mut buf).context("read header")?;
    if &buf[0..MAGIC.len()] != MAGIC {
        anyhow::bail!("invalid PMTiles magic");
    }

    let mut cursor = &buf[MAGIC.len()..];
    let _version = read_u8(&mut cursor)?;
    let read_u64 = |c: &mut &[u8]| -> Result<u64> {
        let mut bytes = [0u8; 8];
        c.read_exact(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    };
    let read_i32 = |c: &mut &[u8]| -> Result<i32> {
        let mut bytes = [0u8; 4];
        c.read_exact(&mut bytes)?;
        Ok(i32::from_le_bytes(bytes))
    };

    let root_offset = read_u64(&mut cursor)?;
    let root_length = read_u64(&mut cursor)?;
    let metadata_offset = read_u64(&mut cursor)?;
    let metadata_length = read_u64(&mut cursor)?;
    let leaf_offset = read_u64(&mut cursor)?;
    let leaf_length = read_u64(&mut cursor)?;
    let data_offset = read_u64(&mut cursor)?;
    let data_length = read_u64(&mut cursor)?;
    let n_addressed_tiles = read_u64(&mut cursor)?;
    let n_tile_entries = read_u64(&mut cursor)?;
    let n_tile_contents = read_u64(&mut cursor)?;

    let mut rest = cursor;
    let clustered = read_u8(&mut rest)?;
    let internal_compression = read_u8(&mut rest)?;
    let tile_compression = read_u8(&mut rest)?;
    let tile_type = read_u8(&mut rest)?;
    let min_zoom = read_u8(&mut rest)?;
    let max_zoom = read_u8(&mut rest)?;
    let min_longitude = read_i32(&mut rest)?;
    let min_latitude = read_i32(&mut rest)?;
    let max_longitude = read_i32(&mut rest)?;
    let max_latitude = read_i32(&mut rest)?;
    let center_zoom = read_u8(&mut rest)?;
    let center_longitude = read_i32(&mut rest)?;
    let center_latitude = read_i32(&mut rest)?;

    Ok(Header {
        root_offset,
        root_length,
        metadata_offset,
        metadata_length,
        leaf_offset,
        leaf_length,
        data_offset,
        data_length,
        n_addressed_tiles,
        n_tile_entries,
        n_tile_contents,
        clustered,
        internal_compression,
        tile_compression,
        tile_type,
        min_zoom,
        max_zoom,
        min_longitude,
        min_latitude,
        max_longitude,
        max_latitude,
        center_zoom,
        center_longitude,
        center_latitude,
    })
}

pub fn write_header(mut file: &File, header: &Header) -> Result<()> {
    let mut buf = Vec::with_capacity(HEADER_SIZE);
    buf.write_all(MAGIC)?;
    buf.write_all(&[VERSION])?;

    let write_u64 = |v: u64, b: &mut Vec<u8>| -> Result<()> {
        b.write_all(&v.to_le_bytes())?;
        Ok(())
    };
    let write_i32 = |v: i32, b: &mut Vec<u8>| -> Result<()> {
        b.write_all(&v.to_le_bytes())?;
        Ok(())
    };

    write_u64(header.root_offset, &mut buf)?;
    write_u64(header.root_length, &mut buf)?;
    write_u64(header.metadata_offset, &mut buf)?;
    write_u64(header.metadata_length, &mut buf)?;
    write_u64(header.leaf_offset, &mut buf)?;
    write_u64(header.leaf_length, &mut buf)?;
    write_u64(header.data_offset, &mut buf)?;
    write_u64(header.data_length, &mut buf)?;
    write_u64(header.n_addressed_tiles, &mut buf)?;
    write_u64(header.n_tile_entries, &mut buf)?;
    write_u64(header.n_tile_contents, &mut buf)?;

    buf.push(header.clustered);
    buf.push(header.internal_compression);
    buf.push(header.tile_compression);
    buf.push(header.tile_type);
    buf.push(header.min_zoom);
    buf.push(header.max_zoom);
    write_i32(header.min_longitude, &mut buf)?;
    write_i32(header.min_latitude, &mut buf)?;
    write_i32(header.max_longitude, &mut buf)?;
    write_i32(header.max_latitude, &mut buf)?;
    buf.push(header.center_zoom);
    write_i32(header.center_longitude, &mut buf)?;
    write_i32(header.center_latitude, &mut buf)?;

    // Pad to HEADER_SIZE
    while buf.len() < HEADER_SIZE {
        buf.push(0);
    }

    file.seek(SeekFrom::Start(0))?;
    file.write_all(&buf)?;
    Ok(())
}

pub fn read_metadata_section(mut file: &File, header: &Header) -> Result<BTreeMap<String, String>> {
    if header.metadata_length == 0 {
        return Ok(BTreeMap::new());
    }
    file.seek(SeekFrom::Start(header.metadata_offset))
        .context("seek metadata")?;
    let mut data = vec![0u8; header.metadata_length as usize];
    file.read_exact(&mut data).context("read metadata")?;

    let decoded = decode_internal_bytes(data, header.internal_compression)?;

    let value: Value = serde_json::from_slice(&decoded).context("parse metadata json")?;
    let mut metadata = BTreeMap::new();
    if let Value::Object(map) = value {
        for (key, value) in map.into_iter() {
            let text = match value {
                Value::String(text) => text,
                other => other.to_string(),
            };
            metadata.insert(key, text);
        }
    }
    Ok(metadata)
}

pub fn decode_internal_bytes(data: Vec<u8>, internal_compression: u8) -> Result<Vec<u8>> {
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(data.as_slice());
        let mut decoded = Vec::new();
        decoder
            .read_to_end(&mut decoded)
            .context("decode gzip metadata")?;
        return Ok(decoded);
    }

    match internal_compression {
        0 => Ok(data),
        1 => {
            if !data.starts_with(&[0x1f, 0x8b]) {
                return Ok(data);
            }
            let mut decoder = GzDecoder::new(data.as_slice());
            let mut decoded = Vec::new();
            decoder
                .read_to_end(&mut decoded)
                .context("decode gzip metadata")?;
            Ok(decoded)
        }
        2 | 3 => {
            let mut decoder = Decompressor::new(data.as_slice(), 4096);
            let mut decoded = Vec::new();
            decoder
                .read_to_end(&mut decoded)
                .context("decode brotli metadata")?;
            Ok(decoded)
        }
        other => anyhow::bail!("unsupported PMTiles metadata compression: {other}"),
    }
}

pub fn encode_internal_bytes(data: &[u8], internal_compression: u8) -> Result<Vec<u8>> {
    match internal_compression {
        0 | 1 => Ok(data.to_vec()),
        2 => {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(data)
                .context("encode gzip internal data")?;
            encoder.finish().context("finish gzip internal data")
        }
        3 => {
            let mut compressed = Vec::new();
            {
                let mut writer = CompressorWriter::new(&mut compressed, 4096, 5, 22);
                writer
                    .write_all(data)
                    .context("encode brotli internal data")?;
            }
            Ok(compressed)
        }
        other => anyhow::bail!("unsupported PMTiles compression: {other}"),
    }
}

const BATCH_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_TILE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct BatchBytes(usize);
impl BatchBytes {
    pub(crate) fn add(&mut self, size: usize) -> bool {
        self.0 += size;
        if self.0 >= BATCH_BYTES {
            self.0 = 0;
            true
        } else {
            false
        }
    }
}

pub(crate) fn decode_batch_tile(data: &[u8], compression: u8) -> Result<Vec<u8>> {
    decode_bounded(data, compression, MAX_TILE_BYTES)
}

pub fn decode_tile_payload_pmtiles(data: &[u8], compression: u8) -> Result<Vec<u8>> {
    decode_bounded(data, compression, usize::MAX)
}

fn decode_bounded(data: &[u8], compression: u8, limit: usize) -> Result<Vec<u8>> {
    let read = |reader: &mut dyn Read, kind: &str| -> Result<Vec<u8>> {
        let mut decoded = Vec::new();
        reader
            .take((limit as u64).saturating_add(1))
            .read_to_end(&mut decoded)
            .with_context(|| format!("decode {kind} tile data"))?;
        anyhow::ensure!(decoded.len() <= limit, "decoded tile exceeds {limit} bytes");
        Ok(decoded)
    };
    if data.starts_with(&[0x1f, 0x8b]) {
        return read(&mut GzDecoder::new(data), "gzip");
    }
    match compression {
        0 | 1 => {
            anyhow::ensure!(data.len() <= limit, "decoded tile exceeds {limit} bytes");
            Ok(data.to_vec())
        }
        2 | 3 => read(&mut Decompressor::new(data, 4096), "brotli"),
        other => anyhow::bail!("unsupported PMTiles tile compression: {other}"),
    }
}

pub fn encode_tile_payload_pmtiles(data: &[u8], tile_compression: u8) -> Result<Vec<u8>> {
    encode_internal_bytes(data, tile_compression)
}

pub fn read_directory_section(
    mut file: &File,
    header: &Header,
    offset: u64,
    length: u64,
) -> Result<Vec<Entry>> {
    if length == 0 {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(offset))
        .context("seek directory")?;
    let mut data = vec![0u8; length as usize];
    file.read_exact(&mut data).context("read directory")?;
    let decoded = decode_internal_bytes(data, header.internal_compression)?;
    decode_directory(&decoded)
}

fn section_offset(base: u64, size: u64, entry: &Entry) -> Result<u64> {
    let end = entry
        .offset
        .checked_add(u64::from(entry.length))
        .context("PMTiles entry overflow")?;
    anyhow::ensure!(end <= size, "PMTiles entry outside section");
    base.checked_add(entry.offset)
        .context("PMTiles offset overflow")
}

pub(crate) fn read_leaf(file: &File, header: &Header, entry: &Entry) -> Result<Vec<Entry>> {
    anyhow::ensure!(entry.length > 0, "empty PMTiles leaf reference");
    let offset = section_offset(header.leaf_offset, header.leaf_length, entry)?;
    read_directory_section(file, header, offset, entry.length.into())
}

/// Walk the directory tree in tile ID order, yielding only payload runs.
/// The caller can time leaf reads without counting time spent skipping runs.
pub(crate) struct DirectoryCursor {
    stack: Vec<std::vec::IntoIter<Entry>>,
    previous_end: u64,
}
impl DirectoryCursor {
    pub(crate) fn new(root: Vec<Entry>) -> Self {
        Self {
            stack: vec![root.into_iter()],
            previous_end: 0,
        }
    }
    pub(crate) fn next_entry(
        &mut self,
        range: &std::ops::Range<u64>,
        mut load_leaf: impl FnMut(&Entry) -> Result<Vec<Entry>>,
    ) -> Result<Option<(std::ops::Range<u64>, Entry)>> {
        while let Some(entries) = self.stack.last_mut() {
            let Some(entry) = entries.next() else {
                self.stack.pop();
                continue;
            };
            anyhow::ensure!(entry.tile_id < zoom_start_id(32), "invalid PMTiles tile ID");
            if entry.tile_id >= range.end {
                break;
            }
            if entry.run_length == 0 {
                if entries
                    .as_slice()
                    .first()
                    .is_some_and(|e| e.tile_id <= range.start)
                {
                    continue;
                }
                anyhow::ensure!(self.stack.len() < 4, "invalid PMTiles directory depth");
                let leaf = load_leaf(&entry)?;
                self.stack.push(leaf.into_iter());
                continue;
            }
            let end = entry
                .tile_id
                .checked_add(u64::from(entry.run_length))
                .context("tile range overflow")?;
            anyhow::ensure!(
                entry.tile_id >= self.previous_end && end <= zoom_start_id(32),
                "invalid PMTiles tile range"
            );
            self.previous_end = end;
            let ids = entry.tile_id.max(range.start)..end.min(range.end);
            if ids.is_empty() {
                continue;
            }
            return Ok(Some((ids, entry)));
        }
        Ok(None)
    }
}

#[inline]
fn zoom_start_id(z: u8) -> u64 {
    ((1u128 << (2 * z)) - 1) as u64 / 3
}

#[inline]
fn zoom_of_tile_id(id: u64) -> u8 {
    // 0: 0..1, 1: 1..5, 2: 5..21, ..., z: zoom_start_id(z)..zoom_start_id(z+1)
    let mut z = 0u8;
    while z < 31 && id >= zoom_start_id(z + 1) {
        z += 1;
    }
    z
}

#[inline]
fn for_each_zoom_run(start_id: u64, run: u32, mut f: impl FnMut(u8, u64, u64)) {
    let mut id = start_id;
    let end = start_id + u64::from(run.max(1));
    while id < end {
        let z = zoom_of_tile_id(id);
        let z_end = if z < 31 {
            zoom_start_id(z + 1).min(end)
        } else {
            end
        };
        f(z, id, z_end - id);
        id = z_end;
    }
}

#[allow(clippy::too_many_arguments)]
pub fn accumulate_tile_counts(
    file: &File,
    header: &Header,
    entries: &[Entry],
    zoom_filter: Option<u8>,
    overall: &mut StatAccum,
    by_zoom: &mut BTreeMap<u8, StatAccum>,
    empty_tiles: &mut u64,
    over_limit_tiles: &mut u64,
    min_len: &mut Option<u64>,
    max_len: &mut Option<u64>,
    zoom_minmax: &mut BTreeMap<u8, (u64, u64)>,
    max_tile_bytes: u64,
    mut progress: Option<&mut ProgressTracker>,
) -> Result<()> {
    for entry in entries {
        if entry.run_length == 0 {
            if entry.length == 0 {
                continue;
            }
            let leaf_offset = header.leaf_offset + entry.offset;
            let leaf_entries =
                read_directory_section(file, header, leaf_offset, entry.length as u64)?;
            accumulate_tile_counts(
                file,
                header,
                &leaf_entries,
                zoom_filter,
                overall,
                by_zoom,
                empty_tiles,
                over_limit_tiles,
                min_len,
                max_len,
                zoom_minmax,
                max_tile_bytes,
                progress.as_deref_mut(),
            )?;
            continue;
        }
        let run = entry.run_length.max(1);
        let length = entry.length as u64;
        for_each_zoom_run(entry.tile_id, run, |z, _first_id, count| {
            if let Some(target_zoom) = zoom_filter
                && z != target_zoom
            {
                return;
            }
            let added_bytes = length * count;
            overall.tile_count += count;
            overall.total_bytes += added_bytes;
            overall.max_bytes = overall.max_bytes.max(length);
            let zoom_stat = by_zoom.entry(z).or_insert_with(|| StatAccum {
                tile_count: 0,
                total_bytes: 0,
                max_bytes: 0,
            });
            zoom_stat.tile_count += count;
            zoom_stat.total_bytes += added_bytes;
            zoom_stat.max_bytes = zoom_stat.max_bytes.max(length);
            if max_tile_bytes > 0 && length > max_tile_bytes {
                *over_limit_tiles += count;
            }
            if length <= crate::mbtiles::EMPTY_TILE_MAX_BYTES {
                *empty_tiles += count;
            }
            *min_len = Some(min_len.map_or(length, |min| min.min(length)));
            *max_len = Some(max_len.map_or(length, |max| max.max(length)));
            zoom_minmax
                .entry(z)
                .and_modify(|(min, max)| {
                    *min = (*min).min(length);
                    *max = (*max).max(length);
                })
                .or_insert((length, length));
            if let Some(progress) = progress.as_deref_mut() {
                progress.inc(count);
            }
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn build_histogram_from_entries(
    file: &File,
    header: &Header,
    entries: &[Entry],
    zoom_filter: Option<u8>,
    total_tiles_used: u64,
    total_bytes_used: u64,
    buckets: usize,
    min_len: u64,
    max_len: u64,
    max_tile_bytes: u64,
    mut progress: Option<&mut ProgressTracker>,
) -> Result<Vec<HistogramBucket>> {
    if buckets == 0 || min_len > max_len {
        return Ok(Vec::new());
    }
    let range = (max_len - min_len).max(1);
    let bucket_size = ((range as f64) / buckets as f64).ceil() as u64;
    let mut counts = vec![0u64; buckets];
    let mut bytes = vec![0u64; buckets];

    let mut stack = vec![entries.to_vec()];
    while let Some(entries) = stack.pop() {
        for entry in entries.iter() {
            if entry.run_length == 0 {
                if entry.length == 0 {
                    continue;
                }
                let leaf_offset = header.leaf_offset + entry.offset;
                let leaf_entries =
                    read_directory_section(file, header, leaf_offset, entry.length as u64)?;
                stack.push(leaf_entries);
                continue;
            }
            let length = entry.length as u64;
            let run = entry.run_length.max(1);
            let mut bucket = ((length.saturating_sub(min_len)) / bucket_size) as usize;
            if bucket >= buckets {
                bucket = buckets - 1;
            }
            for_each_zoom_run(entry.tile_id, run, |z, _first_id, count| {
                if let Some(target_zoom) = zoom_filter
                    && z != target_zoom
                {
                    return;
                }
                counts[bucket] += count;
                bytes[bucket] += length * count;
                if let Some(progress) = progress.as_deref_mut() {
                    progress.inc(count);
                }
            });
        }
    }

    let mut result = Vec::with_capacity(buckets);
    let mut accum_count = 0u64;
    let mut accum_bytes = 0u64;
    let limit_threshold = (max_tile_bytes as f64) * 0.9;

    for i in 0..buckets {
        let b_min = min_len + bucket_size * i as u64;
        let b_max = if i + 1 == buckets {
            max_len
        } else {
            (min_len + bucket_size * (i as u64 + 1)).saturating_sub(1)
        };
        accum_count += counts[i];
        accum_bytes += bytes[i];
        let running_avg = accum_bytes.checked_div(accum_count).unwrap_or_default();
        let pct_tiles = if total_tiles_used == 0 {
            0.0
        } else {
            counts[i] as f64 / total_tiles_used as f64
        };
        let pct_level_bytes = if total_bytes_used == 0 {
            0.0
        } else {
            bytes[i] as f64 / total_bytes_used as f64
        };
        let accum_pct_tiles = if total_tiles_used == 0 {
            0.0
        } else {
            accum_count as f64 / total_tiles_used as f64
        };
        let accum_pct_level_bytes = if total_bytes_used == 0 {
            0.0
        } else {
            accum_bytes as f64 / total_bytes_used as f64
        };
        let avg_over_limit = max_tile_bytes > 0 && (running_avg as f64) > max_tile_bytes as f64;
        let avg_near_limit =
            max_tile_bytes > 0 && !avg_over_limit && (running_avg as f64) >= limit_threshold;
        result.push(HistogramBucket {
            min_bytes: b_min,
            max_bytes: b_max,
            count: counts[i],
            total_bytes: bytes[i],
            running_avg_bytes: running_avg,
            pct_tiles,
            pct_level_bytes,
            accum_pct_tiles,
            accum_pct_level_bytes,
            avg_near_limit,
            avg_over_limit,
        });
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn build_zoom_histograms_from_entries(
    file: &File,
    header: &Header,
    entries: &[Entry],
    zoom_filter: Option<u8>,
    zoom_minmax: &BTreeMap<u8, (u64, u64)>,
    buckets: usize,
    max_tile_bytes: u64,
    mut progress: Option<&mut ProgressTracker>,
) -> Result<Vec<ZoomHistogram>> {
    if buckets == 0 || zoom_minmax.is_empty() {
        return Ok(Vec::new());
    }

    struct ZoomAccum {
        min_len: u64,
        max_len: u64,
        bucket_size: u64,
        counts: Vec<u64>,
        bytes: Vec<u64>,
        used_tiles: u64,
        used_bytes: u64,
    }

    let mut accums: BTreeMap<u8, ZoomAccum> = BTreeMap::new();
    for (zoom, (min_len, max_len)) in zoom_minmax.iter() {
        if let Some(target_zoom) = zoom_filter
            && *zoom != target_zoom
        {
            continue;
        }
        let range = (max_len - min_len).max(1);
        let bucket_size = ((range as f64) / buckets as f64).ceil() as u64;
        accums.insert(
            *zoom,
            ZoomAccum {
                min_len: *min_len,
                max_len: *max_len,
                bucket_size,
                counts: vec![0u64; buckets],
                bytes: vec![0u64; buckets],
                used_tiles: 0,
                used_bytes: 0,
            },
        );
    }

    let mut stack = vec![entries.to_vec()];
    while let Some(entries) = stack.pop() {
        for entry in entries.iter() {
            if entry.run_length == 0 {
                if entry.length == 0 {
                    continue;
                }
                let leaf_offset = header.leaf_offset + entry.offset;
                let leaf_entries =
                    read_directory_section(file, header, leaf_offset, entry.length as u64)?;
                stack.push(leaf_entries);
                continue;
            }
            let length = entry.length as u64;
            let run = entry.run_length.max(1);
            for_each_zoom_run(entry.tile_id, run, |z, _first_id, count| {
                if let Some(target_zoom) = zoom_filter
                    && z != target_zoom
                {
                    return;
                }
                let Some(accum) = accums.get_mut(&z) else {
                    return;
                };
                let mut bucket =
                    ((length.saturating_sub(accum.min_len)) / accum.bucket_size) as usize;
                if bucket >= buckets {
                    bucket = buckets - 1;
                }
                accum.counts[bucket] += count;
                accum.bytes[bucket] += length * count;
                accum.used_tiles += count;
                accum.used_bytes += length * count;
                if let Some(progress) = progress.as_deref_mut() {
                    progress.inc(count);
                }
            });
        }
    }

    let mut result = Vec::new();
    let limit_threshold = (max_tile_bytes as f64) * 0.9;
    for (zoom, accum) in accums.into_iter() {
        let mut buckets_vec = Vec::with_capacity(buckets);
        let mut accum_count = 0u64;
        let mut accum_bytes = 0u64;
        for i in 0..buckets {
            let b_min = accum.min_len + accum.bucket_size * i as u64;
            let b_max = if i + 1 == buckets {
                accum.max_len
            } else {
                (accum.min_len + accum.bucket_size * (i as u64 + 1)).saturating_sub(1)
            };
            accum_count += accum.counts[i];
            accum_bytes += accum.bytes[i];
            let running_avg = accum_bytes.checked_div(accum_count).unwrap_or_default();
            let pct_tiles = if accum.used_tiles == 0 {
                0.0
            } else {
                accum.counts[i] as f64 / accum.used_tiles as f64
            };
            let pct_level_bytes = if accum.used_bytes == 0 {
                0.0
            } else {
                accum.bytes[i] as f64 / accum.used_bytes as f64
            };
            let accum_pct_tiles = if accum.used_tiles == 0 {
                0.0
            } else {
                accum_count as f64 / accum.used_tiles as f64
            };
            let accum_pct_level_bytes = if accum.used_bytes == 0 {
                0.0
            } else {
                accum_bytes as f64 / accum.used_bytes as f64
            };
            let avg_over_limit = max_tile_bytes > 0 && (running_avg as f64) > max_tile_bytes as f64;
            let avg_near_limit =
                max_tile_bytes > 0 && !avg_over_limit && (running_avg as f64) >= limit_threshold;
            buckets_vec.push(HistogramBucket {
                min_bytes: b_min,
                max_bytes: b_max,
                count: accum.counts[i],
                total_bytes: accum.bytes[i],
                running_avg_bytes: running_avg,
                pct_tiles,
                pct_level_bytes,
                accum_pct_tiles,
                accum_pct_level_bytes,
                avg_near_limit,
                avg_over_limit,
            });
        }
        result.push(ZoomHistogram {
            zoom,
            buckets: buckets_vec,
        });
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn collect_top_tiles_from_entries(
    file: &File,
    header: &Header,
    entries: &[Entry],
    zoom_filter: Option<u8>,
    topn: usize,
    bucket: Option<usize>,
    list_options: Option<&TileListOptions>,
    min_len: Option<u64>,
    max_len: Option<u64>,
    histogram_buckets: usize,
    mut progress: Option<&mut ProgressTracker>,
) -> Result<(Vec<TopTile>, Vec<TopTile>)> {
    if topn == 0 && (bucket.is_none() || list_options.is_none()) {
        return Ok((Vec::new(), Vec::new()));
    }

    let mut top_heap: BinaryHeap<Reverse<(u64, u8, u32, u32)>> = BinaryHeap::new();
    let mut bucket_tiles: Vec<TopTile> = Vec::new();
    let bucket_target = bucket.unwrap_or(0);
    let bucketable = bucket.is_some()
        && list_options.is_some()
        && histogram_buckets > 0
        && min_len.is_some()
        && max_len.is_some();

    let mut stack = vec![entries.to_vec()];
    while let Some(entries) = stack.pop() {
        for entry in entries.iter() {
            if entry.run_length == 0 {
                if entry.length == 0 {
                    continue;
                }
                let leaf_offset = header.leaf_offset + entry.offset;
                let leaf_entries =
                    read_directory_section(file, header, leaf_offset, entry.length as u64)?;
                stack.push(leaf_entries);
                continue;
            }
            let length = entry.length as u64;
            let run = entry.run_length.max(1);
            let maybe_bucket = bucketable
                && histogram_bucket_index_pmtiles(length, min_len, max_len, histogram_buckets)
                    == Some(bucket_target);
            for_each_zoom_run(entry.tile_id, run, |z, first_id, count| {
                if let Some(target_zoom) = zoom_filter
                    && z != target_zoom
                {
                    return;
                }
                if let Some(progress) = progress.as_deref_mut() {
                    progress.inc(count);
                }
                if topn > 0 {
                    let could_enter = top_heap.len() < topn
                        || top_heap.peek().is_some_and(|min| length >= min.0.0);
                    if could_enter {
                        for idx in 0..count {
                            let (_tz, x, y) = tile_id_to_xyz(first_id + idx);
                            top_heap.push(Reverse((length, z, x, y)));
                            if top_heap.len() > topn {
                                top_heap.pop();
                            }
                        }
                    }
                }
                if maybe_bucket {
                    let list_options = list_options.expect("list options");
                    for idx in 0..count {
                        let (_tz, x, y) = tile_id_to_xyz(first_id + idx);
                        bucket_tiles.push(TopTile {
                            zoom: z,
                            x,
                            y,
                            bytes: length,
                        });
                        if bucket_tiles.len() > list_options.limit {
                            if list_options.sort == TileSort::Size {
                                bucket_tiles.sort_by_key(|tile| Reverse(tile.bytes));
                            } else {
                                bucket_tiles.sort_by_key(|a| (a.zoom, a.x, a.y));
                            }
                            bucket_tiles.truncate(list_options.limit);
                        }
                    }
                }
            });
        }
    }

    let mut top_tiles = top_heap
        .into_iter()
        .map(|Reverse((bytes, zoom, x, y))| TopTile { zoom, x, y, bytes })
        .collect::<Vec<_>>();
    top_tiles.sort_by_key(|tile| Reverse(tile.bytes));

    Ok((top_tiles, bucket_tiles))
}

const TILE_TYPE_MLT: u8 = 0x06;

pub(crate) fn accumulate_layers(
    map: &mut BTreeMap<String, LayerAccum>,
    tile_type: u8,
    payload: Vec<u8>,
    selected: u64,
    counts: CountOptions,
) -> Result<()> {
    accumulate_layers_with_options(map, tile_type, payload, selected, counts, true)
}

pub(crate) fn accumulate_layers_with_options(
    map: &mut BTreeMap<String, LayerAccum>,
    tile_type: u8,
    payload: Vec<u8>,
    selected: u64,
    counts: CountOptions,
    include_properties: bool,
) -> Result<()> {
    if tile_type == TILE_TYPE_MLT {
        return super::mlt::accumulate(map, &payload, selected, counts, include_properties)
            .context("decode MLT tile");
    }
    crate::counting::accumulate_mvt_with_props(map, payload, selected, counts, include_properties)
}

pub fn build_file_layer_list_pmtiles(
    file: &File,
    header: &Header,
    entries: &[Entry],
    options: &InspectOptions,
    total_tiles: u64,
    progress: Option<&mut ProgressTracker>,
) -> Result<Vec<crate::mbtiles::FileLayerSummary>> {
    counted_layers(
        file,
        header,
        entries,
        options,
        total_tiles,
        progress,
        CountOptions::default(),
    )
}
const PAR_BATCH_SIZE: usize = 256;

#[derive(Default)]
struct LayerBatchTiming {
    decompress: Duration,
    decode: Duration,
    bytes_decoded: u64,
    decoded_entries: u64,
}

struct DecodedLayerTile {
    layers: BTreeMap<String, LayerAccum>,
    decoded_len: u64,
    decompress: Duration,
    decode: Duration,
}

fn flush_layer_batch(
    batch: &mut Vec<(Vec<u8>, u64, u64)>,
    tile_type: u8,
    tile_compression: u8,
    counts: CountOptions,
    map: &mut BTreeMap<String, LayerAccum>,
    debug_timing: bool,
) -> Result<LayerBatchTiming> {
    if batch.is_empty() {
        return Ok(LayerBatchTiming::default());
    }
    let items = std::mem::take(batch);
    let results: Result<Vec<DecodedLayerTile>> = items
        .into_par_iter()
        .map(|(data, selected, id)| {
            let t_dec = debug_timing.then(Instant::now);
            let payload = decode_batch_tile(&data, tile_compression).with_context(|| {
                let (z, x, y) = tile_id_to_xyz(id);
                format!("tile {z}/{x}/{y}")
            })?;
            let decompress = t_dec.map_or(Duration::ZERO, |t| t.elapsed());
            let decoded_len = payload.len() as u64;
            let mut layers: BTreeMap<String, LayerAccum> = BTreeMap::new();
            let t_acc = debug_timing.then(Instant::now);
            accumulate_layers_with_options(
                &mut layers,
                tile_type,
                payload,
                selected,
                counts,
                true,
            )?;
            let decode = t_acc.map_or(Duration::ZERO, |t| t.elapsed());
            Ok(DecodedLayerTile {
                layers,
                decoded_len,
                decompress,
                decode,
            })
        })
        .collect();
    let mut timing = LayerBatchTiming::default();
    for tile in results? {
        timing.bytes_decoded += tile.decoded_len;
        timing.decompress += tile.decompress;
        timing.decode += tile.decode;
        timing.decoded_entries += 1;
        for (name, accum) in tile.layers {
            map.entry(name).or_default().merge(accum);
        }
    }
    Ok(timing)
}

fn counted_layers(
    mut file: &File,
    header: &Header,
    entries: &[Entry],
    options: &InspectOptions,
    total_tiles: u64,
    mut progress: Option<&mut ProgressTracker>,
    counts: CountOptions,
) -> Result<Vec<crate::mbtiles::FileLayerSummary>> {
    if !options.include_layer_list && !counts.enabled() {
        return Ok(Vec::new());
    }

    let mut map: BTreeMap<String, LayerAccum> = BTreeMap::new();
    let mut index: u64 = 0;
    let mut stack = vec![entries.to_vec()];

    let debug_timing = tracing::enabled!(tracing::Level::DEBUG);
    let mut io_elapsed = Duration::ZERO;
    let mut decompress_elapsed = Duration::ZERO;
    let mut decode_elapsed = Duration::ZERO;
    let mut dir_elapsed = Duration::ZERO;
    let mut decoded_entries = 0u64;
    let mut dir_reads = 0u64;
    let mut bytes_read = 0u64;
    let mut bytes_decoded = 0u64;
    let mut budget = BatchBytes::default();
    let mut batch: Vec<(Vec<u8>, u64, u64)> = Vec::with_capacity(PAR_BATCH_SIZE);

    while let Some(entries) = stack.pop() {
        for entry in entries.iter() {
            if entry.run_length == 0 {
                if entry.length == 0 {
                    continue;
                }
                let t0 = debug_timing.then(Instant::now);
                let leaf_offset = header.leaf_offset + entry.offset;
                let leaf_entries =
                    read_directory_section(file, header, leaf_offset, entry.length as u64)?;
                if let Some(t0) = t0 {
                    dir_elapsed += t0.elapsed();
                    dir_reads += 1;
                }
                stack.push(leaf_entries);
                continue;
            }
            let run = entry.run_length.max(1);
            let mut first_id = 0;
            let mut selected = 0u64;
            for idx in 0..run {
                let tile_id = entry.tile_id + idx as u64;
                let (z, _x, _y) = tile_id_to_xyz(tile_id);
                if let Some(target_zoom) = options.zoom
                    && z != target_zoom
                {
                    continue;
                }
                index += 1;
                if let Some(progress) = progress.as_deref_mut() {
                    progress.inc(1);
                }
                if include_sample(index, total_tiles, options.sample.as_ref()) {
                    if selected == 0 {
                        first_id = tile_id;
                    }
                    selected += 1;
                }
            }
            if selected == 0 {
                continue;
            }
            let t_io = debug_timing.then(Instant::now);
            if entry.length as usize > MAX_TILE_BYTES {
                let (z, x, y) = tile_id_to_xyz(first_id);
                anyhow::bail!("tile {z}/{x}/{y} exceeds {MAX_TILE_BYTES} stored bytes");
            }
            let data_offset = header.data_offset + entry.offset;
            let mut data = vec![0u8; entry.length as usize];
            file.seek(SeekFrom::Start(data_offset))
                .context("seek tile data")?;
            file.read_exact(&mut data).context("read tile data")?;
            if let Some(t_io) = t_io {
                io_elapsed += t_io.elapsed();
                bytes_read += data.len() as u64;
            }
            batch.push((data, selected, first_id));
            if budget.add(entry.length as usize) || batch.len() >= PAR_BATCH_SIZE {
                budget = BatchBytes::default();
                let bt = flush_layer_batch(
                    &mut batch,
                    header.tile_type,
                    header.tile_compression,
                    counts,
                    &mut map,
                    debug_timing,
                )?;
                decompress_elapsed += bt.decompress;
                decode_elapsed += bt.decode;
                bytes_decoded += bt.bytes_decoded;
                decoded_entries += bt.decoded_entries;
            }
        }
    }
    let bt = flush_layer_batch(
        &mut batch,
        header.tile_type,
        header.tile_compression,
        counts,
        &mut map,
        debug_timing,
    )?;
    decompress_elapsed += bt.decompress;
    decode_elapsed += bt.decode;
    bytes_decoded += bt.bytes_decoded;
    decoded_entries += bt.decoded_entries;
    if debug_timing {
        tracing::debug!(
            phase = "counted_layers",
            decoded_entries,
            dir_reads,
            bytes_read,
            bytes_decoded,
            dir_ms = dir_elapsed.as_secs_f64() * 1000.0,
            io_ms = io_elapsed.as_secs_f64() * 1000.0,
            decompress_ms = decompress_elapsed.as_secs_f64() * 1000.0,
            decode_accum_ms = decode_elapsed.as_secs_f64() * 1000.0,
            "pmtiles layer decode timing"
        );
    }

    let mut result = map
        .into_iter()
        .map(|(name, accum)| accum.summary(name, counts))
        .collect::<Vec<_>>();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(result)
}

pub fn ensure_pmtiles_path(path: &Path) -> Result<()> {
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("pmtiles") {
        Ok(())
    } else {
        anyhow::bail!("only .pmtiles paths are supported in v0.0.3");
    }
}

pub fn ensure_mbtiles_path(path: &Path) -> Result<()> {
    let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("mbtiles") {
        Ok(())
    } else {
        anyhow::bail!("only .mbtiles paths are supported");
    }
}

fn read_target_tile(
    mut file: &File,
    header: &Header,
    mut entries: Vec<Entry>,
    coord: TileCoord,
) -> Result<(u64, Vec<u8>)> {
    anyhow::ensure!(
        coord.zoom <= 31 && coord.x < (1u32 << coord.zoom) && coord.y < (1u32 << coord.zoom),
        "invalid tile coordinates"
    );
    let id = tile_id_from_xyz(coord.zoom, coord.x, coord.y);
    // PMTiles v3 directories are sorted by the first tile ID in each range.
    for _ in 0..4 {
        let end = entries.partition_point(|e| e.tile_id <= id);
        let Some(entry) = entries[..end].last() else {
            break;
        };
        if entry.run_length == 0 {
            entries = read_directory_section(
                file,
                header,
                header.leaf_offset + entry.offset,
                entry.length.into(),
            )?;
        } else if id - entry.tile_id < u64::from(entry.run_length) {
            let mut data = vec![0; entry.length as usize];
            file.seek(SeekFrom::Start(header.data_offset + entry.offset))?;
            file.read_exact(&mut data).context("read tile data")?;
            return Ok((id, data));
        } else {
            break;
        }
    }
    anyhow::bail!(
        "tile not found: z={} x={} y={}",
        coord.zoom,
        coord.x,
        coord.y
    )
}

fn inspect_tile(
    file: &File,
    header: &Header,
    entries: Vec<Entry>,
    options: &InspectOptions,
) -> Result<TileSummary> {
    let coord = options.tile.context("tile summary requires coordinates")?;
    let (_, data) = read_target_tile(file, header, entries, coord)?;
    let payload = decode_tile_payload_pmtiles(&data, header.tile_compression)?;
    let mut map = BTreeMap::new();
    accumulate_layers(
        &mut map,
        header.tile_type,
        payload,
        1,
        CountOptions::default(),
    )?;
    let mut keys = HashSet::new();
    let mut values = HashSet::new();
    let mut layers = Vec::new();
    for (name, layer) in map {
        if !options.layers.is_empty() && !options.layers.contains(&name) {
            continue;
        }
        let mut property_keys: Vec<_> = layer.property_keys.into_iter().collect();
        property_keys.sort();
        keys.extend(property_keys.iter().cloned());
        let property_value_count = layer.property_values.len();
        values.extend(layer.property_values);
        layers.push(LayerSummary {
            name,
            feature_count: layer.feature_count as usize,
            vertex_count: layer.vertex_count,
            property_key_count: property_keys.len(),
            property_keys,
            property_value_count,
        });
    }
    Ok(TileSummary {
        zoom: coord.zoom,
        x: coord.x,
        y: coord.y,
        tile_bytes: data.len() as u64,
        layer_count: layers.len(),
        total_features: layers.iter().map(|l| l.feature_count).sum(),
        vertex_count: layers.iter().map(|l| l.vertex_count).sum(),
        property_key_count: keys.len(),
        property_value_count: values.len(),
        layers,
    })
}

pub fn inspect_pmtiles_with_options(
    path: &Path,
    options: &InspectOptions,
) -> Result<MbtilesReport> {
    inspect_pmtiles_with_counts(path, options, CountOptions::default())
}

pub fn inspect_pmtiles_with_counts(
    path: &Path,
    options: &InspectOptions,
    counts: CountOptions,
) -> Result<MbtilesReport> {
    ensure_pmtiles_path(path)?;
    let debug_timing = tracing::enabled!(tracing::Level::DEBUG);
    let t_total = Instant::now();
    let t_open = Instant::now();
    let file = File::open(path)
        .with_context(|| format!("failed to open input pmtiles: {}", path.display()))?;
    let header = read_header(&file).context("read header")?;
    let metadata = read_metadata_section(&file, &header)?;

    let root_entries =
        read_directory_section(&file, &header, header.root_offset, header.root_length)
            .context("read root directory")?;
    if debug_timing {
        tracing::debug!(
            phase = "open_and_root",
            ms = t_open.elapsed().as_secs_f64() * 1000.0,
            root_entries = root_entries.len(),
            "inspect_pmtiles timing"
        );
    }
    let total_estimate = header
        .n_addressed_tiles
        .max(header.n_tile_entries)
        .max(header.n_tile_contents);
    let use_bar = options.zoom.is_none() && total_estimate > 0;
    let mut overall = StatAccum {
        tile_count: 0,
        total_bytes: 0,
        max_bytes: 0,
    };
    let mut by_zoom: BTreeMap<u8, StatAccum> = BTreeMap::new();
    let mut empty_tiles = 0u64;
    let mut over_limit_tiles = 0u64;
    let mut min_len: Option<u64> = None;
    let mut max_len: Option<u64> = None;
    let mut zoom_minmax: BTreeMap<u8, (u64, u64)> = BTreeMap::new();
    let mut counting_progress = progress_for_phase(
        "counting tiles",
        total_estimate,
        use_bar,
        options.no_progress,
    );
    let t_counts = Instant::now();
    accumulate_tile_counts(
        &file,
        &header,
        &root_entries,
        options.zoom,
        &mut overall,
        &mut by_zoom,
        &mut empty_tiles,
        &mut over_limit_tiles,
        &mut min_len,
        &mut max_len,
        &mut zoom_minmax,
        options.max_tile_bytes,
        counting_progress.as_mut(),
    )?;
    if debug_timing {
        tracing::debug!(
            phase = "accumulate_tile_counts",
            ms = t_counts.elapsed().as_secs_f64() * 1000.0,
            tile_count = overall.tile_count,
            "inspect_pmtiles timing"
        );
    }
    if let Some(progress) = counting_progress {
        progress.finish();
    }

    let t_hist = Instant::now();
    let histogram = match (min_len, max_len) {
        (Some(min_len), Some(max_len)) => {
            let mut histogram_progress = progress_for_phase(
                "processing histogram",
                total_estimate,
                use_bar,
                options.no_progress,
            );
            let histogram = build_histogram_from_entries(
                &file,
                &header,
                &root_entries,
                options.zoom,
                overall.tile_count,
                overall.total_bytes,
                options.histogram_buckets,
                min_len,
                max_len,
                options.max_tile_bytes,
                histogram_progress.as_mut(),
            )?;
            if let Some(progress) = histogram_progress {
                progress.finish();
            }
            histogram
        }
        _ => Vec::new(),
    };
    if debug_timing {
        tracing::debug!(
            phase = "build_histogram",
            ms = t_hist.elapsed().as_secs_f64() * 1000.0,
            "inspect_pmtiles timing"
        );
    }

    let needs_top_tiles =
        options.topn > 0 || (options.bucket.is_some() && options.list_tiles.is_some());
    let mut top_tiles_progress = if needs_top_tiles {
        progress_for_phase(
            "processing top tiles",
            total_estimate,
            use_bar,
            options.no_progress,
        )
    } else {
        None
    };
    let t_top = Instant::now();
    let (top_tiles, bucket_tiles) = collect_top_tiles_from_entries(
        &file,
        &header,
        &root_entries,
        options.zoom,
        options.topn,
        options.bucket,
        options.list_tiles.as_ref(),
        min_len,
        max_len,
        options.histogram_buckets,
        top_tiles_progress.as_mut(),
    )?;
    if debug_timing {
        tracing::debug!(
            phase = "collect_top_tiles",
            ms = t_top.elapsed().as_secs_f64() * 1000.0,
            "inspect_pmtiles timing"
        );
    }
    if let Some(progress) = top_tiles_progress {
        progress.finish();
    }

    let mut histograms_by_zoom_progress = progress_for_phase(
        "processing histogram by zoom",
        total_estimate,
        use_bar,
        options.no_progress,
    );
    let t_zhist = Instant::now();
    let histograms_by_zoom = build_zoom_histograms_from_entries(
        &file,
        &header,
        &root_entries,
        options.zoom,
        &zoom_minmax,
        options.histogram_buckets,
        options.max_tile_bytes,
        histograms_by_zoom_progress.as_mut(),
    )?;
    if debug_timing {
        tracing::debug!(
            phase = "build_zoom_histograms",
            ms = t_zhist.elapsed().as_secs_f64() * 1000.0,
            "inspect_pmtiles timing"
        );
    }
    if let Some(progress) = histograms_by_zoom_progress {
        progress.finish();
    }
    let mut layers_progress = if options.include_layer_list || counts.enabled() {
        progress_for_phase(
            "processing layers",
            total_estimate,
            use_bar,
            options.no_progress,
        )
    } else {
        None
    };
    let t_layers = Instant::now();
    let mut file_layers = counted_layers(
        &file,
        &header,
        &root_entries,
        options,
        overall.tile_count,
        layers_progress.as_mut(),
        counts,
    )?;
    if debug_timing {
        tracing::debug!(
            phase = "counted_layers_total",
            ms = t_layers.elapsed().as_secs_f64() * 1000.0,
            total_ms = t_total.elapsed().as_secs_f64() * 1000.0,
            "inspect_pmtiles timing"
        );
    }
    if let Some(progress) = layers_progress {
        progress.finish();
    }
    if !options.layers.is_empty() {
        let filter: HashSet<&str> = options.layers.iter().map(|s| s.as_str()).collect();
        file_layers.retain(|layer| filter.contains(layer.name.as_str()));
    }

    let by_zoom = by_zoom
        .into_iter()
        .map(|(zoom, stats)| MbtilesZoomStats {
            zoom,
            stats: stats.into_stats(),
        })
        .collect::<Vec<_>>();

    let overall_stats = overall.into_stats();
    let empty_ratio = if overall_stats.tile_count == 0 {
        0.0
    } else {
        empty_tiles as f64 / overall_stats.tile_count as f64
    };

    let bucket_count = options
        .bucket
        .and_then(|idx| histogram.get(idx).map(|b| b.count));

    let recommended_buckets = if options.recommend {
        let mut indices = histogram
            .iter()
            .enumerate()
            .filter_map(|(idx, bucket)| {
                if bucket.avg_over_limit {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if indices.is_empty() {
            indices = histogram
                .iter()
                .enumerate()
                .filter_map(|(idx, bucket)| {
                    if bucket.avg_near_limit {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
        }
        indices
    } else {
        Vec::new()
    };

    Ok(MbtilesReport {
        metadata,
        overall: overall_stats,
        by_zoom,
        empty_tiles,
        empty_ratio,
        over_limit_tiles,
        sampled: false,
        sample_total_tiles: 0,
        sample_used_tiles: 0,
        histogram,
        histograms_by_zoom,
        file_layers,
        top_tiles,
        bucket_count,
        bucket_tiles,
        tile_summary: options
            .summary
            .then(|| inspect_tile(&file, &header, root_entries, options))
            .transpose()?,
        recommended_buckets,
        top_tile_summaries: Vec::new(),
    })
}

pub fn prune_pmtiles_layer_only(
    input: &Path,
    output: &Path,
    style: &crate::style::MapboxStyle,
    apply_filters: bool,
    keep_unknown_filters: bool,
) -> Result<PruneStats> {
    prune_pmtiles_with_options(
        input,
        output,
        style,
        apply_filters,
        keep_unknown_filters,
        false,
    )
}

pub fn prune_pmtiles_with_options(
    input: &Path,
    output: &Path,
    style: &crate::style::MapboxStyle,
    apply_filters: bool,
    keep_unknown_filters: bool,
    drop_empty_tiles: bool,
) -> Result<PruneStats> {
    ensure_pmtiles_path(input)?;
    ensure_pmtiles_path(output)?;
    crate::format::ensure_distinct_output(input, output)?;

    let file = File::open(input)
        .with_context(|| format!("failed to open input pmtiles: {}", input.display()))?;
    let header = read_header(&file).context("read header")?;
    if header.tile_type == TILE_TYPE_MLT {
        let pruner = super::mlt::Pruner {
            style,
            apply_filters,
            keep_unknown: keep_unknown_filters,
            retained: HashSet::new(),
        };
        return super::optimize_mlt::write(&file, header, output, pruner, drop_empty_tiles);
    }
    let root_entries =
        read_directory_section(&file, &header, header.root_offset, header.root_length)?;

    let mut retained = HashSet::new();
    let keep_layers = style.source_layers();
    let mut stats = PruneStats::default();
    let mut tiles: Vec<(u64, Vec<u8>)> = Vec::new();

    let mut stack = vec![root_entries];
    let mut file = file;
    while let Some(entries) = stack.pop() {
        for entry in entries {
            if entry.run_length == 0 {
                if entry.length == 0 {
                    continue;
                }
                let leaf_offset = header.leaf_offset + entry.offset;
                let leaf_entries =
                    read_directory_section(&file, &header, leaf_offset, entry.length as u64)?;
                stack.push(leaf_entries);
                continue;
            }
            let data_offset = header.data_offset + entry.offset;
            let mut data = vec![0u8; entry.length as usize];
            file.seek(SeekFrom::Start(data_offset))
                .context("seek tile")?;
            file.read_exact(&mut data).context("read tile data")?;
            let payload = decode_tile_payload_pmtiles(&data, header.tile_compression)?;
            let run = entry.run_length.max(1);
            for idx in 0..run {
                let tile_id = entry.tile_id + idx as u64;
                let (z, _x, _y) = tile_id_to_xyz(tile_id);
                let encoded = prune_recording_layers(
                    &payload,
                    z,
                    style,
                    &keep_layers,
                    apply_filters,
                    keep_unknown_filters,
                    (&mut stats, Some(&mut retained)),
                )?;
                if drop_empty_tiles && encoded.empty {
                    continue;
                }
                let tile_data =
                    encode_tile_payload_pmtiles(&encoded.bytes, header.tile_compression)?;
                tiles.push((tile_id, tile_data));
            }
        }
    }

    tiles.sort_by_key(|a| a.0);
    let mut entries = Vec::with_capacity(tiles.len());
    let mut data_section = Vec::new();
    for (tile_id, data) in tiles.iter() {
        let offset = data_section.len() as u64;
        let length = data.len() as u32;
        data_section.extend_from_slice(data);
        entries.push(Entry {
            tile_id: *tile_id,
            offset,
            length,
            run_length: 1,
        });
    }

    // Both vector formats derive the metadata and directory from retained content.
    let mut header = header;
    if entries.is_empty() {
        header.min_zoom = 0;
        header.max_zoom = 0;
        header.center_zoom = 0;
    }
    super::optimize_mlt::write_archive(
        &file,
        header,
        output,
        &retained,
        &entries,
        data_section.as_slice(),
    )?;
    Ok(stats)
}

// A single-tile archive should open on the selected XYZ tile, even if the
// original archive was centered on a different continent.
fn set_tile_bounds(header: &mut Header, coord: TileCoord) {
    let scale = 2_f64.powi(i32::from(coord.zoom));
    let x = f64::from(coord.x);
    let y = f64::from(coord.y);
    let longitude = |x: f64| ((x / scale * 360.0 - 180.0) * 1e7).round() as i32;
    let latitude = |y: f64| {
        ((std::f64::consts::PI * (1.0 - 2.0 * y / scale))
            .sinh()
            .atan()
            .to_degrees()
            * 1e7)
            .round() as i32
    };
    header.min_longitude = longitude(x);
    header.max_longitude = longitude(x + 1.0);
    header.min_latitude = latitude(y + 1.0);
    header.max_latitude = latitude(y);
    header.center_longitude = longitude(x + 0.5);
    header.center_latitude = latitude(y + 0.5);
}

pub fn simplify_pmtiles_tile(
    input: &Path,
    output: &Path,
    coord: crate::mbtiles::TileCoord,
    layers: &[String],
    tolerance: Option<f64>,
) -> Result<crate::mbtiles::SimplifyStats> {
    ensure_pmtiles_path(input)?;
    ensure_pmtiles_path(output)?;
    crate::format::ensure_distinct_output(input, output)?;

    let file = File::open(input)
        .with_context(|| format!("failed to open input pmtiles: {}", input.display()))?;
    let header = read_header(&file).context("read header")?;
    let root_entries =
        read_directory_section(&file, &header, header.root_offset, header.root_length)?;
    let (target_id, data) = read_target_tile(&file, &header, root_entries, coord)?;
    let payload = decode_tile_payload_pmtiles(&data, header.tile_compression)?;
    let keep_layers: HashSet<String> = layers.iter().cloned().collect();
    if header.tile_type == TILE_TYPE_MLT {
        let mut header = header;
        set_tile_bounds(&mut header, coord);
        let mut retained = HashSet::new();
        let (filtered, stats) =
            super::mlt::simplify(&payload, &keep_layers, tolerance, &mut retained)
                .context("simplify MLT tile")?;
        let encoded = if filtered == payload {
            data
        } else {
            encode_tile_payload_pmtiles(&filtered, header.tile_compression)?
        };
        let entry = Entry {
            tile_id: target_id,
            offset: 0,
            length: encoded.len().try_into()?,
            run_length: 1,
        };
        super::optimize_mlt::write_archive(
            &file,
            header,
            output,
            &retained,
            &[entry],
            encoded.as_slice(),
        )?;
        return Ok(stats);
    }
    let metadata = read_metadata_section(&file, &header)?;
    let (filtered, stats) = simplify_tile_payload(&payload, &keep_layers, tolerance)?;
    let tile_data = encode_tile_payload_pmtiles(&filtered, header.tile_compression)?;

    let entry = Entry {
        tile_id: target_id,
        offset: 0,
        length: tile_data.len() as u32,
        run_length: 1,
    };
    let dir_bytes = encode_directory(&[entry])?;
    let dir_section = encode_internal_bytes(&dir_bytes, header.internal_compression)?;
    let metadata_bytes = if metadata.is_empty() {
        Vec::new()
    } else {
        let mut map = serde_json::Map::new();
        for (key, value) in metadata.into_iter() {
            map.insert(key, Value::String(value));
        }
        let json = Value::Object(map).to_string();
        encode_internal_bytes(json.as_bytes(), header.internal_compression)?
    };
    let header = build_header_with_metadata(
        dir_section.len() as u64,
        metadata_bytes.len() as u64,
        tile_data.len() as u64,
        1,
        coord.zoom,
        coord.zoom,
        header.internal_compression,
        header.tile_compression,
        header.tile_type,
    );

    let staged = crate::archive_output::stage(output)?;
    let file = File::create(&staged)
        .with_context(|| format!("failed to create output pmtiles: {}", output.display()))?;
    write_header(&file, &header)?;

    let mut file = file;
    file.seek(SeekFrom::Start(header.root_offset))
        .context("seek root directory")?;
    file.write_all(&dir_section)
        .context("write root directory")?;

    if !metadata_bytes.is_empty() {
        file.seek(SeekFrom::Start(header.metadata_offset))
            .context("seek metadata")?;
        file.write_all(&metadata_bytes).context("write metadata")?;
    }

    file.seek(SeekFrom::Start(header.data_offset))
        .context("seek data")?;
    file.write_all(&tile_data).context("write data")?;

    drop(file);
    crate::archive_output::publish_pm(staged, output)?;
    Ok(stats)
}

pub fn mbtiles_to_pmtiles(input: &Path, output: &Path) -> Result<()> {
    ensure_mbtiles_path(input)?;
    ensure_pmtiles_path(output)?;
    crate::format::ensure_distinct_output(input, output)?;

    let conn = Connection::open(input)
        .with_context(|| format!("failed to open input mbtiles: {}", input.display()))?;

    let mut stmt = conn
        .prepare(
            "SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles ORDER BY zoom_level, tile_column, tile_row",
        )
        .context("prepare tiles")?;
    let mut rows = stmt.query([]).context("query tiles")?;

    let mut tiles = Vec::new();
    let mut min_zoom = u8::MAX;
    let mut max_zoom = u8::MIN;
    while let Some(row) = rows.next().context("read tile row")? {
        let z: u8 = row.get::<_, u8>(0)?;
        let x: u32 = row.get::<_, u32>(1)?;
        let tms_row: u32 = row.get(2)?;
        anyhow::ensure!(
            z <= 31 && x < 1u32 << z && tms_row < 1u32 << z,
            "invalid MBTiles coordinate {z}/{x}/{tms_row}"
        );
        let y = (1u32 << z) - 1 - tms_row;
        let data: Vec<u8> = row.get::<_, Vec<u8>>(3)?;
        min_zoom = min_zoom.min(z);
        max_zoom = max_zoom.max(z);
        let tile_id = tile_id_from_xyz(z, x, y);
        tiles.push((tile_id, data));
    }

    tiles.sort_by_key(|a| a.0);

    let mut entries = Vec::with_capacity(tiles.len());
    let mut data_section = Vec::new();
    for (tile_id, data) in tiles.iter() {
        let offset = data_section.len() as u64;
        let length = data.len() as u32;
        data_section.extend_from_slice(data);
        entries.push(Entry {
            tile_id: *tile_id,
            offset,
            length,
            run_length: 1,
        });
    }

    // Use gzip for index and metadata so readers expecting gzip can open the archive.
    const GZIP: u8 = 2;
    let (dir_bytes, leaves) = super::optimize_mlt::directories(&entries, GZIP)?;
    let mut header = build_header(
        dir_bytes.len() as u64,
        data_section.len() as u64,
        entries.len() as u64,
        if min_zoom == u8::MAX { 0 } else { min_zoom },
        if max_zoom == u8::MIN { 0 } else { max_zoom },
    );

    let gzip = |bytes: &[u8]| bytes.starts_with(&[0x1f, 0x8b]);
    let compressed = tiles.first().is_some_and(|(_, data)| gzip(data));
    anyhow::ensure!(
        tiles.iter().all(|(_, data)| gzip(data) == compressed),
        "mixed gzip and uncompressed tiles"
    );
    header.tile_compression = if compressed { 2 } else { 1 };
    header.internal_compression = GZIP;
    header.clustered = 1;

    let metadata = super::copy_metadata::from_mbtiles(&conn, &mut header)?;
    header.leaf_offset = header.data_offset;
    header.leaf_length = leaves.len() as u64;
    header.data_offset += header.leaf_length;
    let staged = crate::archive_output::stage(output)?;
    let file = File::create(&staged)
        .with_context(|| format!("failed to create output pmtiles: {}", output.display()))?;
    write_header(&file, &header)?;

    let mut file = file;
    file.seek(SeekFrom::Start(header.root_offset))
        .context("seek root directory")?;
    file.write_all(&dir_bytes).context("write root directory")?;

    file.write_all(&metadata).context("write metadata")?;
    file.write_all(&leaves).context("write leaf directories")?;
    file.seek(SeekFrom::Start(header.data_offset))
        .context("seek data")?;
    file.write_all(&data_section).context("write data")?;

    drop(file);
    crate::archive_output::publish_pm(staged, output)?;
    Ok(())
}

pub fn pmtiles_to_mbtiles(input: &Path, output: &Path) -> Result<()> {
    ensure_pmtiles_path(input)?;
    ensure_mbtiles_path(output)?;
    crate::format::ensure_distinct_output(input, output)?;

    let file = File::open(input)
        .with_context(|| format!("failed to open input pmtiles: {}", input.display()))?;
    let header = read_header(&file).context("read header")?;
    anyhow::ensure!(
        header.tile_type != TILE_TYPE_MLT,
        "MLT is supported in PMTiles only. Cannot copy MLT to MBTiles."
    );

    let mut file = file;
    let root = read_directory_section(&file, &header, header.root_offset, header.root_length)?;
    let mut directory = DirectoryCursor::new(root);

    let staged = crate::archive_output::stage(output)?;
    let mut output_conn = Connection::open(&staged)
        .with_context(|| format!("failed to open output mbtiles: {}", output.display()))?;
    output_conn
        .execute_batch(
            "
            CREATE TABLE metadata (name TEXT, value TEXT);
            CREATE TABLE tiles (
                zoom_level INTEGER,
                tile_column INTEGER,
                tile_row INTEGER,
                tile_data BLOB
            );
            ",
        )
        .context("create output schema")?;

    let tx = output_conn
        .transaction()
        .context("begin output transaction")?;
    super::copy_metadata::to_mbtiles(&file, &header, &tx)?;

    let range = 0..zoom_start_id(32);
    while let Some((ids, entry)) = directory.next_entry(&range, |e| read_leaf(&file, &header, e))? {
        let data_offset = section_offset(header.data_offset, header.data_length, &entry)?;
        file.seek(SeekFrom::Start(data_offset))
            .context("seek tile")?;
        let mut data = vec![0; entry.length as usize];
        file.read_exact(&mut data).context("read tile data")?;
        for tile_id in ids {
            let (z, x, y) = tile_id_to_xyz(tile_id);
            let tms_row = (1u32 << z) - 1 - y;
            tx.execute(
                "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (?1, ?2, ?3, ?4)",
                (z as i64, x as i64, tms_row as i64, data.as_slice()),
            )
            .context("insert tile")?;
        }
    }

    tx.commit().context("commit output")?;
    crate::archive_output::publish_mb(output_conn, staged, output)?;
    Ok(())
}

#[test]
fn bounds_parallel_tile_batches_and_expansion() {
    let mut bytes = BatchBytes::default();
    assert!(!bytes.add(10));
    assert!(bytes.add(BATCH_BYTES - 10));
    assert!(!bytes.add(1));
    let compressed = encode_tile_payload_pmtiles(&[0; 1025], 2).unwrap();
    assert!(
        decode_bounded(&compressed, 2, 1024)
            .unwrap_err()
            .to_string()
            .contains("1024")
    );
    assert_eq!(decode_bounded(&compressed, 2, 1025).unwrap().len(), 1025);
}
