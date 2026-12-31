use geo_types::{Geometry, LineString, Polygon};
use proptest::prelude::*;
use vt_optimizer::mbtiles::simplify_geometry;

proptest! {
    #[test]
    fn open_lines_keep_endpoints_and_order(
        coords in prop::collection::vec((-2000i32..2000, -2000i32..2000), 2..80),
        tolerance in 0u16..5000,
    ) {
        let line = LineString::from(coords);
        prop_assume!(line.0.first() != line.0.last());
        let input = Geometry::LineString(line.clone());
        let Geometry::LineString(out) = simplify_geometry(&input, tolerance) else {
            unreachable!()
        };
        prop_assert_eq!(out.0.first(), line.0.first());
        prop_assert_eq!(out.0.last(), line.0.last());
        let mut original = line.0.iter();
        for point in &out.0 {
            prop_assert!(original.any(|p| p == point));
        }
    }

    #[test]
    fn rectangular_rings_remain_closed_and_oriented(
        x in -10000i32..10000,
        y in -10000i32..10000,
        w in 2i32..1024,
        h in 2i32..1024,
        t in 0u16..2048,
        reverse in any::<bool>(),
    ) {
        let mut points = vec![
            (x, y),
            (x + w / 2, y),
            (x + w, y),
            (x + w, y + h),
            (x, y + h),
            (x, y),
        ];
        if reverse {
            points.reverse();
        }
        let input = Geometry::Polygon(Polygon::new(LineString::from(points), vec![]));
        let Geometry::Polygon(out) = simplify_geometry(&input, t) else {
            unreachable!()
        };
        let ring = &out.exterior().0;
        prop_assert!(ring.len() >= 4);
        prop_assert_eq!(ring.first(), ring.last());
        let signed = ring
            .windows(2)
            .map(|p| i64::from(p[0].x) * i64::from(p[1].y) - i64::from(p[0].y) * i64::from(p[1].x))
            .sum::<i64>();
        prop_assert_eq!(signed.signum(), if reverse { -1 } else { 1 });
        prop_assert!(
            ring.iter()
                .all(|p| (x..=x + w).contains(&p.x) && (y..=y + h).contains(&p.y))
        );
    }
}
