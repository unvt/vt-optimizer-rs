use std::fs;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use brotli::CompressorWriter;
use flate2::read::GzDecoder;
use mvt::{GeomEncoder, GeomType, Tile};
use mvt_reader::Reader;
use vt_optimizer::mbtiles::{InspectOptions, inspect_mbtiles};
use vt_optimizer::pmtiles::{
    inspect_pmtiles_with_options, mbtiles_to_pmtiles, pmtiles_to_mbtiles, prune_pmtiles_layer_only,
};
use vt_optimizer::style::read_style;

fn create_sample_mbtiles(path: &Path) {
    let conn = rusqlite::Connection::open(path).expect("open");
    conn.execute_batch(
        "
        CREATE TABLE metadata (name TEXT, value TEXT);
        CREATE TABLE tiles (
            zoom_level INTEGER,
            tile_column INTEGER,
            tile_row INTEGER,
            tile_data BLOB
        );
        ",
    )
    .expect("schema");

    conn.execute(
        "INSERT INTO metadata (name, value) VALUES (?1, ?2)",
        ("name", "sample"),
    )
    .expect("metadata");

    let tile1 = vec![1u8; 10];
    let tile2 = vec![2u8; 20];

    conn.execute(
        "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (0, 0, 0, ?1)",
        (tile1,),
    )
    .expect("tile1");
    conn.execute(
        "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (1, 1, 1, ?1)",
        (tile2,),
    )
    .expect("tile2");
}

fn create_layer_tile() -> Vec<u8> {
    let mut tile = Tile::new(4096);

    let layer = tile.create_layer("roads");
    let geom = GeomEncoder::new(GeomType::Point)
        .point(1.0, 2.0)
        .expect("point")
        .encode()
        .expect("encode");
    let mut feature = layer.into_feature(geom);
    feature.add_tag_string("class", "primary");
    feature.add_tag_string("name", "Main");
    let layer = feature.into_layer();
    tile.add_layer(layer).expect("add roads");

    let layer = tile.create_layer("buildings");
    let geom = GeomEncoder::new(GeomType::Point)
        .point(3.0, 4.0)
        .expect("point")
        .encode()
        .expect("encode");
    let mut feature = layer.into_feature(geom);
    feature.add_tag_string("height", "10");
    let layer = feature.into_layer();
    tile.add_layer(layer).expect("add buildings");

    tile.to_bytes().expect("tile bytes")
}

fn create_layer_mbtiles(path: &Path) {
    let conn = rusqlite::Connection::open(path).expect("open");
    conn.execute_batch(
        "
        CREATE TABLE metadata (name TEXT, value TEXT);
        CREATE TABLE tiles (
            zoom_level INTEGER,
            tile_column INTEGER,
            tile_row INTEGER,
            tile_data BLOB
        );
        ",
    )
    .expect("schema");

    let data = create_layer_tile();
    conn.execute(
        "INSERT INTO tiles (zoom_level, tile_column, tile_row, tile_data) VALUES (0, 0, 0, ?1)",
        (data,),
    )
    .expect("tile insert");
}

fn write_pmtiles_with_metadata(path: &Path, metadata_json: &str) {
    write_pmtiles_with_metadata_and_compression(path, metadata_json, 0);
}

fn write_pmtiles_with_metadata_and_compression(
    path: &Path,
    metadata_json: &str,
    internal_compression: u8,
) {
    const HEADER_SIZE: usize = 127;
    const MAGIC: &[u8; 7] = b"PMTiles";
    const VERSION: u8 = 3;

    let metadata_bytes = match internal_compression {
        0 => metadata_json.as_bytes().to_vec(),
        2 => {
            let mut compressed = Vec::new();
            {
                let mut writer = CompressorWriter::new(&mut compressed, 4096, 5, 22);
                writer
                    .write_all(metadata_json.as_bytes())
                    .expect("compress metadata");
            }
            compressed
        }
        other => panic!("unsupported compression for test: {}", other),
    };
    let metadata_offset = HEADER_SIZE as u64;
    let metadata_length = metadata_bytes.len() as u64;
    let root_offset = metadata_offset + metadata_length;
    let root_length = 0u64;

    let mut header = Vec::with_capacity(HEADER_SIZE);
    header.extend_from_slice(MAGIC);
    header.push(VERSION);

    for value in [
        root_offset,
        root_length,
        metadata_offset,
        metadata_length,
        0u64,        // leaf_offset
        0u64,        // leaf_length
        root_offset, // data_offset
        0u64,        // data_length
    ] {
        header.extend_from_slice(&value.to_le_bytes());
    }

    for value in [0u64, 0u64, 0u64] {
        header.extend_from_slice(&value.to_le_bytes());
    }

    header.push(0); // clustered
    header.push(internal_compression); // internal_compression
    header.push(0); // tile_compression
    header.push(0); // tile_type
    header.push(0); // min_zoom
    header.push(0); // max_zoom
    header.extend_from_slice(&0i32.to_le_bytes()); // min_longitude
    header.extend_from_slice(&0i32.to_le_bytes()); // min_latitude
    header.extend_from_slice(&0i32.to_le_bytes()); // max_longitude
    header.extend_from_slice(&0i32.to_le_bytes()); // max_latitude
    header.push(0); // center_zoom
    header.extend_from_slice(&0i32.to_le_bytes()); // center_longitude
    header.extend_from_slice(&0i32.to_le_bytes()); // center_latitude

    assert_eq!(header.len(), HEADER_SIZE);

    let mut file = File::create(path).expect("create pmtiles");
    file.write_all(&header).expect("write header");
    file.seek(SeekFrom::Start(metadata_offset))
        .expect("seek metadata");
    file.write_all(&metadata_bytes).expect("write metadata");
}

#[test]
fn mbtiles_to_pmtiles_and_back_preserves_counts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input.mbtiles");
    let pmtiles = dir.path().join("output.pmtiles");
    let output = dir.path().join("roundtrip.mbtiles");
    create_sample_mbtiles(&input);

    mbtiles_to_pmtiles(&input, &pmtiles).expect("mbtiles->pmtiles");
    pmtiles_to_mbtiles(&pmtiles, &output).expect("pmtiles->mbtiles");

    let report = inspect_mbtiles(&output).expect("inspect output");
    assert_eq!(report.overall.tile_count, 2);
    assert_eq!(report.overall.total_bytes, 30);
    assert_eq!(report.overall.max_bytes, 20);
    assert_eq!(report.overall.avg_bytes, 15);
}

#[test]
fn optimized_mvt_metadata_keeps_json_types_and_only_surviving_layers() {
    use vt_optimizer::pmtiles::{
        Entry, build_header_with_metadata, decode_internal_bytes, encode_directory, read_header,
        write_header,
    };
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("in.pmtiles");
    let output = d.path().join("out.pmtiles");
    let style = d.path().join("style.json");
    fs::write(&style,r#"{"version":8,"sources":{"osm":{"type":"vector"}},"layers":[{"id":"roads","type":"line","source":"osm","source-layer":"roads"}]}"#).unwrap();
    let bytes = create_layer_tile();
    let meta=br#"{"vector_layers":[{"id":"roads"},{"id":"buildings"}],"custom":{"enabled":true},"tilestats":{},"minzoom":0}"#;
    let root = encode_directory(&[Entry {
        tile_id: 1,
        run_length: 4,
        length: bytes.len() as u32,
        offset: 0,
    }])
    .unwrap();
    let mut h = build_header_with_metadata(
        root.len() as u64,
        meta.len() as u64,
        bytes.len() as u64,
        1,
        1,
        1,
        1,
        1,
        1,
    );
    h.n_addressed_tiles = 4;
    let mut f = File::create(&input).unwrap();
    write_header(&f, &h).unwrap();
    for data in [root.as_slice(), meta.as_slice(), bytes.as_slice()] {
        f.write_all(data).unwrap();
    }
    drop(f);
    prune_pmtiles_layer_only(&input, &output, &read_style(&style).unwrap(), false, true).unwrap();
    let mut f = File::open(&output).unwrap();
    let h = read_header(&f).unwrap();
    assert_eq!(h.n_addressed_tiles, 4);
    assert_eq!(h.n_tile_entries, 1);
    f.seek(SeekFrom::Start(h.metadata_offset)).unwrap();
    let mut meta = vec![0; h.metadata_length as usize];
    f.read_exact(&mut meta).unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&decode_internal_bytes(meta, h.internal_compression).unwrap())
            .unwrap();
    assert_eq!(json["vector_layers"], serde_json::json!([{"id":"roads"}]));
    assert_eq!(json["custom"]["enabled"], true);
    assert_eq!(json["minzoom"], 1);
    assert!(json.get("tilestats").is_none());
}

#[test]
fn inspect_pmtiles_reads_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pmtiles = dir.path().join("metadata.pmtiles");
    write_pmtiles_with_metadata(
        &pmtiles,
        r#"{"name":"sample","minzoom":0,"maxzoom":2,"format":"pbf"}"#,
    );

    let report = inspect_pmtiles_with_options(&pmtiles, &InspectOptions::default())
        .expect("inspect pmtiles");
    assert_eq!(
        report.metadata.get("name").map(String::as_str),
        Some("sample")
    );
    assert_eq!(
        report.metadata.get("minzoom").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        report.metadata.get("maxzoom").map(String::as_str),
        Some("2")
    );
    assert_eq!(
        report.metadata.get("format").map(String::as_str),
        Some("pbf")
    );
}

#[test]
fn inspect_pmtiles_reads_brotli_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pmtiles = dir.path().join("metadata-brotli.pmtiles");
    write_pmtiles_with_metadata_and_compression(&pmtiles, r#"{"name":"sample","minzoom":1}"#, 2);

    let report = inspect_pmtiles_with_options(&pmtiles, &InspectOptions::default())
        .expect("inspect pmtiles");
    assert_eq!(
        report.metadata.get("name").map(String::as_str),
        Some("sample")
    );
    assert_eq!(
        report.metadata.get("minzoom").map(String::as_str),
        Some("1")
    );
}

#[test]
fn prune_pmtiles_removes_unlisted_layers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input_mbtiles = dir.path().join("input.mbtiles");
    let input_pmtiles = dir.path().join("input.pmtiles");
    let output_pmtiles = dir.path().join("output.pmtiles");
    let output_mbtiles = dir.path().join("output.mbtiles");
    let style_path = dir.path().join("style.json");

    create_layer_mbtiles(&input_mbtiles);
    mbtiles_to_pmtiles(&input_mbtiles, &input_pmtiles).expect("mbtiles->pmtiles");

    fs::write(
        &style_path,
        r#"{"version":8,"sources":{"osm":{"type":"vector"}},"layers":[{"id":"roads","type":"line","source":"osm","source-layer":"roads","paint":{"line-width":1}}]}"#,
    )
    .expect("write style");
    let style = read_style(&style_path).expect("read style");

    prune_pmtiles_layer_only(&input_pmtiles, &output_pmtiles, &style, false, true)
        .expect("prune pmtiles");

    pmtiles_to_mbtiles(&output_pmtiles, &output_mbtiles).expect("pmtiles->mbtiles");
    let conn = rusqlite::Connection::open(&output_mbtiles).expect("open output");
    let data: Vec<u8> = conn
        .query_row(
            "SELECT tile_data FROM tiles WHERE zoom_level = 0 AND tile_column = 0 AND tile_row = 0",
            [],
            |row| row.get(0),
        )
        .expect("read tile");
    let payload = if data.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(data.as_slice());
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).expect("decode gzip");
        decoded
    } else {
        data
    };
    let reader = Reader::new(payload).expect("decode");
    let layers = reader.get_layer_metadata().expect("layers");
    assert_eq!(layers.len(), 1);
    assert_eq!(layers[0].name, "roads");
}

#[test]
fn optimize_mvt_drops_empty_coordinates_only_when_requested() {
    use vt_optimizer::pmtiles::{prune_pmtiles_with_options, read_header};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("in.mbtiles");
    let pm = dir.path().join("in.pmtiles");
    create_layer_mbtiles(&db);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("INSERT INTO tiles SELECT 1,0,0,tile_data FROM tiles", [])
        .unwrap();
    mbtiles_to_pmtiles(&db, &pm).unwrap();
    for (min_zoom, drop_empty, expected) in [
        (1, false, (2, 0, 1)),
        (1, true, (1, 1, 1)),
        (2, true, (0, 0, 0)),
    ] {
        let path = dir.path().join("style.json");
        fs::write(&path,serde_json::json!({"version":8,"sources":{"osm":{"type":"vector"}},"layers":[{"id":"roads","type":"line","source":"osm","source-layer":"roads","minzoom":min_zoom}]}).to_string()).unwrap();
        let out = dir
            .path()
            .join(format!("out-{min_zoom}-{drop_empty}.pmtiles"));
        prune_pmtiles_with_options(
            &pm,
            &out,
            &read_style(&path).unwrap(),
            false,
            true,
            drop_empty,
        )
        .unwrap();
        let h = read_header(&File::open(out).unwrap()).unwrap();
        assert_eq!((h.n_addressed_tiles, h.min_zoom, h.max_zoom), expected);
    }
}

#[test]
fn prune_pmtiles_preserves_tile_compression() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input_mbtiles = dir.path().join("input.mbtiles");
    let input_pmtiles = dir.path().join("input.pmtiles");
    let output_pmtiles = dir.path().join("output.pmtiles");
    let style_path = dir.path().join("style.json");

    create_layer_mbtiles(&input_mbtiles);
    mbtiles_to_pmtiles(&input_mbtiles, &input_pmtiles).expect("mbtiles->pmtiles");

    fs::write(
        &style_path,
        r#"{"version":8,"sources":{"osm":{"type":"vector"}},"layers":[{"id":"roads","type":"line","source":"osm","source-layer":"roads","paint":{"line-width":1}}]}"#,
    )
    .expect("write style");
    let style = read_style(&style_path).expect("read style");

    prune_pmtiles_layer_only(&input_pmtiles, &output_pmtiles, &style, false, true)
        .expect("prune pmtiles");

    let input_tile_compression =
        read_tile_compression(&input_pmtiles).expect("read input compression");
    let output_tile_compression =
        read_tile_compression(&output_pmtiles).expect("read output compression");
    assert_eq!(input_tile_compression, output_tile_compression);
}

fn read_tile_compression(path: &Path) -> std::io::Result<u8> {
    const HEADER_SIZE: usize = 127;
    const MAGIC: &[u8; 7] = b"PMTiles";
    let mut buf = [0u8; HEADER_SIZE];
    let mut file = File::open(path)?;
    file.read_exact(&mut buf)?;
    if &buf[0..MAGIC.len()] != MAGIC {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid PMTiles magic",
        ));
    }
    let mut cursor = &buf[MAGIC.len()..];
    let _version = read_u8(&mut cursor)?;
    for _ in 0..8 {
        read_u64(&mut cursor)?;
    }
    for _ in 0..3 {
        read_u64(&mut cursor)?;
    }
    let _clustered = read_u8(&mut cursor)?;
    let _internal = read_u8(&mut cursor)?;
    read_u8(&mut cursor)
}

fn read_u8(cursor: &mut &[u8]) -> std::io::Result<u8> {
    if cursor.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "unexpected eof",
        ));
    }
    let value = cursor[0];
    *cursor = &cursor[1..];
    Ok(value)
}

fn read_u64(cursor: &mut &[u8]) -> std::io::Result<u64> {
    if cursor.len() < 8 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "unexpected eof",
        ));
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&cursor[..8]);
    *cursor = &cursor[8..];
    Ok(u64::from_le_bytes(buf))
}

#[test]
fn inspect_pmtiles_counts_tiles_by_zoom() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input.mbtiles");
    let pmtiles = dir.path().join("output.pmtiles");
    create_sample_mbtiles(&input);

    mbtiles_to_pmtiles(&input, &pmtiles).expect("mbtiles->pmtiles");
    let report = inspect_pmtiles_with_options(&pmtiles, &InspectOptions::default())
        .expect("inspect pmtiles");

    assert_eq!(report.overall.tile_count, 2);
    assert_eq!(report.overall.total_bytes, 30);
    assert_eq!(report.overall.max_bytes, 20);
    assert_eq!(report.overall.avg_bytes, 15);
    assert_eq!(report.by_zoom.len(), 2);
    assert!(report.by_zoom.iter().any(|entry| {
        entry.zoom == 0
            && entry.stats.tile_count == 1
            && entry.stats.total_bytes == 10
            && entry.stats.max_bytes == 10
            && entry.stats.avg_bytes == 10
    }));
    assert!(report.by_zoom.iter().any(|entry| {
        entry.zoom == 1
            && entry.stats.tile_count == 1
            && entry.stats.total_bytes == 20
            && entry.stats.max_bytes == 20
            && entry.stats.avg_bytes == 20
    }));
}

#[test]
fn inspect_pmtiles_builds_histograms_by_zoom() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input.mbtiles");
    let pmtiles = dir.path().join("output.pmtiles");
    create_sample_mbtiles(&input);

    mbtiles_to_pmtiles(&input, &pmtiles).expect("mbtiles->pmtiles");
    let options = InspectOptions {
        histogram_buckets: 3,
        ..Default::default()
    };
    let report = inspect_pmtiles_with_options(&pmtiles, &options).expect("inspect pmtiles");

    assert_eq!(report.histograms_by_zoom.len(), 2);
    let z0 = report
        .histograms_by_zoom
        .iter()
        .find(|entry| entry.zoom == 0)
        .expect("z0 histogram");
    assert_eq!(z0.buckets.len(), 3);
    assert_eq!(z0.buckets[0].count, 1);
    assert_eq!(z0.buckets[0].total_bytes, 10);

    let z1 = report
        .histograms_by_zoom
        .iter()
        .find(|entry| entry.zoom == 1)
        .expect("z1 histogram");
    assert_eq!(z1.buckets.len(), 3);
    assert_eq!(z1.buckets[0].count, 1);
    assert_eq!(z1.buckets[0].total_bytes, 20);
}

#[test]
fn inspect_pmtiles_collects_top_tiles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input.mbtiles");
    let pmtiles = dir.path().join("output.pmtiles");
    create_sample_mbtiles(&input);

    mbtiles_to_pmtiles(&input, &pmtiles).expect("mbtiles->pmtiles");
    let options = InspectOptions {
        topn: 1,
        ..Default::default()
    };
    let report = inspect_pmtiles_with_options(&pmtiles, &options).expect("inspect pmtiles");

    assert_eq!(report.top_tiles.len(), 1);
    let tile = &report.top_tiles[0];
    assert_eq!(tile.zoom, 1);
    assert_eq!(tile.x, 1);
    assert_eq!(tile.y, 0);
    assert_eq!(tile.bytes, 20);
}

#[test]
fn inspect_pmtiles_collects_layer_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input.mbtiles");
    let pmtiles = dir.path().join("output.pmtiles");
    create_layer_mbtiles(&input);

    mbtiles_to_pmtiles(&input, &pmtiles).expect("mbtiles->pmtiles");
    let options = InspectOptions {
        histogram_buckets: 0,
        include_layer_list: true,
        ..Default::default()
    };
    let report = inspect_pmtiles_with_options(&pmtiles, &options).expect("inspect pmtiles");

    let mut layers = report.file_layers.clone();
    layers.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].name, "buildings");
    assert_eq!(layers[0].vertex_count, 1);
    assert_eq!(layers[0].feature_count, 1);
    assert_eq!(layers[0].property_key_count, 1);
    assert_eq!(layers[0].property_value_count, 1);
    assert_eq!(layers[1].name, "roads");
    assert_eq!(layers[1].vertex_count, 1);
    assert_eq!(layers[1].feature_count, 1);
    assert_eq!(layers[1].property_key_count, 2);
    assert_eq!(layers[1].property_value_count, 2);
}

fn mlt_archive(path: &Path, bytes: &[u8]) {
    use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};
    let directory = encode_directory(&[Entry {
        tile_id: 1,
        offset: 0,
        length: bytes.len() as u32,
        run_length: 4,
    }])
    .unwrap();
    let mut header = build_header(directory.len() as u64, bytes.len() as u64, 1, 1, 1);
    header.tile_type = 6;
    header.n_addressed_tiles = 4;
    let mut file = File::create(path).unwrap();
    write_header(&file, &header).unwrap();
    file.write_all(&directory).unwrap();
    file.write_all(bytes).unwrap();
}

#[test]
fn copy_does_not_put_mlt_in_mbtiles() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("mlt.pmtiles");
    let output = dir.path().join("out.mbtiles");
    mlt_archive(&input, &[1, 2, 3]);
    let err = pmtiles_to_mbtiles(&input, &output).unwrap_err();
    assert!(err.to_string().contains("MLT"));
    assert!(!output.exists());
}
#[test]
fn inspect_mlt_layers_and_filtered_tile() {
    // Tag 01, layer "poi", one point (1,2) with unsigned rank=7.
    let mut tile = vec![
        0, 1, 3, b'p', b'o', b'i', 128, 32, 2, 4, 18, 4, b'r', b'a', b'n', b'k', 2, 0x30, 2, 1, 1,
        0, 0x13, 0x42, 2, 2, 2, 4, 0x10, 2, 1, 1, 7,
    ];
    tile[0] = (tile.len() - 1) as u8;
    let mut other = tile.clone();
    other[3..6].copy_from_slice(b"bus");
    tile.extend(other);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.pmtiles");
    mlt_archive(&path, &tile);
    let options = InspectOptions {
        include_layer_list: true,
        summary: true,
        tile: Some(vt_optimizer::mbtiles::TileCoord {
            zoom: 1,
            x: 1,
            y: 0,
        }),
        layers: vec!["poi".into()],
        ..Default::default()
    };
    let unfiltered = InspectOptions {
        layers: vec![],
        ..options.clone()
    };
    let report = inspect_pmtiles_with_options(&path, &unfiltered).unwrap();
    assert_eq!(report.file_layers.len(), 2);
    let all = report.tile_summary.unwrap();
    assert_eq!(
        (
            all.total_features,
            all.property_key_count,
            all.property_value_count
        ),
        (2, 1, 1)
    );
    let report = inspect_pmtiles_with_options(&path, &options).unwrap();
    assert_eq!(report.file_layers.len(), 1);
    let layer = &report.file_layers[0];
    assert_eq!(layer.name, "poi");
    assert_eq!(
        (
            layer.feature_count,
            layer.vertex_count,
            layer.property_key_count,
            layer.property_value_count
        ),
        (4, 4, 1, 1)
    );
    let summary = report.tile_summary.unwrap();
    assert_eq!(
        (
            summary.layer_count,
            summary.total_features,
            summary.vertex_count
        ),
        (1, 1, 1)
    );
    assert_eq!(summary.layers[0].name, "poi");
    assert_eq!(summary.layers[0].property_keys, ["rank"]);
}

#[test]
fn inspect_invalid_mlt_reports_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.pmtiles");
    mlt_archive(&path, &[32, 1]);
    let options = InspectOptions {
        include_layer_list: true,
        ..Default::default()
    };
    let err = inspect_pmtiles_with_options(&path, &options).unwrap_err();
    assert!(err.to_string().contains("MLT"), "{err}");
}

#[test]
fn optimize_mlt_keeps_wire_format_and_filters_features() {
    use mlt_core::{Decoder, Parser};
    use vt_optimizer::pmtiles::{read_directory_section, read_header};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pmtiles");
    let output = dir.path().join("output.pmtiles");
    let json = dir.path().join("style.json");
    // Two points with rank 7 and 8, IDs 41 and 42, extent 8192.
    let mut layer = vec![
        0, 1, 3, b'p', b'o', b'i', 128, 64, 3, 0, 4, 18, 4, b'r', b'a', b'n', b'k', 0x10, 2, 2, 2,
        41, 42, 2, 0x30, 2, 2, 2, 0, 0, 0x13, 0x42, 4, 4, 2, 4, 4, 4, 0x10, 2, 2, 2, 7, 8,
    ];
    layer[0] = (layer.len() - 1) as u8;
    let mut tile = layer.clone();
    let mut hidden = layer.clone();
    hidden[3..6].copy_from_slice(b"bus");
    tile.extend(hidden);
    mlt_archive(&input, &tile);
    fs::write(&json,r#"{"layers":[{"source":"osm","source-layer":"poi","filter":["all",["==","$type","Point"],["==",["get","rank"],8]]},{"source":"osm","source-layer":"bus","minzoom":2}]}"#).unwrap();
    let style = read_style(&json).unwrap();
    for filter in [false, true] {
        let stats = prune_pmtiles_layer_only(&input, &output, &style, filter, true).unwrap();
        assert_eq!(
            stats.removed_features_by_zoom[&1],
            if filter { 12 } else { 8 }
        );
        let mut f = File::open(&output).unwrap();
        let h = read_header(&f).unwrap();
        assert_eq!(
            (h.tile_type, h.tile_compression, h.n_addressed_tiles),
            (6, 1, 4)
        );
        let entries = read_directory_section(&f, &h, h.root_offset, h.root_length).unwrap();
        assert_eq!(entries[0].run_length, 4);
        f.seek(SeekFrom::Start(h.data_offset)).unwrap();
        let mut bytes = vec![0; entries[0].length as usize];
        f.read_exact(&mut bytes).unwrap();
        if !filter {
            assert_eq!(bytes, layer);
            continue;
        }
        let mut layers = Parser::default().parse_layers(&bytes).unwrap();
        assert_eq!(layers.len(), 1);
        let l = layers
            .pop()
            .unwrap()
            .into_tile(&mut Decoder::default())
            .unwrap()
            .unwrap();
        assert_eq!(l.extent().get(), 8192);
        assert_eq!(l.feature_count(), 1);
        assert_eq!(l.features()[0].id(), Some(42));
        assert_eq!(
            l.features()[0].properties(),
            &[mlt_core::PropValue::U32(Some(8))]
        );
        assert_eq!(
            l.features()[0].geometry(),
            &geo_types::Geometry::Point(geo_types::Point::new(3, 4))
        );
    }
}

#[test]
fn optimize_mlt_unknown_filter_keep_and_drop() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pmtiles");
    let output = dir.path().join("output.pmtiles");
    let json = dir.path().join("style.json");
    mlt_archive(
        &input,
        &[
            21, 1, 3, b'p', b'o', b'i', 128, 32, 1, 4, 2, 0x30, 2, 1, 1, 0, 0x13, 0x42, 2, 2, 2, 4,
        ],
    );
    fs::write(
        &json,
        r#"{"layers":[{"source":"osm","source-layer":"poi","filter":["==","missing",1]}]}"#,
    )
    .unwrap();
    let style = read_style(&json).unwrap();
    for keep in [true, false] {
        let stats = prune_pmtiles_layer_only(&input, &output, &style, true, keep).unwrap();
        assert_eq!(stats.unknown_filters, 4);
        let r = inspect_pmtiles_with_options(
            &output,
            &InspectOptions {
                include_layer_list: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.file_layers.len(), usize::from(keep));
    }
}

#[test]
fn optimize_mlt_derives_zoom_range_from_retained_tiles() {
    use vt_optimizer::pmtiles::{read_header, write_header};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pmtiles");
    let output = dir.path().join("output.pmtiles");
    let json = dir.path().join("style.json");
    mlt_archive(
        &input,
        &[
            21, 1, 3, b'p', b'o', b'i', 128, 32, 1, 4, 2, 0x30, 2, 1, 1, 0, 0x13, 0x42, 2, 2, 2, 4,
        ],
    );
    let f = File::options().read(true).write(true).open(&input).unwrap();
    let mut h = read_header(&f).unwrap();
    h.min_zoom = 0;
    h.max_zoom = 14;
    write_header(&f, &h).unwrap();
    fs::write(
        &json,
        r#"{"layers":[{"source":"osm","source-layer":"poi"}]}"#,
    )
    .unwrap();
    prune_pmtiles_layer_only(&input, &output, &read_style(&json).unwrap(), false, true).unwrap();
    let h = read_header(&File::open(output).unwrap()).unwrap();
    assert_eq!((h.min_zoom, h.max_zoom), (1, 1));
}

#[test]
fn optimize_mlt_cli_drops_empty_zoom_in_shared_run() {
    use vt_optimizer::pmtiles::{Entry, encode_directory, read_header, write_header};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pmtiles");
    let json = dir.path().join("style.json");
    mlt_archive(
        &input,
        &[
            21, 1, 3, b'p', b'o', b'i', 128, 32, 1, 4, 2, 0x30, 2, 1, 1, 0, 0x13, 0x42, 2, 2, 2, 4,
        ],
    );
    let mut f = File::options().read(true).write(true).open(&input).unwrap();
    let mut h = read_header(&f).unwrap();
    h.min_zoom = 0;
    write_header(&f, &h).unwrap();
    f.write_all(
        &encode_directory(&[Entry {
            tile_id: 0,
            run_length: 4,
            length: 22,
            offset: 0,
        }])
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &json,
        r#"{"layers":[{"source":"osm","source-layer":"poi","minzoom":1}]}"#,
    )
    .unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_vt-optimizer"))
        .current_dir(dir.path())
        .args([
            "optimize",
            "input.pmtiles",
            "--output",
            "result.pmtiles",
            "--style",
            "style.json",
            "--drop-empty-tiles",
            "--report-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let h = read_header(&File::open(dir.path().join("result.pmtiles")).unwrap()).unwrap();
    assert_eq!((h.min_zoom, h.max_zoom, h.n_addressed_tiles), (1, 1, 3));
}

#[test]
fn simplify_mlt_filters_layers_and_preserves_coordinates_ids_and_properties() {
    use geo_types::{Geometry, LineString, Point};
    use mlt_core::{
        Decoder, Parser, PropKind, PropValue, TileLayer,
        encoder::{EncoderConfig, Profile},
    };
    use vt_optimizer::mbtiles::TileCoord;
    use vt_optimizer::pmtiles::{read_directory_section, read_header, simplify_pmtiles_tile};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.pmtiles");
    let output = dir.path().join("output.pmtiles");
    let cfg = EncoderConfig::from_profile(Profile::FastEncoding);
    let mut roads = TileLayer::builder("roads", 8192).unwrap();
    let key = roads.add_property("rank", PropKind::U32).unwrap();
    let mut feature = roads.feature(Geometry::LineString(LineString::from(vec![
        (-4, 1),
        (0, 2),
        (8, 1),
    ])));
    feature
        .id(Some(42))
        .property(key, PropValue::U32(Some(8)))
        .unwrap();
    feature.finish().unwrap();
    let mut poi = TileLayer::builder("poi", 4096).unwrap();
    poi.feature(Geometry::Point(Point::new(1, 2)))
        .finish()
        .unwrap();
    let mut bytes = roads.finish().encode(cfg).unwrap();
    bytes.extend(poi.finish().encode(cfg).unwrap());
    mlt_archive(&input, &bytes);
    let coord = TileCoord {
        zoom: 1,
        x: 1,
        y: 0,
    };
    let read = || {
        let mut file = File::open(&output).unwrap();
        let h = read_header(&file).unwrap();
        assert_eq!(
            (h.tile_type, h.tile_compression, h.n_addressed_tiles),
            (6, 1, 1)
        );
        assert_eq!((h.min_zoom, h.max_zoom, h.center_zoom), (1, 1, 1));
        assert_eq!(
            (h.min_longitude, h.max_longitude, h.min_latitude),
            (0, 1800000000, 0)
        );
        assert!(h.center_longitude > 0 && h.center_latitude > 0);
        let entries = read_directory_section(&file, &h, h.root_offset, h.root_length).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].tile_id,
            vt_optimizer::pmtiles::tile_id_from_xyz(1, 1, 0)
        );
        file.seek(SeekFrom::Start(h.data_offset)).unwrap();
        let mut data = Vec::new();
        file.read_to_end(&mut data).unwrap();
        data
    };
    let stats = simplify_pmtiles_tile(&input, &output, coord, &[], None).unwrap();
    assert_eq!(
        (
            stats.feature_count,
            stats.vertices_before,
            stats.vertices_after
        ),
        (2, 4, 4)
    );
    assert_eq!(read(), bytes);
    let stats =
        simplify_pmtiles_tile(&input, &output, coord, &["roads".into()], Some(1.5)).unwrap();
    assert_eq!(
        (
            stats.feature_count,
            stats.vertices_before,
            stats.vertices_after
        ),
        (1, 3, 2)
    );
    let data = read();
    let mut layers = Parser::default().parse_layers(&data).unwrap();
    assert_eq!(layers.len(), 1);
    let layer = layers
        .pop()
        .unwrap()
        .into_tile(&mut Decoder::default())
        .unwrap()
        .unwrap();
    assert_eq!((layer.name(), layer.extent().get()), ("roads", 8192));
    let f = &layer.features()[0];
    assert_eq!(f.id(), Some(42));
    assert_eq!(f.properties(), [PropValue::U32(Some(8))]);
    assert_eq!(
        f.geometry(),
        &Geometry::LineString(LineString::from(vec![(-4, 1), (8, 1)]))
    );
}

#[test]
fn copy_expands_runs_in_root_and_leaf_directories() {
    use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};
    let dir = tempfile::tempdir().unwrap();
    let data = create_layer_tile();
    let entries = encode_directory(&[Entry {
        tile_id: 1,
        run_length: 2,
        offset: 0,
        length: data.len() as u32,
    }])
    .unwrap();
    for leaf in [false, true] {
        let input = dir.path().join(format!("{leaf}.pmtiles"));
        let output = input.with_extension("mbtiles");
        let (root, leaves) = if leaf {
            (
                encode_directory(&[Entry {
                    tile_id: 1,
                    run_length: 0,
                    offset: 0,
                    length: entries.len() as u32,
                }])
                .unwrap(),
                entries.as_slice(),
            )
        } else {
            (entries.clone(), &[][..])
        };
        let mut header = build_header(root.len() as u64, data.len() as u64, 1, 1, 1);
        header.tile_type = 1;
        header.n_addressed_tiles = 2;
        header.leaf_offset = header.data_offset;
        header.leaf_length = leaves.len() as u64;
        header.data_offset += header.leaf_length;
        let mut f = File::create(&input).unwrap();
        write_header(&f, &header).unwrap();
        f.write_all(&root).unwrap();
        f.write_all(leaves).unwrap();
        f.write_all(&data).unwrap();
        drop(f);
        pmtiles_to_mbtiles(&input, &output).unwrap();
        let db = rusqlite::Connection::open(output).unwrap();
        let mut stmt = db
            .prepare(
                "SELECT zoom_level,tile_column,tile_row,tile_data FROM tiles ORDER BY tile_row",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Vec<u8>>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows.len(), 2, "leaf={leaf}");
        assert_eq!(rows, vec![(1, 0, 0, data.clone()), (1, 0, 1, data.clone())]);
    }
}

#[test]
fn copy_rejects_leaf_pointer_outside_leaf_section() {
    use vt_optimizer::pmtiles::{Entry, build_header, encode_directory, write_header};
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("bad.pmtiles");
    let root = encode_directory(&[Entry {
        tile_id: 0,
        run_length: 0,
        offset: 0,
        length: 1,
    }])
    .unwrap();
    let mut header = build_header(root.len() as u64, 1, 1, 0, 0);
    header.leaf_offset = header.data_offset;
    // The byte belongs to tile data, not to the empty leaf section.
    let mut f = File::create(&input).unwrap();
    write_header(&f, &header).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&[0]).unwrap();
    drop(f);
    let err = pmtiles_to_mbtiles(&input, &input.with_extension("mbtiles")).unwrap_err();
    assert!(err.to_string().contains("outside section"));
}

#[test]
fn mvt_zoom_run_applies_style_and_weights_removed_features() {
    use vt_optimizer::pmtiles::{
        Entry, build_header, encode_directory, prune_pmtiles_with_options, read_directory_section,
        read_header, write_header,
    };
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("shared.pmtiles");
    let style = dir.path().join("style.json");
    fs::write(
        &style,
        r#"{"layers":[{"source":"osm","source-layer":"roads","minzoom":1}]}"#,
    )
    .unwrap();
    let style = read_style(&style).unwrap();
    let data = create_layer_tile();
    // One z0 tile and three z1 tiles share both roads and buildings.
    let root = encode_directory(&[Entry {
        tile_id: 0,
        run_length: 4,
        offset: 0,
        length: data.len() as u32,
    }])
    .unwrap();
    let mut h = build_header(root.len() as u64, data.len() as u64, 1, 0, 1);
    h.n_addressed_tiles = 4;
    let mut f = File::create(&input).unwrap();
    write_header(&f, &h).unwrap();
    f.write_all(&root).unwrap();
    f.write_all(&data).unwrap();
    drop(f);
    for drop_empty in [false, true] {
        let out = dir.path().join(format!("out-{drop_empty}.pmtiles"));
        let stats =
            prune_pmtiles_with_options(&input, &out, &style, false, true, drop_empty).unwrap();
        assert_eq!(
            stats.removed_features_by_zoom,
            std::collections::BTreeMap::from([(0, 2), (1, 3)])
        );
        let f = File::open(out).unwrap();
        let h = read_header(&f).unwrap();
        let entries = read_directory_section(&f, &h, h.root_offset, h.root_length).unwrap();
        let runs = entries
            .iter()
            .map(|e| (e.tile_id, e.run_length))
            .collect::<Vec<_>>();
        if drop_empty {
            assert_eq!(runs, [(1, 3)]);
            assert_eq!((h.min_zoom, h.max_zoom, h.n_addressed_tiles), (1, 1, 3));
        } else {
            assert_eq!(runs, [(0, 1), (1, 3)]);
            assert_eq!((h.min_zoom, h.max_zoom, h.n_addressed_tiles), (0, 1, 4));
        }
    }
}
