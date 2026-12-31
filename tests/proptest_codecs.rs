use proptest::prelude::*;
use vt_optimizer::pmtiles::{
    Entry, decode_directory, decode_internal_bytes, encode_directory, encode_internal_bytes,
};
use vt_optimizer::style::read_style;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn directory_round_trip(
        runs in prop::collection::vec((1u32..100, 1u32..50000, 0u64..3), 1..60),
    ) {
        let mut id = 0;
        let mut offset = 0;
        let mut entries = vec![];
        for (run_length, length, gap) in runs {
            offset += gap;
            entries.push(Entry {
                tile_id: id,
                offset,
                run_length,
                length,
            });
            id += u64::from(run_length);
            offset += u64::from(length);
        }
        let encoded = encode_directory(&entries).unwrap();
        let decoded = decode_directory(&encoded).unwrap();
        prop_assert_eq!(decoded.len(), entries.len());
        for (a, b) in entries.iter().zip(decoded) {
            prop_assert_eq!(
                (a.tile_id, a.run_length, a.offset, a.length),
                (b.tile_id, b.run_length, b.offset, b.length)
            );
        }
    }

    #[test]
    fn compression_round_trip(
        content in prop::collection::vec(any::<u8>(), 0..2048),
    ) {
        for codec in [1, 2, 3] {
            let encoded = encode_internal_bytes(&content, codec).unwrap();
            prop_assert_eq!(
                decode_internal_bytes(encoded, codec).unwrap(),
                content.clone()
            );
        }
    }

    #[test]
    fn style_preserves_layer_names(
        name in prop::collection::vec(any::<char>(), 1..32).prop_map(|v|v.into_iter().collect::<String>()),
    ) {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("style.json");
        let json = serde_json::json!({"version":8,"layers":[{"source":"osm","source-layer":name}]});
        std::fs::write(&path, json.to_string()).unwrap();
        prop_assert!(read_style(&path).unwrap().source_layers().contains(&name));
    }
}

#[test]
fn missing_required_style_fields_are_errors() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("style.json");
    for json in [
        "{}",
        "{\"layers\":false}",
        "{\"layers\":[{}]}",
        "{\"layers\":[",
    ] {
        std::fs::write(&path, json).unwrap();
        assert!(read_style(&path).is_err());
    }
}

#[test]
fn known_invalid_formats_return_errors() {
    assert!(decode_directory(&[1, 0, 1, 1]).is_err());
    assert!(decode_internal_bytes(vec![31, 139, 8], 2).is_err());
    assert!(decode_internal_bytes(vec![], 3).is_err());
    assert!(decode_internal_bytes(vec![], 255).is_err());
}

#[test]
fn raw_directory_can_start_with_gzip_magic() {
    let entries = (139..170)
        .map(|tile_id| Entry {
            tile_id,
            offset: tile_id - 139,
            length: 1,
            run_length: 1,
        })
        .collect::<Vec<_>>();
    let raw = encode_directory(&entries).unwrap();
    assert_eq!(&raw[..2], &[0x1f, 0x8b]);
    assert_eq!(decode_internal_bytes(raw.clone(), 1).unwrap(), raw);
}
