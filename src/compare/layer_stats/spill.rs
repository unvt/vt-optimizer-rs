//! Disk-backed value counts. Keep only zooms and key names in the output index.
use super::*;
use rusqlite::{Connection, params};
use serde::{
    Serializer,
    ser::{Error, SerializeMap},
};

pub(super) struct Store {
    db: Connection,
}
impl Store {
    pub(super) fn open() -> Result<Self> {
        // An empty SQLite filename creates a private, automatically deleted database.
        let db = Connection::open("")?;
        db.execute_batch(
            "PRAGMA cache_size=-4096;
 CREATE TABLE counts(layer TEXT,z INTEGER,k TEXT,v TEXT,a INTEGER,b INTEGER,
 PRIMARY KEY(layer,z,k,v)) WITHOUT ROWID, STRICT;
 BEGIN",
        )?;
        Ok(Self { db })
    }
    pub(super) fn add(&self, name: &str, l: &Layer) -> Result<()> {
        let mut stmt = self.db.prepare_cached(
            "INSERT INTO counts VALUES(?,?,?,?,?,?)
 ON CONFLICT(layer,z,k,v) DO UPDATE SET a=a+excluded.a,b=b+excluded.b",
        )?;
        for (v, [a, b]) in &l.by_value {
            stmt.execute(params![
                name,
                -1,
                "",
                v,
                i64::try_from(*a)?,
                i64::try_from(*b)?
            ])?;
        }
        for (z, keys) in &l.by_zoom_value {
            for (k, values) in keys {
                for (v, [a, b]) in values {
                    stmt.execute(params![
                        name,
                        z,
                        k,
                        v,
                        i64::try_from(*a)?,
                        i64::try_from(*b)?
                    ])?;
                }
            }
        }
        Ok(())
    }
    fn groups<'a>(&'a self, name: &'a str) -> Result<BTreeMap<u8, BTreeMap<String, Values<'a>>>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT DISTINCT z,k FROM counts WHERE layer=? AND z>=0 ORDER BY z,k",
        )?;
        let mut rows = stmt.query([name])?;
        let mut groups = BTreeMap::<u8, BTreeMap<String, Values>>::new();
        while let Some(row) = rows.next()? {
            let z: u8 = row.get(0)?;
            let key: String = row.get(1)?;
            groups
                .entry(z)
                .or_default()
                .insert(key.clone(), Values(self, name, i32::from(z), key));
        }
        Ok(groups)
    }
    pub(super) fn text(&self, name: &str, row: &impl Fn(&str, [u64; 2])) -> Result<()> {
        for (z, keys) in self.groups(name)? {
            for (k, values) in keys {
                values.visit(|v, n| {
                    row(&format!("  z{z} {k}={v}"), n);
                    Ok(())
                })?;
            }
        }
        Values(self, name, -1, String::new()).visit(|v, n| {
            row(&format!("  {v}"), n);
            Ok(())
        })
    }
    pub(super) fn json(&self, layers: &BTreeMap<String, Layer>) -> Result<()> {
        #[derive(Serialize)]
        struct Report<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            top_tiles: &'a Option<top::Ranking>,
            total: [u64; 2],
            by_zoom: &'a BTreeMap<u8, [u64; 2]>,
            by_value: Values<'a>,
            #[serde(skip_serializing_if = "BTreeMap::is_empty")]
            by_zoom_value: BTreeMap<u8, BTreeMap<String, Values<'a>>>,
        }
        let mut reports = BTreeMap::new();
        for (name, l) in layers {
            reports.insert(
                name,
                Report {
                    top_tiles: &l.top_tiles,
                    total: l.total,
                    by_zoom: &l.by_zoom,
                    by_value: Values(self, name, -1, String::new()),
                    by_zoom_value: self.groups(name)?,
                },
            );
        }
        let mut writer = std::io::BufWriter::new(std::io::stdout().lock());
        serde_json::to_writer(&mut writer, &reports)?;
        std::io::Write::write_all(&mut writer, b"\n")?;
        std::io::Write::flush(&mut writer)?;
        Ok(())
    }
}
struct Values<'a>(&'a Store, &'a str, i32, String);
impl Values<'_> {
    fn visit(&self, mut f: impl FnMut(&str, [u64; 2]) -> Result<()>) -> Result<()> {
        let mut stmt = self
            .0
            .db
            .prepare_cached("SELECT v,a,b FROM counts WHERE layer=? AND z=? AND k=? ORDER BY v")?;
        let mut rows = stmt.query(params![self.1, self.2, self.3])?;
        while let Some(row) = rows.next()? {
            f(
                row.get_ref(0)?.as_str()?,
                [
                    row.get::<_, i64>(1)?.try_into()?,
                    row.get::<_, i64>(2)?.try_into()?,
                ],
            )?;
        }
        Ok(())
    }
}
impl Serialize for Values<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        self.visit(|v, n| {
            map.serialize_entry(v, &n)
                .map_err(|e| anyhow::anyhow!("{e}"))
        })
        .map_err(S::Error::custom)?;
        map.end()
    }
}
