//! Full scan of one volume into the index.
//!
//! Sizes are allocated bytes (what the files occupy on disk), not their
//! reported length, and follow `du -x`: symlinks are not followed, other
//! volumes are not entered, and a file with several hard links is counted
//! once, in the first folder it is met in (folders are read in name order).
//! Unlike `du`, APFS clones that still share all their data are counted
//! once too.
//!
//! Changes are found by comparing each scan with the one before, not by
//! watching the disk. Nothing has to be running while files change: the
//! next scan picks up whatever happened in between.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Statement};

use crate::{volume, Result};

pub struct ScanSummary {
    pub root: PathBuf,
    pub scanned_bytes: u64,
    pub dirs: u64,
    /// Folders whose contents could not be listed, so they are missing
    /// from `scanned_bytes`.
    pub unreadable: Vec<PathBuf>,
    pub duration: Duration,
    /// When the previous scan of this folder started (unix seconds) and the
    /// bytes gained since. `None` on the first scan of a folder.
    pub since_previous: Option<(u64, i64)>,
}

/// Scans `root`, replaces the index with the result and records how each
/// folder's size changed since the previous scan. If the scan fails the
/// previous index is kept.
// ponytail: every scan reads the whole tree, about four minutes for a
// million folders. Replay FSEvents history since the last scan and rescan
// only the folders it names if that wait matters.
pub fn scan(root: &Path, conn: &mut Connection) -> Result<ScanSummary> {
    let started = Instant::now();
    let started_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let meta = fs::symlink_metadata(&root)?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", root.display()).into());
    }

    let tx = conn.transaction()?;
    let previous: Option<(Vec<u8>, i64, i64)> = tx
        .query_row(
            "SELECT name, total_bytes, COALESCE((SELECT MAX(started_at) FROM scans), 0)
             FROM dirs WHERE parent IS NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let previous = previous
        .filter(|(name, ..)| name == root.as_os_str().as_encoded_bytes())
        .map(|(_, total, started_at)| (total, started_at));
    if previous.is_none() {
        // A different folder: the history kept so far says nothing about it.
        tx.execute_batch("DELETE FROM changes; DELETE FROM scans;")?;
    }
    tx.execute_batch(
        "DROP TABLE IF EXISTS temp.before;
         CREATE TEMP TABLE before (id INTEGER PRIMARY KEY, total_bytes INTEGER NOT NULL);
         INSERT INTO before SELECT id, total_bytes FROM dirs;
         DELETE FROM dirs;",
    )?;

    let (scanned_bytes, dirs, unreadable) = {
        let mut walker = Walker {
            dev: meta.dev(),
            seen_links: HashSet::new(),
            seen_clones: HashSet::new(),
            dirs: 0,
            unreadable: Vec::new(),
            insert: tx.prepare(
                "INSERT INTO dirs (id, parent, name, own_bytes, total_bytes, unreadable)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?,
        };
        let bytes = walker.walk(&root, root.as_os_str(), &meta, None)?;
        (bytes, walker.dirs, walker.unreadable)
    };

    let vol = volume::stats(&root)?;
    let duration = started.elapsed();
    tx.execute(
        "INSERT INTO scans (started_at, duration_ms, volume_total, volume_used, is_mount_root)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            started_at as i64,
            duration.as_millis() as i64,
            vol.total as i64,
            vol.used as i64,
            volume::is_mount_root(&root)?,
        ],
    )?;
    if previous.is_some() {
        // A folder that was not there before gained its whole size.
        tx.execute(
            "INSERT INTO changes (dir, scan, delta)
             SELECT d.id, ?1, d.total_bytes - COALESCE(b.total_bytes, 0)
             FROM dirs d LEFT JOIN temp.before b ON b.id = d.id
             WHERE d.total_bytes != COALESCE(b.total_bytes, 0)",
            [tx.last_insert_rowid()],
        )?;
    }
    tx.execute_batch("DROP TABLE temp.before")?;
    tx.commit()?;

    let since_previous =
        previous.map(|(total, started_at)| (started_at as u64, scanned_bytes as i64 - total));
    Ok(ScanSummary { root, scanned_bytes, dirs, unreadable, duration, since_previous })
}

struct Walker<'a> {
    dev: u64,
    /// Inodes of multi-link files already counted.
    seen_links: HashSet<u64>,
    /// Data of cloned files already counted.
    seen_clones: HashSet<u64>,
    dirs: u64,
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
        // The inode number, so a folder is the same row in every scan even
        // if it is renamed or moved.
        let id = meta.ino() as i64;
        self.dirs += 1;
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
                    continue;
                }
                let counted_already = (meta.nlink() > 1 && !self.seen_links.insert(meta.ino()))
                    || (meta.is_file()
                        && meta.blocks() > 0
                        && clone_id(&entry.path()).is_some_and(|id| !self.seen_clones.insert(id)));
                if !counted_already {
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

/// Identifies the data of a file that may share it with clones; files with
/// the same id share all of it. `None` for a file that was never cloned.
// ponytail: a clone that has since been modified gets an id of its own, so
// it is counted in full although it still shares its unmodified blocks.
// This also costs one more system call per file; getattrlistbulk would
// fetch it together with the sizes for a whole folder at a time.
#[cfg(target_os = "macos")]
fn clone_id(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    const EF_MAY_SHARE_BLOCKS: u64 = 1;
    #[repr(C, packed)]
    struct Reply {
        length: u32,
        clone_id: u64,
        flags: u64,
    }
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: attrlist is plain integers, for which all-zero is valid.
    let mut request: libc::attrlist = unsafe { std::mem::zeroed() };
    request.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    request.forkattr = libc::ATTR_CMNEXT_CLONEID | libc::ATTR_CMNEXT_EXT_FLAGS;
    let mut reply = Reply { length: 0, clone_id: 0, flags: 0 };
    // SAFETY: c_path is NUL-terminated, and reply is writable and as large
    // as the size passed.
    let status = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&mut request as *mut libc::attrlist).cast(),
            (&mut reply as *mut Reply).cast(),
            std::mem::size_of::<Reply>(),
            libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
        )
    };
    (status == 0 && reply.flags & EF_MAY_SHARE_BLOCKS != 0).then_some(reply.clone_id)
}

#[cfg(not(target_os = "macos"))]
fn clone_id(_path: &Path) -> Option<u64> {
    None
}
