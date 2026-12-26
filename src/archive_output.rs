//! Stage archives beside the destination so publication uses the same filesystem.
use anyhow::{Context, Result, ensure};
use std::path::Path;
use tempfile::{Builder, TempPath};

pub(crate) fn stage(output: &Path) -> Result<TempPath> {
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let ext = output
        .extension()
        .and_then(|s| s.to_str())
        .context("missing output extension")?;
    if ext.eq_ignore_ascii_case("mbtiles") {
        ensure!(
            !output.try_exists()?,
            "MBTiles output already exists: {}",
            output.display()
        );
    }
    let mut builder = Builder::new();
    // New archives follow the same umask as regular File::create output.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if output.try_exists()? { 0o600 } else { 0o666 };
        builder.permissions(std::fs::Permissions::from_mode(mode));
    }
    Ok(builder
        .prefix(".vt-optimizer-")
        .suffix(&format!(".{ext}"))
        .tempfile_in(dir)?
        .into_temp_path())
}

pub(crate) fn publish_mb(
    db: rusqlite::Connection,
    stage: TempPath,
    destination: &Path,
) -> Result<()> {
    // Flush a WAL before moving the database without its sidecars.
    let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
    ensure!(
        mode.eq_ignore_ascii_case("delete"),
        "could not finalize SQLite journal"
    );
    let status: String = db.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    ensure!(status == "ok", "SQLite quick check: {status}");
    db.close().map_err(|(_, err)| err)?;
    stage.persist_noclobber(destination)?;
    Ok(())
}

pub(crate) fn publish_pm(stage: TempPath, destination: &Path) -> Result<()> {
    crate::verify::verify(&stage).context("check staged PMTiles")?;
    #[cfg(unix)]
    if destination.try_exists()? {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(destination)?.permissions().mode() & 0o777;
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(mode))?;
    }
    stage.persist(destination)?;
    Ok(())
}

#[test]
fn interrupted_pmtiles_write_does_not_replace_existing_archive() {
    let d = tempfile::tempdir().unwrap();
    let dest = d.path().join("served.pmtiles");
    std::fs::write(&dest, b"existing archive").unwrap();
    let partial = stage(&dest).unwrap();
    std::fs::write(&partial, b"PMTiles").unwrap();
    assert!(publish_pm(partial, &dest).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing archive");
}
