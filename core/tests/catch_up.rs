//! Checks that catching up from FSEvents leaves the same index a full walk
//! would, and records the same changes.
#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use disk_spacer_core::{fsevents, index, scan};
use rusqlite::Connection;
use tempfile::TempDir;

type Row = (Option<i64>, Vec<u8>, i64, i64, bool);

fn ino(path: &Path) -> i64 {
    fs::metadata(path).unwrap().ino() as i64
}

fn write(path: &Path, bytes: usize) {
    File::create(path).unwrap().write_all(&vec![7u8; bytes]).unwrap();
}

fn append(path: &Path, bytes: usize) {
    OpenOptions::new().append(true).open(path).unwrap().write_all(&vec![9u8; bytes]).unwrap();
}

fn c_path(path: &Path) -> std::ffi::CString {
    std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
}

fn clone(from: &Path, to: &Path) {
    assert!(Command::new("cp").arg("-c").arg(from).arg(to).status().unwrap().success());
}

/// Every folder in the index: parent, name, own and total bytes, unreadable.
fn dirs(conn: &Connection) -> BTreeMap<i64, Row> {
    let mut stmt = conn
        .prepare("SELECT id, parent, name, own_bytes, total_bytes, unreadable FROM dirs")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn full_walk(root: &Path) -> BTreeMap<i64, Row> {
    let db = TempDir::new().unwrap();
    let mut conn = index::open(&db.path().join("index.db")).unwrap();
    assert!(scan::scan(root, &mut conn, true).unwrap().full_walk);
    dirs(&conn)
}

/// Waits until FSEvents has recorded everything done under `root` so far.
/// fseventsd numbers events in the order it receives them, so once a file
/// created now shows up in the history, all earlier changes are in it.
fn settle(root: &Path) {
    let mark = fsevents::current_id();
    let sentinel = root.join(format!("settled-{mark}"));
    File::create(&sentinel).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let mut events = Vec::new();
        fsevents::history(root, mark, Duration::from_secs(10), |e| events.push(e));
        if events.iter().any(|e| e.id > mark && e.path.file_name() == sentinel.file_name()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("FSEvents did not report {} within 30 seconds", sentinel.display());
}

/// Pushes what was done under `root` so far out of the block of history a
/// replay from now starts with. A replay sends that whole block, so without
/// this every folder just created would be read again whether it changed or
/// not, and the test would prove little.
fn age_history(root: &Path) {
    let churn = TempDir::new().unwrap();
    for _ in 0..50 {
        let mut named = false;
        let quiet = fsevents::history(root, fsevents::current_id(), Duration::from_secs(10), |e| {
            named |= e.flags & fsevents::HISTORY_DONE == 0
        }) && !named;
        if quiet {
            return;
        }
        for i in 0..2_000 {
            let path = churn.path().join(i.to_string());
            File::create(&path).unwrap();
            fs::remove_file(&path).unwrap();
        }
    }
    panic!("the history of {} would not age", root.display());
}

#[test]
fn catching_up_gives_what_a_full_walk_gives() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("root");
    let outside = tmp.path().join("outside");
    for dir in [
        "grows",
        "shrinks",
        "loses",
        "old/a/b",
        "to_rename/x",
        "to_move/y",
        "dest",
        "leaves/z",
        "locks",
        "opens",
        "links/a",
        "links/b",
        "originals",
        "clones",
        "tree/deep",
        "same",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::create_dir_all(outside.join("arrives/deep")).unwrap();
    write(&root.join("grows/f"), 10_000);
    write(&root.join("shrinks/f"), 500_000);
    write(&root.join("loses/f"), 80_000);
    write(&root.join("loses/kept"), 4_000);
    write(&root.join("old/a/b/f"), 30_000);
    write(&root.join("to_rename/x/f"), 20_000);
    write(&root.join("to_move/y/f"), 40_000);
    write(&root.join("leaves/z/f"), 60_000);
    write(&root.join("locks/f"), 70_000);
    write(&root.join("opens/f"), 75_000);
    write(&root.join("tree/deep/f"), 150_000);
    write(&root.join("same/f"), 5_000);
    write(&outside.join("arrives/deep/f"), 90_000);
    // A file with two links, counted in "links/a" until that link goes.
    write(&root.join("links/a/f"), 200_000);
    fs::hard_link(root.join("links/a/f"), root.join("links/b/f")).unwrap();
    // Not a clone yet; cloning it later makes it share with the copy.
    write(&root.join("originals/f"), 300_000);

    fs::set_permissions(root.join("opens"), fs::Permissions::from_mode(0o000)).unwrap();
    age_history(&root);

    let db = TempDir::new().unwrap();
    let mut conn = index::open(&db.path().join("index.db")).unwrap();
    assert!(scan::scan(&root, &mut conn, false).unwrap().full_walk);
    let before = dirs(&conn);

    // Nothing is watching while this happens; the next scan has to find it.
    write(&root.join("grows/g"), 300_000);
    append(&root.join("grows/f"), 50_000);
    OpenOptions::new().write(true).open(root.join("shrinks/f")).unwrap().set_len(1_000).unwrap();
    fs::remove_file(root.join("loses/f")).unwrap();
    fs::create_dir_all(root.join("new/a/b/c")).unwrap();
    write(&root.join("new/a/f"), 11_000);
    write(&root.join("new/a/b/c/f"), 12_000);
    fs::remove_dir_all(root.join("old")).unwrap();
    fs::rename(root.join("to_rename"), root.join("renamed")).unwrap();
    write(&root.join("renamed/x/g"), 13_000);
    // Changed, then moved: the change is recorded under a path that no
    // longer exists.
    write(&root.join("to_move/y/g"), 14_000);
    fs::rename(root.join("to_move"), root.join("dest/moved")).unwrap();
    fs::rename(outside.join("arrives"), root.join("arrived")).unwrap();
    fs::rename(root.join("leaves"), outside.join("left")).unwrap();
    fs::set_permissions(root.join("locks"), fs::Permissions::from_mode(0o000)).unwrap();
    fs::remove_file(root.join("links/a/f")).unwrap();
    append(&root.join("links/b/f"), 100_000);
    fs::set_permissions(root.join("opens"), fs::Permissions::from_mode(0o700)).unwrap();
    clone(&root.join("originals/f"), &root.join("clones/f"));
    // A whole folder cloned at once: the history names only the two tops,
    // and the copy, first in name order, now counts what "tree/deep" did.
    let (from, to) = (c_path(&root.join("tree")), c_path(&root.join("clones/tree")));
    // SAFETY: both are NUL-terminated paths.
    assert_eq!(unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) }, 0);
    settle(&root);

    let caught_up = scan::scan(&root, &mut conn, false).unwrap();
    let full = full_walk(&root);
    fs::set_permissions(root.join("locks"), fs::Permissions::from_mode(0o700)).unwrap();

    assert!(!caught_up.full_walk, "fell back to a full walk");
    let after = dirs(&conn);
    assert_eq!(after, full);
    assert_eq!(caught_up.scanned_bytes as i64, full[&ino(&root)].3);

    // Each folder's recorded change is its total now minus its total before.
    let last_scan: i64 = conn.query_row("SELECT MAX(id) FROM scans", [], |r| r.get(0)).unwrap();
    let recorded: BTreeMap<i64, i64> = conn
        .prepare("SELECT dir, delta FROM changes WHERE scan = ?1")
        .unwrap()
        .query_map([last_scan], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let expected: BTreeMap<i64, i64> = after
        .iter()
        .map(|(id, row)| (*id, row.3 - before.get(id).map_or(0, |b| b.3)))
        .filter(|(_, delta)| *delta != 0)
        .collect();
    assert_eq!(recorded, expected);
    // The root and the folders on the way to a change are among them.
    let root_id = ino(&root);
    let dest = ino(&root.join("dest"));
    assert!(recorded.contains_key(&root_id) && recorded.contains_key(&dest));
    let same = ino(&root.join("same"));
    assert!(!recorded.contains_key(&same));

    // Both scans are listed, with the volume's figures.
    let scans: Vec<(bool, i64, i64)> = conn
        .prepare("SELECT full_walk, volume_total, volume_used FROM scans ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(scans.iter().map(|s| s.0).collect::<Vec<_>>(), [true, false]);
    assert!(scans.iter().all(|s| s.1 > 0 && s.2 > 0));

    // Nothing changed since: caught up again, with nothing to record.
    settle(&root);
    let again = scan::scan(&root, &mut conn, false).unwrap();
    assert!(!again.full_walk);
    assert_eq!(dirs(&conn), full_walk(&root));
}

#[test]
fn an_older_file_gaining_a_hard_link_moves_where_it_is_counted() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    write(&root.join("b/f"), 100_000);
    age_history(root);
    let db = TempDir::new().unwrap();
    let mut conn = index::open(&db.path().join("index.db")).unwrap();
    scan::scan(root, &mut conn, false).unwrap();

    // Now counted in "a", which comes first, and no longer in "b".
    fs::hard_link(root.join("b/f"), root.join("a/f")).unwrap();
    settle(root);
    let summary = scan::scan(root, &mut conn, false).unwrap();

    assert!(!summary.full_walk);
    assert_eq!(dirs(&conn), full_walk(root));
}

#[test]
fn doubtful_history_means_a_full_walk() {
    let tmp = TempDir::new().unwrap();
    let db = TempDir::new().unwrap();
    let mut conn = index::open(&db.path().join("index.db")).unwrap();
    scan::scan(tmp.path(), &mut conn, false).unwrap();
    settle(tmp.path());
    assert!(!scan::scan(tmp.path(), &mut conn, false).unwrap().full_walk);
    assert!(scan::scan(tmp.path(), &mut conn, true).unwrap().full_walk);

    for doubt in [
        "UPDATE scans SET fsevents_uuid = 'another history'",
        "UPDATE scans SET fsevents_id = NULL",
        "UPDATE scans SET started_at = started_at - 8 * 86400 WHERE full_walk",
    ] {
        conn.execute(doubt, []).unwrap();
        assert!(scan::scan(tmp.path(), &mut conn, false).unwrap().full_walk, "{doubt}");
    }
}

#[test]
fn a_folder_that_could_not_be_read_is_read_once_it_can() {
    // Full Disk Access being given changes nothing on disk, so nothing in
    // the history names those folders. Stand in for it by marking a folder
    // unreadable in the index.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("private/inner")).unwrap();
    write(&root.join("private/inner/f"), 40_000);
    age_history(root);
    let db = TempDir::new().unwrap();
    let mut conn = index::open(&db.path().join("index.db")).unwrap();
    scan::scan(root, &mut conn, false).unwrap();
    let truth = dirs(&conn);
    conn.execute("UPDATE dirs SET unreadable = 1 WHERE id = ?1", [ino(&root.join("private"))])
        .unwrap();
    settle(root);

    let summary = scan::scan(root, &mut conn, false).unwrap();

    assert!(!summary.full_walk);
    assert!(summary.unreadable.is_empty());
    assert_eq!(dirs(&conn), truth);
}
