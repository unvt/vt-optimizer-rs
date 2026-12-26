use std::fs;
use vt_optimizer::{mbtiles::copy_mbtiles, pmtiles::mbtiles_to_pmtiles};

#[test]
fn copy_rejects_aliases_before_opening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mbtiles");
    let link = dir.path().join("link.pmtiles");
    fs::write(&input, b"sentinel").unwrap();
    fs::hard_link(&input, &link).unwrap();
    for result in [
        copy_mbtiles(&input, &input),
        mbtiles_to_pmtiles(&input, &link),
    ] {
        assert!(result.unwrap_err().to_string().contains("same file"));
    }
    assert_eq!(fs::read(&input).unwrap(), b"sentinel");
}
