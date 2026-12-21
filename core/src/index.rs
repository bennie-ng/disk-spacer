//! The on-disk index: one row per folder, none per file.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::Result;

pub fn open(db: &Path) -> Result<Connection> {
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let conn = Connection::open(db)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dirs (
             id          INTEGER PRIMARY KEY,
             parent      INTEGER,           -- NULL for the scan root
             name        BLOB NOT NULL,     -- full path for the scan root
             own_bytes   INTEGER NOT NULL,  -- the folder itself + its files
             total_bytes INTEGER NOT NULL,  -- own_bytes + all subfolders
             unreadable  INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS dirs_parent ON dirs (parent);
         CREATE TABLE IF NOT EXISTS scan (
             started_at    INTEGER NOT NULL,  -- unix seconds
             duration_ms   INTEGER NOT NULL,
             volume_total  INTEGER NOT NULL,
             volume_used   INTEGER NOT NULL,
             is_mount_root INTEGER NOT NULL
         );",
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

pub struct ScanInfo {
    pub started_at: u64,
    pub duration_ms: u64,
    pub volume_total: u64,
    pub volume_used: u64,
    pub is_mount_root: bool,
    pub unreadable_dirs: u64,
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

/// The scan root, or `None` if nothing has been scanned yet.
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
             FROM scan",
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
