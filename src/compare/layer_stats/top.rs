use super::*;
use std::{collections::BTreeSet, ops::Range};

#[derive(Serialize)]
struct Difference {
    tile_id: u64,
    xyz: String,
    layer: String,
    a: Option<u64>,
    b: Option<u64>,
    delta: i128,
    by_value: BTreeMap<String, [u64; 2]>,
}
#[derive(Default, Serialize)]
pub(super) struct Ranking {
    common: Vec<Difference>,
    only_a: Vec<Difference>,
    only_b: Vec<Difference>,
}
impl Ranking {
    pub(super) fn print(&self) {
        for (group, rows) in [
            ("common", &self.common),
            ("only_a", &self.only_a),
            ("only_b", &self.only_b),
        ] {
            for d in rows {
                let show = |v: Option<u64>| v.map_or_else(|| "-".into(), |n| n.to_string());
                println!(
                    "  {group} {}/{} A={} B={} delta={:+} {:?}",
                    d.xyz,
                    d.layer,
                    show(d.a),
                    show(d.b),
                    d.delta,
                    d.by_value
                );
            }
        }
    }
}

struct Run {
    ids: Range<u64>,
    weight: u64,
    layers: BTreeMap<String, Layer>,
}
impl Run {
    fn next(
        cursor: &mut Cursor,
        range: &Range<u64>,
        scan: &mut Scan<'_>,
        side: usize,
        keys: &HashSet<&str>,
    ) -> Result<Option<Self>> {
        let Some((ids, e)) = cursor.next_entry(range)? else {
            return Ok(None);
        };
        let mut tile = Scan {
            args: scan.args,
            side,
            key_buf: String::new(),
            layers: Default::default(),
            dump: Default::default(),
            target: None,
            weights: vec![],
        };
        let mut id = ids.start;
        while id < ids.end {
            let z = tile_id_to_xyz(id).0;
            let end = ids.end.min(zoom_start(z + 1));
            tile.weights.push((z, end - id));
            id = end;
        }
        let data = cursor.payload(&e).with_context(|| xyz(ids.start))?;
        tile.decode(cursor.header.tile_type, data, keys)
            .with_context(|| xyz(ids.start))?;
        Ok(Some(Self {
            weight: ids.end - ids.start,
            ids,
            layers: tile.layers,
        }))
    }
}

// Sweep run boundaries. Each payload is decoded once with its full zoom weights.
// Divide the weighted counts by the original run length for individual coordinates.
pub(super) fn rank(
    scan: &mut Scan<'_>,
    range: Range<u64>,
    keys: &HashSet<&str>,
    limit: usize,
    store: Option<&spill::Store>,
) -> Result<()> {
    let mut cursors = [
        Cursor::open(&scan.args.a, Default::default())?.0,
        Cursor::open(
            scan.args.b.as_ref().context("missing B")?,
            Default::default(),
        )?
        .0,
    ];
    for c in &cursors {
        ensure!(
            matches!(c.header.tile_type, 0 | 1 | 6),
            "expected MVT or MLT"
        );
    }
    let mut runs = [
        Run::next(&mut cursors[0], &range, scan, 0, keys)?,
        Run::next(&mut cursors[1], &range, scan, 1, keys)?,
    ];
    let mut rankings = BTreeMap::<String, Ranking>::new();
    while let Some(start) = runs.iter().flatten().map(|r| r.ids.start).min() {
        let end = runs
            .iter()
            .flatten()
            .map(|r| {
                if r.ids.start == start {
                    r.ids.end
                } else {
                    r.ids.start
                }
            })
            .min()
            .unwrap();
        {
            let active = runs
                .each_ref()
                .map(|r| r.as_ref().filter(|r| r.ids.start == start));
            let names = active
                .iter()
                .flatten()
                .flat_map(|r| r.layers.keys())
                .collect::<BTreeSet<_>>();
            for name in names {
                let count = |i: usize| {
                    active[i].map(|r| r.layers.get(name).map_or(0, |l| l.total[i] / r.weight))
                };
                let (a, b) = (count(0), count(1));
                if a == b {
                    continue;
                }
                let delta = i128::from(b.unwrap_or_default()) - i128::from(a.unwrap_or_default());
                let top = rankings.entry(name.clone()).or_default();
                let rows = match (a, b) {
                    (None, _) => &mut top.only_b,
                    (_, None) => &mut top.only_a,
                    _ => &mut top.common,
                };
                // All coordinates in this intersection tie. Earlier IDs always win ties.
                for id in start..end.min(start + limit as u64) {
                    let pos = rows.partition_point(|d| d.delta.abs() >= delta.abs());
                    if pos >= limit {
                        break;
                    }
                    let mut by_value = BTreeMap::<String, [u64; 2]>::new();
                    for (i, run) in active.iter().enumerate() {
                        if let Some(r) = run
                            && let Some(layer) = r.layers.get(name)
                        {
                            for (k, n) in &layer.by_value {
                                by_value.entry(k.clone()).or_default()[i] = n[i] / r.weight;
                            }
                        }
                    }
                    rows.insert(
                        pos,
                        Difference {
                            tile_id: id,
                            xyz: xyz(id),
                            layer: name.clone(),
                            a,
                            b,
                            delta,
                            by_value,
                        },
                    );
                    rows.truncate(limit);
                }
            }
        }
        for (i, slot) in runs.iter_mut().enumerate() {
            if let Some(r) = slot
                && r.ids.start == start
            {
                r.ids.start = end;
                if end == r.ids.end {
                    merge_layers(
                        &mut scan.layers,
                        std::mem::take(&mut r.layers),
                        scan.args.max_values,
                        store,
                    )?;
                    *slot = Run::next(&mut cursors[i], &range, scan, i, keys)?;
                }
            }
        }
    }
    for (name, l) in &mut scan.layers {
        l.top_tiles = Some(rankings.remove(name).unwrap_or_default());
    }
    Ok(())
}
