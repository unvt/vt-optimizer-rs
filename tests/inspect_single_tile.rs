//! `inspect` must not scan the archive when only one tile's summary is printed.
//!
//! The fixtures are broken away from the requested tile, so a scan fails while
//! a direct lookup succeeds.
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

use mvt::{GeomEncoder, GeomType, Tile};
use vt_optimizer::mbtiles::{
    InspectOptions, TileCoord, inspect_mbtiles_tile, inspect_mbtiles_with_options,
};
use vt_optimizer::output::{apply_stats_filter, parse_stats_filter};
use vt_optimizer::pmtiles::{
    Entry, build_header, encode_directory, inspect_pmtiles_tile, inspect_pmtiles_with_options,
    tile_id_from_xyz, write_header,
};

const COORD: TileCoord = TileCoord {
    zoom: 3,
    x: 4,
    y: 5,
};

fn vector_tile() -> Vec<u8> {
    let mut tile = Tile::new(4096);
    for name in ["roads", "buildings"] {
        let geom = GeomEncoder::new(GeomType::Point)
            .point(1.0, 2.0)
            .unwrap()
            .encode()
            .unwrap();
        let mut feature = tile.create_layer(name).into_feature(geom);
        feature.add_tag_string("class", name);
        tile.add_layer(feature.into_layer()).unwrap();
    }
    tile.to_bytes().unwrap()
}

/// One leaf holds the requested tile. The other leaf is optionally unreadable.
fn write_pmtiles(path: &Path, broken: bool) {
    let data = vector_tile();
    let id = tile_id_from_xyz(COORD.zoom, COORD.x, COORD.y);
    let entry = |tile_id| Entry {
        tile_id,
        offset: 0,
        length: data.len() as u32,
        run_length: 1,
    };
    let good = encode_directory(&[entry(id)]).unwrap();
    let other = if broken {
        vec![0xff; 16]
    } else {
        encode_directory(&[entry(id + 1)]).unwrap()
    };
    let leaf = |tile_id, offset: usize, length: usize| Entry {
        tile_id,
        offset: offset as u64,
        length: length as u32,
        run_length: 0,
    };
    let root = encode_directory(&[
        leaf(id, 0, good.len()),
        leaf(id + 1, good.len(), other.len()),
    ])
    .unwrap();

    let mut header = build_header(root.len() as u64, data.len() as u64, 1, 1, 1);
    header.tile_type = 1;
    header.leaf_offset = header.root_offset + root.len() as u64;
    header.leaf_length = (good.len() + other.len()) as u64;
    header.data_offset = header.leaf_offset + header.leaf_length;
    let mut file = File::create(path).unwrap();
    write_header(&file, &header).unwrap();
    for section in [&root, &good, &other, &data] {
        file.write_all(section).unwrap();
    }
}

/// A row with a text column number cannot be scanned.
fn write_mbtiles(path: &Path, broken: bool) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE metadata (name TEXT, value TEXT);
         INSERT INTO metadata VALUES ('name', 'fixture');
         CREATE TABLE tiles (zoom_level INTEGER, tile_column INTEGER, tile_row INTEGER, tile_data BLOB);",
    )
    .unwrap();
    conn.execute("INSERT INTO tiles VALUES (3, 4, 5, ?1)", [vector_tile()])
        .unwrap();
    if broken {
        conn.execute("INSERT INTO tiles VALUES (3, 'broken', 5, x'00')", [])
            .unwrap();
    } else {
        conn.execute("INSERT INTO tiles VALUES (3, 5, 5, ?1)", [vector_tile()])
            .unwrap();
    }
}

fn inspect(path: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .arg("inspect")
        .arg(path)
        .arg("--no-progress")
        .args(args)
        .output()
        .unwrap()
}

const ZXY: [&str; 6] = ["-z", "3", "-x", "4", "-y", "5"];
const TILE: [&str; 3] = ["--tile", "3/4/5", "--summary"];

fn with<'a>(base: &[&'a str], extra: &[&'a str]) -> Vec<&'a str> {
    [base, extra].concat()
}

#[test]
fn printing_one_tile_summary_does_not_scan_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let pmtiles = dir.path().join("broken.pmtiles");
    let mbtiles = dir.path().join("broken.mbtiles");
    write_pmtiles(&pmtiles, true);
    write_mbtiles(&mbtiles, true);
    for path in [&pmtiles, &mbtiles] {
        for args in [
            ZXY.to_vec(),
            with(&ZXY, &["--include-layer-list"]),
            with(&TILE, &["--stats", "tile_summary"]),
            with(
                &TILE,
                &[
                    "--stats",
                    "metadata,tile_summary",
                    "--report-format",
                    "json",
                ],
            ),
            with(
                &ZXY,
                &["--stats", "tile_summary", "--report-format", "ndjson"],
            ),
        ] {
            let output = inspect(path, &args);
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("roads"),
                "{} {args:?}: {stdout}{}",
                path.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn archive_wide_sections_still_scan() {
    let dir = tempfile::tempdir().unwrap();
    let pmtiles = dir.path().join("broken.pmtiles");
    let mbtiles = dir.path().join("broken.mbtiles");
    write_pmtiles(&pmtiles, true);
    write_mbtiles(&mbtiles, true);
    for path in [&pmtiles, &mbtiles] {
        for args in [
            TILE.to_vec(),
            with(&TILE, &["--stats", "tile_summary,histogram"]),
            with(
                &TILE,
                &["--stats", "tile_summary,layers", "--include-layer-list"],
            ),
            with(&ZXY, &["--report-format", "json"]),
            with(&ZXY, &["--report-format", "ndjson"]),
            with(&ZXY, &["--bucket", "0"]),
            with(&ZXY, &["--recommend"]),
        ] {
            let output = inspect(path, &args);
            assert!(!output.status.success(), "{} {args:?}", path.display());
        }
    }
}

#[test]
fn direct_lookup_matches_the_filtered_full_report() {
    let dir = tempfile::tempdir().unwrap();
    let pmtiles = dir.path().join("ok.pmtiles");
    let mbtiles = dir.path().join("ok.mbtiles");
    write_pmtiles(&pmtiles, false);
    write_mbtiles(&mbtiles, false);
    let filter = parse_stats_filter(Some("metadata,tile_summary")).unwrap();
    for layers in [vec![], vec!["roads".to_string()]] {
        let options = InspectOptions {
            no_progress: true,
            topn: 10,
            histogram_buckets: 10,
            tile: Some(COORD),
            summary: true,
            layers: layers.clone(),
            ..Default::default()
        };
        let full = inspect_pmtiles_with_options(&pmtiles, &options).unwrap();
        assert_eq!(full.overall.tile_count, 2);
        assert_eq!(
            inspect_pmtiles_tile(&pmtiles, COORD, &layers).unwrap(),
            apply_stats_filter(full, &filter)
        );
        let full = inspect_mbtiles_with_options(&mbtiles, options).unwrap();
        assert_eq!(full.overall.tile_count, 2);
        assert_eq!(
            inspect_mbtiles_tile(&mbtiles, COORD, &layers).unwrap(),
            apply_stats_filter(full, &filter)
        );
    }
}

#[test]
fn missing_tile_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let pmtiles = dir.path().join("ok.pmtiles");
    let mbtiles = dir.path().join("ok.mbtiles");
    write_pmtiles(&pmtiles, false);
    write_mbtiles(&mbtiles, false);
    for path in [&pmtiles, &mbtiles] {
        let output = inspect(path, &["-z", "3", "-x", "0", "-y", "0"]);
        assert!(!output.status.success(), "{}", path.display());
    }
}
