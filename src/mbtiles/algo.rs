use anyhow::Result;
use geo_types::{
    Coord, Geometry, Line, LineString, MultiLineString, MultiPoint, MultiPolygon, Polygon,
};
use mvt::{GeomData, GeomEncoder, GeomType};

use crate::mbtiles::stats::HistogramBucket;
use crate::mbtiles::types::SampleSpec;

// Keep the requested number of buckets even for constant-size inputs.
// Trailing empty buckets extend beyond the largest observed tile.
pub(crate) fn bucket_bounds(
    min: u64,
    max: u64,
    width: u64,
    index: usize,
    buckets: usize,
) -> (u64, u64) {
    let start = min.saturating_add(width.saturating_mul(index as u64));
    let end = if index + 1 == buckets {
        max.max(start)
    } else {
        start.saturating_add(width - 1)
    };
    (start, end)
}

pub fn histogram_bucket_index(
    value: u64,
    min_len: Option<u64>,
    max_len: Option<u64>,
    buckets: usize,
) -> Option<usize> {
    if buckets == 0 {
        return None;
    }
    let min_len = min_len?;
    let max_len = max_len?;
    if min_len > max_len {
        return None;
    }
    let range = (max_len - min_len).max(1);
    let bucket_size = range.div_ceil(buckets as u64);
    let mut bucket = ((value.saturating_sub(min_len)) / bucket_size) as usize;
    if bucket >= buckets {
        bucket = buckets - 1;
    }
    Some(bucket)
}

pub fn count_vertices<T: geo_types::CoordNum>(geometry: &Geometry<T>) -> usize {
    match geometry {
        geo_types::Geometry::Point(_) => 1,
        geo_types::Geometry::MultiPoint(points) => points.len(),
        geo_types::Geometry::LineString(line) => ring_coords(line).len(),
        geo_types::Geometry::MultiLineString(lines) => {
            lines.iter().map(|l| ring_coords(l).len()).sum()
        }
        geo_types::Geometry::Line(_) => 2,
        geo_types::Geometry::Polygon(polygon) => {
            let mut count = ring_coords(polygon.exterior()).len();
            for ring in polygon.interiors() {
                count += ring_coords(ring).len();
            }
            count
        }
        geo_types::Geometry::MultiPolygon(polygons) => polygons
            .iter()
            .map(|polygon| {
                let mut count = ring_coords(polygon.exterior()).len();
                for ring in polygon.interiors() {
                    count += ring_coords(ring).len();
                }
                count
            })
            .sum(),
        geo_types::Geometry::Rect(_rect) => 4,
        geo_types::Geometry::Triangle(_) => 3,
        geo_types::Geometry::GeometryCollection(collection) => {
            collection.iter().map(count_vertices).sum()
        }
    }
}

pub fn format_property_value(value: &mvt_reader::feature::Value) -> String {
    match value {
        mvt_reader::feature::Value::String(text) => text.clone(),
        mvt_reader::feature::Value::Float(val) => val.to_string(),
        mvt_reader::feature::Value::Double(val) => val.to_string(),
        mvt_reader::feature::Value::Int(val) => val.to_string(),
        mvt_reader::feature::Value::UInt(val) => val.to_string(),
        mvt_reader::feature::Value::SInt(val) => val.to_string(),
        mvt_reader::feature::Value::Bool(val) => val.to_string(),
        mvt_reader::feature::Value::Null => "null".to_string(),
    }
}

pub fn encode_linestring(encoder: &mut GeomEncoder<f32>, line: &LineString<f32>) -> Result<()> {
    for coord in ring_coords(line) {
        encoder
            .add_point(coord.x, coord.y)
            .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
    }
    Ok(())
}

pub fn ring_coords<T: geo_types::CoordNum>(line: &LineString<T>) -> &[Coord<T>] {
    let coords = line.0.as_slice();
    if coords.len() > 1 && coords.first() == coords.last() {
        &coords[..coords.len() - 1]
    } else {
        coords
    }
}

pub fn encode_geometry(geometry: &Geometry<f32>) -> Result<GeomData> {
    match geometry {
        Geometry::Point(point) => {
            let encoder = GeomEncoder::new(GeomType::Point)
                .point(point.x(), point.y())
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::MultiPoint(MultiPoint(points)) => {
            let mut encoder = GeomEncoder::new(GeomType::Point);
            for point in points {
                encoder
                    .add_point(point.x(), point.y())
                    .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
            }
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::LineString(line) => {
            let mut encoder = GeomEncoder::new(GeomType::Linestring);
            encode_linestring(&mut encoder, line)?;
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::Line(Line { start, end }) => {
            let line = LineString::from(vec![(start.x, start.y), (end.x, end.y)]);
            let mut encoder = GeomEncoder::new(GeomType::Linestring);
            encode_linestring(&mut encoder, &line)?;
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::MultiLineString(MultiLineString(lines)) => {
            let mut encoder = GeomEncoder::new(GeomType::Linestring);
            for (idx, line) in lines.iter().enumerate() {
                encode_linestring(&mut encoder, line)?;
                if idx + 1 < lines.len() {
                    encoder
                        .complete_geom()
                        .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
                }
            }
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::Polygon(polygon) => {
            let mut encoder = GeomEncoder::new(GeomType::Polygon);
            let mut rings: Vec<&LineString<f32>> =
                Vec::with_capacity(1 + polygon.interiors().len());
            rings.push(polygon.exterior());
            for ring in polygon.interiors() {
                rings.push(ring);
            }
            for (idx, ring) in rings.iter().enumerate() {
                encode_linestring(&mut encoder, ring)?;
                if idx + 1 < rings.len() {
                    encoder
                        .complete_geom()
                        .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
                }
            }
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::MultiPolygon(MultiPolygon(polygons)) => {
            let mut encoder = GeomEncoder::new(GeomType::Polygon);
            for (poly_idx, polygon) in polygons.iter().enumerate() {
                let mut rings: Vec<&LineString<f32>> =
                    Vec::with_capacity(1 + polygon.interiors().len());
                rings.push(polygon.exterior());
                for ring in polygon.interiors() {
                    rings.push(ring);
                }
                for (idx, ring) in rings.iter().enumerate() {
                    encode_linestring(&mut encoder, ring)?;
                    if idx + 1 < rings.len() || poly_idx + 1 < polygons.len() {
                        encoder
                            .complete_geom()
                            .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))?;
                    }
                }
            }
            encoder
                .encode()
                .map_err(|err| anyhow::anyhow!("encode geometry: {err}"))
        }
        Geometry::GeometryCollection(_) => {
            anyhow::bail!("geometry collections are not supported for pruning");
        }
        Geometry::Rect(rect) => {
            let exterior = LineString::from(vec![
                (rect.min().x, rect.min().y),
                (rect.max().x, rect.min().y),
                (rect.max().x, rect.max().y),
                (rect.min().x, rect.max().y),
                (rect.min().x, rect.min().y),
            ]);
            let polygon = Polygon::new(exterior, Vec::new());
            encode_geometry(&Geometry::Polygon(polygon))
        }
        Geometry::Triangle(tri) => {
            let exterior = LineString::from(vec![
                (tri.v1().x, tri.v1().y),
                (tri.v2().x, tri.v2().y),
                (tri.v3().x, tri.v3().y),
                (tri.v1().x, tri.v1().y),
            ]);
            let polygon = Polygon::new(exterior, Vec::new());
            encode_geometry(&Geometry::Polygon(polygon))
        }
    }
}

pub fn simplify_geometry<T: geo_types::CoordNum + Into<f64>>(
    geometry: &Geometry<T>,
    tolerance: impl Into<f64>,
) -> Geometry<T> {
    let tolerance = tolerance.into();
    if tolerance <= 0.0 {
        return geometry.clone();
    }

    match geometry {
        Geometry::LineString(line) => {
            let simplified = simplify_line(&line.0, tolerance);
            Geometry::LineString(LineString::from(simplified))
        }
        Geometry::MultiLineString(lines) => {
            let simplified = lines
                .0
                .iter()
                .map(|line| LineString::from(simplify_line(&line.0, tolerance)))
                .collect::<Vec<_>>();
            Geometry::MultiLineString(MultiLineString(simplified))
        }
        Geometry::Polygon(polygon) => {
            let exterior = simplify_ring(&polygon.exterior().0, tolerance);
            let interiors = polygon
                .interiors()
                .iter()
                .map(|ring| simplify_ring(&ring.0, tolerance))
                .map(LineString::from)
                .collect::<Vec<_>>();
            Geometry::Polygon(Polygon::new(LineString::from(exterior), interiors))
        }
        Geometry::MultiPolygon(polygons) => {
            let simplified = polygons
                .0
                .iter()
                .map(|polygon| {
                    let exterior = simplify_ring(&polygon.exterior().0, tolerance);
                    let interiors = polygon
                        .interiors()
                        .iter()
                        .map(|ring| simplify_ring(&ring.0, tolerance))
                        .map(LineString::from)
                        .collect::<Vec<_>>();
                    Polygon::new(LineString::from(exterior), interiors)
                })
                .collect::<Vec<_>>();
            Geometry::MultiPolygon(MultiPolygon(simplified))
        }
        _ => geometry.clone(),
    }
}

fn simplify_ring<T: geo_types::CoordNum + Into<f64>>(
    points: &[Coord<T>],
    tolerance: f64,
) -> Vec<Coord<T>> {
    if points.len() <= 4 {
        return points.to_vec();
    }

    let closed = points.first() == points.last();
    let core = if closed {
        points[..points.len() - 1].to_vec()
    } else {
        points.to_vec()
    };
    let simplified = simplify_line(&core, tolerance);
    // Reject a collapsed or reversed ring. Translate to its first vertex
    // before taking cross products to retain precision at large coordinates.
    let area = |ring: &[Coord<T>]| {
        let origin = ring[0];
        let x = |p: Coord<T>| p.x.into() - origin.x.into();
        let y = |p: Coord<T>| p.y.into() - origin.y.into();
        ring.windows(2)
            .map(|w| x(w[0]) * y(w[1]) - x(w[1]) * y(w[0]))
            .sum::<f64>()
    };
    if simplified.len() < 3 || area(&simplified) * area(&core) <= 0.0 {
        return points.to_vec();
    }
    let mut out = simplified;
    if closed {
        out.push(out[0]);
    }
    out
}

fn simplify_line<T: geo_types::CoordNum + Into<f64>>(
    points: &[Coord<T>],
    tolerance: f64,
) -> Vec<Coord<T>> {
    if points.len() <= 2 {
        return points.to_vec();
    }
    let sq_tolerance = tolerance * tolerance;
    let mut reduced = simplify_radial_dist(points, sq_tolerance);
    if reduced.len() < 2 {
        return points.to_vec();
    }
    if reduced.len() <= 2 {
        return reduced;
    }
    reduced = simplify_douglas_peucker(&reduced, sq_tolerance);
    if reduced.len() == 2 && reduced[0] == reduced[1] {
        return points.to_vec();
    }
    reduced
}

fn simplify_radial_dist<T: geo_types::CoordNum + Into<f64>>(
    points: &[Coord<T>],
    sq_tolerance: f64,
) -> Vec<Coord<T>> {
    let mut prev = points[0];
    let mut out = vec![prev];
    for point in points.iter().skip(1) {
        if get_sq_dist(*point, prev) > sq_tolerance {
            out.push(*point);
            prev = *point;
        }
    }
    if prev != *points.last().unwrap() {
        out.push(*points.last().unwrap());
    }
    out
}

// Ramer–Douglas–Peucker algorithm
fn simplify_douglas_peucker<T: geo_types::CoordNum + Into<f64>>(
    points: &[Coord<T>],
    sq_tolerance: f64,
) -> Vec<Coord<T>> {
    let last = points.len() - 1;
    let mut simplified = vec![points[0]];
    simplify_dp_step(points, 0, last, sq_tolerance, &mut simplified);
    simplified.push(points[last]);
    simplified
}

fn simplify_dp_step<T: geo_types::CoordNum + Into<f64>>(
    points: &[Coord<T>],
    first: usize,
    last: usize,
    sq_tolerance: f64,
    simplified: &mut Vec<Coord<T>>,
) {
    let mut max_sq_dist = sq_tolerance;
    let mut index = None;

    for i in (first + 1)..last {
        let sq_dist = get_sq_seg_dist(points[i], points[first], points[last]);
        if sq_dist > max_sq_dist {
            index = Some(i);
            max_sq_dist = sq_dist;
        }
    }

    if let Some(idx) = index {
        if idx - first > 1 {
            simplify_dp_step(points, first, idx, sq_tolerance, simplified);
        }
        simplified.push(points[idx]);
        if last - idx > 1 {
            simplify_dp_step(points, idx, last, sq_tolerance, simplified);
        }
    }
}

fn get_sq_dist<T: geo_types::CoordNum + Into<f64>>(p1: Coord<T>, p2: Coord<T>) -> f64 {
    let dx = p1.x.into() - p2.x.into();
    let dy = p1.y.into() - p2.y.into();
    dx * dx + dy * dy
}

fn get_sq_seg_dist<T: geo_types::CoordNum + Into<f64>>(
    p: Coord<T>,
    p1: Coord<T>,
    p2: Coord<T>,
) -> f64 {
    let mut x = p1.x.into();
    let mut y = p1.y.into();
    let dx = p2.x.into() - x;
    let dy = p2.y.into() - y;

    if dx != 0.0 || dy != 0.0 {
        let t = ((p.x.into() - x) * dx + (p.y.into() - y) * dy) / (dx * dx + dy * dy);
        if t > 1.0 {
            x = p2.x.into();
            y = p2.y.into();
        } else if t > 0.0 {
            x += dx * t;
            y += dy * t;
        }
    }

    let dx = p.x.into() - x;
    let dy = p.y.into() - y;
    dx * dx + dy * dy
}

pub fn include_sample(index: u64, total: u64, spec: Option<&SampleSpec>) -> bool {
    match spec {
        None => true,
        Some(SampleSpec::Count(count)) => index <= *count,
        Some(SampleSpec::Ratio(ratio)) => {
            if *ratio >= 1.0 {
                return true;
            }
            if *ratio <= 0.0 {
                return false;
            }
            let threshold = (ratio * u64::MAX as f64) as u64;
            let hash = splitmix64(index ^ total);
            hash <= threshold
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

pub fn build_histogram_from_sizes(
    tile_sizes: &[u64],
    total_tiles_used: u64,
    total_bytes_used: u64,
    buckets: usize,
    min_len: u64,
    max_len: u64,
    max_tile_bytes: u64,
) -> Vec<HistogramBucket> {
    if buckets == 0 || min_len > max_len {
        return Vec::new();
    }

    let range = (max_len - min_len).max(1);
    let bucket_size = range.div_ceil(buckets as u64);
    let mut counts = vec![0u64; buckets];
    let mut bytes = vec![0u64; buckets];

    for &length in tile_sizes {
        let mut bucket = ((length.saturating_sub(min_len)) / bucket_size) as usize;
        if bucket >= buckets {
            bucket = buckets - 1;
        }
        counts[bucket] += 1;
        bytes[bucket] += length;
    }

    let mut result = Vec::with_capacity(buckets);
    let mut accum_count = 0u64;
    let mut accum_bytes = 0u64;
    let limit_threshold = (max_tile_bytes as f64) * 0.9;

    for i in 0..buckets {
        let (b_min, b_max) =
            crate::mbtiles::algo::bucket_bounds(min_len, max_len, bucket_size, i, buckets);
        accum_count += counts[i];
        accum_bytes += bytes[i];
        let running_avg = accum_bytes.checked_div(accum_count).unwrap_or_default();
        let pct_tiles = if total_tiles_used == 0 {
            0.0
        } else {
            counts[i] as f64 / total_tiles_used as f64
        };
        let pct_level_bytes = if total_bytes_used == 0 {
            0.0
        } else {
            bytes[i] as f64 / total_bytes_used as f64
        };
        let accum_pct_tiles = if total_tiles_used == 0 {
            0.0
        } else {
            accum_count as f64 / total_tiles_used as f64
        };
        let accum_pct_level_bytes = if total_bytes_used == 0 {
            0.0
        } else {
            accum_bytes as f64 / total_bytes_used as f64
        };
        let avg_over_limit = max_tile_bytes > 0 && (running_avg as f64) > max_tile_bytes as f64;
        let avg_near_limit =
            max_tile_bytes > 0 && !avg_over_limit && (running_avg as f64) >= limit_threshold;
        result.push(HistogramBucket {
            min_bytes: b_min,
            max_bytes: b_max,
            count: counts[i],
            total_bytes: bytes[i],
            running_avg_bytes: running_avg,
            pct_tiles,
            pct_level_bytes,
            accum_pct_tiles,
            accum_pct_level_bytes,
            avg_near_limit,
            avg_over_limit,
        });
    }
    result
}

#[cfg(test)]
mod boundary_tests {
    use super::*;

    fn point(x: f64, y: f64) -> Coord<f64> {
        Coord { x, y }
    }

    #[test]
    fn squared_distances_project_onto_the_finite_segment() {
        let a = point(2., 3.);
        let b = point(8., 11.);
        assert_eq!(get_sq_dist(a, b), 100.);
        for (p, expected) in [
            (point(1., 10.), 25.),
            (point(-1., -1.), 25.),
            (point(11., 15.), 25.),
            (a, 0.),
            (b, 0.),
        ] {
            for (start, end) in [(a, b), (b, a)] {
                let d = get_sq_seg_dist(p, start, end);
                assert!((d - expected).abs() < 1e-10, "{p:?}: {d}");
            }
        }
        assert_eq!(get_sq_seg_dist(a, b, b), 100.);
        assert_eq!(get_sq_seg_dist(point(5., 7.), a, point(2., 11.)), 9.);
        assert_eq!(get_sq_seg_dist(point(5., 7.), a, point(8., 3.)), 16.);
    }

    #[test]
    fn simplification_threshold_is_strict_and_preserves_endpoints() {
        let a = point(3., 4.);
        let b = point(6., 8.);
        let c = point(13., 4.);
        assert_eq!(simplify_radial_dist(&[a, b, c], 25.), [a, c]);
        assert_eq!(simplify_radial_dist(&[a, b, c], 24.), [a, b, c]);
        assert_eq!(simplify_line(&[a, b, c], 4.), [a, c]);
        assert_eq!(simplify_line(&[a, b, c], 3.9), [a, b, c]);
        assert_eq!(simplify_line(&[a, b], 100.), [a, b]);
        assert_eq!(simplify_line(&[a, a, a], 1.), [a, a, a]);
        let closed = [a, point(5., 4.), point(13., 4.), a];
        assert_eq!(simplify_line(&closed, 100.), closed);
        let zig = [
            a,
            point(4., 8.),
            point(5., 4.),
            point(6., 14.),
            point(7., 4.),
            point(8., 8.),
            c,
        ];
        assert_eq!(simplify_douglas_peucker(&zig, 0.01), zig);
    }

    #[test]
    fn translated_area_guard_rejects_collapsed_ring() {
        for (x, y) in [(100, -90), (-200, 30), (0, 0)] {
            let ring = LineString::from(vec![
                (x, y),
                (x + 10, y + 1),
                (x + 20, y),
                (x + 10, y),
                (x, y),
            ]);
            assert_eq!(simplify_ring(&ring.0, 2.), ring.0);
        }
    }
}

#[cfg(test)]
#[test]
fn simplification_reduces_a_ring_to_a_triangle_without_opening_it() {
    let line = LineString::from(vec![(20, 30), (25, 30), (30, 30), (20, 40), (20, 30)]);
    let triangle = LineString::from(vec![(20, 30), (30, 30), (20, 40), (20, 30)]);
    assert_eq!(simplify_ring(&line.0, 1.), triangle.0);
    let line = LineString::from(vec![(4, 4), (6, 4), (12, 4)]);
    assert_eq!(simplify_line(&line.0, 3.), [line.0[0], line.0[2]]);
}
