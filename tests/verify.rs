use std::{fs::File, io::Write, path::Path, process::Command};
use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};

fn verify(input: &Path, ok: bool) {
    let r = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("verify")
        .arg(input)
        .output()
        .unwrap();
    assert_eq!(r.status.success(), ok, "{r:?}");
    if !ok {
        assert!(!r.stderr.is_empty())
    }
}

#[test]
fn verify_never_creates_missing_inputs() {
    let d = tempfile::tempdir().unwrap();
    for name in ["none.pmtiles", "none.mbtiles"] {
        let path = d.path().join(name);
        verify(&path, false);
        assert!(!path.exists());
    }
}

#[test]
fn verify_checks_sections_version_and_counts() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("test.pmtiles");
    let root = encode_directory(&[Entry {
        tile_id: 1,
        run_length: 2,
        offset: 0,
        length: 1,
    }])
    .unwrap();
    let mut h = build_header(root.len() as u64, 1, 1, 1, 1);
    h.n_addressed_tiles = 2;
    let mut f = File::create(&path).unwrap();
    write_header(&f, &h).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&[7]).unwrap();
    drop(f);
    verify(&path, true);
    let bytes = std::fs::read(&path).unwrap();
    for (i, v) in [(7, 2), (72, 1), (56, 255), (127, 127)] {
        let mut bad = bytes.clone();
        bad[i] = v;
        std::fs::write(&path, bad).unwrap();
        verify(&path, false);
    }
    std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    verify(&path, false);
}
#[test]
fn verify_checks_mbtiles_rows_and_duplicates() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("test.mbtiles");
    let db = rusqlite::Connection::open(&p).unwrap();
    db.execute_batch("CREATE TABLE metadata(name TEXT,value TEXT); CREATE TABLE tiles(zoom_level INTEGER,tile_column INTEGER,tile_row INTEGER,tile_data BLOB); INSERT INTO tiles VALUES(1,0,1,x'01');").unwrap();
    verify(&p, true);
    db.execute_batch("INSERT INTO tiles SELECT * FROM tiles")
        .unwrap();
    verify(&p, false);
    db.execute_batch("DELETE FROM tiles; INSERT INTO tiles VALUES(1,2,0,x'01')")
        .unwrap();
    verify(&p, false);
}

#[test]
fn deep_reports_bad_gzip_with_xyz() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("test.mbtiles");
    let db = rusqlite::Connection::open(&p).unwrap();
    db.execute_batch("CREATE TABLE metadata(name TEXT,value TEXT); CREATE TABLE tiles(zoom_level INTEGER,tile_column INTEGER,tile_row INTEGER,tile_data BLOB); INSERT INTO tiles VALUES(1,0,1,x'1f8b00');").unwrap();
    let deep = || {
        Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("verify")
            .arg(&p)
            .arg("--deep")
            .output()
            .unwrap()
    };
    verify(&p, true);
    let r = deep();
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("1/0/0"));
    db.execute("UPDATE tiles SET tile_data=x'1a0a0a04726f616428207802'", [])
        .unwrap();
    let r = deep();
    assert!(r.status.success(), "{r:?}");
}

fn assert_rejected(path: &Path, cmd: &str, args: &[&str], expected: &[&str]) {
    let result = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg(cmd)
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{error}");
    assert!(!error.contains("panicked"), "{error}");
    for message in expected {
        assert!(error.contains(message), "expected {message:?} in {error}");
    }
}

#[test]
fn verify_rejects_inconsistent_leaf_and_out_of_bounds_payload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.pmtiles");
    for (first, len, expected) in [
        (1, 1, None),
        (2, 1, Some("invalid first tile in leaf")),
        (1, 2, Some("outside data section")),
    ] {
        let leaf = encode_directory(&[Entry {
            tile_id: first,
            run_length: 1,
            offset: 0,
            length: len,
        }])
        .unwrap();
        let root = encode_directory(&[Entry {
            tile_id: 1,
            run_length: 0,
            offset: 0,
            length: leaf.len() as u32,
        }])
        .unwrap();
        let mut h = build_header(root.len() as u64, 1, 1, 1, 1);
        h.leaf_offset = h.data_offset;
        h.leaf_length = leaf.len() as u64;
        h.data_offset += h.leaf_length;
        let mut file = File::create(&path).unwrap();
        write_header(&file, &h).unwrap();
        file.write_all(&root).unwrap();
        file.write_all(&leaf).unwrap();
        file.write_all(&[0]).unwrap();
        drop(file);
        if let Some(message) = expected {
            assert_rejected(&path, "verify", &[], &[message]);
        } else {
            verify(&path, true);
        }
    }
}

fn gzip_archive(path: &Path, data: &[u8]) {
    let root = encode_directory(&[Entry {
        tile_id: 1,
        run_length: 1,
        offset: 0,
        length: data.len() as u32,
    }])
    .unwrap();
    let mut h = build_header(root.len() as u64, data.len() as u64, 1, 1, 1);
    h.tile_type = 1;
    h.tile_compression = 2;
    let mut file = File::create(path).unwrap();
    write_header(&file, &h).unwrap();
    file.write_all(&root).unwrap();
    file.write_all(data).unwrap();
}

#[test]
fn deep_verification_locates_truncated_gzip_in_pmtiles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gzip.pmtiles");
    gzip_archive(&path, &[0x1f, 0x8b, 8, 0]);
    verify(&path, true);
    assert_rejected(&path, "verify", &["--deep"], &["1/0/0", "gzip"]);
}

#[test]
fn layer_stats_reports_xyz_when_gzip_expands_beyond_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversize.pmtiles");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    // Keep the fixture small on disk and stream the uncompressed input.
    std::io::copy(
        &mut std::io::Read::take(std::io::repeat(0), 64 * 1024 * 1024 + 1),
        &mut encoder,
    )
    .unwrap();
    gzip_archive(&path, &encoder.finish().unwrap());
    assert_rejected(
        &path,
        "layer-stats",
        &[],
        &["1/0/0", "decoded tile exceeds", "67108864"],
    );
}

// LeanGeodesy Directory.overlap_lost: lookup of 7 would stop at the run starting at 6.
#[test]
fn overlap_lost_and_adjacent_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.pmtiles");
    for second in [8, 6] {
        let root = encode_directory(&[
            Entry {
                tile_id: 5,
                run_length: 3,
                offset: 100,
                length: 10,
            },
            Entry {
                tile_id: second,
                run_length: 1,
                offset: 200,
                length: 10,
            },
        ])
        .unwrap();
        let mut h = build_header(root.len() as u64, 210, 2, 2, 2);
        h.n_addressed_tiles = 4;
        let mut f = File::create(&path).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&[0; 210]).unwrap();
        drop(f);
        if second == 8 {
            assert_eq!(vt_optimizer::verify::verify(&path).unwrap(), 4);
        } else {
            assert_rejected(&path, "verify", &[], &["overlapping tile range at 6"]);
        }
    }
}

// RowTable.two_answers: an index is optional, ambiguous coordinates are not.
#[test]
fn duplicate_coordinate_with_distinct_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows.mbtiles");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);
 INSERT INTO tiles VALUES(0,0,0,X'01'),(31,2147483647,2147483647,X'03');").unwrap();
    assert_eq!(vt_optimizer::verify::verify(&path).unwrap(), 2);
    db.execute_batch("INSERT INTO tiles VALUES(0,0,0,X'02')")
        .unwrap();
    assert_rejected(&path, "verify", &[], &["duplicate TMS coordinate 0/0/0"]);
}

#[test]
fn deep_checks_nested_leaf_offsets_and_depth() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested.pmtiles");
    let tile = hex_tile();
    for (depth, valid) in [(4, true), (5, false), (3, false)] {
        // The leading padding distinguishes a relative offset from the section start.
        let mut leaves = vec![0; 3];
        let mut root = encode_directory(&[Entry {
            tile_id: 1,
            run_length: 1,
            offset: 2,
            length: tile.len() as u32,
        }])
        .unwrap();
        for _ in 1..depth {
            let link = Entry {
                tile_id: 1,
                run_length: 0,
                offset: leaves.len() as u64,
                length: root.len() as u32,
            };
            leaves.extend(root);
            root = encode_directory(&[link]).unwrap();
        }
        let mut h = build_header(root.len() as u64, 2 + tile.len() as u64, 1, 1, 1);
        h.tile_type = 1;
        h.leaf_offset = h.data_offset;
        h.leaf_length = leaves.len() as u64;
        h.data_offset += h.leaf_length;
        let mut f = File::create(&path).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&leaves).unwrap();
        f.write_all(&[0, 0]).unwrap();
        if depth == 3 {
            f.write_all(&vec![0; tile.len()]).unwrap();
        } else {
            f.write_all(&tile).unwrap();
        }
        drop(f);
        if valid {
            assert_eq!(
                vt_optimizer::verify::verify_with_options(&path, true).unwrap(),
                1
            );
        } else if depth == 5 {
            assert_rejected(&path, "verify", &[], &["invalid directory depth"]);
        } else {
            verify(&path, true);
            assert_rejected(&path, "verify", &["--deep"], &["1/0/0"]);
        }
    }
}

fn hex_tile() -> Vec<u8> {
    vec![26, 10, 10, 4, b'r', b'o', b'a', b'd', 40, 32, 120, 2]
}
