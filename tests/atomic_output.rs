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
