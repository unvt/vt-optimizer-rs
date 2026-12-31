//! Schema comparisons across different tile generators.
mod spill;
mod top;
use super::{Cursor, xyz, zoom_start};
use crate::{
    counting::CountOptions,
    mbtiles::{format_property_value, parse_tile_spec},
    pmtiles::{decode_batch_tile, mlt::value_text, tile_id_from_xyz, tile_id_to_xyz},
};
use anyhow::{Context, Result, ensure};
use geo_types::{CoordNum, Geometry as G, LineString, Polygon};
use mlt_core::{Decoder, LendingIterator, ParsedLayer, Parser};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    path::PathBuf,
};

#[derive(Debug, clap::Args)]
pub struct Args {
    a: PathBuf,
    b: Option<PathBuf>,
    /// Include only these comma-separated layer names.
    #[arg(long, value_delimiter = ',', conflicts_with = "dump")]
    layers: Vec<String>,
    /// Attribute keys to group independently.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "class,subclass,kind,admin_level,brunnel,rank,network,ramp,oneway,level,layer,maritime,disputed,intermittent,capital,iso_a2"
    )]
    keys: Vec<String>,
    #[arg(long,value_parser=clap::value_parser!(u8).range(0..=31))]
    zoom: Option<u8>,
    /// Group each attribute value by zoom as well.
    #[arg(long, conflicts_with = "dump")]
    by_zoom_value: bool,
    /// Include geometry in tile buffers.
    #[arg(long)]
    with_buffer: bool,
    /// Count each part of a multi-geometry separately.
    #[arg(long, group = "metric")]
    parts: bool,
    /// Sum line lengths in pixels.
    #[arg(long, group = "metric")]
    length: bool,
    /// Stream exact value counts through a temporary SQLite database.
    #[arg(long,conflicts_with_all=["dump","max_values"])]
    spill_values: bool,
    /// Fail when a layer exceeds this many distinct key=value groups.
    #[arg(long,conflicts_with="dump",value_parser=clap::value_parser!(u32).range(1..))]
    max_values: Option<u32>,
    /// Sum polygon areas in square pixels.
    #[arg(long, group = "metric")]
    area: bool,
    /// Show individual features and part endpoints, including buffers.
    #[arg(long,value_name="Z/X/Y/LAYER",conflicts_with_all=["zoom","metric","with_buffer"])]
    dump: Option<String>,
    /// Rank the largest absolute metric differences per layer and coverage group.
    #[arg(long, requires="b", conflicts_with="dump", value_parser=clap::value_parser!(u32).range(1..))]
    top_tiles: Option<u32>,
    #[arg(long,default_value="text",value_parser=["text","json"])]
    report_format: String,
}

type KeyValues = BTreeMap<String, BTreeMap<String, [u64; 2]>>;
#[derive(Default, Serialize)]
struct Layer {
    #[serde(skip_serializing_if = "Option::is_none")]
    top_tiles: Option<top::Ranking>,
    total: [u64; 2],
    by_zoom: BTreeMap<u8, [u64; 2]>,
    by_value: BTreeMap<String, [u64; 2]>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    by_zoom_value: BTreeMap<u8, KeyValues>,
}

#[derive(Serialize)]
struct Feature {
    attributes: BTreeMap<String, String>,
    parts: Vec<Part>,
}
#[derive(Serialize)]
struct Part {
    points: usize,
    length_px: f64,
    first: [f64; 2],
    last: [f64; 2],
}

struct Scan<'a> {
    args: &'a Args,
    key_buf: String,
    side: usize,
    layers: BTreeMap<String, Layer>,
    dump: [Vec<Feature>; 2],
    target: Option<&'a str>,
    weights: Vec<(u8, u64)>,
}

const PAR_BATCH_SIZE: usize = 256;

fn add_count(dst: &mut u64, n: u64) -> Result<()> {
    *dst = dst.checked_add(n).context("layer statistic overflow")?;
    Ok(())
}

fn merge_layers(
    dst: &mut BTreeMap<String, Layer>,
    src: BTreeMap<String, Layer>,
    limit: Option<u32>,
    store: Option<&spill::Store>,
) -> Result<()> {
    for (name, layer) in src {
        let out = dst.entry(name.clone()).or_default();
        add_count(&mut out.total[0], layer.total[0])?;
        add_count(&mut out.total[1], layer.total[1])?;
        for (&z, n) in &layer.by_zoom {
            let e = out.by_zoom.entry(z).or_default();
            add_count(&mut e[0], n[0])?;
            add_count(&mut e[1], n[1])?;
        }
        if let Some(db) = store {
            db.add(&name, &layer)?;
            continue;
        }
        for (z, keys) in layer.by_zoom_value {
            let dst = out.by_zoom_value.entry(z).or_default();
            for (key, values) in keys {
                let counts = dst.entry(key).or_default();
                for (value, n) in values {
                    let e = counts.entry(value).or_default();
                    add_count(&mut e[0], n[0])?;
                    add_count(&mut e[1], n[1])?;
                }
            }
        }
        for (v, n) in layer.by_value {
            let e = out.by_value.entry(v).or_default();
            add_count(&mut e[0], n[0])?;
            add_count(&mut e[1], n[1])?;
        }
        check_limit(&name, out, limit)?;
    }
    Ok(())
}
fn check_limit(name: &str, layer: &Layer, limit: Option<u32>) -> Result<()> {
    if let Some(n) = limit {
        ensure!(
            layer.by_value.len() <= n as usize,
            "{name} exceeds --max-values {n}"
        );
    }
    Ok(())
}

struct BatchItem {
    raw: Vec<u8>,
    weights: Vec<(u8, u64)>,
    first_id: u64,
}

struct BatchContext<'a> {
    tile_type: u8,
    tile_compression: u8,
    args: &'a Args,
    key_set: &'a HashSet<&'a str>,
    side: usize,
    debug_timing: bool,
}

struct DecodedBatchTile {
    layers: BTreeMap<String, Layer>,
    decoded_len: u64,
    decompress: std::time::Duration,
    decode: std::time::Duration,
}

#[derive(Default)]
struct BatchTiming {
    bytes_decoded: u64,
    decoded_entries: u64,
    decompress: std::time::Duration,
    decode: std::time::Duration,
}

fn flush_batch(
    batch: &mut Vec<BatchItem>,
    ctx: &BatchContext<'_>,
    dst: &mut BTreeMap<String, Layer>,
    store: Option<&spill::Store>,
) -> Result<BatchTiming> {
    if batch.is_empty() {
        return Ok(BatchTiming::default());
    }
    let items = std::mem::take(batch);
    let results: Result<Vec<DecodedBatchTile>> = items
        .into_par_iter()
        .map(|item| {
            let t_dec = ctx.debug_timing.then(std::time::Instant::now);
            let payload = decode_batch_tile(&item.raw, ctx.tile_compression)
                .with_context(|| format!("tile {}", xyz(item.first_id)))?;
            let decompress = t_dec.map_or(std::time::Duration::ZERO, |t| t.elapsed());
            let decoded_len = payload.len() as u64;
            let mut local = Scan {
                args: ctx.args,
                key_buf: String::new(),
                side: ctx.side,
                layers: BTreeMap::new(),
                dump: Default::default(),
                target: None,
                weights: item.weights,
            };
            let t_acc = ctx.debug_timing.then(std::time::Instant::now);
            local
                .decode(ctx.tile_type, payload, ctx.key_set)
                .with_context(|| format!("tile {}", xyz(item.first_id)))?;
            let decode = t_acc.map_or(std::time::Duration::ZERO, |t| t.elapsed());
            Ok(DecodedBatchTile {
                layers: local.layers,
                decoded_len,
                decompress,
                decode,
            })
        })
        .collect();
    let mut timing = BatchTiming::default();
    for tile in results? {
        timing.bytes_decoded += tile.decoded_len;
        timing.decoded_entries += 1;
        timing.decompress += tile.decompress;
        timing.decode += tile.decode;
        merge_layers(dst, tile.layers, ctx.args.max_values, store)?;
    }
    Ok(timing)
}

pub fn run(args: Args) -> Result<()> {
    let mut target = None;
    let range = if let Some(spec) = &args.dump {
        let (tile, name) = spec.rsplit_once('/').context("expected z/x/y/layer")?;
        let c = parse_tile_spec(tile)?;
        ensure!(
            !name.is_empty() && c.zoom <= 31 && c.x < 1 << c.zoom && c.y < 1 << c.zoom,
            "invalid tile/layer: {spec}"
        );
        target = Some(name);
        let id = tile_id_from_xyz(c.zoom, c.x, c.y);
        id..id + 1
    } else if let Some(z) = args.zoom {
        zoom_start(z)..zoom_start(z + 1)
    } else {
        0..zoom_start(32)
    };
    let key_set: HashSet<&str> = args.keys.iter().map(String::as_str).collect();
    let mut scan = Scan {
        args: &args,
        key_buf: String::new(),
        side: 0,
        layers: BTreeMap::new(),
        dump: Default::default(),
        target,
        weights: vec![],
    };
    let db = args.spill_values.then(spill::Store::open).transpose()?;
    let store = db.as_ref();
    if let Some(limit) = args.top_tiles {
        top::rank(&mut scan, range, &key_set, limit as usize, store)?;
        return scan.print(store);
    }
    let debug_timing = tracing::enabled!(tracing::Level::DEBUG);
    let t_total = std::time::Instant::now();
    for (side, path) in std::iter::once(&args.a).chain(args.b.as_ref()).enumerate() {
        scan.side = side;
        let (mut cursor, _) = Cursor::open(path, Default::default())?;
        ensure!(
            matches!(cursor.header.tile_type, 0 | 1 | 6),
            "expected MVT or MLT"
        );
        let mut decode_elapsed = std::time::Duration::ZERO;
        let mut decoded_entries = 0u64;
        if scan.target.is_some() {
            while let Some((ids, e)) = cursor.next_entry(&range)? {
                scan.weights.clear();
                let mut id = ids.start;
                while id < ids.end {
                    let z = tile_id_to_xyz(id).0;
                    let end = ids.end.min(zoom_start(z + 1));
                    scan.weights.push((z, end - id));
                    id = end;
                }
                let payload = cursor.payload(&e)?;
                let t_dec = debug_timing.then(std::time::Instant::now);
                scan.decode(cursor.header.tile_type, payload, &key_set)
                    .with_context(|| format!("{} tile {}", path.display(), xyz(ids.start)))?;
                if let Some(t_dec) = t_dec {
                    decode_elapsed += t_dec.elapsed();
                    decoded_entries += 1;
                }
            }
        } else {
            let ctx = BatchContext {
                tile_type: cursor.header.tile_type,
                tile_compression: cursor.header.tile_compression,
                args: &args,
                key_set: &key_set,
                side,
                debug_timing,
            };
            let mut budget = crate::pmtiles::BatchBytes::default();
            let mut batch: Vec<BatchItem> = Vec::with_capacity(PAR_BATCH_SIZE);
            while let Some((ids, e)) = cursor.next_entry(&range)? {
                let mut weights = Vec::new();
                let mut id = ids.start;
                while id < ids.end {
                    let z = tile_id_to_xyz(id).0;
                    let end = ids.end.min(zoom_start(z + 1));
                    weights.push((z, end - id));
                    id = end;
                }
                let raw = cursor.raw_tile(&e)?;
                batch.push(BatchItem {
                    raw,
                    weights,
                    first_id: ids.start,
                });
                if budget.add(e.length as usize) || batch.len() >= PAR_BATCH_SIZE {
                    budget = Default::default();
                    let bt = flush_batch(&mut batch, &ctx, &mut scan.layers, store)?;
                    cursor.timing.bytes_decoded += bt.bytes_decoded;
                    cursor.timing.decompress_elapsed += bt.decompress;
                    decoded_entries += bt.decoded_entries;
                    decode_elapsed += bt.decode;
                }
            }
            let bt = flush_batch(&mut batch, &ctx, &mut scan.layers, store)?;
            cursor.timing.bytes_decoded += bt.bytes_decoded;
            cursor.timing.decompress_elapsed += bt.decompress;
            decoded_entries += bt.decoded_entries;
            decode_elapsed += bt.decode;
        }
        if debug_timing {
            let t = &cursor.timing;
            tracing::debug!(
                side = if side == 0 { "A" } else { "B" },
                dir_reads = t.dir_reads,
                dir_ms = t.dir_elapsed.as_secs_f64() * 1000.0,
                decoded_entries,
                bytes_read = t.bytes_read,
                bytes_decoded = t.bytes_decoded,
                io_ms = t.io_elapsed.as_secs_f64() * 1000.0,
                decompress_ms = t.decompress_elapsed.as_secs_f64() * 1000.0,
                decode_accum_ms = decode_elapsed.as_secs_f64() * 1000.0,
                "layer-stats cursor timing"
            );
        }
    }
    if debug_timing {
        tracing::debug!(
            total_ms = t_total.elapsed().as_secs_f64() * 1000.0,
            "layer-stats total timing"
        );
    }
    scan.print(store)
}

impl Scan<'_> {
    fn accepts(&self, name: &str) -> bool {
        self.target.is_none_or(|t| t == name)
            && (self.args.layers.is_empty() || self.args.layers.iter().any(|l| l == name))
    }
    fn decode(&mut self, kind: u8, data: Vec<u8>, key_set: &HashSet<&str>) -> Result<()> {
        if kind == 6 {
            let mut mlt_decoder = Decoder::default();
            for raw in Parser::default().parse_layers(&data)? {
                if raw.name().is_some_and(|name| !self.accepts(name)) {
                    continue;
                }
                let ParsedLayer::Tag01(layer) = raw.decode_all(&mut mlt_decoder)? else {
                    anyhow::bail!("unsupported MLT layer tag")
                };
                let mut features = layer.iter_features();
                while let Some(f) = features.next() {
                    let f = f?;
                    let attrs = f.iter_properties().filter_map(|c| {
                        let name = c.name();
                        key_set
                            .iter()
                            .find(|&&k| name == k)
                            .map(|&k| (k.to_owned(), value_text(c.value())))
                    });
                    self.record(layer.name(), layer.extent().get(), f.geometry(), attrs)?;
                }
            }
        } else {
            let reader = mvt_reader::Reader::new(data).map_err(|e| anyhow::anyhow!("{e}"))?;
            for layer in reader
                .get_layer_metadata()
                .map_err(|e| anyhow::anyhow!("{e}"))?
            {
                if !self.accepts(&layer.name) {
                    continue;
                }
                for f in reader
                    .get_features(layer.layer_index)
                    .map_err(|e| anyhow::anyhow!("{e}"))?
                {
                    let attrs = f
                        .properties
                        .into_iter()
                        .flatten()
                        .filter(|(k, _)| key_set.contains(k.as_str()))
                        .map(|(k, v)| (k, format_property_value(&v)));
                    self.record(&layer.name, layer.extent, &f.geometry, attrs)?;
                }
            }
        }
        Ok(())
    }
    fn record<T: CoordNum + Into<f64>>(
        &mut self,
        name: &str,
        extent: u32,
        g: &G<T>,
        attrs: impl Iterator<Item = (String, String)>,
    ) -> Result<()> {
        ensure!(extent > 0, "zero extent for {name}");
        if self.target.is_some() {
            self.dump[self.side].push(Feature {
                attributes: attrs.collect(),
                parts: describe(g, extent),
            });
            return Ok(());
        }
        let a = self.args;
        let counts = CountOptions {
            parts: a.parts,
            length: false,
            in_tile_only: !a.with_buffer,
        };
        let m = counts.measure(g, extent);
        if m.parts == 0 {
            return Ok(());
        }
        let n = if a.area {
            let area = |p: &Polygon<T>| polygon_area(p, extent, a.with_buffer);
            match g {
                G::Polygon(p) => area(p),
                G::MultiPolygon(ps) => ps.0.iter().map(area).sum(),
                _ => return Ok(()),
            }
            .round() as u64
        } else if a.length {
            let length = |line: &LineString<T>| line_length(line, extent, a.with_buffer);
            match g {
                G::LineString(l) => length(l),
                G::MultiLineString(ls) => ls.0.iter().map(length).sum(),
                _ => return Ok(()),
            }
            .round() as u64
        } else if a.parts {
            m.parts
        } else {
            1
        };
        let l = self.layers.entry(name.to_owned()).or_default();
        let mut total = 0;
        for &(z, w) in &self.weights {
            let value = n.checked_mul(w).context("run total overflow")?;
            add_count(&mut l.by_zoom.entry(z).or_default()[self.side], value)?;
            add_count(&mut total, value)?;
        }
        add_count(&mut l.total[self.side], total)?;
        for (k, v) in attrs {
            self.key_buf.clear();
            let _ = write!(self.key_buf, "{k}={v}");
            if a.by_zoom_value {
                for &(z, w) in &self.weights {
                    let entry = l
                        .by_zoom_value
                        .entry(z)
                        .or_default()
                        .entry(k.clone())
                        .or_default()
                        .entry(v.clone())
                        .or_default();
                    add_count(&mut entry[self.side], n * w)?;
                }
            }
            if let Some(counts) = l.by_value.get_mut(&self.key_buf) {
                add_count(&mut counts[self.side], total)?;
            } else {
                l.by_value.insert(self.key_buf.clone(), {
                    let mut c = [0u64; 2];
                    c[self.side] = total;
                    c
                });
                check_limit(name, l, a.max_values)?;
            }
        }
        Ok(())
    }
    fn print(self, store: Option<&spill::Store>) -> Result<()> {
        if self.args.report_format == "json" {
            if self.target.is_some() {
                println!("{}", serde_json::to_string(&self.dump)?)
            } else {
                if let Some(db) = store {
                    return db.json(&self.layers);
                }
                println!("{}", serde_json::to_string(&self.layers)?)
            }
        } else if let Some(spec) = &self.args.dump {
            for (path, features) in std::iter::once(&self.args.a)
                .chain(self.args.b.as_ref())
                .zip(self.dump)
            {
                println!("== {} {spec}", path.display());
                for f in features {
                    let attrs = f
                        .attributes
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    println!("{attrs} ({} parts)", f.parts.len());
                    for p in f.parts {
                        println!(
                            "   {} pts, {:.1} px, ({:.0},{:.0}) .. ({:.0},{:.0})",
                            p.points, p.length_px, p.first[0], p.first[1], p.last[0], p.last[1]
                        );
                    }
                }
            }
        } else {
            let pair = self.args.b.is_some();
            println!(
                "{:<44} {:>12}{}",
                "layer / zoom / value",
                "a",
                if pair { "            b      a/b" } else { "" }
            );
            let row = |label: &str, [a, b]: [u64; 2]| {
                if pair {
                    let ratio = if b == 0 {
                        "-".into()
                    } else {
                        format!("{:.3}", a as f64 / b as f64)
                    };
                    println!("{label:<44} {a:>12} {b:>12} {ratio:>8}")
                } else {
                    println!("{label:<44} {a:>12}")
                }
            };
            for (name, l) in self.layers {
                row(&name, l.total);
                if let Some(top) = l.top_tiles {
                    top.print();
                }
                for (z, n) in l.by_zoom {
                    row(&format!("  z{z}"), n)
                }
                if let Some(db) = store {
                    db.text(&name, &row)?;
                    continue;
                }
                for (z, keys) in l.by_zoom_value {
                    for (k, values) in keys {
                        for (v, n) in values {
                            row(&format!("  z{z} {k}={v}"), n)
                        }
                    }
                }
                for (v, n) in l.by_value {
                    row(&format!("  {v}"), n)
                }
            }
        }
        Ok(())
    }
}

// Cosmotiler uses integer division for segment midpoints and rounds once
// per feature. Keep inspect/compare's fractional measurements unchanged.
fn line_length<T: CoordNum + Into<f64>>(line: &LineString<T>, extent: u32, buffer: bool) -> f64 {
    let e = f64::from(extent);
    let inside = |sum: f64| (0.0..e).contains(&(sum * 0.5).trunc());
    line.0
        .windows(2)
        .filter_map(|w| {
            let (x, y) = (w[0].x.into(), w[0].y.into());
            let (u, v) = (w[1].x.into(), w[1].y.into());
            (buffer || (inside(x + u) && inside(y + v))).then(|| (u - x).hypot(v - y) * 256. / e)
        })
        .sum()
}

fn describe<T: CoordNum + Into<f64>>(g: &G<T>, extent: u32) -> Vec<Part> {
    let mut parts = vec![];
    let scale = 4096. / f64::from(extent);
    let normalized = |p: &geo_types::Coord<T>| [p.x.into() * scale, p.y.into() * scale];
    let mut add = |coords: &[geo_types::Coord<T>]| {
        if let (Some(first), Some(last)) = (coords.first(), coords.last()) {
            let length_px = coords
                .windows(2)
                .map(|w| {
                    let [x, y] = normalized(&w[0]);
                    let [u, v] = normalized(&w[1]);
                    (x - u).hypot(y - v) / 16.
                })
                .sum();
            parts.push(Part {
                points: coords.len(),
                length_px,
                first: normalized(first),
                last: normalized(last),
            });
        }
    };
    match g {
        G::Point(p) => add(std::slice::from_ref(&p.0)),
        G::MultiPoint(ps) => ps.0.iter().for_each(|p| add(std::slice::from_ref(&p.0))),
        G::LineString(l) => add(&l.0),
        G::MultiLineString(ls) => ls.0.iter().for_each(|l| add(&l.0)),
        G::Polygon(p) => add(&p.exterior().0),
        G::MultiPolygon(ps) => ps.0.iter().for_each(|p| add(&p.exterior().0)),
        _ => {}
    }
    parts
}

fn polygon_area<T: CoordNum + Into<f64>>(p: &Polygon<T>, extent: u32, buffer: bool) -> f64 {
    let e = f64::from(extent);
    let area = |ring: &LineString<T>| {
        let mut points: Vec<[f64; 2]> = ring.0.iter().map(|p| [p.x.into(), p.y.into()]).collect();
        // Sutherland-Hodgman clipping against each edge of the tile.
        if !buffer {
            for (axis, bound, sign) in [(0, 0., 1.), (0, e, -1.), (1, 0., 1.), (1, e, -1.)] {
                let Some(mut prev) = points.last().copied() else {
                    return 0.;
                };
                let inside = |p: [f64; 2]| (p[axis] - bound) * sign >= 0.;
                let mut clipped = Vec::with_capacity(points.len());
                for next in points {
                    if inside(prev) != inside(next) {
                        let t = (bound - prev[axis]) / (next[axis] - prev[axis]);
                        let mut hit = prev;
                        hit[axis] = bound;
                        let other = 1 - axis;
                        hit[other] += t * (next[other] - prev[other]);
                        clipped.push(hit);
                    }
                    if inside(next) {
                        clipped.push(next)
                    }
                    prev = next;
                }
                points = clipped;
            }
        }
        points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .map(|(a, b)| a[0] * b[1] - a[1] * b[0])
            .sum::<f64>()
            .abs()
            / 2.
    };
    (area(p.exterior()) - p.interiors().iter().map(area).sum::<f64>()).max(0.) * (256. / e).powi(2)
}

#[test]
fn clipped_area_subtracts_holes_and_scales_extent() {
    let p = Polygon::new(
        LineString::from(vec![(-20, 0), (20, 0), (20, 20), (-20, 20)]),
        vec![LineString::from(vec![(2, 2), (2, 6), (6, 6), (6, 2)])],
    );
    assert_eq!(polygon_area(&p, 512, false), 96.);
    assert_eq!(polygon_area(&p, 512, true), 196.);
}

#[test]
fn reject_aggregate_overflow() {
    let mut layers = BTreeMap::new();
    let layer = |n| {
        BTreeMap::from([(
            "poi".to_string(),
            Layer {
                total: [n, 0],
                ..Default::default()
            },
        )])
    };
    merge_layers(&mut layers, layer(u64::MAX), None, None).unwrap();
    assert!(merge_layers(&mut layers, layer(1), None, None).is_err());
}
