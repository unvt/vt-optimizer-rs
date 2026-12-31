use proptest::prelude::*;
use vt_optimizer::{
    mbtiles::{InspectOptions, inspect_mbtiles_with_options},
    pmtiles::{decode_directory, decode_internal_bytes, decode_tile_payload_pmtiles},
    style::read_style,
    verify::verify_with_options,
};

fn assert_no_panic_bytes(data: &[u8]) {
    let _ = decode_directory(data);

    for codec in [0u8, 1, 2, 3, 255] {
        let _ = decode_internal_bytes(data.to_vec(), codec);
    }
    for codec in [0u8, 1, 2, 3, 4, 255] {
        let _ = decode_tile_payload_pmtiles(data, codec);
    }

    if let Ok(reader) = mvt_reader::Reader::new(data.to_vec())
        && let Ok(layers) = reader.get_layer_metadata()
    {
        for layer in layers {
            let _ = reader.get_features(layer.layer_index);
        }
    }
    if let Ok(layers) = mlt_core::Parser::default().parse_layers(data) {
        let mut decoder = mlt_core::Decoder::default();
        for raw in layers {
            let _ = raw.decode_all(&mut decoder);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn fuzz_directory_compression_and_tile_decoders(
        data in prop::collection::vec(any::<u8>(), 0..512),
    ) {
        assert_no_panic_bytes(&data);
    }

    #[test]
    fn fuzz_truncated_and_mutated_style_json(
        text in "\\PC{0,256}",
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("style.json");
        std::fs::write(&path, text).unwrap();
        let _ = read_style(&path);
    }

    #[test]
    fn fuzz_corrupt_pmtiles_and_mbtiles_files(
        data in prop::collection::vec(any::<u8>(), 0..384),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let pm = dir.path().join("corrupt.pmtiles");
        std::fs::write(&pm, &data).unwrap();
        let _ = verify_with_options(&pm, true);

        let mb = dir.path().join("corrupt.mbtiles");
        std::fs::write(&mb, &data).unwrap();
        let _ = verify_with_options(&mb, true);
        let _ = inspect_mbtiles_with_options(
            &mb,
            InspectOptions {
                no_progress: true,
                ..Default::default()
            },
        );
    }
}

#[test]
fn fuzz_truncated_valid_pmtiles_header_and_magic_variants() {
    let dir = tempfile::tempdir().unwrap();
    let base = b"PMTiles\x03".to_vec();
    for len in 0..=160 {
        let mut buf = base.clone();
        buf.resize(len, 0xff);
        let path = dir.path().join("trunc.pmtiles");
        std::fs::write(&path, &buf).unwrap();
        assert!(verify_with_options(&path, true).is_err());
    }
}

#[test]
fn fuzz_deeply_nested_and_malformed_style_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("style.json");
    let nested = format!(
        "{{\"version\":8,\"layers\":[{{\"source\":\"s\",\"source-layer\":\"l\",\"filter\":{}true{}}}]}}",
        "[".repeat(64),
        "]".repeat(64),
    );
    for raw in [
        nested.as_str(),
        "\0\0\0",
        "[]",
        "null",
        "{\"version\":8,\"layers\":[{\"source-layer\":123}]}",
        "{\"version\":8,\"layers\":[{\"source\":\"s\",\"source-layer\":\"l\",\"minzoom\":\"x\"}]}",
    ] {
        std::fs::write(&path, raw).unwrap();
        let _ = read_style(&path);
    }
}

#[test]
fn overlong_varint_in_directory_returns_error_instead_of_panicking() {
    // n_entries = 1 followed by an overlong 11-byte varint with continuation bits set.
    let mut data = vec![1u8];
    data.extend(std::iter::repeat_n(0x80u8, 11));
    data.push(0);
    assert!(decode_directory(&data).is_err());

    // 10-byte u64 varint with overflow bit (byte > 1 at shift 63).
    let mut overflow = vec![1u8];
    overflow.extend(std::iter::repeat_n(0x80u8, 9));
    overflow.push(2);
    overflow.extend(std::iter::repeat_n(0u8, 8));
    assert!(decode_directory(&overflow).is_err());
}

#[test]
fn fuzz_deterministic_bitflips_on_mvt_and_mlt_seeds() {
    // Minimal MVT tile with one layer and one point feature.
    let mvt_seed = vec![26, 10, 10, 4, b'r', b'o', b'a', b'd', 40, 32, 120, 2];
    // Mutate every byte position across several XOR masks and truncations.
    for len in 0..=mvt_seed.len() {
        assert_no_panic_bytes(&mvt_seed[..len]);
    }
    for i in 0..mvt_seed.len() {
        for mask in [0x01u8, 0x0f, 0x7f, 0x80, 0xff] {
            let mut mutated = mvt_seed.clone();
            mutated[i] ^= mask;
            assert_no_panic_bytes(&mutated);
        }
    }
}
