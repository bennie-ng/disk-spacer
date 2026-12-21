//! The on-disk index: one row per folder, none per file, plus how much each
//! folder's size changed from one scan to the next.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::Result;

/// Bump when the tables change. A scan rebuilds the index, so an older
/// layout is dropped, history included, rather than migrated.
const SCHEMA_VERSION: i32 = 4;

pub fn open(db: &Path) -> Result<Connection> {
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(db)?;
    // Readers see the last finished scan while a new one is being written,
    // instead of waiting for it.
    conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        conn.execute_batch(&format!(
            "DROP TABLE IF EXISTS dirs;
             DROP TABLE IF EXISTS scan;
             DROP TABLE IF EXISTS scans;
             DROP TABLE IF EXISTS changes;
             DROP TABLE IF EXISTS shared;
             PRAGMA user_version = {SCHEMA_VERSION};"
        ))?;
    }
    // ponytail: `changes` and `scans` grow with every scan and are never
    // pruned. Drop scans older than some age once the index size matters.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dirs (
             id          INTEGER PRIMARY KEY, -- inode number: the same folder
                                              -- keeps its id across scans
             parent      INTEGER,           -- NULL for the scan root
             name        BLOB NOT NULL,     -- full path for the scan root
             own_bytes   INTEGER NOT NULL,  -- the folder itself + its files
             total_bytes INTEGER NOT NULL,  -- own_bytes + all subfolders
             unreadable  INTEGER NOT NULL,
             open        INTEGER NOT NULL DEFAULT 0  -- a first scan is still
                                              -- reading it: sizes so far
         );
         CREATE INDEX IF NOT EXISTS dirs_parent ON dirs (parent);
         CREATE TABLE IF NOT EXISTS scans (
             id            INTEGER PRIMARY KEY,
             started_at    INTEGER NOT NULL,  -- unix seconds
             duration_ms   INTEGER NOT NULL,
             volume_total  INTEGER NOT NULL,
             volume_used   INTEGER NOT NULL,
             is_mount_root INTEGER NOT NULL,
             full_walk     INTEGER NOT NULL,  -- 0: caught up from FSEvents
             fsevents_id   INTEGER,           -- latest event before the scan
             fsevents_uuid TEXT               -- the volume's event history
         );
         -- One row per folder whose total differed from the scan before.
         -- A folder's size at an earlier scan is its size now minus the
         -- deltas recorded since.
         CREATE TABLE IF NOT EXISTS changes (
             dir   INTEGER NOT NULL,
             scan  INTEGER NOT NULL,
             delta INTEGER NOT NULL,
             PRIMARY KEY (dir, scan)
         ) WITHOUT ROWID;
         -- Every file that may share its data with another: hard links
         -- (key: inode) and APFS clones (key: clone id). Each is counted in
         -- the folder that holds its first copy in name order, as a full
         -- walk meets them, so a scan that revisits only some folders can
         -- still tell where each should be counted.
         CREATE TABLE IF NOT EXISTS shared (
             dir     INTEGER NOT NULL,
             name    BLOB NOT NULL,
             kind    INTEGER NOT NULL,  -- 0 hard link, 1 clone
             key     INTEGER NOT NULL,
             bytes   INTEGER NOT NULL,
             counted INTEGER NOT NULL,  -- in its folder's own_bytes
             PRIMARY KEY (dir, name)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS shared_key ON shared (kind, key);",
    )?;
    Ok(conn)
}

pub struct Dir {
    pub id: i64,
    pub name: String,
    pub own_bytes: u64,
    pub total_bytes: u64,
    pub unreadable: bool,
}

/// The latest scan.
pub struct ScanInfo {
    pub started_at: u64,
    pub duration_ms: u64,
    pub volume_total: u64,
    pub volume_used: u64,
    pub is_mount_root: bool,
    pub unreadable_dirs: u64,
}

/// An earlier scan to compare the latest one with.
pub struct Baseline {
    pub scan: i64,
    pub started_at: u64,
}

const DIR_COLUMNS: &str = "id, name, own_bytes, total_bytes, unreadable";

fn dir_from_row(row: &rusqlite::Row) -> rusqlite::Result<Dir> {
    let name: Vec<u8> = row.get(1)?;
    Ok(Dir {
        id: row.get(0)?,
        name: String::from_utf8_lossy(&name).into_owned(),
        own_bytes: row.get::<_, i64>(2)? as u64,
        total_bytes: row.get::<_, i64>(3)? as u64,
        unreadable: row.get(4)?,
    })
}

/// The scan root, or `None` if nothing has been scanned yet. While a first
/// scan is running, or after one was interrupted, there is a root but no
/// `scan_info`, and sizes are only what had been found.
pub fn root(conn: &Connection) -> Result<Option<Dir>> {
    Ok(conn
        .query_row(
            &format!("SELECT {DIR_COLUMNS} FROM dirs WHERE parent IS NULL"),
            [],
            dir_from_row,
        )
        .optional()?)
}

/// Subfolders of `parent`, largest first.
pub fn children(conn: &Connection, parent: i64) -> Result<Vec<Dir>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {DIR_COLUMNS} FROM dirs WHERE parent = ?1 ORDER BY total_bytes DESC, name"
    ))?;
    let rows = stmt.query_map([parent], dir_from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Looks up an absolute path inside the scanned tree.
pub fn find(conn: &Connection, path: &Path) -> Result<Option<Dir>> {
    let Some(mut dir) = root(conn)? else { return Ok(None) };
    let Ok(rest) = path.strip_prefix(&dir.name) else { return Ok(None) };
    for part in rest.components() {
        let found = conn
            .query_row(
                &format!("SELECT {DIR_COLUMNS} FROM dirs WHERE parent = ?1 AND name = ?2"),
                params![dir.id, part.as_os_str().as_encoded_bytes()],
                dir_from_row,
            )
            .optional()?;
        match found {
            Some(child) => dir = child,
            None => return Ok(None),
        }
    }
    Ok(Some(dir))
}

pub fn scan_info(conn: &Connection) -> Result<Option<ScanInfo>> {
    Ok(conn
        .query_row(
            "SELECT started_at, duration_ms, volume_total, volume_used, is_mount_root,
                    (SELECT COUNT(*) FROM dirs WHERE unreadable)
             FROM scans ORDER BY id DESC LIMIT 1",
            [],
            |row| {
                Ok(ScanInfo {
                    started_at: row.get::<_, i64>(0)? as u64,
                    duration_ms: row.get::<_, i64>(1)? as u64,
                    volume_total: row.get::<_, i64>(2)? as u64,
                    volume_used: row.get::<_, i64>(3)? as u64,
                    is_mount_root: row.get(4)?,
                    unreadable_dirs: row.get::<_, i64>(5)? as u64,
                })
            },
        )
        .optional()?)
}

/// The scan to compare the latest one with: the newest earlier scan that
/// started at or before `cutoff` (unix seconds), or the oldest scan when
/// none is that old. Without a cutoff, the scan before the latest. `None`
/// when there has only been one scan.
pub fn baseline(conn: &Connection, cutoff: Option<u64>) -> Result<Option<Baseline>> {
    let cutoff = cutoff.map_or(i64::MAX, |c| c as i64);
    Ok(conn
        .query_row(
            "SELECT id, started_at FROM scans WHERE id < (SELECT MAX(id) FROM scans)
             ORDER BY started_at <= ?1 DESC,
                      CASE WHEN started_at <= ?1 THEN id ELSE -id END DESC
             LIMIT 1",
            [cutoff],
            |row| Ok(Baseline { scan: row.get(0)?, started_at: row.get::<_, i64>(1)? as u64 }),
        )
        .optional()?)
}

/// Bytes `dir` gained (negative: lost) over the scans after `since`.
pub fn growth(conn: &Connection, dir: i64, since: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(delta), 0) FROM changes WHERE dir = ?1 AND scan > ?2",
        [dir, since],
        |row| row.get(0),
    )?)
}

/// Subfolders of `parent` whose size changed after scan `since`, with the
/// change in bytes, biggest change first. Folders that no longer exist are
/// not listed; their loss shows in the parent's own change.
pub fn changed_children(conn: &Connection, parent: i64, since: i64) -> Result<Vec<(Dir, i64)>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT * FROM (
             SELECT {DIR_COLUMNS},
                    (SELECT COALESCE(SUM(delta), 0) FROM changes
                     WHERE dir = dirs.id AND scan > ?2) AS growth
             FROM dirs WHERE parent = ?1)
         WHERE growth != 0 ORDER BY ABS(growth) DESC, name"
    ))?;
    let rows = stmt.query_map([parent, since], |row| Ok((dir_from_row(row)?, row.get(5)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Every folder whose contents could not be listed.
pub fn unreadable(conn: &Connection) -> Result<Vec<PathBuf>> {
    let mut stmt = conn.prepare("SELECT id FROM dirs WHERE unreadable ORDER BY id")?;
    let ids: Vec<i64> = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    ids.into_iter().map(|id| path(conn, id)).collect()
}

pub(crate) fn path(conn: &Connection, dir: i64) -> Result<PathBuf> {
    let mut names = Vec::new();
    let mut next = Some(dir);
    while let Some(id) = next {
        let (name, parent): (Vec<u8>, Option<i64>) =
            conn.query_row("SELECT name, parent FROM dirs WHERE id = ?1", [id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        names.push(name);
        next = parent;
    }
    Ok(names.iter().rev().map(|name| OsStr::from_bytes(name)).collect())
}
