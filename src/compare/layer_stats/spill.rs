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
 ah INTEGER CHECK(ah BETWEEN 0 AND 4294967295),
 bh INTEGER CHECK(bh BETWEEN 0 AND 4294967295),
 PRIMARY KEY(layer,z,k,v)) WITHOUT ROWID, STRICT;
 BEGIN",
        )?;
        Ok(Self { db })
    }
    pub(super) fn add(&self, name: &str, l: &Layer) -> Result<()> {
        // SQLite INTEGER is signed. Store two 32-bit limbs per count. The sums
        // fit in i64 and the high-limb constraints reject overflow past u64::MAX.
        let mut stmt = self.db.prepare_cached(
            "INSERT INTO counts VALUES(?,?,?,?,?,?,?,?)
             ON CONFLICT(layer,z,k,v) DO UPDATE SET
             ah=ah+excluded.ah+((a+excluded.a)>>32),
             bh=bh+excluded.bh+((b+excluded.b)>>32),
             a=(a+excluded.a)&4294967295, b=(b+excluded.b)&4294967295",
        )?;
        let mut add = |z: i32, k: &str, v: &str, [a, b]: [u64; 2]| -> Result<()> {
            stmt.execute(params![
                name,
                z,
                k,
                v,
                a as u32,
                b as u32,
                (a >> 32) as u32,
                (b >> 32) as u32
            ])?;
            Ok(())
        };
        for (v, &n) in &l.by_value {
            add(-1, "", v, n)?;
        }
        for (&z, keys) in &l.by_zoom_value {
            for (k, values) in keys {
                for (v, &n) in values {
                    add(i32::from(z), k, v, n)?;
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
        let mut stmt = self.0.db.prepare_cached(
            "SELECT v,a,b,ah,bh FROM counts WHERE layer=? AND z=? AND k=? ORDER BY v",
        )?;
        let mut rows = stmt.query(params![self.1, self.2, self.3])?;
        while let Some(row) = rows.next()? {
            f(
                row.get_ref(0)?.as_str()?,
                [
                    u64::from(row.get::<_, u32>(1)?) | (u64::from(row.get::<_, u32>(3)?) << 32),
                    u64::from(row.get::<_, u32>(2)?) | (u64::from(row.get::<_, u32>(4)?) << 32),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsigned_counters_round_trip_and_carry() {
        let store = Store::open().unwrap();
        for n in [[u64::MAX - 1, i64::MAX as u64], [1, 1]] {
            let mut l = Layer::default();
            l.by_value.insert("name=".into(), n);
            store.add("a", &l).unwrap();
        }
        let mut values = Vec::new();
        Values(&store, "a", -1, String::new())
            .visit(|_, n| {
                values.push(n);
                Ok(())
            })
            .unwrap();
        assert_eq!(values, [[u64::MAX, 1 << 63]]);
        let mut too_many = Layer::default();
        too_many.by_value.insert("name=".into(), [1, 0]);
        assert!(store.add("a", &too_many).is_err());
    }
}
