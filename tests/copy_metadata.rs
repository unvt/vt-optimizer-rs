use rusqlite::Connection;
use std::fs::File;
use vt_optimizer::pmtiles::{
    mbtiles_to_pmtiles, pmtiles_to_mbtiles, read_header, read_metadata_section,
};
#[test]
fn copy_translates_structured_vector_metadata() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().join("a.mbtiles");
    let b = d.path().join("b.pmtiles");
    let c = d.path().join("c.mbtiles");
    let db = Connection::open(&a).unwrap();
    db.execute_batch(r#"CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);
 CREATE TABLE metadata(name TEXT,value TEXT);
 INSERT INTO metadata VALUES ('name','Tokyo'),('format','pbf'),('json','{"vector_layers":[{"id":"poi","fields":{"rank":"Number"}}],"tilestats":{"layerCount":1}}');
 INSERT INTO tiles VALUES(0,0,0,x'00');"#).unwrap();
    mbtiles_to_pmtiles(&a, &b).unwrap();
    let f = File::open(&b).unwrap();
    let h = read_header(&f).unwrap();
    let m = read_metadata_section(&f, &h).unwrap();
    assert_eq!(m["name"], "Tokyo");
    assert_eq!(h.tile_type, 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&m["vector_layers"]).unwrap()[0]["id"],
        "poi"
    );
    pmtiles_to_mbtiles(&b, &c).unwrap();
    let db = Connection::open(&c).unwrap();
    let meta = |name: &str| {
        db.query_row("SELECT value FROM metadata WHERE name=?1", [name], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert_eq!(meta("name"), "Tokyo");
    assert_eq!(meta("format"), "pbf");
    let json: serde_json::Value = serde_json::from_str(&meta("json")).unwrap();
    assert_eq!(json["vector_layers"][0]["fields"]["rank"], "Number");
    assert_eq!(json["tilestats"]["layerCount"], 1);
}
