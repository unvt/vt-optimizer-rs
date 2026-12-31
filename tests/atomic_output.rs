use vt_optimizer::mbtiles::{TileCoord, copy_mbtiles, simplify_mbtiles_tile};
#[test]
fn failed_simplification_leaves_no_partial_archive() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("empty.mbtiles");
    let dst = dir.path().join("out.mbtiles");
    rusqlite::Connection::open(&src).unwrap().execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data)").unwrap();
    let r = simplify_mbtiles_tile(
        &src,
        &dst,
        TileCoord {
            zoom: 0,
            x: 0,
            y: 0,
        },
        &[],
        None,
    );
    assert!(r.unwrap_err().to_string().contains("tile not found"));
    assert!(!dst.exists());
    copy_mbtiles(&src, &dst).unwrap();
    let original = std::fs::read(&dst).unwrap();
    assert!(copy_mbtiles(&src, &dst).is_err());
    assert_eq!(std::fs::read(dst).unwrap(), original);
}

#[test]
fn duplicate_coordinate_rolls_back_and_retry_creates_unique_index() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("input.mbtiles");
    let out = d.path().join("out.mbtiles");
    let db = rusqlite::Connection::open(&src).unwrap();
    db.execute_batch("CREATE TABLE metadata(name,value); CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data); INSERT INTO tiles VALUES(0,0,0,X'01'),(0,0,0,X'02')").unwrap();
    assert!(copy_mbtiles(&src, &out).is_err());
    assert_eq!(d.path().read_dir().unwrap().count(), 1);
    db.execute("DELETE FROM tiles WHERE rowid=2", []).unwrap();
    copy_mbtiles(&src, &out).unwrap();
    let result = rusqlite::Connection::open(out).unwrap();
    assert!(
        result
            .execute("INSERT INTO tiles SELECT * FROM tiles", [])
            .is_err()
    );
}

#[test]
fn normalized_copy_preserves_shared_images_and_rejects_missing_references() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("in.mbtiles");
    let out = d.path().join("out.mbtiles");
    let db = rusqlite::Connection::open(&src).unwrap();
    db.execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE map(zoom_level,tile_column,tile_row,tile_id);CREATE TABLE images(tile_id,tile_data);
 INSERT INTO map VALUES(1,0,0,'same'),(1,1,0,'same');INSERT INTO images VALUES('same',X'01')").unwrap();
    copy_mbtiles(&src, &out).unwrap();
    assert_eq!(vt_optimizer::verify::verify(&out).unwrap(), 2);
    db.execute("DELETE FROM images", []).unwrap();
    let missing = d.path().join("missing.mbtiles");
    assert!(copy_mbtiles(&src, &missing).is_err());
    assert!(!missing.exists());
}

#[test]
fn missing_source_is_never_created_by_copy() {
    let d = tempfile::tempdir().unwrap();
    assert!(
        copy_mbtiles(
            &d.path().join("missing.mbtiles"),
            &d.path().join("out.mbtiles")
        )
        .is_err()
    );
    assert_eq!(d.path().read_dir().unwrap().count(), 0);
}

#[test]
fn conversions_use_readonly_sources_and_unique_output_coordinates() {
    use vt_optimizer::pmtiles::{mbtiles_to_pmtiles, pmtiles_to_mbtiles};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mbtiles");
    let pm = dir.path().join("tiles.pmtiles");
    let out = dir.path().join("result.mbtiles");
    assert!(mbtiles_to_pmtiles(&input, &pm).is_err());
    assert!(!input.exists());
    rusqlite::Connection::open(&input).unwrap().execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);INSERT INTO tiles VALUES(0,0,0,X'01')").unwrap();
    mbtiles_to_pmtiles(&input, &pm).unwrap();
    pmtiles_to_mbtiles(&pm, &out).unwrap();
    let db = rusqlite::Connection::open(out).unwrap();
    assert!(
        db.execute("INSERT INTO tiles SELECT * FROM tiles", [])
            .is_err()
    );
}

#[test]
fn failed_pmtiles_rename_preserves_destination_and_removes_stage() {
    let d = tempfile::tempdir().unwrap();
    let src = d.path().join("in.mbtiles");
    let out = d.path().join("out.pmtiles");
    rusqlite::Connection::open(&src).unwrap().execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);INSERT INTO tiles VALUES(0,0,0,X'01')").unwrap();
    std::fs::create_dir(&out).unwrap();
    let marker = out.join("existing");
    std::fs::write(&marker, b"keep").unwrap();
    assert!(vt_optimizer::pmtiles::mbtiles_to_pmtiles(&src, &out).is_err());
    assert_eq!(std::fs::read(marker).unwrap(), b"keep");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 2);
}
