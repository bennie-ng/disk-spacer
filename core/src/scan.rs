//! Scans one volume, or one folder, into the index.
//!
//! Sizes are allocated bytes (what the files occupy on disk), not their
//! reported length, and follow `du -x`: symlinks are not followed, other
//! volumes are not entered, and a file with several hard links is counted
//! once, in the first folder it is met in (folders are read in name order).
//! Unlike `du`, APFS clones that still share all their data are counted
//! once too.
//!
//! Changes are found by comparing each scan with the one before. Nothing has
//! to be running while files change: the next scan picks up whatever
//! happened in between. On macOS a scan normally reads again only the
//! folders that the volume's FSEvents history says changed since the last
//! scan (see `update`), and walks the whole tree when that history cannot
//! be trusted.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Statement};

use crate::{index, volume, Result};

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
    /// False when the scan caught up from FSEvents instead of reading the
    /// whole tree.
    pub full_walk: bool,
}

/// `shared.kind` of a file with several hard links, keyed by inode.
pub(crate) const LINK: i64 = 0;
/// `shared.kind` of an APFS clone, keyed by clone id.
pub(crate) const CLONE: i64 = 1;

/// Scans `root`, updates the index and records how each folder's size
/// changed since the previous scan. Reads only what changed since the last
/// scan when it can, unless `full` is set. If the scan fails the previous
/// index is kept.
pub fn scan(root: &Path, conn: &mut Connection, full: bool) -> Result<ScanSummary> {
    let started = Instant::now();
    let started_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let root = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let meta = fs::symlink_metadata(&root)?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", root.display()).into());
    }
    // Before anything is read, so the next scan replays every change made
    // from here on, including those made while this one runs.
    #[cfg(target_os = "macos")]
    let (event_id, history_id) =
        (Some(crate::fsevents::current_id() as i64), crate::fsevents::history_id(meta.dev()));
    #[cfg(not(target_os = "macos"))]
    let (event_id, history_id) = (None::<i64>, None::<String>);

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
    // Every folder's total before this scan touched it (0 for a new one),
    // to record the changes against.
    tx.execute_batch(
        "DROP TABLE IF EXISTS temp.before;
         CREATE TEMP TABLE before (id INTEGER PRIMARY KEY, parent INTEGER, total_bytes INTEGER NOT NULL);
         CREATE TEMP TRIGGER dir_added AFTER INSERT ON main.dirs BEGIN
             INSERT OR IGNORE INTO before VALUES (new.id, new.parent, 0); END;
         CREATE TEMP TRIGGER dir_changed AFTER UPDATE ON main.dirs BEGIN
             INSERT OR IGNORE INTO before VALUES (old.id, old.parent, old.total_bytes); END;
         CREATE TEMP TRIGGER dir_removed AFTER DELETE ON main.dirs BEGIN
             INSERT OR IGNORE INTO before VALUES (old.id, old.parent, old.total_bytes); END;",
    )?;

    #[cfg(target_os = "macos")]
    let caught_up =
        !full && previous.is_some() && crate::update::catch_up(&tx, &root, &meta, started_at)?;
    #[cfg(not(target_os = "macos"))]
    let caught_up = {
        let _ = full;
        false
    };
    if !caught_up {
        tx.execute_batch("DELETE FROM dirs; DELETE FROM shared;")?;
        Walker::new(&tx, meta.dev(), false)?.walk(&root, root.as_os_str(), &meta, None)?;
    }

    let (scanned_bytes, dirs): (i64, i64) = tx.query_row(
        "SELECT (SELECT total_bytes FROM dirs WHERE parent IS NULL), (SELECT COUNT(*) FROM dirs)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let vol = volume::stats(&root)?;
    let duration = started.elapsed();
    tx.execute(
        "INSERT INTO scans (started_at, duration_ms, volume_total, volume_used, is_mount_root,
                            full_walk, fsevents_id, fsevents_uuid)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            started_at as i64,
            duration.as_millis() as i64,
            vol.total as i64,
            vol.used as i64,
            volume::is_mount_root(&root)?,
            !caught_up,
            event_id,
            history_id,
        ],
    )?;
    if previous.is_some() {
        // A folder that was not there before gained its whole size; one
        // that is gone gets no row, its loss shows in its parent.
        tx.execute(
            "INSERT INTO changes (dir, scan, delta)
             SELECT d.id, ?1, d.total_bytes - b.total_bytes
             FROM temp.before b JOIN dirs d ON d.id = b.id
             WHERE d.total_bytes != b.total_bytes",
            [tx.last_insert_rowid()],
        )?;
    }
    tx.execute_batch(
        "DROP TRIGGER temp.dir_added; DROP TRIGGER temp.dir_changed;
         DROP TRIGGER temp.dir_removed; DROP TABLE temp.before;",
    )?;
    tx.commit()?;

    let since_previous =
        previous.map(|(total, started_at)| (started_at as u64, scanned_bytes - total));
    Ok(ScanSummary {
        root,
        scanned_bytes: scanned_bytes as u64,
        dirs: dirs as u64,
        unreadable: index::unreadable(conn)?,
        duration,
        since_previous,
        full_walk: !caught_up,
    })
}

/// Reads folders into the index.
pub(crate) struct Walker<'a> {
    conn: &'a Connection,
    dev: u64,
    /// Hard links and clones already counted in this walk.
    seen: HashSet<(i64, i64)>,
    insert_dir: Statement<'a>,
    insert_shared: Statement<'a>,
    /// Set when catching up: a folder's old rows go before it is read again,
    /// and the rest below is kept for `update` to settle which folder
    /// counts each hard link and clone.
    catching_up: bool,
    /// Bytes of each folder read, not counting hard links and clones.
    pub(crate) plain: HashMap<i64, u64>,
    /// Hard-linked files met: inode to link count, birth time and bytes.
    pub(crate) links: HashMap<i64, (u64, Option<SystemTime>, u64)>,
    /// Clone ids met on the file they were first cloned from.
    pub(crate) clone_sources: HashSet<i64>,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(conn: &'a Connection, dev: u64, catching_up: bool) -> Result<Self> {
        Ok(Walker {
            conn,
            dev,
            seen: HashSet::new(),
            insert_dir: conn.prepare(
                "INSERT INTO dirs (id, parent, name, own_bytes, total_bytes, unreadable)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?,
            insert_shared: conn.prepare(
                "INSERT INTO shared (dir, name, kind, key, bytes, counted)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?,
            catching_up,
            plain: HashMap::new(),
            links: HashMap::new(),
            clone_sources: HashSet::new(),
        })
    }

    /// Indexes one folder and everything below it; returns its total bytes.
    pub(crate) fn walk(
        &mut self,
        path: &Path,
        name: &OsStr,
        meta: &Metadata,
        parent: Option<i64>,
    ) -> Result<u64> {
        // The inode number, so a folder is the same row in every scan even
        // if it is renamed or moved.
        let id = meta.ino() as i64;
        if self.catching_up {
            // Moved here from elsewhere in the tree: what the index held
            // for it is out of date.
            remove_tree(self.conn, id)?;
        }
        let mut plain = allocated(meta);
        let mut own = plain;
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
                let (file_plain, file_own) =
                    self.file(id, &entry.file_name(), &entry.path(), &meta)?;
                plain += file_plain;
                own += file_own;
            }
        }

        self.insert_dir.execute(params![
            id,
            parent,
            name.as_encoded_bytes(),
            own as i64,
            (own + below) as i64,
            unreadable,
        ])?;
        if self.catching_up {
            self.plain.insert(id, plain);
        }
        Ok(own + below)
    }

    /// Accounts for one file in folder `dir`: returns its bytes if it shares
    /// its data with no other file, and its bytes if this walk counts it in
    /// `dir`.
    pub(crate) fn file(
        &mut self,
        dir: i64,
        name: &OsStr,
        path: &Path,
        meta: &Metadata,
    ) -> Result<(u64, u64)> {
        let bytes = allocated(meta);
        let clone = if meta.is_file() && meta.blocks() > 0 { clone_id(path) } else { None };
        let key = match clone {
            Some(clone) => (CLONE, clone as i64),
            None if meta.nlink() > 1 => (LINK, meta.ino() as i64),
            None => return Ok((bytes, bytes)),
        };
        let first = self.seen.insert(key);
        self.insert_shared.execute(params![
            dir,
            name.as_encoded_bytes(),
            key.0,
            key.1,
            bytes as i64,
            first
        ])?;
        if self.catching_up {
            if key.0 == LINK {
                self.links.insert(key.1, (meta.nlink(), meta.created().ok(), bytes));
            } else if key.1 == meta.ino() as i64 {
                self.clone_sources.insert(key.1);
            }
        }
        Ok((0, if first { bytes } else { 0 }))
    }
}

/// Removes a folder and everything below it from the index.
pub(crate) fn remove_tree(conn: &Connection, id: i64) -> Result<()> {
    // UNION, not UNION ALL: while catching up, folders moved into one
    // another can briefly form a loop.
    const TREE: &str = "WITH RECURSIVE tree(id) AS (
                            SELECT ?1 UNION SELECT d.id FROM dirs d JOIN tree ON d.parent = tree.id)
                        SELECT id FROM tree";
    if conn.query_row("SELECT 1 FROM dirs WHERE id = ?1", [id], |_| Ok(())).optional()?.is_some() {
        conn.execute(&format!("DELETE FROM shared WHERE dir IN ({TREE})"), [id])?;
        conn.execute(&format!("DELETE FROM dirs WHERE id IN ({TREE})"), [id])?;
    }
    Ok(())
}

pub(crate) fn allocated(meta: &Metadata) -> u64 {
    // st_blocks is in 512-byte units whatever the filesystem's block size.
    meta.blocks() * 512
}

/// Identifies the data of a file that may share it with clones; files with
/// the same id share all of it. `None` for a file that was never cloned.
/// The id is the inode of the file the first clone was made from.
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
