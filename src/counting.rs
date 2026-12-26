//! Per-feature measurements shared by MVT and MLT, independent of archive format.
use crate::mbtiles::{count_vertices, format_property_value, ring_coords};
use anyhow::Result;
use geo_types::{Coord, CoordNum, Geometry, LineString, Polygon};
use mvt_reader::Reader;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, Default, clap::Args)]
pub struct CountOptions {
    /// Exclude parts found only in tile buffers from layer statistics.
    #[arg(long, visible_alias = "in-tile")]
    pub in_tile_only: bool,
    /// Include counts of individual geometry parts in layer statistics.
    #[arg(long)]
    pub parts: bool,
    /// Include line lengths in pixels normalized to a 256-pixel tile.
    #[arg(long, visible_alias = "line-length")]
    pub length: bool,
}

#[derive(Default)]
pub(crate) struct Measure {
    pub parts: u64,
    pub vertices: u64,
    pub length: f64,
}

impl CountOptions {
    pub fn enabled(self) -> bool {
        self.in_tile_only || self.parts || self.length
    }

    pub(crate) fn measure<T: CoordNum + Into<f64>>(self, g: &Geometry<T>, extent: u32) -> Measure {
        if !self.enabled() {
            return Measure {
                parts: 1,
                vertices: count_vertices(g) as u64,
                length: 0.,
            };
        }
        let mut m = Measure::default();
        let extent = f64::from(extent);
        let inside = |x: f64, y: f64| x >= 0. && x < extent && y >= 0. && y < extent;
        let overlaps = |coords: &[Coord<T>]| {
            if !self.in_tile_only {
                return true;
            }
            let (mut x0, mut y0, mut x1, mut y1) = (
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            );
            for c in coords {
                let (x, y) = (c.x.into(), c.y.into());
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
            x1 > 0. && x0 < extent && y1 > 0. && y0 < extent
        };
        let point = |m: &mut Measure, c: Coord<T>| {
            if !self.in_tile_only || inside(c.x.into(), c.y.into()) {
                m.parts += 1;
                m.vertices += 1;
            }
        };
        let line = |m: &mut Measure, l: &LineString<T>| {
            if !overlaps(&l.0) {
                return;
            }
            m.parts += 1;
            m.vertices += ring_coords(l).len() as u64;
            if self.length && extent > 0. {
                for pair in l.0.windows(2) {
                    let (x, y) = (pair[0].x.into(), pair[0].y.into());
                    let (u, v) = (pair[1].x.into(), pair[1].y.into());
                    if !self.in_tile_only || inside((x + u) * 0.5, (y + v) * 0.5) {
                        m.length += (u - x).hypot(v - y) * 256. / extent;
                    }
                }
            }
        };
        let polygon = |m: &mut Measure, p: &Polygon<T>| {
            if overlaps(&p.exterior().0) {
                m.parts += 1;
                m.vertices += ring_coords(p.exterior()).len() as u64;
                for hole in p.interiors() {
                    m.vertices += ring_coords(hole).len() as u64;
                }
            }
        };
        match g {
            Geometry::Point(p) => point(&mut m, p.0),
            Geometry::MultiPoint(ps) => {
                for p in ps {
                    point(&mut m, p.0)
                }
            }
            Geometry::LineString(l) => line(&mut m, l),
            Geometry::MultiLineString(ls) => {
                for l in ls {
                    line(&mut m, l)
                }
            }
            Geometry::Polygon(p) => polygon(&mut m, p),
            Geometry::MultiPolygon(ps) => {
                for p in ps {
                    polygon(&mut m, p)
                }
            }
            _ => {
                m.parts = 1;
                m.vertices = count_vertices(g) as u64;
            }
        }
        m
    }
}

#[derive(Debug, Default)]
pub struct LayerAccum {
    pub part_count: u64,
    pub line_length_px: f64,
    pub feature_count: u64,
    pub vertex_count: u64,
    pub layer_type: Option<String>,
    pub property_keys: HashSet<String>,
    pub property_values: HashSet<String>,
}

impl LayerAccum {
    pub(crate) fn record<T: geo_types::CoordNum + Into<f64>>(
        &mut self,
        geometry: &geo_types::Geometry<T>,
        extent: u32,
        counts: CountOptions,
        n: u64,
    ) -> bool {
        let m = counts.measure(geometry, extent);
        if m.parts == 0 {
            return false;
        }
        self.feature_count += n;
        self.vertex_count += m.vertices * n;
        self.part_count += m.parts * n;
        self.line_length_px += m.length * n as f64;
        true
    }
    pub(crate) fn merge(&mut self, other: Self) {
        self.feature_count += other.feature_count;
        self.vertex_count += other.vertex_count;
        self.part_count += other.part_count;
        self.line_length_px += other.line_length_px;
        self.property_keys.extend(other.property_keys);
        self.property_values.extend(other.property_values);
    }
    pub(crate) fn summary(
        self,
        name: String,
        counts: CountOptions,
    ) -> crate::mbtiles::FileLayerSummary {
        crate::mbtiles::FileLayerSummary {
            name,
            feature_count: self.feature_count,
            vertex_count: self.vertex_count,
            part_count: counts.parts.then_some(self.part_count),
            line_length_px: counts.length.then_some(self.line_length_px),
            property_key_count: self.property_keys.len(),
            property_value_count: self.property_values.len(),
        }
    }

    pub fn new() -> Self {
        Self::default()
    }
}

pub(crate) fn accumulate_mvt(
    map: &mut BTreeMap<String, LayerAccum>,
    payload: Vec<u8>,
    selected: u64,
    counts: CountOptions,
) -> Result<()> {
    accumulate_mvt_with_props(map, payload, selected, counts, true)
}

pub(crate) fn accumulate_mvt_with_props(
    map: &mut BTreeMap<String, LayerAccum>,
    payload: Vec<u8>,
    selected: u64,
    counts: CountOptions,
    include_properties: bool,
) -> Result<()> {
    let reader =
        Reader::new(payload).map_err(|err| anyhow::anyhow!("decode vector tile: {err}"))?;
    let layers = reader
        .get_layer_metadata()
        .map_err(|err| anyhow::anyhow!("read layer metadata: {err}"))?;
    for layer in layers {
        let entry = map.entry(layer.name.clone()).or_default();

        let features = reader
            .get_features(layer.layer_index)
            .map_err(|err| anyhow::anyhow!("read layer features: {err}"))?;
        // The MVT decoder skips records without a geometry type. Preserve the
        // declared count unless we need geometry to test tile membership.
        if !counts.in_tile_only {
            entry.feature_count += (layer.feature_count - features.len()) as u64 * selected;
        }
        for feature in features {
            if !entry.record(&feature.geometry, layer.extent, counts, selected) {
                continue;
            }
            if include_properties && let Some(props) = feature.properties {
                for (key, value) in props {
                    entry.property_keys.insert(key);
                    entry.property_values.insert(format_property_value(&value));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{MultiPoint, MultiPolygon};

    const OPT: CountOptions = CountOptions {
        in_tile_only: true,
        parts: true,
        length: true,
    };

    #[test]
    fn multipoints_use_half_open_boundaries() {
        let pts = MultiPoint::from(vec![(0, 0), (15, 15), (16, 1), (1, 16), (-1, 1)]);
        let m = OPT.measure(&Geometry::MultiPoint(pts), 16);
        assert_eq!((m.parts, m.vertices, m.length), (2, 2, 0.));
    }

    #[test]
    fn holes_are_vertices_but_not_parts_or_lines() {
        let hole = LineString::from(vec![(1, 1), (1, 3), (3, 3), (3, 1), (1, 1)]);
        let a = Polygon::new(
            LineString::from(vec![(-2, -2), (8, -2), (8, 8), (-2, 8), (-2, -2)]),
            vec![hole],
        );
        let b = Polygon::new(
            LineString::from(vec![(16, 0), (20, 0), (20, 4), (16, 4), (16, 0)]),
            vec![],
        );
        let m = OPT.measure(&Geometry::MultiPolygon(MultiPolygon(vec![a, b])), 16);
        assert_eq!((m.parts, m.vertices, m.length), (1, 8, 0.));
    }

    #[test]
    fn segment_midpoints_and_lengths_retain_fractions() {
        // Midpoints at -0.5 and 512 are outside. The middle segment is 1.5 px.
        let line = LineString::from(vec![(-2, 10), (1, 10), (4, 10), (1020, 10)]);
        let m = OPT.measure(&Geometry::LineString(line), 512);
        assert_eq!(m.length, 1.5);
    }
}
