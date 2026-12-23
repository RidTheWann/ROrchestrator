//! Safety copies taken before a schema change (`lib/db/backup.js`).
//!
//! There is no automated restore: recovery means copying a backup back by hand.

use crate::driver::{Db, Result, p};
use crate::local::Local;
use jsval::{Js, re};
use std::path::{Path, PathBuf};
use std::{fs, time::SystemTime};

const KEEP_BACKUPS: usize = 3;
/// Large tables whose loss does not matter.
const EXCLUDE: [&str; 2] = ["requestDetails", "thinkingCache"];

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `<data dir>/db/backups/<label>-<version>-<local time>`, created.
pub fn make_dir(data_dir: &Path, label: &str) -> Result<PathBuf> {
    let t = Local::now();
    let slug = format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second);
    let dir = data_dir.join("db").join("backups").join(format!("{label}-{APP_VERSION}-{slug}"));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Copies every table except [`EXCLUDE`] into a new database in `dest_dir`.
pub fn copy_db(db: &Db, dest_dir: &Path) -> Result<()> {
    let dest = dest_dir.join("data.sqlite");
    let _ = fs::remove_file(&dest);
    db.run("ATTACH DATABASE ? AS bak", p![dest.to_string_lossy()])?;
    let copied = db.tx(|db| {
        let tables = db.all(
            "SELECT name, sql FROM main.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            &[],
        )?;
        for t in tables {
            let name = t.at("name").text();
            if EXCLUDE.contains(&name) {
                continue;
            }
            db.exec(&re!(r"CREATE TABLE\s+", "i").sub(t.at("sql").text(), "CREATE TABLE bak."))?;
            db.exec(&format!("INSERT INTO bak.{name} SELECT * FROM main.{name}"))?;
        }
        Ok(())
    });
    let _ = db.exec("DETACH DATABASE bak");
    copied
}

/// Keeps the newest backups and deletes the rest.
pub fn prune(data_dir: &Path) {
    let Ok(entries) = fs::read_dir(data_dir.join("db").join("backups")) else { return };
    let mut dirs: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    // Newest first; same-time entries by name, like `readdirSync`.
    dirs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, old) in dirs.into_iter().skip(KEEP_BACKUPS) {
        let _ = fs::remove_dir_all(old);
    }
}
