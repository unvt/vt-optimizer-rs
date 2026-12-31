use std::{fs::File, io::Write, path::Path};
use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, tile_id_to_xyz, write_header};

/// Consecutive MVT runs; each record contains its run length and one payload.
pub fn archive(path: &Path, start: u64, runs: &[(u32, Vec<u8>)]) {
    let mut id = start;
    let mut entries = vec![];
    let mut data = vec![];
    for (run, bytes) in runs {
        entries.push(Entry {
            tile_id: id,
            run_length: *run,
            length: bytes.len().try_into().unwrap(),
            offset: data.len() as u64,
        });
        data.extend_from_slice(bytes);
        id += u64::from(*run);
    }
    let root = encode_directory(&entries).unwrap();
    let mut header = build_header(
        root.len() as u64,
        data.len() as u64,
        entries.len() as u64,
        tile_id_to_xyz(start).0,
        tile_id_to_xyz(id - 1).0,
    );
    header.tile_type = 1;
    header.n_addressed_tiles = id - start;
    let mut f = File::create(path).unwrap();
    write_header(&f, &header).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&data).unwrap();
}
