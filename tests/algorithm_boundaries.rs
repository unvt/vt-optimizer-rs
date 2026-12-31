use geo_types::{Geometry, LineString, MultiLineString, MultiPolygon, Polygon};
use vt_optimizer::mbtiles::{
    SampleSpec, build_histogram_from_sizes, count_vertices, encode_geometry,
    histogram_bucket_index, include_sample, ring_coords, simplify_geometry,
};

#[test]
fn histogram_edges_and_empty_inputs() {
    let index = histogram_bucket_index;
    assert_eq!(index(10, None, Some(12), 1), None);
    assert_eq!(index(10, Some(10), None, 1), None);
    assert_eq!(index(10, Some(12), Some(10), 1), None);
    assert_eq!(index(10, Some(10), Some(10), 0), None);
    assert_eq!(index(10, Some(10), Some(10), 3), Some(0));
    for (value, expected) in [
        (0, 0),
        (10, 0),
        (13, 0),
        (14, 1),
        (17, 1),
        (18, 2),
        (21, 2),
        (22, 2),
        (99, 2),
    ] {
        assert_eq!(index(value, Some(10), Some(22), 3), Some(expected));
    }
    assert!(build_histogram_from_sizes(&[], 0, 0, 0, 1, 1, 0).is_empty());
    assert!(build_histogram_from_sizes(&[], 0, 0, 1, 2, 1, 0).is_empty());
    let empty = build_histogram_from_sizes(&[], 0, 0, 3, 7, 7, 0);
    for b in empty {
        assert!(b.min_bytes <= b.max_bytes);
        assert_eq!(
            (
                b.pct_tiles,
                b.pct_level_bytes,
                b.accum_pct_tiles,
                b.accum_pct_level_bytes
            ),
            (0., 0., 0., 0.)
        );
        assert!(!b.avg_near_limit && !b.avg_over_limit);
    }
}

#[test]
fn histogram_cumulative_values_and_limits() {
    let hist = build_histogram_from_sizes(&[10, 13, 14, 18, 22], 5, 77, 3, 10, 22, 15);
    assert_eq!(hist.len(), 3);
    for (b, (lo, hi, count, bytes, cum, cum_bytes)) in hist.iter().zip([
        (10, 13, 2, 23, 2, 23),
        (14, 17, 1, 14, 3, 37),
        (18, 22, 2, 40, 5, 77),
    ]) {
        assert_eq!(
            (b.min_bytes, b.max_bytes, b.count, b.total_bytes),
            (lo, hi, count, bytes)
        );
        assert_eq!(b.running_avg_bytes, cum_bytes / cum);
        assert_eq!(b.pct_tiles, count as f64 / 5.);
        assert_eq!(b.pct_level_bytes, bytes as f64 / 77.);
        assert_eq!(b.accum_pct_tiles, cum as f64 / 5.);
        assert_eq!(b.accum_pct_level_bytes, cum_bytes as f64 / 77.);
    }
    for (n, limit, near, over) in [
        (89, 100, false, false),
        (90, 100, true, false),
        (100, 100, true, false),
        (101, 100, false, true),
        (101, 0, false, false),
    ] {
        let h = build_histogram_from_sizes(&[n], 1, n, 1, n, n, limit);
        assert_eq!((h[0].avg_near_limit, h[0].avg_over_limit), (near, over));
    }
}

#[test]
fn sample_count_and_ratio_match_pmtiles() {
    for i in 1..=32 {
        assert!(include_sample(i, 32, None));
        assert_eq!(include_sample(i, 32, Some(&SampleSpec::Count(3))), i <= 3);
        for ratio in [0., 0.1, 0.5, 0.9, 1.] {
            let spec = SampleSpec::Ratio(ratio);
            assert_eq!(
                include_sample(i, 32, Some(&spec)),
                vt_optimizer::pmtiles::include_sample(i, 32, Some(&spec))
            );
        }
    }
}

fn round_trip(geometry: Geometry<f32>) {
    let mut tile = mvt::Tile::new(256);
    let layer = tile
        .create_layer("sample")
        .into_feature(encode_geometry(&geometry).unwrap())
        .into_layer();
    tile.add_layer(layer).unwrap();
    let reader = mvt_reader::Reader::new(tile.to_bytes().unwrap()).unwrap();
    let features = reader.get_features(0).unwrap();
    assert_eq!(features.len(), 1);
    // The MVT reader groups polygon rings into a MultiPolygon.
    let expected = match geometry {
        Geometry::Polygon(p) => Geometry::MultiPolygon(MultiPolygon(vec![p])),
        g => g,
    };
    assert_eq!(features[0].get_geometry(), &expected);
}

#[test]
fn geometry_round_trips_all_parts_and_counts_open_vertices() {
    let singleton = LineString::from(vec![(1, 2)]);
    assert_eq!(ring_coords(&singleton).len(), 1);
    let lines = MultiLineString(
        (0..3)
            .map(|y| LineString::from(vec![(1., y as f32), (4., y as f32), (8., y as f32)]))
            .collect(),
    );
    let geom = Geometry::MultiLineString(lines);
    assert_eq!(count_vertices(&simplify_geometry(&geom, 0.1)), 6);
    round_trip(geom);
    let square = |x: f32| {
        let outer = LineString::from(vec![
            (x, 0.),
            (x + 40., 0.),
            (x + 40., 40.),
            (x, 40.),
            (x, 0.),
        ]);
        let holes = [x + 2., x + 20.]
            .into_iter()
            .map(|a| LineString::from(vec![(a, 2.), (a, 8.), (a + 6., 8.), (a + 6., 2.), (a, 2.)]))
            .collect();
        Polygon::new(outer, holes)
    };
    let polygon = Geometry::Polygon(square(0.));
    assert_eq!(count_vertices(&polygon), 12);
    round_trip(polygon);
    let polygons =
        Geometry::MultiPolygon(MultiPolygon(vec![square(0.), square(50.), square(100.)]));
    assert_eq!(count_vertices(&polygons), 36);
    round_trip(polygons);
}
