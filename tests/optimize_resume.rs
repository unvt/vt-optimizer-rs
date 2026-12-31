use std::process::Command;

#[test]
fn unsupported_restart_is_rejected_before_opening_files() {
    let dir = tempfile::tempdir().unwrap();
    for flag in [
        vec!["--resume"],
        vec!["--checkpoint", "state.json"],
        vec!["--checkpoint", "state.json", "--resume"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .current_dir(dir.path())
            .args(["optimize", "input.mbtiles", "--style", "style.json"])
            .args(flag)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .contains("checkpoint and resume are not supported")
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}

#[test]
fn corrupt_checkpoint_is_preserved_and_failed_optimization_can_restart() {
    use vt_optimizer::mbtiles::{PruneOptions, prune_mbtiles_layer_only};
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("input.mbtiles");
    let out = d.path().join("out.mbtiles");
    let checkpoint = d.path().join("state.json");
    std::fs::write(&checkpoint, b"{unfinished").unwrap();
    let path = d.path().join("style.json");
    std::fs::write(
        &path,
        r#"{"layers":[{"source":"osm","source-layer":"roads"}]}"#,
    )
    .unwrap();
    let style = vt_optimizer::style::read_style(&path).unwrap();
    let db = rusqlite::Connection::open(&input).unwrap();
    db.execute_batch("CREATE TABLE metadata(name,value);CREATE TABLE tiles(zoom_level,tile_column,tile_row,tile_data);
 INSERT INTO tiles VALUES(3,0,0,X'1a0a0a04726f616428207802'),(3,0,1,X'1f8b00'),(3,0,2,X'01'),(3,0,3,X'01'),(3,0,4,X'01')").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("optimize")
        .arg(&input)
        .arg("--output")
        .arg(&out)
        .arg("--style")
        .arg(&path)
        .arg("--resume")
        .arg("--checkpoint")
        .arg(&checkpoint)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("not supported"));
    let run = || {
        prune_mbtiles_layer_only(
            &input,
            &out,
            &style,
            false,
            PruneOptions {
                threads: 1,
                readers: 1,
                io_batch: 1,
                read_cache_mb: None,
                write_cache_mb: None,
                keep_unknown_filters: true,
                drop_empty_tiles: false,
            },
        )
    };
    assert!(run().is_err());
    assert!(!out.exists());
    assert_eq!(d.path().read_dir().unwrap().count(), 3);
    db.execute(
        "UPDATE tiles SET tile_data=(SELECT tile_data FROM tiles WHERE tile_row=0)",
        [],
    )
    .unwrap();
    run().unwrap();
    assert_eq!(vt_optimizer::verify::verify(&out).unwrap(), 5);
    assert_eq!(std::fs::read(checkpoint).unwrap(), b"{unfinished");
}
