#[path = "support/archive.rs"]
mod support;
use mvt::{GeomEncoder, GeomType, Tile};
use proptest::prelude::*;
use std::{path::Path, process::Command};

fn names() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("東京🌍=a\n'".into()),
        "[a-zA-Z0-9]{1,8}",
        prop::collection::vec(any::<char>(), 0..16).prop_map(|s| s.into_iter().collect())
    ]
}

fn tile(rows: &[(usize, String, i64)], keys: &[String]) -> Vec<u8> {
    let mut tile = Tile::new(256);
    let mut layer = tile.create_layer("poi");
    for (i, (idx, value, number)) in rows.iter().enumerate() {
        let mut feature = layer.into_feature(
            GeomEncoder::new(GeomType::Point)
                .point((i % 200) as f64, 1.)
                .unwrap()
                .encode()
                .unwrap(),
        );
        feature.add_tag_string(&keys[idx % keys.len()], value);
        feature.add_tag_int("rank", *number);
        layer = feature.into_layer();
    }
    tile.add_layer(layer).unwrap();
    tile.to_bytes().unwrap()
}

fn check(dir: &Path, keys: &[String], rows: &[(usize, String, i64)]) {
    let a = dir.join("a.pmtiles");
    let b = dir.join("b.pmtiles");
    let data = tile(rows, keys);
    support::archive(&a, 0, &[(3, data.clone()), (4, data)]);
    support::archive(&b, 1, &[(2, tile(&rows[..rows.len().div_ceil(2)], keys))]);
    let mut selected = keys.to_vec();
    selected.push("rank".into());
    let run = |spill: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"));
        cmd.arg("layer-stats").arg(&a).arg(&b).args([
            "--keys",
            &selected.join(","),
            "--by-zoom-value",
            "--report-format",
            "json",
        ]);
        if spill {
            cmd.arg("--spill-values");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    let bytes = run(false);
    assert!(bytes == run(true), "SQLite disagrees with memory");
    let report: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let poi = &report["poi"];
    assert_eq!(
        poi["total"],
        serde_json::json!([7 * rows.len(), 2 * rows.len().div_ceil(2)])
    );
    for (idx, value, _) in rows {
        assert!(poi["by_zoom_value"]["0"][&keys[idx % keys.len()]][value].is_array());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn spill_matches_memory(
        keys in prop::collection::vec("k[東京a-z=]{0,6}", 1..9),
        rows in prop::collection::vec((0usize..100, names(), prop_oneof![Just(i64::MIN), Just(i64::MAX), any::<i64>()]), 1..50),
    ) {
        let d = tempfile::tempdir().unwrap();
        check(d.path(), &keys, &rows);
    }
}
#[test]
fn high_cardinality_and_extremes() {
    let d = tempfile::tempdir().unwrap();
    let rows = (0..2048)
        .map(|i| {
            (
                i,
                format!("台東区={i}"),
                if i % 2 == 0 { i64::MIN } else { i64::MAX },
            )
        })
        .collect::<Vec<_>>();
    check(d.path(), &["名前".into(), "type".into()], &rows);
}
