use rusqlite::Connection;
use std::fs::File;
use vt_optimizer::pmtiles::{
    mbtiles_to_pmtiles, pmtiles_to_mbtiles, read_directory_section, read_header,
    read_metadata_section,
};
#[test]
fn large_copy_writes_bounded_root_and_addressable_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.mbtiles");
    let dst = dir.path().join("dst.pmtiles");
    let roundtrip = dir.path().join("roundtrip.mbtiles");
    let db = Connection::open(&src).unwrap();
    db.execute_batch("CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);CREATE TABLE metadata(name,value);INSERT INTO metadata VALUES ('name','indexed');
 WITH RECURSIVE idx(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM idx WHERE i<4999)
 INSERT INTO tiles SELECT 7,i%128,i/128,x'01' FROM idx").unwrap();
    mbtiles_to_pmtiles(&src, &dst).unwrap();
    let file = File::open(&dst).unwrap();
    let h = read_header(&file).unwrap();
    assert!(h.root_offset + h.root_length <= 16384);
    assert_eq!(h.internal_compression, 2);
    assert_eq!(h.metadata_offset + h.metadata_length, h.leaf_offset);
    assert!(h.leaf_length > 0);
    assert_eq!(h.leaf_offset + h.leaf_length, h.data_offset);
    assert_eq!(read_metadata_section(&file, &h).unwrap()["name"], "indexed");
    let root = read_directory_section(&file, &h, h.root_offset, h.root_length).unwrap();
    assert!(root.iter().all(|p| p.run_length == 0));
    pmtiles_to_mbtiles(&dst, &roundtrip).unwrap();
    let rows: i64 = Connection::open(roundtrip)
        .unwrap()
        .query_row("SELECT count(*) FROM tiles", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 5000);
}
