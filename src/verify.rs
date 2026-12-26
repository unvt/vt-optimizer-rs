//! Read-only archive structure checks. Payloads are not decoded here.
use crate::{
    format::TileFormat,
    pmtiles::{self, HEADER_SIZE, Header, VERSION},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub fn verify(path: &Path) -> Result<u64> {
    match TileFormat::from_extension(path).context("expected .mbtiles or .pmtiles")? {
        TileFormat::Pmtiles => verify_pmtiles(path),
        TileFormat::Mbtiles => verify_mbtiles(path),
    }
}

fn verify_mbtiles(path: &Path) -> Result<u64> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("BEGIN")?;
    let integrity: String = db.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    ensure!(integrity == "ok", "SQLite integrity check: {integrity}");
    db.prepare("SELECT name,value FROM metadata")
        .context("invalid metadata schema")?;
    let source=if db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='tiles' COLLATE NOCASE AND type IN ('table','view'))",[],|r|r.get::<_,bool>(0))?{
 "tiles"
 }else{
 "map LEFT JOIN images USING(tile_id)"
 };
    let mut stmt = db
        .prepare(&format!(
            "SELECT zoom_level,tile_column,tile_row,typeof(tile_data) FROM {source} ORDER BY 1,2,3"
        ))
        .context("invalid tile schema")?;
    let mut rows = stmt.query([])?;
    let mut last = None;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let (z, x, y) = (r.get::<_, u8>(0)?, r.get::<_, u32>(1)?, r.get::<_, u32>(2)?);
        ensure!(
            z <= 31 && x < 1u32 << z && y < 1u32 << z,
            "invalid TMS coordinate {z}/{x}/{y}"
        );
        ensure!(
            last != Some((z, x, y)),
            "duplicate TMS coordinate {z}/{x}/{y}"
        );
        ensure!(
            r.get::<_, String>(3)? == "blob",
            "missing tile data at TMS {z}/{x}/{y}"
        );
        last = Some((z, x, y));
        count += 1;
    }
    Ok(count)
}

struct Index<'a> {
    file: &'a File,
    header: &'a Header,
    end: u64,
    entries: u64,
    addressed: u64,
}

impl Index<'_> {
    fn walk(&mut self, offset: u64, len: u64, depth: u8, first: Option<u64>) -> Result<()> {
        ensure!(depth <= 4, "invalid directory depth");
        let h = self.header;
        let items = pmtiles::read_directory_section(self.file, h, offset, len)
            .with_context(|| format!("directory at {offset}"))?;
        if let Some(id) = first {
            ensure!(
                items.first().is_some_and(|e| e.tile_id == id),
                "invalid first tile in leaf at {offset}"
            );
        }
        for e in items {
            ensure!(
                e.tile_id >= self.end,
                "overlapping tile range at {}",
                e.tile_id
            );
            let end = e
                .offset
                .checked_add(e.length.into())
                .context("entry overflow")?;
            if e.run_length == 0 {
                ensure!(
                    e.length > 0 && end <= h.leaf_length,
                    "leaf outside section at {}",
                    e.tile_id
                );
                self.walk(
                    h.leaf_offset + e.offset,
                    e.length.into(),
                    depth + 1,
                    Some(e.tile_id),
                )?;
            } else {
                ensure!(
                    end <= h.data_length,
                    "tile {} outside data section",
                    e.tile_id
                );
                self.end = e
                    .tile_id
                    .checked_add(e.run_length.into())
                    .context("tile ID overflow")?;
                ensure!(self.end <= u64::MAX / 3, "invalid tile ID");
                self.entries += 1;
                self.addressed += u64::from(e.run_length);
            }
        }
        Ok(())
    }
}

fn verify_pmtiles(path: &Path) -> Result<u64> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let h = pmtiles::read_header(&file)?;
    file.seek(SeekFrom::Start(7))?;
    let mut v = [0];
    file.read_exact(&mut v)?;
    ensure!(v[0] == VERSION, "unsupported PMTiles version {}", v[0]);
    ensure!(h.root_length > 0, "missing root directory");
    ensure!(
        h.min_zoom <= h.max_zoom && h.max_zoom <= 31,
        "invalid zoom range"
    );
    let mut sections = [
        (h.root_offset, h.root_length, "root"),
        (h.leaf_offset, h.leaf_length, "leaf"),
        (h.metadata_offset, h.metadata_length, "metadata"),
        (h.data_offset, h.data_length, "data"),
    ];
    sections.sort_by_key(|s| s.0);
    let mut prev = HEADER_SIZE as u64;
    for (start, len, name) in sections {
        if len == 0 {
            continue;
        }
        ensure!(
            start >= prev && start <= size && len <= size - start,
            "invalid {name} section"
        );
        prev = start + len;
    }
    pmtiles::read_metadata_section(&file, &h).context("metadata section")?;
    let mut index = Index {
        file: &file,
        header: &h,
        end: 0,
        entries: 0,
        addressed: 0,
    };
    index.walk(h.root_offset, h.root_length, 1, None)?;
    ensure!(
        h.n_tile_entries == 0 || h.n_tile_entries == index.entries,
        "tile entry count mismatch"
    );
    ensure!(
        h.n_addressed_tiles == 0 || h.n_addressed_tiles == index.addressed,
        "addressed tile count mismatch"
    );
    ensure!(
        h.n_tile_contents <= index.entries,
        "more tile contents than entries"
    );
    Ok(index.addressed)
}
