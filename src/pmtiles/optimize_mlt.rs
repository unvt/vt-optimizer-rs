//! MLT tiles stay in PMTiles v3. Stream payloads to disk while building the index.
use super::{
    Entry, HEADER_SIZE, Header, decode_internal_bytes, decode_tile_payload_pmtiles,
    encode_directory, encode_internal_bytes, mlt::Pruner, read_directory_section, tile_id_to_xyz,
    write_header,
};
use crate::mbtiles::PruneStats;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

// PMTiles v3 uses 1=none, 2=gzip and 3=brotli. The existing encoder uses 0-based IDs.
pub(super) fn compress(bytes: &[u8], code: u8) -> Result<Vec<u8>> {
    match code {
        0 | 1 => Ok(bytes.to_vec()),
        2 | 3 => encode_internal_bytes(bytes, code - 1),
        _ => anyhow::bail!("unsupported MLT PMTiles compression: {code}"),
    }
}

fn metadata(
    mut file: &File,
    h: &Header,
    retained: &std::collections::HashSet<String>,
) -> Result<Vec<u8>> {
    let mut json = if h.metadata_length == 0 {
        serde_json::json!({})
    } else {
        file.seek(SeekFrom::Start(h.metadata_offset))?;
        let mut bytes = vec![0; h.metadata_length as usize];
        file.read_exact(&mut bytes)?;
        serde_json::from_slice::<Value>(&decode_internal_bytes(bytes, h.internal_compression)?)?
    };
    let map = json
        .as_object_mut()
        .context("expected PMTiles metadata object")?;
    if let Some(layers) = map.get_mut("vector_layers").and_then(Value::as_array_mut) {
        layers.retain(|l| l["id"].as_str().is_some_and(|id| retained.contains(id)));
    }
    for (key, zoom) in [("minzoom", h.min_zoom), ("maxzoom", h.max_zoom)] {
        if let Some(value) = map.get_mut(key) {
            *value = if value.is_string() {
                Value::String(zoom.to_string())
            } else {
                Value::from(zoom)
            };
        }
    }
    map.remove("tilestats");
    compress(&serde_json::to_vec(&json)?, h.internal_compression)
}

fn directories(entries: &[Entry], compression: u8) -> Result<(Vec<u8>, Vec<u8>)> {
    const MAX_ROOT: usize = 16384 - HEADER_SIZE;
    let encode = |entries: &[Entry]| compress(&encode_directory(entries)?, compression);
    if entries.len() <= 4096 {
        let root = encode(entries)?;
        if root.len() <= MAX_ROOT {
            return Ok((root, vec![]));
        }
    }
    let mut width = 4096;
    loop {
        let mut leaves = Vec::new();
        let mut root = Vec::new();
        for chunk in entries.chunks(width) {
            let bytes = encode(chunk)?;
            root.push(Entry {
                tile_id: chunk[0].tile_id,
                run_length: 0,
                offset: leaves.len() as u64,
                length: bytes.len().try_into()?,
            });
            leaves.extend(bytes);
        }
        let bytes = encode(&root)?;
        if bytes.len() <= MAX_ROOT {
            return Ok((bytes, leaves));
        }
        width *= 2;
    }
}

pub(super) fn write(
    mut file: &File,
    h: Header,
    output: &Path,
    mut pruner: Pruner<'_>,
    drop_empty_tiles: bool,
) -> Result<PruneStats> {
    let dir = output.parent().unwrap_or(Path::new("."));
    let mut data = tempfile::tempfile_in(dir)?;
    let mut stats = PruneStats::default();
    let mut entries: Vec<Entry> = Vec::new();
    let mut previous = Vec::new();

    let root = read_directory_section(file, &h, h.root_offset, h.root_length)?;
    let mut stack = vec![root.into_iter()];
    while let Some(level) = stack.last_mut() {
        let Some(e) = level.next() else {
            stack.pop();
            continue;
        };
        if e.run_length == 0 {
            ensure!(stack.len() < 4, "invalid PMTiles directory depth");
            let offset = h
                .leaf_offset
                .checked_add(e.offset)
                .context("leaf offset overflow")?;
            stack.push(read_directory_section(file, &h, offset, e.length.into())?.into_iter());
            continue;
        }
        file.seek(SeekFrom::Start(
            h.data_offset
                .checked_add(e.offset)
                .context("tile offset overflow")?,
        ))?;
        let mut bytes = vec![0; e.length as usize];
        file.read_exact(&mut bytes)?;
        let payload = decode_tile_payload_pmtiles(&bytes, h.tile_compression)?;
        let end = e
            .tile_id
            .checked_add(u64::from(e.run_length))
            .context("tile range overflow")?;
        ensure!(end <= u64::MAX / 3, "invalid PMTiles tile ID");
        let mut id = e.tile_id;
        while id < end {
            // A run can span multiple zooms with different style visibility.
            let (z, x, y) = tile_id_to_xyz(id);
            let next = end.min((((1u128 << (2 * (z + 1))) - 1) / 3) as u64);
            let n = next - id;
            let mut delta = PruneStats::default();
            let optimized = pruner
                .prune(&payload, z, &mut delta)
                .with_context(|| format!("optimize MLT tile {z}/{x}/{y}"))?;
            for count in delta
                .removed_features_by_zoom
                .values_mut()
                .chain(delta.unknown_filters_by_layer.values_mut())
            {
                *count *= n;
            }
            delta.unknown_filters *= n as usize;
            stats.merge(delta);
            if drop_empty_tiles && optimized.is_empty() {
                id = next;
                continue;
            }

            let encoded = if optimized == payload {
                bytes.clone()
            } else {
                compress(&optimized, h.tile_compression)?
            };
            if let Some(last) = entries.last_mut()
                && last.tile_id + u64::from(last.run_length) == id
                && let Some(run) = last.run_length.checked_add(n as u32)
                && encoded == previous
            {
                last.run_length = run;
            } else {
                entries.push(Entry {
                    tile_id: id,
                    run_length: n as u32,
                    offset: data.stream_position()?,
                    length: encoded.len().try_into()?,
                });
                data.write_all(&encoded)?;
                previous = encoded;
            }
            id = next;
        }
    }
    data.rewind()?;
    write_archive(file, h, output, &pruner.retained, &entries, data)?;
    Ok(stats)
}

pub(super) fn write_archive(
    file: &File,
    mut h: Header,
    output: &Path,
    retained: &std::collections::HashSet<String>,
    entries: &[Entry],
    mut data: impl Read,
) -> Result<()> {
    if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
        h.min_zoom = tile_id_to_xyz(first.tile_id).0;
        h.max_zoom = tile_id_to_xyz(last.tile_id + u64::from(last.run_length) - 1).0;
        h.center_zoom = h.center_zoom.clamp(h.min_zoom, h.max_zoom);
    }
    let metadata = metadata(file, &h, retained)?;
    let (root, leaves) = directories(entries, h.internal_compression)?;
    h.root_offset = HEADER_SIZE as u64;
    h.root_length = root.len() as u64;
    h.metadata_offset = h.root_offset + h.root_length;
    h.metadata_length = metadata.len() as u64;
    h.leaf_offset = h.metadata_offset + h.metadata_length;
    h.leaf_length = leaves.len() as u64;
    h.data_offset = h.leaf_offset + h.leaf_length;
    h.data_length = entries.last().map_or(0, |e| e.offset + u64::from(e.length));
    h.n_addressed_tiles = entries.iter().map(|e| u64::from(e.run_length)).sum();
    h.n_tile_entries = entries.len() as u64;
    h.n_tile_contents = h.n_tile_entries;
    h.clustered = 1;
    let staged = crate::archive_output::stage(output)?;
    let mut out = File::create(&staged)?;
    write_header(&out, &h)?;
    out.write_all(&root)?;
    out.write_all(&metadata)?;
    out.write_all(&leaves)?;
    std::io::copy(&mut data, &mut out)?;
    drop(out);
    crate::archive_output::publish_pm(staged, output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pmtiles::decode_directory;

    #[test]
    fn large_index_round_trips_through_leaf_directories() {
        let entries = (0..5000)
            .map(|n| Entry {
                tile_id: n * 2,
                offset: n * 7,
                length: 7,
                run_length: 1,
            })
            .collect::<Vec<_>>();
        for compression in [1, 2, 3] {
            let (root, leaves) = directories(&entries, compression).unwrap();
            assert!(root.len() + HEADER_SIZE <= 16384);
            if compression == 2 {
                assert!(root.starts_with(&[0x1f, 0x8b]));
            }
            let decode = |bytes| {
                decode_directory(&decode_internal_bytes(bytes, compression).unwrap()).unwrap()
            };
            let pointers = decode(root);
            assert_eq!(pointers.len(), 2);
            let mut recovered = Vec::new();
            for pointer in pointers {
                assert_eq!(pointer.run_length, 0);
                let start = pointer.offset as usize;
                let chunk = decode(leaves[start..start + pointer.length as usize].to_vec());
                assert_eq!(chunk[0].tile_id, pointer.tile_id);
                recovered.extend(chunk);
            }
            assert_eq!(recovered.len(), entries.len());
            for (actual, expected) in recovered.iter().zip(&entries) {
                assert_eq!(
                    (
                        actual.tile_id,
                        actual.offset,
                        actual.length,
                        actual.run_length
                    ),
                    (expected.tile_id, expected.offset, 7, 1)
                );
            }
        }
    }
}
