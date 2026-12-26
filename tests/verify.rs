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
