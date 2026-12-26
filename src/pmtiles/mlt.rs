use std::collections::BTreeMap;

use anyhow::Result;
use mlt_core::{Decoder, LendingIterator, ParsedLayer, Parser, PropValueRef};

use super::LayerAccum;
use crate::{
    mbtiles::{PruneStats, count_vertices},
    style::{FilterResult, MapboxStyle},
};
use mlt_core::encoder::{EncoderConfig, Profile};
use varint_rs::VarintReader;

pub(super) fn accumulate(
    map: &mut BTreeMap<String, LayerAccum>,
    payload: &[u8],
    selected: u64,
    counts: crate::counting::CountOptions,
    include_properties: bool,
) -> Result<()> {
    let mut decoder = Decoder::default();
    for raw in Parser::default().parse_layers(payload)? {
        let ParsedLayer::Tag01(layer) = raw.decode_all(&mut decoder)? else {
            anyhow::bail!("unsupported MLT layer tag");
        };
        let entry = map.entry(layer.name().to_owned()).or_default();
        let mut features = layer.iter_features();
        while let Some(feature) = features.next() {
            let feature = feature?;
            if !entry.record(feature.geometry(), layer.extent().get(), counts, selected) {
                continue;
            }
            if include_properties {
                for column in feature.iter_properties() {
                    entry.property_keys.insert(column.name().to_string());
                    entry.property_values.insert(value_text(column.value()));
                }
            }
        }
    }
    Ok(())
}

// Match the MVT report's distinct-value counts across property types.
pub(crate) fn value_text(value: PropValueRef<'_>) -> String {
    match value {
        PropValueRef::Bool(v) => v.to_string(),
        PropValueRef::I8(v) => v.to_string(),
        PropValueRef::U8(v) => v.to_string(),
        PropValueRef::I32(v) => v.to_string(),
        PropValueRef::U32(v) => v.to_string(),
        PropValueRef::I64(v) => v.to_string(),
        PropValueRef::U64(v) => v.to_string(),
        PropValueRef::F32(v) => v.to_string(),
        PropValueRef::F64(v) => v.to_string(),
        PropValueRef::Str(v) => v.to_string(),
    }
}

pub(super) struct Pruner<'a> {
    pub style: &'a MapboxStyle,
    pub apply_filters: bool,
    pub keep_unknown: bool,
    pub retained: std::collections::HashSet<String>,
}

impl Pruner<'_> {
    pub fn prune(&mut self, payload: &[u8], zoom: u8, stats: &mut PruneStats) -> Result<Vec<u8>> {
        let mut result = Vec::new();
        let mut decoder = Decoder::default();
        let mut remaining = payload;
        for raw in Parser::default().parse_layers(payload)? {
            let original = take_layer(&mut remaining)?;
            let ParsedLayer::Tag01(layer) = raw.decode_all(&mut decoder)? else {
                anyhow::bail!("unsupported MLT layer tag");
            };
            let name = layer.name();
            let count = layer.feature_count();
            if count == 0 || !self.style.is_layer_visible_on_zoom(name, zoom) {
                stats.record_removed_layer(name, zoom);
                stats.record_removed_features(zoom, count as u64);
                continue;
            }
            if self.apply_filters && self.style.needs_filter(name, zoom) {
                let mut keep = Vec::with_capacity(count);
                let mut features = layer.iter_features();
                while let Some(feature) = features.next() {
                    let feature = feature?;
                    keep.push(
                        match self.style.evaluate_feature(
                            name,
                            zoom,
                            &feature,
                            &mut stats.unknown_filters,
                        ) {
                            FilterResult::True => true,
                            FilterResult::False => false,
                            FilterResult::Unknown => {
                                stats.record_unknown_layer(name);
                                self.keep_unknown
                            }
                        },
                    );
                }
                drop(features);
                let removed = keep.iter().filter(|&&v| !v).count();
                stats.record_removed_features(zoom, removed as u64);
                if removed == count {
                    stats.record_removed_layer(name, zoom);
                    continue;
                }
                if removed > 0 {
                    let tile = layer.into_tile(&mut decoder)?;
                    let mut builder = tile.builder_like();
                    builder.add_properties_like(&tile)?;
                    for (feature, keep) in tile.features().iter().zip(keep) {
                        if keep {
                            builder.push_feature(feature.clone())?;
                        }
                    }
                    result.extend(
                        builder
                            .finish()
                            .encode(EncoderConfig::from_profile(Profile::FastEncoding))?,
                    );
                    self.retained.insert(name.to_owned());
                    continue;
                }
            }
            self.retained.insert(name.to_owned());
            result.extend_from_slice(original);
        }
        Ok(result)
    }
}

fn take_layer<'a>(remaining: &mut &'a [u8]) -> Result<&'a [u8]> {
    // Preserve the original length prefix, dictionaries and streams for intact layers.
    let before = *remaining;
    let len = remaining.read_u32_varint()? as usize;
    *remaining = remaining
        .get(len..)
        .ok_or_else(|| anyhow::anyhow!("truncated MLT layer"))?;
    Ok(&before[..before.len() - remaining.len()])
}

pub(super) fn simplify(
    payload: &[u8],
    keep: &std::collections::HashSet<String>,
    tolerance: Option<f64>,
    retained: &mut std::collections::HashSet<String>,
) -> Result<(Vec<u8>, crate::mbtiles::SimplifyStats)> {
    use crate::mbtiles::{SimplifyStats, simplify_geometry};
    let mut stats = SimplifyStats {
        feature_count: 0,
        vertices_before: 0,
        vertices_after: 0,
    };
    let mut result = Vec::new();
    let mut decoder = Decoder::default();
    let mut remaining = payload;
    for raw in Parser::default().parse_layers(payload)? {
        let original = take_layer(&mut remaining)?;
        let Some(name) = raw.name() else {
            anyhow::bail!("unsupported MLT layer tag")
        };
        if !keep.is_empty() && !keep.contains(name) {
            continue;
        }
        retained.insert(name.to_owned());
        let layer = raw
            .into_tile(&mut decoder)?
            .ok_or_else(|| anyhow::anyhow!("unsupported MLT layer tag"))?;
        let mut builder = layer.builder_like();
        let keys = builder.add_properties_like(&layer)?;
        let mut changed = false;
        for feature in layer.features() {
            stats.feature_count += 1;
            let geometry = feature.geometry();
            let before = count_vertices(geometry) as u64;
            stats.vertices_before += before;
            let Some(value) = tolerance.filter(|v| *v > 0.0) else {
                stats.vertices_after += before;
                continue;
            };
            let simplified = simplify_geometry(geometry, value);
            stats.vertices_after += count_vertices(&simplified) as u64;
            changed |= &simplified != geometry;
            let mut row = builder.feature(simplified);
            row.id(feature.id());
            for (key, prop) in keys.iter().zip(feature.properties()) {
                row.property(*key, prop.clone())?;
            }
            row.finish()?;
        }
        if changed {
            result.extend(
                builder
                    .finish()
                    .encode(EncoderConfig::from_profile(Profile::FastEncoding))?,
            );
        } else {
            result.extend_from_slice(original);
        }
    }
    Ok((result, stats))
}
