use std::{fs::File, io::Write};
use vt_optimizer::pmtiles::{
    Entry, build_header, encode_directory, pmtiles_to_mbtiles, write_header,
};
#[test]
fn northern_xyz_is_stored_in_southern_origin_tms_order() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("north.pmtiles");
    let output = d.path().join("north.mbtiles");
    // PMTiles ID 1 is XYZ 1/0/0, independent of the reverse converter.
    let root = encode_directory(&[Entry {
        tile_id: 1,
        run_length: 1,
        length: 1,
        offset: 0,
    }])
    .unwrap();
    let mut f = File::create(&input).unwrap();
    write_header(&f, &build_header(root.len() as u64, 1, 1, 1, 1)).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&[7]).unwrap();
    drop(f);
    pmtiles_to_mbtiles(&input, &output).unwrap();
    let db = rusqlite::Connection::open(output).unwrap();
    let row: i64 = db
        .query_row(
            "SELECT tile_row FROM tiles WHERE zoom_level=1 AND tile_column=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(row, 1);
}
