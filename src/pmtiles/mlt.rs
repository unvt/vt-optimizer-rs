use std::collections::BTreeMap;

use anyhow::Result;
use mlt_core::{Decoder, LendingIterator, ParsedLayer, Parser, PropValueRef};

use super::LayerAccum;
use crate::mbtiles::count_vertices;

pub(super) fn accumulate(
    map: &mut BTreeMap<String, LayerAccum>,
    payload: &[u8],
    selected: u64,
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
            entry.feature_count += selected;
            entry.vertex_count += count_vertices(feature.geometry()) as u64 * selected;
            for column in feature.iter_properties() {
                entry.property_keys.insert(column.name().to_string());
                entry.property_values.insert(value_text(column.value()));
            }
        }
    }
    Ok(())
}

// Match the MVT report's distinct-value counts across property types.
fn value_text(value: PropValueRef<'_>) -> String {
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
