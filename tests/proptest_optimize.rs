#[path = "support/archive.rs"]
mod support;
use mvt::{GeomEncoder, GeomType, Tile};
use proptest::prelude::*;
use std::fs::{self, File};
use vt_optimizer::{
    pmtiles::{
        prune_pmtiles_with_options, read_directory_section, read_header, tile_id_from_xyz,
        tile_id_to_xyz,
    },
    style::read_style,
    verify::verify_with_options,
};

fn points(n: u8) -> Vec<u8> {
    let mut tile = Tile::new(256);
    let mut layer = tile.create_layer("poi");
    for i in 0..n {
        let mut f = layer.into_feature(
            GeomEncoder::new(GeomType::Point)
                .point(f64::from(i), 5.)
                .unwrap()
                .encode()
                .unwrap(),
        );
        f.add_tag_int("rank", i.into());
        f.add_tag_string("kind", "café");
        f.add_tag_string("name", "東京");
        layer = f.into_layer();
    }
    tile.add_layer(layer).unwrap();
    tile.to_bytes().unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn prune_is_monotone_and_optimize_idempotent(
        start in 0u64..23,
        counts in prop::collection::vec((1u32..6, 1u8..15), 1..6),
        limit in 0u8..16,
        drop_empty in any::<bool>(),
    ) {
        let d = tempfile::tempdir().unwrap();
        let path = |f: &str| d.path().join(f);
        let style = path("filter.json");
        fs::write(&style,serde_json::json!({"layers":[{"source":"osm","source-layer":"poi","filter":["in","rank",(0..limit).collect::<Vec<_>>()]}]}).to_string()).unwrap();
        let style = read_style(&style).unwrap();
        let raw = path("raw.pmtiles");
        let once = path("once.pmtiles");
        let twice = path("twice.pmtiles");
        support::archive(
            &raw,
            start,
            &counts
                .iter()
                .map(|&(run, n)| (run, points(n)))
                .collect::<Vec<_>>(),
        );
        let first = prune_pmtiles_with_options(&raw, &once, &style, true, false, drop_empty).unwrap();
        let second =
            prune_pmtiles_with_options(&once, &twice, &style, true, false, drop_empty).unwrap();
        let removed = counts
            .iter()
            .map(|&(r, n)| u64::from(r) * u64::from(n.saturating_sub(limit)))
            .sum::<u64>();
        prop_assert_eq!(
            first.removed_features_by_zoom.values().sum::<u64>(),
            removed
        );
        prop_assert_eq!(second.removed_features_by_zoom.values().sum::<u64>(), 0);
        prop_assert!(fs::read(&once).unwrap() == fs::read(&twice).unwrap());
        let expected = if limit == 0 && drop_empty {
            0
        } else {
            counts.iter().map(|p| u64::from(p.0)).sum()
        };
        prop_assert_eq!(verify_with_options(&once, true).unwrap(), expected);
        let file = File::open(&once).unwrap();
        let header = read_header(&file).unwrap();
        let entries =
            read_directory_section(&file, &header, header.root_offset, header.root_length).unwrap();
        let ids = entries
            .iter()
            .flat_map(|e| e.tile_id..e.tile_id + u64::from(e.run_length))
            .collect::<Vec<_>>();
        prop_assert_eq!(&ids, &(start..start + expected).collect::<Vec<_>>());
        for id in ids {
            let (z, x, y) = tile_id_to_xyz(id);
            prop_assert!(x < 1 << z && y < 1 << z);
            prop_assert!((header.min_zoom..=header.max_zoom).contains(&z));
            prop_assert_eq!(tile_id_from_xyz(z, x, y), id);
        }
    }
}

#[test]
fn single_point_with_three_properties_has_stable_bytes() {
    let d = tempfile::tempdir().unwrap();
    let input = d.path().join("input.pmtiles");
    let style = d.path().join("style.json");
    fs::write(
        &style,
        r#"{"layers":[{"source":"osm","source-layer":"poi"}]}"#,
    )
    .unwrap();
    let style = read_style(&style).unwrap();
    support::archive(&input, 0, &[(1, points(1))]);
    let mut current = input;
    for n in 0..4 {
        let next = d.path().join(format!("{n}.pmtiles"));
        prune_pmtiles_with_options(&current, &next, &style, false, true, false).unwrap();
        if n > 0 {
            assert_eq!(fs::read(&current).unwrap(), fs::read(&next).unwrap());
        }
        current = next;
    }
}
