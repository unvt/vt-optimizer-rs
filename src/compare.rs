//! Merge ordered PMTiles directories without materializing an archive-wide XYZ index.
pub mod layer_stats;
use crate::{
    cli::CompareArgs,
    mbtiles::parse_tile_spec,
    pmtiles::{
        Entry, Header, LayerAccum, accumulate_layers_with_options, decode_batch_tile,
        read_directory_section, read_header, tile_id_from_xyz, tile_id_to_xyz,
    },
};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
    fs::File,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Serialize)]
struct Archive {
    path: PathBuf,
    file_bytes: u64,
    tile_type: String,
    compression: String,
    min_zoom: u8,
    max_zoom: u8,
}

#[derive(Default, Serialize)]
struct Counts {
    tiles_a: u64,
    tiles_b: u64,
    common: u64,
    only_a: u64,
    only_b: u64,
    bytes_a: u64,
    bytes_b: u64,
}
impl Counts {
    fn add(&mut self, n: u64, a: Option<u32>, b: Option<u32>) {
        match (a, b) {
            (Some(_), Some(_)) => self.common += n,
            (Some(_), None) => self.only_a += n,
            (None, Some(_)) => self.only_b += n,
            _ => unreachable!(),
        }
        self.tiles_a = self.common + self.only_a;
        self.tiles_b = self.common + self.only_b;
        self.bytes_a += n * u64::from(a.unwrap_or_default());
        self.bytes_b += n * u64::from(b.unwrap_or_default());
    }
}
#[derive(Default, Serialize)]
struct Layer {
    #[serde(skip_serializing_if = "Option::is_none")]
    parts_a: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parts_b: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_length_px_a: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_length_px_b: Option<f64>,
    features_a: u64,
    features_b: u64,
    vertices_a: u64,
    vertices_b: u64,
}
#[derive(Serialize)]
struct Change {
    tile: String,
    bytes_a: u32,
    bytes_b: u32,
    delta_bytes: i64,
}
#[derive(Default, Serialize)]
struct ContentCounts {
    identical: u64,
    same_decompressed: u64,
    different: u64,
}

#[derive(Default, Serialize)]
struct ContentReport {
    total: ContentCounts,
    by_zoom: BTreeMap<u8, ContentCounts>,
    different_examples: Vec<String>,
}

#[derive(Clone, Copy)]
enum ContentMatch {
    Identical,
    SameDecompressed,
    Different,
}

struct ContentItem {
    raw_a: Vec<u8>,
    raw_b: Vec<u8>,
    zoom: u8,
    ids: Range<u64>,
}

fn flush_content_batch(
    batch: &mut Vec<ContentItem>,
    comp_a: u8,
    comp_b: u8,
    topn: usize,
    content: &mut ContentReport,
) -> Result<()> {
    if batch.is_empty() {
        return Ok(());
    }
    let items = std::mem::take(batch);
    let results: Result<Vec<(u8, Range<u64>, ContentMatch)>> = items
        .into_par_iter()
        .map(|item| {
            let status = if item.raw_a == item.raw_b {
                ContentMatch::Identical
            } else {
                let first = xyz(item.ids.start);
                let dec_a = decode_batch_tile(&item.raw_a, comp_a)
                    .with_context(|| format!("decode A tile {first}"))?;
                let dec_b = decode_batch_tile(&item.raw_b, comp_b)
                    .with_context(|| format!("decode B tile {first}"))?;
                if dec_a == dec_b {
                    ContentMatch::SameDecompressed
                } else {
                    ContentMatch::Different
                }
            };
            Ok((item.zoom, item.ids, status))
        })
        .collect();
    for (zoom, ids, status) in results? {
        let count = ids.end - ids.start;
        let z = content.by_zoom.entry(zoom).or_default();
        match status {
            ContentMatch::Identical => {
                content.total.identical += count;
                z.identical += count;
            }
            ContentMatch::SameDecompressed => {
                content.total.same_decompressed += count;
                z.same_decompressed += count;
            }
            ContentMatch::Different => {
                content.total.different += count;
                z.different += count;
                let remaining = topn.saturating_sub(content.different_examples.len());
                if remaining > 0 {
                    content
                        .different_examples
                        .extend(ids.take(remaining).map(xyz));
                }
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Report {
    a: Archive,
    b: Archive,
    total: Counts,
    by_zoom: BTreeMap<u8, Counts>,
    only_a_examples: Vec<String>,
    only_b_examples: Vec<String>,
    largest_changes: Vec<Change>,
    layers: Option<BTreeMap<String, Layer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<ContentReport>,
}

// The exclusive upper bound of z31 is (2^64 - 1) / 3.
fn zoom_start(z: u8) -> u64 {
    ((1u128 << (2 * z)) - 1) as u64 / 3
}
fn selection(args: &CompareArgs) -> Result<Range<u64>> {
    if let Some(spec) = &args.tile {
        let c = parse_tile_spec(spec)?;
        ensure!(
            c.zoom <= 31 && c.x < 1 << c.zoom && c.y < 1 << c.zoom,
            "invalid XYZ tile: {spec}"
        );
        let id = tile_id_from_xyz(c.zoom, c.x, c.y);
        Ok(id..id + 1)
    } else if let Some(z) = args.zoom {
        Ok(zoom_start(z)..zoom_start(z + 1))
    } else {
        Ok(0..zoom_start(32))
    }
}

#[derive(Default)]
struct CursorTiming {
    dir_reads: u64,
    dir_elapsed: Duration,
    decoded_entries: u64,
    bytes_read: u64,
    bytes_decoded: u64,
    io_elapsed: Duration,
    decompress_elapsed: Duration,
    decode_elapsed: Duration,
    merge_elapsed: Duration,
}

const PAR_BATCH_SIZE: usize = 256;

struct Cursor {
    file: File,
    header: Header,
    directory: crate::pmtiles::DirectoryCursor,
    counts: crate::counting::CountOptions,
    budget: crate::pmtiles::BatchBytes,
    pending_layers: Vec<(Vec<u8>, u64, u64)>,
    debug_timing: bool,
    timing: CursorTiming,
}
impl Cursor {
    fn open(path: &Path, counts: crate::counting::CountOptions) -> Result<(Self, Archive)> {
        let file = File::open(path)?;
        let h = read_header(&file)?;
        let root = read_directory_section(&file, &h, h.root_offset, h.root_length)?;
        let info = Archive {
            path: path.to_owned(),
            file_bytes: file.metadata()?.len(),
            tile_type: match h.tile_type {
                1 => "MVT".into(),
                6 => "MLT".into(),
                n => format!("unknown({n})"),
            },
            compression: match h.tile_compression {
                1 => "none",
                2 => "gzip",
                3 => "brotli",
                4 => "zstd",
                _ => "unknown",
            }
            .into(),
            min_zoom: h.min_zoom,
            max_zoom: h.max_zoom,
        };
        Ok((
            Self {
                file,
                header: h,
                directory: crate::pmtiles::DirectoryCursor::new(root),
                counts,
                budget: Default::default(),
                pending_layers: Vec::with_capacity(PAR_BATCH_SIZE),
                debug_timing: tracing::enabled!(tracing::Level::DEBUG),
                timing: CursorTiming::default(),
            },
            info,
        ))
    }

    fn next_run_entry(
        &mut self,
        range: &Range<u64>,
        layers: &mut Option<BTreeMap<String, Layer>>,
        is_a: bool,
    ) -> Result<Option<(Range<u64>, Entry)>> {
        let Some((ids, entry)) = self.next_entry(range)? else {
            return Ok(None);
        };
        if let Some(map) = layers {
            self.queue_layers(&entry, ids.end - ids.start, ids.start, map, is_a)?;
        }
        Ok(Some((ids, entry)))
    }
    fn next_entry(&mut self, range: &Range<u64>) -> Result<Option<(Range<u64>, Entry)>> {
        self.directory.next_entry(range, |entry| {
            let t_dir = self.debug_timing.then(Instant::now);
            let leaf = crate::pmtiles::read_leaf(&self.file, &self.header, entry)?;
            if let Some(t_dir) = t_dir {
                self.timing.dir_elapsed += t_dir.elapsed();
                self.timing.dir_reads += 1;
            }
            Ok(leaf)
        })
    }
    fn raw_bytes(&mut self, e: &Entry) -> Result<Vec<u8>> {
        let h = &self.header;
        let offset = h
            .data_offset
            .checked_add(e.offset)
            .context("tile offset overflow")?;
        let t_io = self.debug_timing.then(Instant::now);
        self.file.seek(SeekFrom::Start(offset))?;
        ensure!(
            e.length as usize <= crate::pmtiles::MAX_TILE_BYTES,
            "tile {} exceeds {} stored bytes",
            xyz(e.tile_id),
            crate::pmtiles::MAX_TILE_BYTES
        );
        let mut data = vec![0; e.length as usize];
        self.file.read_exact(&mut data)?;
        if let Some(t_io) = t_io {
            self.timing.io_elapsed += t_io.elapsed();
            self.timing.bytes_read += data.len() as u64;
        }
        Ok(data)
    }
    fn raw_tile(&mut self, e: &Entry) -> Result<Vec<u8>> {
        ensure!(
            matches!(self.header.tile_type, 0 | 1 | 6),
            "layer comparison requires MVT or MLT"
        );
        self.raw_bytes(e)
    }
    fn payload(&mut self, e: &Entry) -> Result<Vec<u8>> {
        let data = self.raw_tile(e)?;
        let t_dec = self.debug_timing.then(Instant::now);
        let payload = decode_batch_tile(&data, self.header.tile_compression)
            .with_context(|| xyz(e.tile_id))?;
        if let Some(t_dec) = t_dec {
            self.timing.decompress_elapsed += t_dec.elapsed();
            self.timing.bytes_decoded += payload.len() as u64;
        }
        Ok(payload)
    }
    fn queue_layers(
        &mut self,
        e: &Entry,
        n: u64,
        first_id: u64,
        map: &mut BTreeMap<String, Layer>,
        is_a: bool,
    ) -> Result<()> {
        let data = self.raw_tile(e)?;
        self.pending_layers.push((data, n, first_id));
        if self.budget.add(e.length as usize) || self.pending_layers.len() >= PAR_BATCH_SIZE {
            self.budget = Default::default();
            self.flush_layers(map, is_a)?;
        }
        Ok(())
    }
    fn flush_layers(&mut self, map: &mut BTreeMap<String, Layer>, is_a: bool) -> Result<()> {
        if self.pending_layers.is_empty() {
            return Ok(());
        }
        let items = std::mem::take(&mut self.pending_layers);
        let tile_type = self.header.tile_type;
        let tile_compression = self.header.tile_compression;
        let counts = self.counts;
        let debug_timing = self.debug_timing;
        struct DecodedTile {
            layers: BTreeMap<String, LayerAccum>,
            decoded_len: u64,
            decompress: Duration,
            decode: Duration,
        }
        let results: Result<Vec<DecodedTile>> = items
            .into_par_iter()
            .map(|(data, n, first_id)| {
                let t_dec = debug_timing.then(Instant::now);
                let payload = decode_batch_tile(&data, tile_compression)
                    .with_context(|| format!("decode tile {}", xyz(first_id)))?;
                let decompress = t_dec.map_or(Duration::ZERO, |t| t.elapsed());
                let decoded_len = payload.len() as u64;
                let mut layers = BTreeMap::new();
                let t_acc = debug_timing.then(Instant::now);
                accumulate_layers_with_options(&mut layers, tile_type, payload, n, counts, false)
                    .with_context(|| format!("decode tile {}", xyz(first_id)))?;
                let decode = t_acc.map_or(Duration::ZERO, |t| t.elapsed());
                Ok(DecodedTile {
                    layers,
                    decoded_len,
                    decompress,
                    decode,
                })
            })
            .collect();
        let results = results?;
        let t_merge = debug_timing.then(Instant::now);
        for tile in results {
            if debug_timing {
                self.timing.bytes_decoded += tile.decoded_len;
                self.timing.decompress_elapsed += tile.decompress;
                self.timing.decode_elapsed += tile.decode;
                self.timing.decoded_entries += 1;
            }
            for (name, stats) in tile.layers {
                let l = map.entry(name).or_default();
                if counts.parts {
                    let a = l.parts_a.get_or_insert(0);
                    let b = l.parts_b.get_or_insert(0);
                    *(if is_a { a } else { b }) += stats.part_count;
                }
                if counts.length {
                    let a = l.line_length_px_a.get_or_insert(0.);
                    let b = l.line_length_px_b.get_or_insert(0.);
                    *(if is_a { a } else { b }) += stats.line_length_px;
                }
                if is_a {
                    l.features_a += stats.feature_count;
                    l.vertices_a += stats.vertex_count;
                } else {
                    l.features_b += stats.feature_count;
                    l.vertices_b += stats.vertex_count;
                }
            }
        }
        if let Some(t_merge) = t_merge {
            self.timing.merge_elapsed += t_merge.elapsed();
        }
        Ok(())
    }
}

fn xyz(id: u64) -> String {
    let (z, x, y) = tile_id_to_xyz(id);
    format!("{z}/{x}/{y}")
}

fn compare(args: &CompareArgs) -> Result<Report> {
    let debug_timing = tracing::enabled!(tracing::Level::DEBUG);
    let t_total = Instant::now();
    let selection = selection(args)?;
    let (mut left, a) =
        Cursor::open(&args.a, args.counts).with_context(|| format!("open {}", args.a.display()))?;
    let (mut right, b) =
        Cursor::open(&args.b, args.counts).with_context(|| format!("open {}", args.b.display()))?;
    let mut report = Report {
        a,
        b,
        total: Counts::default(),
        by_zoom: BTreeMap::new(),
        only_a_examples: vec![],
        only_b_examples: vec![],
        largest_changes: vec![],
        layers: (args.include_layer_list || args.tile.is_some() || args.counts.enabled())
            .then(BTreeMap::new),
        content: args.content.then(ContentReport::default),
    };
    let mut content_batch: Vec<ContentItem> = Vec::new();
    let mut content_budget = crate::pmtiles::BatchBytes::default();
    // Keep the smallest absolute change at the heap root. Prefer lower IDs on ties.
    let mut largest = BinaryHeap::new();
    let (mut a, mut b) = (None, None);
    let mut z = 0;
    // Split each run only at the next coverage or zoom boundary.
    loop {
        if a.is_none() {
            a = left
                .next_run_entry(&selection, &mut report.layers, true)
                .context("read A")?;
        }
        if b.is_none() {
            b = right
                .next_run_entry(&selection, &mut report.layers, false)
                .context("read B")?;
        }
        let Some(start) = [&a, &b].into_iter().flatten().map(|(r, _)| r.start).min() else {
            break;
        };
        while start >= zoom_start(z + 1) {
            z += 1;
        }
        let mut end = zoom_start(z + 1);
        for (r, _) in [&a, &b].into_iter().flatten() {
            end = end.min(if r.start == start { r.end } else { r.start });
        }
        let advance = |slot: &mut Option<(Range<u64>, Entry)>| {
            let (r, entry) = slot.as_mut()?;
            if r.start != start {
                return None;
            }
            let out = entry.clone();
            r.start = end;
            if r.is_empty() {
                *slot = None;
            }
            Some(out)
        };
        let (ea, eb) = (advance(&mut a), advance(&mut b));
        let (x, y) = (ea.as_ref().map(|e| e.length), eb.as_ref().map(|e| e.length));
        report.total.add(end - start, x, y);
        report.by_zoom.entry(z).or_default().add(end - start, x, y);
        if let (Some(content), Some(ea), Some(eb)) = (&mut report.content, &ea, &eb) {
            let raw_a = left.raw_bytes(ea).context("read A content")?;
            let raw_b = right.raw_bytes(eb).context("read B content")?;
            let batch_bytes = raw_a.len().saturating_add(raw_b.len());
            content_batch.push(ContentItem {
                raw_a,
                raw_b,
                zoom: z,
                ids: start..end,
            });
            if content_budget.add(batch_bytes) || content_batch.len() >= PAR_BATCH_SIZE {
                content_budget = Default::default();
                flush_content_batch(
                    &mut content_batch,
                    left.header.tile_compression,
                    right.header.tile_compression,
                    args.topn,
                    content,
                )?;
            }
        }
        match (x, y) {
            (Some(x), Some(y)) if x != y => {
                for id in (start..end).take(args.topn) {
                    let candidate = Reverse((x.abs_diff(y), Reverse(id), x, y));
                    if largest.len() == args.topn {
                        if largest.peek().is_some_and(|v| candidate >= *v) {
                            break;
                        }
                        largest.pop();
                    }
                    largest.push(candidate);
                }
            }
            (Some(_), Some(_)) => {}
            _ => {
                let examples = if x.is_some() {
                    &mut report.only_a_examples
                } else {
                    &mut report.only_b_examples
                };
                examples.extend((start..end).take(args.topn - examples.len()).map(xyz));
            }
        }
    }
    if let Some(content) = &mut report.content {
        flush_content_batch(
            &mut content_batch,
            left.header.tile_compression,
            right.header.tile_compression,
            args.topn,
            content,
        )?;
    }
    if let Some(map) = &mut report.layers {
        left.flush_layers(map, true).context("read A")?;
        right.flush_layers(map, false).context("read B")?;
    }
    report.largest_changes = largest
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((_, Reverse(id), x, y))| Change {
            tile: xyz(id),
            bytes_a: x,
            bytes_b: y,
            delta_bytes: i64::from(y) - i64::from(x),
        })
        .collect();
    if debug_timing {
        for (side, cursor) in [("A", &left), ("B", &right)] {
            let t = &cursor.timing;
            tracing::debug!(
                side,
                dir_reads = t.dir_reads,
                dir_ms = t.dir_elapsed.as_secs_f64() * 1000.0,
                decoded_entries = t.decoded_entries,
                bytes_read = t.bytes_read,
                bytes_decoded = t.bytes_decoded,
                io_ms = t.io_elapsed.as_secs_f64() * 1000.0,
                decompress_ms = t.decompress_elapsed.as_secs_f64() * 1000.0,
                decode_accum_ms = t.decode_elapsed.as_secs_f64() * 1000.0,
                merge_ms = t.merge_elapsed.as_secs_f64() * 1000.0,
                "compare cursor timing"
            );
        }
        tracing::debug!(
            total_ms = t_total.elapsed().as_secs_f64() * 1000.0,
            "compare total timing"
        );
    }
    Ok(report)
}

fn print_counts(label: &str, c: &Counts) {
    println!(
        "{label:>5} {:>10} {:>10} {:>10} {:>14} {:>14} {:+15}",
        c.common,
        c.only_a,
        c.only_b,
        c.bytes_a,
        c.bytes_b,
        i128::from(c.bytes_b) - i128::from(c.bytes_a)
    );
}

pub fn run(args: CompareArgs) -> Result<()> {
    let r = compare(&args)?;
    if args.report_format == "json" {
        println!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    for (label, archive) in [("A", &r.a), ("B", &r.b)] {
        println!(
            "{label}  {}  ({} / {}, z{}–{}, {} bytes)",
            archive.path.display(),
            archive.tile_type,
            archive.compression,
            archive.min_zoom,
            archive.max_zoom,
            archive.file_bytes
        );
    }
    let delta = i128::from(r.b.file_bytes) - i128::from(r.a.file_bytes);
    println!(
        "File size B - A: {delta:+} bytes ({:+.2}%)",
        100.0 * delta as f64 / r.a.file_bytes as f64
    );
    println!(
        "Tiles: A {}, B {} ({:+})",
        r.total.tiles_a,
        r.total.tiles_b,
        i128::from(r.total.tiles_b) - i128::from(r.total.tiles_a)
    );
    if let Some(tile) = args.tile {
        println!("Tile {tile}");
    }
    println!("\nCoverage and stored bytes per XYZ (including repeated tiles)");
    println!(
        "{:>5} {:>10} {:>10} {:>10} {:>14} {:>14} {:>15}",
        "Zoom", "Common", "Only A", "Only B", "Bytes A", "Bytes B", "B - A"
    );
    for (z, c) in &r.by_zoom {
        print_counts(&z.to_string(), c);
    }
    print_counts("Total", &r.total);
    for (label, examples) in [("A", r.only_a_examples), ("B", r.only_b_examples)] {
        if !examples.is_empty() {
            println!("Only {label} (examples): {}", examples.join(", "));
        }
    }
    if !r.largest_changes.is_empty() {
        println!("\nLargest size changes at common coordinates (bytes)");
        for c in r.largest_changes {
            println!(
                "{:<22} {:>10} -> {:>10} ({:+})",
                c.tile, c.bytes_a, c.bytes_b, c.delta_bytes
            );
        }
    }
    if let Some(content) = r.content {
        println!("\nCommon tile content");
        println!(
            "{:>5} {:>12} {:>18} {:>12}",
            "Zoom", "Identical", "Same decompressed", "Different"
        );
        for (z, c) in &content.by_zoom {
            println!(
                "{z:>5} {:>12} {:>18} {:>12}",
                c.identical, c.same_decompressed, c.different
            );
        }
        println!(
            "{:>5} {:>12} {:>18} {:>12}",
            "Total",
            content.total.identical,
            content.total.same_decompressed,
            content.total.different
        );
        if !content.different_examples.is_empty() {
            println!(
                "Different (examples): {}",
                content.different_examples.join(", ")
            );
        }
    }
    if let Some(layers) = r.layers {
        if args.counts.in_tile_only {
            println!("\nLayer counts exclude buffer-only parts.");
        }
        print!(
            "\n{:<26} {:>12} {:>12} {:>12} {:>12} {:>12} {:>12}",
            "Layer", "Features A", "Features B", "B - A", "Vertices A", "Vertices B", "B - A"
        );
        if args.counts.parts {
            print!(" {:>12} {:>12} {:>12}", "Parts A", "Parts B", "B - A");
        }
        if args.counts.length {
            print!(
                " {:>16} {:>16} {:>16}",
                "Length A (px)", "Length B (px)", "B - A"
            );
        }
        println!();
        for (name, l) in layers {
            print!(
                "{name:<26} {:>12} {:>12} {:+12} {:>12} {:>12} {:+12}",
                l.features_a,
                l.features_b,
                i128::from(l.features_b) - i128::from(l.features_a),
                l.vertices_a,
                l.vertices_b,
                i128::from(l.vertices_b) - i128::from(l.vertices_a)
            );
            if let (Some(a), Some(b)) = (l.parts_a, l.parts_b) {
                print!(" {a:>12} {b:>12} {:+12}", i128::from(b) - i128::from(a));
            }
            if let (Some(a), Some(b)) = (l.line_length_px_a, l.line_length_px_b) {
                print!(" {a:>16.3} {b:>16.3} {:+16.3}", b - a);
            }
            println!();
        }
    }
    Ok(())
}
