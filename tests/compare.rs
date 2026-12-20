use serde_json::Value;
use std::{fs::File, io::Write, path::Path, process::Command};
use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};

fn archive(path: &Path, start: u64, run: u32, data: &[u8], leaf: bool) {
    let mut dir = encode_directory(&[Entry {
        tile_id: start,
        run_length: run,
        offset: 0,
        length: data.len() as u32,
    }])
    .unwrap();
    let mut leaves = vec![];
    if leaf {
        leaves = dir;
        dir = encode_directory(&[Entry {
            tile_id: start,
            run_length: 0,
            offset: 0,
            length: leaves.len() as u32,
        }])
        .unwrap();
    }
    let mut h = build_header(dir.len() as u64, data.len() as u64, 1, 0, 1);
    h.n_addressed_tiles = run.into();
    h.tile_type = 6;
    h.leaf_offset = h.data_offset;
    h.leaf_length = leaves.len() as u64;
    h.data_offset += h.leaf_length;
    let mut file = File::create(path).unwrap();
    write_header(&file, &h).unwrap();
    file.write_all(&dir).unwrap();
    file.write_all(&leaves).unwrap();
    file.write_all(data).unwrap();
}

fn compare(a: &Path, b: &Path, args: &[&str]) -> Value {
    let result = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(a)
        .arg(b)
        .args(["--report-format", "json"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).unwrap()
}

#[test]
fn compare_aligns_runs_across_zoom_and_leaf_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    archive(&a, 0, 4, &[1, 2, 3], true);
    archive(&b, 2, 3, &[4, 5], false);
    let d = compare(&a, &b, &[]);
    assert_eq!(d["total"]["common"], 2);
    assert_eq!(d["total"]["only_a"], 2);
    assert_eq!(d["total"]["only_b"], 1);
    assert_eq!(d["total"]["bytes_a"], 12);
    assert_eq!(d["total"]["bytes_b"], 6);
    assert_eq!(d["by_zoom"]["0"]["only_a"], 1);
    assert_eq!(d["by_zoom"]["1"]["common"], 2);
    assert_eq!(d["largest_changes"][0]["delta_bytes"], -1);
    assert_eq!(d["only_a_examples"][0], "0/0/0");
    let z = compare(&a, &b, &["--zoom", "1", "--topn", "0"]);
    assert_eq!(z["total"]["only_a"], 1);
    assert_eq!(z["largest_changes"], serde_json::json!([]));
    assert!(z["by_zoom"].get("0").is_none());
}

#[test]
fn compare_mlt_counts_features_and_vertices_per_address() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    // Tag 01 with one point and no properties.
    let tile = [
        21, 1, 3, b'p', b'o', b'i', 128, 32, 1, 4, 2, 0x30, 2, 1, 1, 0, 0x13, 0x42, 2, 2, 2, 4,
    ];
    archive(&a, 1, 2, &tile, false);
    archive(&b, 1, 1, &tile, true);
    let d = compare(&a, &b, &["--include-layer-list"]);
    assert_eq!(d["layers"]["poi"]["features_a"], 2);
    assert_eq!(d["layers"]["poi"]["vertices_b"], 1);
    let same = compare(&a, &a, &["--tile", "1/0/0"]);
    assert_eq!(same["layers"]["poi"]["features_a"], 1);
    assert_eq!(same["total"]["common"], 1);
    assert_eq!(same["largest_changes"], serde_json::json!([]));
}

#[test]
fn compare_text_reports_totals_and_rejects_invalid_xyz() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    archive(&a, 1, 4, &[1], false);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("compare")
            .arg(&a)
            .arg(&a)
            .args(args)
            .output()
            .unwrap()
    };
    let output = run(&[]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Tiles: A 4, B 4"));
    assert!(!run(&["--tile", "1/2/0"]).status.success());
    assert!(!run(&["--include-layer-list"]).status.success());
}

#[test]
fn compare_zoom_31_and_missing_side() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    archive(&a, (1u64 << 62) / 3, 1, &[0], false);
    archive(&b, 0, 1, &[0], false);
    let d = compare(&a, &b, &["--zoom", "31"]);
    assert_eq!(d["only_a_examples"][0], "31/0/0");
    assert_eq!(d["total"]["tiles_a"], 1);
    assert_eq!(d["total"]["tiles_b"], 0);
}
