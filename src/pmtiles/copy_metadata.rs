//! Translate string-valued MBTiles metadata and PMTiles JSON on copy.
use super::{Header, decode_internal_bytes};
use anyhow::{Context, Result};
use rusqlite::{Connection, Transaction};
use serde_json::{Map, Value};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

pub(super) fn from_mbtiles(db: &Connection, h: &mut Header) -> Result<Vec<u8>> {
    let mut map = Map::new();
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='metadata' COLLATE NOCASE)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        let mut stmt =
            db.prepare("SELECT name, CAST(value AS TEXT) FROM metadata WHERE value IS NOT NULL")?;
        let mut rows = stmt.query([])?;
        let mut fields = Map::new();
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let value: String = row.get(1)?;
            if key == "json" {
                map.extend(
                    serde_json::from_str::<Map<String, Value>>(&value)
                        .context("invalid MBTiles json metadata")?,
                );
            } else {
                fields.insert(key, Value::String(value));
            }
        }
        map.extend(fields);
    }
    h.tile_type = match map.get("format").and_then(Value::as_str) {
        Some("pbf" | "mvt") => 1,
        Some("png") => 2,
        Some("jpg" | "jpeg") => 3,
        Some("webp") => 4,
        Some("avif") => 5,
        _ => 0,
    };
    let bytes = super::encode_internal_bytes(&serde_json::to_vec(&map)?, h.internal_compression)?;
    h.metadata_offset = h.data_offset;
    h.metadata_length = bytes.len() as u64;
    h.data_offset += h.metadata_length;
    Ok(bytes)
}

pub(super) fn to_mbtiles(mut file: &File, h: &Header, tx: &Transaction<'_>) -> Result<()> {
    let mut map = Map::new();
    if h.metadata_length > 0 {
        file.seek(SeekFrom::Start(h.metadata_offset))?;
        let mut data = vec![0; usize::try_from(h.metadata_length)?];
        file.read_exact(&mut data)?;
        map = serde_json::from_slice(&decode_internal_bytes(data, h.internal_compression)?)
            .context("invalid PMTiles metadata")?;
    }
    let format = match h.tile_type {
        1 => "pbf",
        2 => "png",
        3 => "jpg",
        4 => "webp",
        5 => "avif",
        _ => "",
    };
    if !format.is_empty() {
        map.insert("format".into(), Value::from(format));
    }
    let mut insert = tx.prepare("INSERT INTO metadata(name,value) VALUES(?1,?2)")?;
    let mut json = Map::new();
    for (k, v) in map {
        match v {
            Value::String(s) if k != "json" => {
                insert.execute([k, s])?;
            }
            _ if matches!(k.as_str(), "minzoom" | "maxzoom") && v.is_number() => {
                insert.execute([k, v.to_string()])?;
            }
            _ => {
                json.insert(k, v);
            }
        }
    }
    if !json.is_empty() {
        insert.execute(["json", &serde_json::to_string(&json)?])?;
    }
    Ok(())
}
