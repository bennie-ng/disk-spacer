//! Catches the index up with the disk from the volume's FSEvents history,
//! reading again only the folders that changed since the last scan.
//!
//! The history names files and folders, as they were named at the time,
//! with their inode numbers. Each one's parent folder is read again
//! (entries only, not subfolders), and so is each folder named itself. A
//! folder that is new to the index, or that was renamed or moved, is read
//! with everything below it: changes made inside it before it moved are
//! recorded under paths that no longer lead anywhere. A folder that is no
//! longer listed anywhere it was looked for is dropped with what is below.
//!
//! Hard links and clones are counted once, in the folder holding the first
//! copy in name order, exactly as a full walk counts them. The `shared`
//! table lists every copy, so whenever one is added, removed or moved, the
//! folder that counts it is worked out again from all of them. A copy met
//! for the first time may have others the history did not name: a clone's
//! original is found by its inode (the clone id), and the folder of a hard
//! link's original is named in the history when the link is added. If a
//! file older than the last scan still has links nowhere in the index, it
//! falls back to a full walk.
//!
//! FSEvents reports a write to a file only when the file is closed, so a
//! file still open and growing (a database, a log, a disk image in use) is
//! missed until it is closed. When that, or anything else, moves the
//! volume's used space away from the index by more than `MAX_DRIFT` since
//! the last full walk, it walks the whole volume instead. (Only for a whole
//! volume; a scan of one folder in it has no such check.)
//!
//! Anything that makes the history doubtful also falls back to a full walk:
//! no history, a different history (`fsevents::history_id`), logs dropped
//! since the last scan, wrapped event ids, events that had to be coalesced
//! (`MUST_SCAN_SUB_DIRS` on the root), a replay on course to take more
//! than half a full walk, the index not fitting together afterwards, or a
//! week since the last full walk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};

use crate::fsevents::{
    self, EVENT_IDS_WRAPPED, HISTORY_DONE, ITEM_IS_DIR, ITEM_RENAMED, MUST_SCAN_SUB_DIRS,
    ROOT_CHANGED,
};
use crate::scan::{allocated, list, remove_tree, Walker, LINK};
use crate::{index, Result};

/// A full walk at least this often, whatever the history says.
// ponytail: a backstop for what the history cannot show: Full Disk Access
// taken away (folders read before stay as they were, rather than turning
// unreadable) and anything this code gets wrong. Make it a setting if a
// week turns out wrong.
const FULL_WALK_EVERY: u64 = 7 * 86_400;

/// How far the space used on the volume but not seen by the scan may move
/// from what it was at the last full walk, in bytes.
// ponytail: a guess from this Mac, where it moved by about 20 MB in ten
// minutes. Local snapshots coming and going move it too and cost a full
// walk each time; tune it with data from more Macs. Growth below it in
// files held open stays unseen until they close or the weekly full walk;
// listing this user's open files (libproc) and reading their folders
// again would close most of that gap.
const MAX_DRIFT: i64 = 1_000_000_000;

/// Brings the index up to date from FSEvents inside the caller's
/// transaction. Returns false, with the index untouched, when the caller
/// has to walk the whole tree instead.
pub(crate) fn catch_up(conn: &Connection, root: &Path, meta: &Metadata, now: u64) -> Result<bool> {
    let last: Option<(Option<i64>, Option<String>, i64, i64)> = conn
        .query_row(
            "SELECT fsevents_id, fsevents_uuid, started_at, duration_ms FROM scans ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((Some(since), Some(history_id), last_started, last_ms)) = last else {
        return Ok(false);
    };
    let last_full: Option<(i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT id, started_at, duration_ms, volume_used FROM scans WHERE full_walk ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((full_id, full_started, full_ms, full_used)) = last_full else { return Ok(false) };
    let (root_id, root_total): (i64, i64) =
        conn.query_row("SELECT id, total_bytes FROM dirs WHERE parent IS NULL", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    // The space the last full walk could not see: used minus its total.
    let unseen_then = full_used - root_total
        + conn.query_row(
            "SELECT COALESCE(SUM(delta), 0) FROM changes WHERE dir = ?1 AND scan > ?2",
            [root_id, full_id],
            |row| row.get::<_, i64>(0),
        )?;
    let dev = meta.dev();
    if root_id != meta.ino() as i64
        || now.saturating_sub(full_started as u64) > FULL_WALK_EVERY
        || fsevents::history_id(dev).as_deref() != Some(history_id.as_str())
        || !fsevents::reaches_back_to(dev, last_started as u64)
    {
        return Ok(false);
    }

    // ponytail: fseventsd replays history at a fixed pace, two minutes for
    // a day of this Mac's, whatever changed in it, so after a long gap a
    // full walk is quicker. The replay gives up within seconds once its
    // pace says it will need more than half a full walk; an app that keeps
    // a live stream open between scans would not need to replay at all.
    let budget = Duration::from_millis(full_ms as u64 / 2).max(Duration::from_secs(10));
    let mut named = Named::default();
    if !fsevents::history(root, since as u64, budget, |event| named.add(event)) {
        return Ok(false);
    }

    conn.execute_batch(
        "SAVEPOINT catch_up;
         CREATE TEMP TABLE affected (
             kind INTEGER, key INTEGER,
             existed INTEGER NOT NULL,  -- listed in `shared` before this scan
             checked INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (kind, key));
         CREATE TEMP TRIGGER shared_removed AFTER DELETE ON main.shared BEGIN
             INSERT OR IGNORE INTO affected (kind, key, existed) VALUES (old.kind, old.key, 1); END;
         CREATE TEMP TRIGGER shared_added AFTER INSERT ON main.shared BEGIN
             INSERT OR IGNORE INTO affected (kind, key, existed) VALUES (new.kind, new.key,
                 (SELECT COUNT(*) FROM shared WHERE kind = new.kind AND key = new.key) > 1); END;",
    )?;
    let last_ended = last_started as u64 + (last_ms as u64).div_ceil(1000) + 1;
    let caught_up = CatchUp::new(conn, root, meta)?.run(named, last_ended).and_then(|done| {
        // Only for a whole volume: for a folder in it, the rest of the
        // volume moves the figure too.
        if !done || !crate::volume::is_mount_root(root)? {
            return Ok(done);
        }
        let total: i64 =
            conn.query_row("SELECT total_bytes FROM dirs WHERE id = ?1", [root_id], |row| {
                row.get(0)
            })?;
        let unseen_now = crate::volume::stats(root)?.used as i64 - total;
        Ok((unseen_now - unseen_then).abs() <= MAX_DRIFT)
    });
    conn.execute_batch(match caught_up {
        Ok(true) => {
            "DROP TRIGGER temp.shared_removed; DROP TRIGGER temp.shared_added;
                     DROP TABLE temp.affected; RELEASE catch_up;"
        }
        _ => {
            "ROLLBACK TO catch_up; RELEASE catch_up;
              DROP TRIGGER IF EXISTS temp.shared_removed; DROP TRIGGER IF EXISTS temp.shared_added;
              DROP TABLE IF EXISTS temp.affected;"
        }
    })?;
    caught_up
}

/// What the history names, folded as the events arrive: a day of them
/// held one by one would take hundreds of megabytes.
#[derive(Default)]
struct Named {
    /// Folders to read again, entries only, as named then.
    paths: HashSet<PathBuf>,
    /// Folders named by inode, and whether they were renamed or moved.
    dirs: HashMap<i64, bool>,
    /// Folders whose events were coalesced, to read with all below them.
    deep_paths: Vec<PathBuf>,
    /// Something the history cannot be trusted after.
    doubtful: bool,
}

impl Named {
    fn add(&mut self, event: fsevents::Event) {
        if event.flags & HISTORY_DONE != 0 {
            return;
        }
        if event.flags & (EVENT_IDS_WRAPPED | ROOT_CHANGED) != 0
            || event.path.as_os_str().is_empty()
        {
            self.doubtful = true;
            return;
        }
        if event.flags & MUST_SCAN_SUB_DIRS != 0 {
            self.deep_paths.push(event.path);
            return;
        }
        if let Some(parent) = event.path.parent() {
            if !self.paths.contains(parent) {
                self.paths.insert(parent.to_path_buf());
            }
        }
        if event.flags & ITEM_IS_DIR != 0 || event.inode.is_none() {
            match event.inode {
                Some(inode) => {
                    *self.dirs.entry(inode as i64).or_default() |= event.flags & ITEM_RENAMED != 0
                }
                None => {
                    self.paths.insert(event.path);
                }
            }
        }
    }
}

struct CatchUp<'a> {
    conn: &'a Connection,
    root_id: i64,
    dev: u64,
    fsid: libc::fsid_t,
    walker: Walker<'a>,
    /// Folders to read again, entries only.
    queue: VecDeque<(i64, PathBuf)>,
    /// Folders gone from where they were listed, and that parent.
    orphans: Vec<(i64, i64)>,
}

impl<'a> CatchUp<'a> {
    fn new(conn: &'a Connection, root: &Path, meta: &Metadata) -> Result<Self> {
        let c_root = std::ffi::CString::new(root.as_os_str().as_bytes())?;
        let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: c_root is NUL-terminated and fs is writable.
        if unsafe { libc::statfs(c_root.as_ptr(), fs.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(CatchUp {
            conn,
            root_id: meta.ino() as i64,
            dev: meta.dev(),
            // SAFETY: statfs returned 0, so it filled the struct.
            fsid: unsafe { fs.assume_init().f_fsid },
            walker: Walker::new(conn, meta.dev(), true)?,
            queue: VecDeque::new(),
            orphans: Vec::new(),
        })
    }

    fn run(mut self, named: Named, last_ended: u64) -> Result<bool> {
        let Named { paths, dirs, deep_paths, doubtful } = named;
        if doubtful {
            return Ok(false);
        }
        for path in deep_paths {
            match self.resolve(&path)? {
                Some((id, _)) if id == self.root_id => return Ok(false),
                Some((id, path)) => self.deep(id, &path)?,
                None => {}
            }
        }
        for (id, renamed) in dirs {
            if !self.known(id)? {
                continue;
            }
            if renamed && id == self.root_id {
                return Ok(false);
            }
            match self.locate(id as u64) {
                Some(path) if renamed => self.deep(id, &path)?,
                Some(path) => self.queue.push_back((id, path)),
                None => {}
            }
        }
        let mut paths: Vec<_> = paths.into_iter().collect();
        paths.sort_by_key(|p| p.components().count());
        for path in paths {
            if let Some(found) = self.resolve(&path)? {
                self.queue.push_back(found);
            }
        }
        // Folders that could not be read last time and now can, after Full
        // Disk Access was given for instance: nothing on disk changed, so
        // the history does not name them.
        // ponytail: asking costs about 5 ms a folder (the 731 that privacy
        // protection keeps from this Mac's terminal take 4 seconds), so a
        // spread of at most 32 is asked first, and all only if one of them
        // opened. A grant that opens only a few folders, none of them in
        // the sample, waits for the weekly full walk.
        let unreadable: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM dirs WHERE unreadable ORDER BY id")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let conn = self.conn;
        let opens = |id: i64| -> Result<Option<PathBuf>> {
            let path = index::path(conn, id)?;
            Ok(list(&path).is_ok().then_some(path))
        };
        // The folders macOS asks about one at a time (Desktop, Documents,
        // Downloads) sit directly in the home folder, and an answer opens
        // only that one, so those are always asked.
        let home = std::env::var_os("HOME").and_then(|home| fs::metadata(home).ok());
        let in_home: Vec<i64> = conn
            .prepare("SELECT id FROM dirs WHERE unreadable AND parent = ?1")?
            .query_map([home.map_or(0, |meta| meta.ino() as i64)], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let spread = unreadable.iter().step_by(unreadable.len().div_ceil(32).max(1));
        let mut any_opens = false;
        for &id in in_home.iter().chain(spread) {
            if opens(id)?.is_some() {
                any_opens = true;
                break;
            }
        }
        if any_opens {
            for &id in &unreadable {
                if let Some(path) = opens(id)? {
                    self.queue.push_back((id, path));
                }
            }
        }

        loop {
            while let Some((id, path)) = self.queue.pop_front() {
                self.rescan(id, &path)?;
            }
            if !self.check_new_copies(last_ended)? {
                return Ok(false);
            }
            if self.queue.is_empty() {
                break;
            }
        }
        for (id, parent) in std::mem::take(&mut self.orphans) {
            let still_there: Option<Option<i64>> = self
                .conn
                .query_row("SELECT parent FROM dirs WHERE id = ?1", [id], |row| row.get(0))
                .optional()?;
            if still_there == Some(Some(parent)) {
                remove_tree(self.conn, id)?;
            }
        }
        self.settle()
    }

    /// Reads a folder's entries again. Subfolders it did not have before,
    /// or had under another name, are read in full.
    fn rescan(&mut self, id: i64, path: &Path) -> Result<()> {
        if self.walker.plain.contains_key(&id) || !self.known(id)? {
            return Ok(());
        }
        let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
        if meta.ino() as i64 != id || !meta.is_dir() {
            return Ok(());
        }
        self.conn.execute("DELETE FROM shared WHERE dir = ?1", [id])?;
        let mut plain = allocated(&meta);
        let mut present = HashSet::new();
        let listing = list(path);
        let unreadable = listing.is_err();
        for entry in listing.into_iter().flatten().filter_map(|e| e.ok()) {
            let Ok(meta) = entry.metadata() else { continue };
            let name = entry.file_name();
            if !meta.is_dir() {
                plain += self.walker.file(id, &name, &entry.path(), &meta)?.0;
                continue;
            }
            if meta.dev() != self.dev {
                continue;
            }
            let child = meta.ino() as i64;
            present.insert(child);
            let row: Option<(Option<i64>, Vec<u8>)> = self
                .conn
                .query_row("SELECT parent, name FROM dirs WHERE id = ?1", [child], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            if row != Some((Some(id), name.as_bytes().to_vec())) {
                self.walker.walk(&entry.path(), &name, &meta, Some(id))?;
            }
        }
        let children: Vec<i64> = self
            .conn
            .prepare("SELECT id FROM dirs WHERE parent = ?1")?
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        self.orphans.extend(children.into_iter().filter(|c| !present.contains(c)).map(|c| (c, id)));
        self.conn
            .execute("UPDATE dirs SET unreadable = ?2 WHERE id = ?1", params![id, unreadable])?;
        self.walker.plain.insert(id, plain);
        Ok(())
    }

    /// Reads a known folder and everything below it again.
    fn deep(&mut self, id: i64, path: &Path) -> Result<()> {
        let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
        let Some(name) = path.file_name() else { return Ok(()) };
        if meta.ino() as i64 != id || !meta.is_dir() {
            return Ok(());
        }
        // Its parent on disk if that is indexed; otherwise (a folder that
        // is new, or /Users spelled through its firmlink) its parent in the
        // index, which a read of the right parent corrects.
        let parent = match path.parent().map(fs::symlink_metadata) {
            Some(Ok(parent)) if parent.dev() == self.dev && self.known(parent.ino() as i64)? => {
                Some(parent.ino() as i64)
            }
            _ => self
                .conn
                .query_row("SELECT parent FROM dirs WHERE id = ?1", [id], |row| row.get(0))?,
        };
        self.walker.walk(path, name, &meta, parent)?;
        Ok(())
    }

    /// A hard link or clone met for the first time can have copies in
    /// folders the history did not name. Returns false if they cannot be
    /// found; queues their folders if they can.
    fn check_new_copies(&mut self, last_ended: u64) -> Result<bool> {
        let fresh: Vec<(i64, i64, i64)> = self
            .conn
            .prepare(
                "SELECT a.kind, a.key, COUNT(*) FROM temp.affected a
                 JOIN shared s ON s.kind = a.kind AND s.key = a.key
                 WHERE NOT a.existed AND NOT a.checked GROUP BY a.kind, a.key",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        self.conn.execute("UPDATE temp.affected SET checked = 1 WHERE NOT existed", [])?;
        for (kind, key, copies) in fresh {
            if kind == LINK {
                let Some(&(links, born, _)) = self.walker.links.get(&key) else { continue };
                let born_since = born
                    .and_then(|b| b.duration_since(UNIX_EPOCH).ok())
                    .is_some_and(|b| b.as_secs() > last_ended);
                // Links missing from the index are in folders this scan
                // cannot read, outside the tree, or, for a file older than
                // the last scan, in a folder that still counts it in full.
                if (copies as u64) < links && !born_since {
                    return Ok(false);
                }
            } else if !self.walker.clone_sources.contains(&key) {
                // The clone id is the inode of the file first cloned. A
                // whole cloned folder names only its top in the history, so
                // the original's folder may need reading too.
                let found = self.locate(key as u64).and_then(|p| p.parent().map(Path::to_path_buf));
                if let Some(folder) = found {
                    if let Some(found) = self.resolve(&folder)? {
                        self.queue.push_back(found);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Works out again which folder counts each hard link and clone whose
    /// copies changed, then the own and total bytes of every folder
    /// affected. Returns false if the index no longer fits together.
    fn settle(self) -> Result<bool> {
        let keys: Vec<(i64, i64)> = self
            .conn
            .prepare("SELECT kind, key FROM temp.affected")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut copies = self
            .conn
            .prepare("SELECT dir, name, bytes, counted FROM shared WHERE kind = ?1 AND key = ?2")?;
        let mut update = self
            .conn
            .prepare("UPDATE shared SET bytes = ?3, counted = ?4 WHERE dir = ?1 AND name = ?2")?;
        let mut names = HashMap::new();
        let mut delta = HashMap::<i64, i64>::new();
        for (kind, key) in keys {
            let rows: Vec<(i64, Vec<u8>, i64, bool)> = copies
                .query_map([kind, key], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            // The first in name order, as a full walk would meet them.
            let mut first: Option<(Vec<Vec<u8>>, usize)> = None;
            for (i, (dir, name, ..)) in rows.iter().enumerate() {
                let Some(mut order) = self.names_below_root(*dir, &mut names)? else {
                    return Ok(false);
                };
                order.push(name.clone());
                if first.as_ref().is_none_or(|(best, _)| order < *best) {
                    first = Some((order, i));
                }
            }
            // All links of a file share its size, which may have changed
            // through a link in a folder not read again.
            let size =
                if kind == LINK { self.walker.links.get(&key).map(|l| l.2 as i64) } else { None };
            for (i, (dir, name, bytes, counted)) in rows.iter().enumerate() {
                let (new_bytes, new_counted) =
                    (size.unwrap_or(*bytes), first.as_ref().map(|f| f.1) == Some(i));
                if (new_bytes, new_counted) != (*bytes, *counted) {
                    update.execute(params![dir, name, new_bytes, new_counted])?;
                    if !self.walker.plain.contains_key(dir) {
                        *delta.entry(*dir).or_default() +=
                            new_counted as i64 * new_bytes - *counted as i64 * bytes;
                    }
                }
            }
        }

        let mut own = self.conn.prepare(
            "UPDATE dirs SET own_bytes = ?2 +
                 (SELECT COALESCE(SUM(bytes), 0) FROM shared WHERE dir = ?1 AND counted)
             WHERE id = ?1",
        )?;
        for (id, plain) in &self.walker.plain {
            own.execute(params![id, *plain as i64])?;
        }
        for (id, change) in &delta {
            self.conn.execute(
                "UPDATE dirs SET own_bytes = own_bytes + ?2 WHERE id = ?1",
                [id, change],
            )?;
        }

        // Totals, deepest folder first, for every folder touched, every
        // folder that lost one and all their ancestors.
        let mut touched: HashSet<i64> =
            self.walker.plain.keys().chain(delta.keys()).copied().collect();
        let mut before = self.conn.prepare("SELECT id, parent FROM temp.before")?;
        for row in before
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)))?
        {
            let (id, parent) = row?;
            touched.insert(id);
            touched.extend(parent);
        }
        let mut depth = HashMap::<i64, usize>::new();
        for id in touched {
            let mut chain = Vec::new();
            let mut next = Some(id);
            let mut top = 0;
            while let Some(at) = next {
                if let Some(d) = depth.get(&at) {
                    top = d + 1;
                    break;
                }
                let parent: Option<Option<i64>> = self
                    .conn
                    .query_row("SELECT parent FROM dirs WHERE id = ?1", [at], |row| row.get(0))
                    .optional()?;
                match parent {
                    Some(parent) => next = parent,
                    // Gone from the index: fine for the folder itself, not
                    // for an ancestor of one still there.
                    None if chain.is_empty() => break,
                    None => return Ok(false),
                }
                chain.push(at);
                if chain.len() > 10_000 {
                    return Ok(false);
                }
            }
            for (i, at) in chain.iter().rev().enumerate() {
                depth.insert(*at, top + i);
            }
        }
        let mut order: Vec<_> = depth.into_iter().collect();
        order.sort_by_key(|&(_, d)| std::cmp::Reverse(d));
        let mut total = self.conn.prepare(
            "UPDATE dirs SET total_bytes = own_bytes +
                 (SELECT COALESCE(SUM(total_bytes), 0) FROM dirs c WHERE c.parent = ?1)
             WHERE id = ?1",
        )?;
        for (id, _) in order {
            total.execute([id])?;
        }
        Ok(true)
    }

    /// Names from below the root down to `dir`, or `None` if `dir` does not
    /// lead up to the root.
    fn names_below_root(
        &self,
        dir: i64,
        cache: &mut HashMap<i64, Vec<Vec<u8>>>,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let mut chain = Vec::new();
        let mut at = dir;
        let mut names = loop {
            if let Some(names) = cache.get(&at) {
                break names.clone();
            }
            let row: Option<(Option<i64>, Vec<u8>)> = self
                .conn
                .query_row("SELECT parent, name FROM dirs WHERE id = ?1", [at], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            match row {
                None => return Ok(None),
                Some((None, _)) => break Vec::new(),
                Some((Some(parent), name)) => {
                    chain.push((at, name));
                    at = parent;
                }
            }
            if chain.len() > 10_000 {
                return Ok(None);
            }
        };
        for (id, name) in chain.into_iter().rev() {
            names.push(name);
            cache.insert(id, names.clone());
        }
        Ok(Some(names))
    }

    /// The nearest folder at or above `path` that is in the index.
    fn resolve(&self, path: &Path) -> Result<Option<(i64, PathBuf)>> {
        let mut path: PathBuf = path.components().collect();
        loop {
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.is_dir() && meta.dev() == self.dev && self.known(meta.ino() as i64)? {
                    return Ok(Some((meta.ino() as i64, path)));
                }
            }
            if !path.pop() {
                return Ok(None);
            }
        }
    }

    /// Where the file or folder with this inode is now, if it still exists
    /// on this volume. Reliable for folders and files with one link.
    fn locate(&self, inode: u64) -> Option<PathBuf> {
        extern "C" {
            fn fsgetpath(
                buf: *mut libc::c_char,
                size: usize,
                fsid: *mut libc::fsid_t,
                id: u64,
            ) -> isize;
        }
        let mut buf = vec![0u8; libc::PATH_MAX as usize * 4];
        let mut fsid = self.fsid;
        // SAFETY: buf is writable for its length and fsid is a valid fsid_t.
        let len = unsafe { fsgetpath(buf.as_mut_ptr().cast(), buf.len(), &mut fsid, inode) };
        if len <= 0 {
            return None;
        }
        buf.truncate(buf.iter().position(|&b| b == 0).unwrap_or(len as usize));
        let path = PathBuf::from(OsStr::from_bytes(&buf));
        let meta = fs::symlink_metadata(&path).ok()?;
        (meta.ino() == inode && meta.dev() == self.dev).then_some(path)
    }

    fn known(&self, id: i64) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM dirs WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }
}
