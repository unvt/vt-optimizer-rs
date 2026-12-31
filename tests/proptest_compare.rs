#[path = "support/archive.rs"]
mod support;
use proptest::prelude::*;
use serde_json::Value;
use std::{path::Path, process::Command};

fn compare(a: &Path, b: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(a)
        .arg(b)
        .args(["--topn", "128", "--report-format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn symmetry_and_identity(
        a0 in 0u64..25,
        b0 in 0u64..25,
        a in prop::collection::vec((1u32..6, 1usize..30), 1..10),
        b in prop::collection::vec((1u32..6, 1usize..30), 1..10),
    ) {
        let d = tempfile::tempdir().unwrap();
        let write = |name: &str, start, runs: &[(u32, usize)]| {
            let file = d.path().join(name);
            let records = runs
                .iter()
                .map(|&(n, len)| (n, vec![1; len]))
                .collect::<Vec<_>>();
            support::archive(&file, start, &records);
            (file, runs.iter().map(|r| u64::from(r.0)).sum::<u64>())
        };
        let (x, na) = write("a.pmtiles", a0, &a);
        let (y, nb) = write("b.pmtiles", b0, &b);
        let ab = compare(&x, &y);
        let ba = compare(&y, &x);
        let aa = compare(&x, &x);
        let common = (a0 + na).min(b0 + nb).saturating_sub(a0.max(b0));
        prop_assert_eq!(&ab["total"]["common"], &Value::from(common));
        prop_assert_eq!(&aa["total"]["common"], &Value::from(na));
        prop_assert_eq!(aa["largest_changes"].as_array().unwrap().len(), 0);
        for key in ["only_a", "only_b"] {
            prop_assert_eq!(&aa["total"][key], &Value::from(0));
        }
        for (l, r) in [
            ("tiles_a", "tiles_b"),
            ("bytes_a", "bytes_b"),
            ("only_a", "only_b"),
        ] {
            prop_assert_eq!(&ab["total"][l], &ba["total"][r]);
            prop_assert_eq!(&ab["total"][r], &ba["total"][l]);
        }
        let forward = ab["largest_changes"].as_array().unwrap();
        let reverse = ba["largest_changes"].as_array().unwrap();
        prop_assert_eq!(forward.len(), reverse.len());
        for (p, q) in forward.iter().zip(reverse) {
            prop_assert_eq!(&p["tile"], &q["tile"]);
            prop_assert_eq!(
                p["delta_bytes"].as_i64().unwrap(),
                -q["delta_bytes"].as_i64().unwrap()
            );
        }
    }
}
