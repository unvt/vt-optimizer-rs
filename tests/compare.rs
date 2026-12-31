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
