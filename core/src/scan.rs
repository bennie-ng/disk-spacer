//! Full scan of one volume into the index.
//!
//! Sizes are allocated bytes (what the files occupy on disk), not their
//! reported length, and follow `du -x`: symlinks are not followed, other
//! volumes are not entered, and a file with several hard links is counted
//! once, in the first folder it is met in (folders are read in name order).

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, Statement};

use crate::{volume, Result};

pub struct ScanSummary {
    pub root: PathBuf,
    pub scanned_bytes: u64,
    pub dirs: u64,
    /// Folders whose contents could not be listed, so they are missing
    /// from `scanned_bytes`.
    pub unreadable: Vec<PathBuf>,
    pub duration: Duration,
}

/// Scans `root` and replaces the index with the result. If the scan fails
/// the previous index is kept.
pub fn scan(root: &Path, conn: &mut Connection) -> Result<ScanSummary> {
    let started = Instant::now();
    let started_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let meta = fs::symlink_metadata(&root)?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", root.display()).into());
    }

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM dirs", [])?;
    let (scanned_bytes, dirs, unreadable) = {
        let mut walker = Walker {
            dev: meta.dev(),
            seen_links: HashSet::new(),
            next_id: 1,
            unreadable: Vec::new(),
            insert: tx.prepare(
                "INSERT INTO dirs (id, parent, name, own_bytes, total_bytes, unreadable)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?,
        };
        let bytes = walker.walk(&root, root.as_os_str(), &meta, None)?;
        (bytes, (walker.next_id - 1) as u64, walker.unreadable)
    };

    let vol = volume::stats(&root)?;
    let duration = started.elapsed();
    tx.execute("DELETE FROM scan", [])?;
    tx.execute(
        "INSERT INTO scan (started_at, duration_ms, volume_total, volume_free, is_mount_root)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            started_at as i64,
            duration.as_millis() as i64,
            vol.total as i64,
            vol.free as i64,
            volume::is_mount_root(&root)?,
        ],
    )?;
    tx.commit()?;

    Ok(ScanSummary { root, scanned_bytes, dirs, unreadable, duration })
}

struct Walker<'a> {
    dev: u64,
    /// Inodes of multi-link files already counted.
    seen_links: HashSet<u64>,
    next_id: i64,
    unreadable: Vec<PathBuf>,
    insert: Statement<'a>,
}

impl Walker<'_> {
    /// Indexes one folder and everything below it; returns its total bytes.
    fn walk(
        &mut self,
        path: &Path,
        name: &OsStr,
        meta: &Metadata,
        parent: Option<i64>,
    ) -> Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let mut own = allocated(meta);
        let mut below = 0;

        let listing = fs::read_dir(path);
        let unreadable = listing.is_err();
        if let Ok(listing) = listing {
            // An entry that fails here vanished mid-scan; nothing to count.
            let mut entries: Vec<_> = listing.filter_map(|e| e.ok()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    if meta.dev() == self.dev {
                        below += self.walk(&entry.path(), &entry.file_name(), &meta, Some(id))?;
                    }
                } else if meta.nlink() == 1 || self.seen_links.insert(meta.ino()) {
                    own += allocated(&meta);
                }
            }
        } else {
            self.unreadable.push(path.to_path_buf());
        }

        self.insert.execute(params![
            id,
            parent,
            name.as_encoded_bytes(),
            own as i64,
            (own + below) as i64,
            unreadable,
        ])?;
        Ok(own + below)
    }
}

fn allocated(meta: &Metadata) -> u64 {
    // st_blocks is in 512-byte units whatever the filesystem's block size.
    meta.blocks() * 512
}
