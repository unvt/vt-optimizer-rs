use serde_json::Value;
use std::{fs::File, io::Write, path::Path, process::Command};
use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};

fn archive(path: &Path, start: u64, run: u32, data: &[u8], leaf: bool) {
    archive_typed(path, start, run, data, leaf, 6);
}

fn archive_typed(path: &Path, start: u64, run: u32, data: &[u8], leaf: bool, tile_type: u8) {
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
    h.tile_type = tile_type;
    h.leaf_offset = h.data_offset;
    h.leaf_length = leaves.len() as u64;
    h.data_offset += h.leaf_length;
    let mut file = File::create(path).unwrap();
    write_header(&file, &h).unwrap();
    file.write_all(&dir).unwrap();
    file.write_all(&leaves).unwrap();
    file.write_all(data).unwrap();
}

#[test]
fn layer_stats_rejects_excess_distinct_values_across_archives() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    let mut tile = [
        32, 1, 3, b'p', b'o', b'i', 128, 32, 2, 4, 18, 4, b'r', b'a', b'n', b'k', 2, 0x30, 2, 1, 1,
        0, 0x13, 0x42, 2, 2, 2, 4, 0x10, 2, 1, 1, 7,
    ];
    archive(&a, 0, 4, &tile, true);
    *tile.last_mut().unwrap() = 8;
    archive(&b, 1, 1, &tile, false);
    for second in [&a, &b] {
        for format in ["text", "json"] {
            for top in [false, true] {
                let run = |spill: bool| {
                    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"));
                    cmd.arg("layer-stats").arg(&a).arg(second).args([
                        "--keys",
                        "rank",
                        "--by-zoom-value",
                        "--report-format",
                        format,
                    ]);
                    if top {
                        cmd.args(["--top-tiles", "1"]);
                    }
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
                assert_eq!(run(false), run(true));
            }
        }
    }
    for extra in [vec![], vec!["--top-tiles", "1"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("layer-stats")
            .arg(&a)
            .arg(&b)
            .args(["--keys", "rank", "--max-values", "1"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("poi exceeds --max-values"));
    }
}

#[test]
fn top_tiles_ranks_split_roads_and_distinguishes_missing_coordinates() {
    use mlt_core::{
        TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    for (path, start, count) in [(&a, 0, 1), (&b, 2, 2)] {
        let mut builder = TileLayer::builder("roads", 256).unwrap();
        for i in 0..count {
            builder
                .feature(
                    geo_types::LineString::from(vec![
                        (10 + i * 10, 20),
                        (if count == 1 { 30 } else { 20 + i * 10 }, 20),
                    ])
                    .into(),
                )
                .finish()
                .unwrap();
        }
        let data = builder
            .finish()
            .encode(EncoderConfig::from_profile(Profile::FastEncoding))
            .unwrap();
        archive(path, start, 3, &data, false);
    }
    let run = |threads: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .env("RAYON_NUM_THREADS", threads)
            .arg("layer-stats")
            .arg(&a)
            .arg(&b)
            .args(["--parts", "--top-tiles", "1", "--report-format", "json"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let result = run("1");
    assert_eq!(result, run("4"));
    assert_eq!(result["roads"]["total"], serde_json::json!([3, 6]));
    let top = &result["roads"]["top_tiles"];
    assert_eq!(top["common"][0]["tile_id"], 2);
    assert_eq!(top["common"][0]["delta"], 1);
    assert_eq!(top["only_a"][0]["tile_id"], 0);
    assert_eq!(top["only_a"][0]["b"], Value::Null);
    assert_eq!(top["only_b"][0]["tile_id"], 3);
    assert_eq!(top["only_b"].as_array().unwrap().len(), 1);
}

#[test]
fn top_tiles_orders_signed_deltas_and_separates_zero_from_missing() {
    use mlt_core::{
        TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    fn write_counts(path: &Path, counts: &[(u64, usize)]) {
        let mut data = vec![];
        let mut entries = vec![];
        for &(tile_id, count) in counts {
            // A tile containing only water measures zero roads, unlike a missing tile.
            let mut layer =
                TileLayer::builder(if count == 0 { "water" } else { "roads" }, 256).unwrap();
            for i in 0..count.max(1) {
                layer
                    .feature(geo_types::Point::new(i as i32 + 10, 10).into())
                    .finish()
                    .unwrap();
            }
            let bytes = layer
                .finish()
                .encode(EncoderConfig::from_profile(Profile::FastEncoding))
                .unwrap();
            entries.push(Entry {
                tile_id,
                run_length: 1,
                offset: data.len() as u64,
                length: bytes.len() as u32,
            });
            data.extend(bytes);
        }
        let root = encode_directory(&entries).unwrap();
        let mut h = build_header(
            root.len() as u64,
            data.len() as u64,
            entries.len() as u64,
            2,
            2,
        );
        h.tile_type = 6;
        let mut f = File::create(path).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&data).unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    write_counts(
        &a,
        &[(5, 1), (6, 0), (7, 7), (8, 4), (9, 1), (10, 3), (11, 8)],
    );
    write_counts(
        &b,
        &[(5, 2), (6, 4), (7, 1), (8, 0), (9, 5), (10, 3), (12, 9)],
    );
    for (limit, ids) in [("3", vec![7, 6, 8]), ("10", vec![7, 6, 8, 9, 5])] {
        let output = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("layer-stats")
            .arg(&a)
            .arg(&b)
            .args([
                "--layers",
                "roads",
                "--top-tiles",
                limit,
                "--report-format",
                "json",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let top = &report["roads"]["top_tiles"];
        let common = top["common"].as_array().unwrap();
        assert_eq!(
            common
                .iter()
                .map(|r| r["tile_id"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(common[0]["delta"], -6);
        assert_eq!(common[1]["a"], 0);
        assert_eq!(common[1]["delta"], 4);
        assert_eq!(common[2]["b"], 0);
        assert_eq!(common[2]["delta"], -4);
        for (group, id, missing, delta) in [("only_a", 11, "b", -8), ("only_b", 12, "a", 9)] {
            let row = &top[group][0];
            assert_eq!(row["tile_id"], id);
            assert_eq!(row.get(missing), Some(&Value::Null));
            assert_eq!(row["delta"], delta);
        }
    }
}

#[test]
fn compare_content_classifies_identical_same_decompressed_and_different() {
    use vt_optimizer::pmtiles::{
        Entry, build_header, encode_directory, encode_tile_payload_pmtiles, write_header,
    };

    fn make_tile(kind: &[u8]) -> Vec<u8> {
        let field = |n: u8, b: &[u8]| -> Vec<u8> {
            let mut out = vec![(n << 3) | 2, b.len() as u8];
            out.extend_from_slice(b);
            out
        };
        let feature = [0x12u8, 2, 0, 0, 0x18, 1, 0x22, 3, 9, 50, 34];
        let mut layer = field(1, b"landuse");
        layer.extend(field(2, &feature));
        layer.extend(field(3, b"class"));
        layer.extend(field(4, &field(1, kind)));
        layer.extend([0x28, 0x80, 0x20, 0x78, 0x02]);
        field(3, &layer)
    }

    fn write_archive(path: &std::path::Path, compression: u8, tiles: &[(u64, Vec<u8>)]) {
        let mut entries = Vec::new();
        let mut data = Vec::new();
        for (tile_id, raw) in tiles {
            let stored = encode_tile_payload_pmtiles(raw, compression).unwrap();
            entries.push(Entry {
                tile_id: *tile_id,
                run_length: 1,
                offset: data.len() as u64,
                length: stored.len() as u32,
            });
            data.extend(stored);
        }
        let root = encode_directory(&entries).unwrap();
        let mut h = build_header(
            root.len() as u64,
            data.len() as u64,
            entries.len() as u64,
            0,
            1,
        );
        h.tile_type = 1;
        h.tile_compression = compression;
        h.n_addressed_tiles = entries.len() as u64;
        let mut f = File::create(path).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&data).unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    let c = dir.path().join("c_gzip.pmtiles");
    let same = make_tile(b"park");
    let diff = make_tile(b"wood");
    write_archive(
        &a,
        1,
        &[(0, same.clone()), (1, same.clone()), (2, same.clone())],
    );
    write_archive(&b, 1, &[(0, same.clone()), (1, diff.clone())]);
    write_archive(&c, 2, &[(0, same.clone()), (1, same.clone())]);

    // Default compare omits content field.
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(&a)
        .arg(&b)
        .args(["--report-format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let plain: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(plain.get("content").is_none());

    // Equal size, different bytes: identical vs different.
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(&a)
        .arg(&b)
        .args(["--content", "--report-format", "json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["content"]["total"]["identical"], 1);
    assert_eq!(r["content"]["total"]["same_decompressed"], 0);
    assert_eq!(r["content"]["total"]["different"], 1);
    assert_eq!(r["content"]["by_zoom"]["0"]["identical"], 1);
    assert_eq!(r["content"]["by_zoom"]["1"]["different"], 1);
    assert_eq!(
        r["content"]["different_examples"],
        serde_json::json!(["1/0/0"])
    );

    // Different compression, identical decompressed bytes.
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(&a)
        .arg(&c)
        .args(["--content", "--zoom", "1", "--report-format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["content"]["total"]["identical"], 0);
    assert_eq!(r["content"]["total"]["same_decompressed"], 1);
    assert_eq!(r["content"]["total"]["different"], 0);

    // --tile works with --content.
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(&a)
        .arg(&b)
        .args(["--content", "--tile", "1/0/0", "--report-format", "json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["content"]["total"]["different"], 1);
    assert_eq!(
        r["content"]["different_examples"],
        serde_json::json!(["1/0/0"])
    );

    // Text output prints counts and example coordinates.
    let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("compare")
        .arg(&a)
        .arg(&b)
        .arg("--content")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Identical"));
    assert!(text.contains("1/0/0"));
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
fn compare_swap_exchanges_sides_and_negates_changes() {
    use mlt_core::{
        TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    for (file, start, run, n) in [(&a, 0, 4, 1), (&b, 2, 3, 3)] {
        let mut layer = TileLayer::builder("roads", 256).unwrap();
        for y in 1..=n {
            layer
                .feature(geo_types::LineString::from(vec![(1, y), (4, y + 4)]).into())
                .finish()
                .unwrap();
        }
        let bytes = layer
            .finish()
            .encode(EncoderConfig::from_profile(Profile::FastEncoding))
            .unwrap();
        archive(file, start, run, &bytes, start == 0);
    }
    let args = ["--include-layer-list", "--parts", "--length"];
    let ab = compare(&a, &b, &args);
    let ba = compare(&b, &a, &args);
    assert_eq!(ab["only_a_examples"], ba["only_b_examples"]);
    assert_eq!(ab["only_b_examples"], ba["only_a_examples"]);
    let swapped = |x: &Value, y: &Value, fields: &[&str]| {
        for field in fields {
            let a = format!("{field}_a");
            let b = format!("{field}_b");
            assert!(x[&a].is_number() && x[&b].is_number());
            assert_eq!(x[&a], y[&b]);
            assert_eq!(x[&b], y[&a]);
        }
    };
    for (x, y) in [
        (&ab["total"], &ba["total"]),
        (&ab["by_zoom"]["0"], &ba["by_zoom"]["0"]),
        (&ab["by_zoom"]["1"], &ba["by_zoom"]["1"]),
    ] {
        swapped(x, y, &["tiles", "only", "bytes"]);
        assert_eq!(x["common"], y["common"]);
    }
    swapped(
        &ab["layers"]["roads"],
        &ba["layers"]["roads"],
        &["features", "vertices", "parts", "line_length_px"],
    );
    let changes = ab["largest_changes"].as_array().unwrap();
    let reverse = ba["largest_changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes.len(), reverse.len());
    for (x, y) in changes.iter().zip(reverse) {
        assert_eq!(x["tile"], y["tile"]);
        swapped(x, y, &["bytes"]);
        let delta = x["bytes_b"].as_i64().unwrap() - x["bytes_a"].as_i64().unwrap();
        assert_ne!(delta, 0);
        assert_eq!(x["delta_bytes"], delta);
        assert_eq!(y["delta_bytes"], -delta);
    }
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

fn layer_report(file: &Path, flags: &[&str]) -> Value {
    let r = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("inspect")
        .arg(file)
        .args([
            "--include-layer-list",
            "--no-progress",
            "--report-format",
            "json",
        ])
        .args(flags)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    serde_json::from_slice::<Value>(&r.stdout).unwrap()["file_layers"][0].clone()
}

#[test]
fn mvt_mlt_parity_before_and_after_style_filtering() {
    use geo_types::{Geometry, LineString, Point, Polygon};
    use mlt_core::{
        PropKind, PropValue, TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    use vt_optimizer::{pmtiles::prune_pmtiles_layer_only, style::read_style};
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(format!("{name}.pmtiles"));
    let a = path("mvt");
    let b = path("mlt");
    let mut tile = mvt::Tile::new(256);
    let mut mvt = tile.create_layer("sample");
    let mut mlt = TileLayer::builder("sample", 256).unwrap();
    let kind = mlt.add_property("kind", PropKind::Str).unwrap();
    let shapes = |coords: &[(i32, i32)]| {
        let ints = LineString::from(coords.to_vec());
        let floats = LineString::from(
            coords
                .iter()
                .map(|&(x, y)| (x as f32, y as f32))
                .collect::<Vec<_>>(),
        );
        (ints, floats)
    };
    let (li, lf) = shapes(&[(10, 10), (13, 14), (25, 14)]);
    let (ri, rf) = shapes(&[(10, 10), (30, 10), (30, 20), (10, 20), (10, 10)]);
    for (value, ints, floats) in [
        (
            "point",
            Geometry::Point(Point::new(5, 5)),
            Geometry::Point(Point::new(5., 5.)),
        ),
        ("line", Geometry::LineString(li), Geometry::LineString(lf)),
        (
            "area",
            Geometry::Polygon(Polygon::new(ri, vec![])),
            Geometry::Polygon(Polygon::new(rf, vec![])),
        ),
        (
            "remove",
            Geometry::Point(Point::new(8, 9)),
            Geometry::Point(Point::new(8., 9.)),
        ),
    ] {
        let mut f = mvt.into_feature(vt_optimizer::mbtiles::encode_geometry(&floats).unwrap());
        f.add_tag_string("kind", value);
        mvt = f.into_layer();
        let mut f = mlt.feature(ints);
        f.property(kind, PropValue::Str(Some(value.into())))
            .unwrap();
        f.finish().unwrap();
    }
    tile.add_layer(mvt).unwrap();
    archive_typed(&a, 0, 2, &tile.to_bytes().unwrap(), false, 1);
    archive(
        &b,
        0,
        2,
        &mlt.finish()
            .encode(EncoderConfig::from_profile(Profile::FastEncoding))
            .unwrap(),
        true,
    );
    let style_path = dir.path().join("style.json");
    std::fs::write(
        &style_path,
        r#"{"layers":[{"source":"osm","source-layer":"sample","filter":["!=","kind","remove"]}]}"#,
    )
    .unwrap();
    let style = read_style(&style_path).unwrap();
    let c = path("filtered-mvt");
    let d = path("filtered-mlt");
    for (input, output) in [(&a, &c), (&b, &d)] {
        let stats = prune_pmtiles_layer_only(input, output, &style, true, false).unwrap();
        assert_eq!(
            stats.removed_features_by_zoom,
            std::collections::BTreeMap::from([(0, 1), (1, 1)])
        );
    }
    for (left, right, count) in [(&a, &b, 4), (&c, &d, 3)] {
        assert_format_parity(left, right, count);
    }
}

// The shared run covers one coordinate each at z0 and z1.
// The line has length 5 + 12 and the rectangle covers 20 x 10 pixels.
fn assert_format_parity(left: &Path, right: &Path, count: i32) {
    let x = layer_report(left, &["--parts", "--length"]);
    let y = layer_report(right, &["--parts", "--length"]);
    for key in [
        "feature_count",
        "vertex_count",
        "part_count",
        "line_length_px",
    ] {
        assert!(x[key].is_number());
        assert_eq!(x[key], y[key], "{key}");
    }
    for (metric, total) in [
        (None, count),
        (Some("--parts"), count),
        (Some("--length"), 17),
        (Some("--area"), 200),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("layer-stats")
            .arg(left)
            .arg(right)
            .args([
                "--keys",
                "kind",
                "--by-zoom-value",
                "--report-format",
                "json",
            ])
            .args(metric)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let l = &report["sample"];
        assert_eq!(
            l["total"],
            serde_json::json!([2 * total, 2 * total]),
            "{metric:?}"
        );
        for z in ["0", "1"] {
            assert_eq!(l["by_zoom"][z], serde_json::json!([total, total]));
            let values = &l["by_zoom_value"][z]["kind"];
            match metric {
                Some("--area") => assert_eq!(values["area"], serde_json::json!([200, 200])),
                Some("--length") => assert_eq!(values["line"], serde_json::json!([17, 17])),
                _ => {
                    assert_eq!(values.as_object().unwrap().len(), count as usize);
                    for k in ["point", "line", "area"] {
                        assert_eq!(values[k], serde_json::json!([1, 1]));
                    }
                    assert_eq!(values.get("remove").is_some(), count == 4);
                }
            }
        }
    }
}

#[test]
fn layer_counts_normalize_mlt_parts_and_line_lengths_across_extents() {
    use geo_types::{Geometry, LineString, MultiLineString};
    use mlt_core::{
        TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    for (file, scale) in [(&a, 1), (&b, 2)] {
        let mut l = TileLayer::builder("roads", 256 * scale as u32).unwrap();
        let lines = vec![
            LineString::from(vec![(-20 * scale, 10), (-10 * scale, 10), (10 * scale, 10)]),
            LineString::from(vec![(0, 20), (30 * scale, 20)]),
            LineString::from(vec![(0, 10), (0, 20)]),
            LineString::from(vec![(-10, 30), (-1, 30)]),
        ];
        if scale == 1 {
            l.feature(Geometry::MultiLineString(MultiLineString(lines)))
                .finish()
                .unwrap();
        } else {
            for line in lines {
                l.feature(Geometry::LineString(line)).finish().unwrap();
            }
        }
        let data = l
            .finish()
            .encode(EncoderConfig::from_profile(Profile::FastEncoding))
            .unwrap();
        archive(file, 1, 2, &data, scale == 1);
    }
    let default = layer_report(&a, &[]);
    assert_eq!(default["feature_count"], 2);
    assert_eq!(default["vertex_count"], 18);
    assert!(default.get("part_count").is_none() && default.get("line_length_px").is_none());
    let flags = ["--in-tile-only", "--parts", "--length"];
    let row = layer_report(&a, &flags);
    assert_eq!(row["part_count"], 4);
    assert_eq!(row["feature_count"], 2);
    assert_eq!(row["vertex_count"], 10);
    assert_eq!(row["line_length_px"], 100.0);
    let report = compare(&a, &b, &flags);
    let l = &report["layers"]["roads"];
    assert_eq!(l["features_a"], 2);
    assert_eq!(l["features_b"], 4);
    assert_eq!(l["parts_a"], 4);
    assert_eq!(l["parts_b"], 4);
    assert_eq!(l["line_length_px_a"], 100.0);
    assert_eq!(l["line_length_px_b"], 100.0);
    let all = layer_report(&a, &["--parts", "--length"]);
    assert_eq!(all["part_count"], 8);
    assert_eq!(all["line_length_px"], 158.0);
}

#[test]
fn layer_counts_mvt_points_are_half_open_and_skip_buffer_attributes() {
    use mvt::{GeomEncoder, GeomType, Tile};
    let dir = tempfile::tempdir().unwrap();
    let mb = dir.path().join("points.mbtiles");
    let pm = dir.path().join("points.pmtiles");
    let mut tile = Tile::new(256);
    let mut layer = tile.create_layer("poi");
    for (i, (x, y)) in [
        (0., 0.),
        (255., 255.),
        (256., 1.),
        (1., 256.),
        (-1., 10.),
        (5., -1.),
    ]
    .into_iter()
    .enumerate()
    {
        let geom = GeomEncoder::new(GeomType::Point)
            .point(x, y)
            .unwrap()
            .encode()
            .unwrap();
        let mut f = layer.into_feature(geom);
        f.add_tag_string("name", &i.to_string());
        layer = f.into_layer();
    }
    tile.add_layer(layer).unwrap();
    let db = rusqlite::Connection::open(&mb).unwrap();
    db.execute_batch("CREATE TABLE metadata(name TEXT,value TEXT); CREATE TABLE tiles(zoom_level INTEGER,tile_column INTEGER,tile_row INTEGER,tile_data BLOB);").unwrap();
    db.execute(
        "INSERT INTO tiles VALUES(0,0,0,?1)",
        [tile.to_bytes().unwrap()],
    )
    .unwrap();
    vt_optimizer::pmtiles::mbtiles_to_pmtiles(&mb, &pm).unwrap();
    for path in [&mb, &pm] {
        assert_eq!(layer_report(path, &[])["feature_count"], 6);
        let l = layer_report(path, &["--in-tile-only", "--parts", "--length"]);
        assert_eq!(l["feature_count"], 2);
        assert_eq!(l["part_count"], 2);
        assert_eq!(l["property_value_count"], 2);
        assert_eq!(l["line_length_px"], 0.0);
    }
}

#[test]
fn mvt_keeps_declared_feature_count_without_spatial_filter() {
    let dir = tempfile::tempdir().unwrap();
    let mb = dir.path().join("untyped.mbtiles");
    let db = rusqlite::Connection::open(&mb).unwrap();
    db.execute_batch("CREATE TABLE metadata(name TEXT,value TEXT); CREATE TABLE tiles(zoom_level INTEGER,tile_column INTEGER,tile_row INTEGER,tile_data BLOB);").unwrap();
    // One protobuf feature without an optional geometry type. The MVT reader skips it.
    let data = vec![0x1a_u8, 9, 0x0a, 3, b'p', b'o', b'i', 0x12, 0, 0x78, 2];
    db.execute("INSERT INTO tiles VALUES(0,0,0,?1)", [data])
        .unwrap();
    assert_eq!(layer_report(&mb, &[])["feature_count"], 1);
    assert_eq!(layer_report(&mb, &["--parts"])["part_count"], 0);
    assert_eq!(layer_report(&mb, &["--in-tile-only"])["feature_count"], 0);
}

#[test]
fn layer_stats_weights_zoom_runs_and_groups_values() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.pmtiles");
    let b = dir.path().join("b.pmtiles");
    let tile = [
        32, 1, 3, b'p', b'o', b'i', 128, 32, 2, 4, 18, 4, b'r', b'a', b'n', b'k', 2, 0x30, 2, 1, 1,
        0, 0x13, 0x42, 2, 2, 2, 4, 0x10, 2, 1, 1, 7,
    ];
    archive(&a, 0, 4, &tile, true);
    archive(&b, 1, 1, &tile, false);
    let output = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("layer-stats")
        .arg(a)
        .arg(b)
        .args([
            "--by-zoom-value",
            "--keys",
            "rank",
            "--report-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let poi = &report["poi"];
    assert_eq!(poi["by_zoom"]["0"], serde_json::json!([1, 0]));
    assert_eq!(poi["by_zoom"]["1"], serde_json::json!([3, 1]));
    assert_eq!(poi["by_value"]["rank=7"], serde_json::json!([4, 1]));
    assert_eq!(
        poi["by_zoom_value"]["0"]["rank"]["7"],
        serde_json::json!([1, 0])
    );
    assert_eq!(
        poi["by_zoom_value"]["1"]["rank"]["7"],
        serde_json::json!([3, 1])
    );
}

#[test]
fn layer_stats_boundary_midpoint_and_dump() {
    use mlt_core::{
        TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.pmtiles");
    let mut builder = TileLayer::builder("roads", 256).unwrap();
    let line = geo_types::LineString::from(vec![(-2, 4), (1, 4), (5, 4)]);
    builder.feature(line.into()).finish().unwrap();
    let data = builder
        .finish()
        .encode(EncoderConfig::from_profile(Profile::FastEncoding))
        .unwrap();
    archive(&path, 0, 1, &data, false);
    let run = |args: &[&str]| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("layer-stats")
            .arg(&path)
            .args(["--report-format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let dump = run(&["--dump", "0/0/0/roads"]);
    let part = &dump[0][0]["parts"][0];
    assert_eq!(part["points"], 3);
    assert_eq!(part["first"], serde_json::json!([-32.0, 64.0]));
    assert_eq!(part["last"], serde_json::json!([80.0, 64.0]));
    assert_eq!(part["length_px"], 7.0);
    assert_eq!(run(&["--zoom", "1"]), serde_json::json!({}));
    assert_eq!(run(&["--length"])["roads"]["total"][0], 7);
}

#[test]
fn layer_stats_selects_multiple_named_layers() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("layers.pmtiles");
    let mut payload = Vec::new();
    for name in ["poi", "bus", "sea"] {
        let mut layer = mlt_core::TileLayer::builder(name, 256).unwrap();
        layer
            .feature(geo_types::Point::new(1, 2).into())
            .finish()
            .unwrap();
        payload.extend(
            layer
                .finish()
                .encode(mlt_core::encoder::EncoderConfig::from_profile(
                    mlt_core::encoder::Profile::FastEncoding,
                ))
                .unwrap(),
        );
    }
    archive(&file, 0, 1, &payload, false);
    let run = |layers: &str| {
        let r = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
            .arg("layer-stats")
            .arg(&file)
            .args(["--layers", layers, "--report-format", "json"])
            .output()
            .unwrap();
        assert!(r.status.success(), "{r:?}");
        serde_json::from_slice::<Value>(&r.stdout).unwrap()
    };
    let result = run("poi,bus");
    assert_eq!(result.as_object().unwrap().len(), 2);
    assert!(result.get("sea").is_none());
    assert_eq!(run("missing"), serde_json::json!({}));
}

#[test]
fn spill_matches_memory_across_batches_with_unicode_and_empty_strings() {
    use mlt_core::{
        PropKind, PropValue, TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("names.pmtiles");
    let special = [
        "",
        "東京🌏",
        "k=v=x",
        "a\"b\\c\nd",
        "'sql'",
        "é",
        "e\u{301}",
    ];
    let mut entries = vec![];
    let mut data = vec![];
    // Cross the 256-entry boundary with repeated names and 2,056 unique names.
    for i in 0..257 {
        let mut layer = TileLayer::builder("poi", 256).unwrap();
        let key = layer.add_property("name", PropKind::Str).unwrap();
        for name in special
            .iter()
            .map(|s| s.to_string())
            .chain((0..8).map(|j| format!("id={i}/{j}")))
        {
            let mut feature = layer.feature(geo_types::Point::new(5, 6).into());
            feature
                .property(key, PropValue::Str(Some(name.into())))
                .unwrap();
            feature.finish().unwrap();
        }
        let bytes = layer
            .finish()
            .encode(EncoderConfig::from_profile(Profile::FastEncoding))
            .unwrap();
        entries.push(Entry {
            tile_id: 341 + i,
            run_length: 1,
            length: bytes.len() as u32,
            offset: data.len() as u64,
        });
        data.extend(bytes);
    }
    let root = encode_directory(&entries).unwrap();
    let mut h = build_header(
        root.len() as u64,
        data.len() as u64,
        entries.len() as u64,
        5,
        5,
    );
    h.tile_type = 6;
    let mut f = File::create(&path).unwrap();
    write_header(&f, &h).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&data).unwrap();
    drop(f);
    let run = |spill: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"));
        cmd.arg("layer-stats").arg(&path).arg(&path).args([
            "--keys",
            "name",
            "--by-zoom-value",
            "--report-format",
            "json",
        ]);
        if spill {
            cmd.arg("--spill-values");
        }
        let r = cmd.output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        r.stdout
    };
    let bytes = run(true);
    assert!(
        bytes == run(false),
        "SQLite output differs from in-memory output"
    );
    let report: Value = serde_json::from_slice(&bytes).unwrap();
    let poi = &report["poi"];
    let names = &poi["by_zoom_value"]["5"]["name"];
    assert_eq!(names.as_object().unwrap().len(), 2056 + special.len());
    for v in special {
        assert_eq!(names[v], serde_json::json!([257, 257]));
        assert_eq!(poi["by_value"][format!("name={v}")], names[v]);
    }
    assert_eq!(names["id=256/7"], serde_json::json!([1, 1]));
}

#[test]
fn parallel_reports_match_across_batch_and_zoom_boundaries() {
    use mlt_core::{
        PropKind, PropValue, TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    let dir = tempfile::tempdir().unwrap();
    let expanded = dir.path().join("expanded.pmtiles");
    let shared = dir.path().join("shared.pmtiles");
    let mut layer = TileLayer::builder("roads", 256).unwrap();
    let key = layer.add_property("kind", PropKind::Str).unwrap();
    let mut feature = layer.feature(geo_types::LineString::from(vec![(1, 1), (4, 5)]).into());
    feature
        .property(key, PropValue::Str(Some("path".into())))
        .unwrap();
    feature.finish().unwrap();
    let bytes = layer
        .finish()
        .encode(EncoderConfig::from_profile(Profile::FastEncoding))
        .unwrap();
    // z4 starts at ID 85 and has exactly 256 coordinates, one full batch.
    for n in [255u32, 256, 257, 513] {
        let entries = (0..n)
            .map(|i| Entry {
                tile_id: 85 + u64::from(i),
                offset: u64::from(i) * bytes.len() as u64,
                length: bytes.len() as u32,
                run_length: 1,
            })
            .collect::<Vec<_>>();
        let root = encode_directory(&entries).unwrap();
        let max_zoom = if n > 256 { 5 } else { 4 };
        let mut h = build_header(
            root.len() as u64,
            bytes.len() as u64 * u64::from(n),
            n.into(),
            4,
            max_zoom,
        );
        h.tile_type = 6;
        let mut f = File::create(&expanded).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&bytes.repeat(n as usize)).unwrap();
        drop(f);

        let root = encode_directory(&[Entry {
            tile_id: 85,
            offset: 0,
            length: bytes.len() as u32,
            run_length: n,
        }])
        .unwrap();
        let mut h = build_header(root.len() as u64, bytes.len() as u64, 1, 4, max_zoom);
        h.tile_type = 6;
        h.n_addressed_tiles = n.into();
        let mut f = File::create(&shared).unwrap();
        write_header(&f, &h).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(&bytes).unwrap();
        drop(f);

        let run = |cmd: &str, flags: &[&str]| {
            let execute = |threads: &str| {
                let r = Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
                    .env("RAYON_NUM_THREADS", threads)
                    .arg(cmd)
                    .arg(&expanded)
                    .arg(&shared)
                    .args(flags)
                    .args(["--report-format", "json"])
                    .output()
                    .unwrap();
                assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
                r.stdout
            };
            let single = execute("1");
            assert!(
                single == execute("4"),
                "{cmd} changed with thread count for {n} entries"
            );
            serde_json::from_slice::<Value>(&single).unwrap()
        };
        let stats = run(
            "layer-stats",
            &["--length", "--by-zoom-value", "--keys", "kind"],
        );
        let roads = &stats["roads"];
        let pair = |count: u32| serde_json::json!([5 * count, 5 * count]);
        assert_eq!(roads["total"], pair(n));
        assert_eq!(
            roads["by_zoom_value"]["4"]["kind"]["path"],
            pair(n.min(256))
        );
        if n > 256 {
            assert_eq!(roads["by_zoom_value"]["5"]["kind"]["path"], pair(n - 256));
        } else {
            assert!(roads["by_zoom"].get("5").is_none());
        }
        let diff = run("compare", &["--include-layer-list", "--parts", "--length"]);
        assert_eq!(diff["total"]["common"], n);
        let roads = &diff["layers"]["roads"];
        for side in ["a", "b"] {
            assert_eq!(roads[format!("features_{side}")], n);
            assert_eq!(roads[format!("parts_{side}")], n);
            assert_eq!(roads[format!("line_length_px_{side}")], 5. * f64::from(n));
        }
    }
}
