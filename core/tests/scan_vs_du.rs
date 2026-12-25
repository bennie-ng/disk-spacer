//! Checks scan results against `du`, the reference for allocated sizes.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::Arc;

use disk_spacer_core::{index, scan};
use rusqlite::Connection;
use tempfile::TempDir;

/// Allocated bytes of a tree according to `du -s`.
fn du(path: &Path) -> u64 {
    let out = Command::new("du").arg("-s").arg(path).env("BLOCKSIZE", "512").output().unwrap();
    assert!(out.status.success(), "du failed: {}", String::from_utf8_lossy(&out.stderr));
    let blocks: u64 =
        String::from_utf8(out.stdout).unwrap().split_whitespace().next().unwrap().parse().unwrap();
    blocks * 512
}

fn write(path: &Path, bytes: usize) {
    File::create(path).unwrap().write_all(&vec![7u8; bytes]).unwrap();
}

/// Scans `root` into a fresh index kept outside the scanned tree.
fn scan_tree(root: &Path) -> (TempDir, Connection, scan::ScanSummary) {
    let db_dir = TempDir::new().unwrap();
    let mut conn = index::open(&db_dir.path().join("index.db")).unwrap();
    let summary = scan::scan(root, &mut conn, false).unwrap();
    (db_dir, conn, summary)
}

/// Bytes the folder at `path` gained after scan `since`.
fn growth(conn: &Connection, path: &Path, since: i64) -> i64 {
    let dir = index::find(conn, &path.canonicalize().unwrap()).unwrap().unwrap();
    index::growth(conn, dir.id, since).unwrap()
}

fn total(conn: &Connection, path: &Path) -> u64 {
    index::find(conn, &path.canonicalize().unwrap()).unwrap().unwrap().total_bytes
}

#[test]
fn totals_match_du() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("a/deep/deeper")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    write(&root.join("top.bin"), 10_000);
    write(&root.join("a/one.bin"), 1);
    write(&root.join("a/deep/two.bin"), 300_000);
    write(&root.join("a/deep/deeper/three.bin"), 70_000);
    write(&root.join("b/four.bin"), 5_000_000);
    File::create(root.join("b/zero.bin")).unwrap();
    // Hard links inside one folder, and symlinks that must not be followed.
    fs::hard_link(root.join("b/four.bin"), root.join("b/four-again.bin")).unwrap();
    symlink(root.join("b"), root.join("a/link-to-b")).unwrap();
    symlink(root.join("b/four.bin"), root.join("a/link-to-four")).unwrap();

    let (_db, conn, summary) = scan_tree(root);

    assert_eq!(summary.scanned_bytes, du(root));
    assert_eq!(total(&conn, root), du(root));
    for sub in ["a", "a/deep", "a/deep/deeper", "b", "empty"] {
        assert_eq!(total(&conn, &root.join(sub)), du(&root.join(sub)), "folder {sub}");
    }
    assert_eq!(summary.dirs, 6);
    assert!(summary.unreadable.is_empty());
}

#[test]
fn sparse_file_counts_what_it_occupies() {
    let tmp = TempDir::new().unwrap();
    let file = File::create(tmp.path().join("sparse.img")).unwrap();
    file.set_len(1 << 30).unwrap();
    drop(file);

    let (_db, _conn, summary) = scan_tree(tmp.path());

    assert_eq!(summary.scanned_bytes, du(tmp.path()));
    assert!(summary.scanned_bytes < 1 << 20, "a 1 GiB hole counted as data");
}

#[test]
fn hard_link_across_folders_is_counted_once() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    write(&root.join("a/shared.bin"), 2_000_000);
    fs::hard_link(root.join("a/shared.bin"), root.join("b/shared.bin")).unwrap();

    let (_db, conn, summary) = scan_tree(root);

    assert_eq!(summary.scanned_bytes, du(root));
    // Counted in "a", the first folder in name order, and not again in "b".
    assert_eq!(total(&conn, &root.join("a")), du(&root.join("a")));
    assert!(total(&conn, &root.join("b")) < 2_000_000);
}

#[test]
fn every_total_is_own_plus_subfolders() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("x/y/z")).unwrap();
    fs::create_dir_all(root.join("x/w")).unwrap();
    write(&root.join("x/f"), 9_000);
    write(&root.join("x/y/f"), 40_000);
    write(&root.join("x/y/z/f"), 1_000);
    write(&root.join("x/w/f"), 123_456);

    let (_db, conn, _summary) = scan_tree(root);

    let broken: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM dirs d WHERE total_bytes != own_bytes +
                 (SELECT COALESCE(SUM(total_bytes), 0) FROM dirs c WHERE c.parent = d.id)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(broken, 0);
}

#[test]
fn a_first_scan_shows_what_it_has_found_as_it_goes() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    for dir in ["a", "a/b", "a/b/c", "d"] {
        fs::create_dir(root.join(dir)).unwrap();
        write(&root.join(dir).join("f"), 50_000);
    }
    fs::hard_link(root.join("a/f"), root.join("d/link")).unwrap();
    // Commit at every folder, and look at the index each time a row is
    // written: the folders being read are there, marked open, and each
    // one's size so far is its own plus what is below it.
    scan::PUBLISH_EVERY_MS.store(0, Relaxed);
    let db_dir = TempDir::new().unwrap();
    let db = db_dir.path().join("index.db");
    let mut conn = index::open(&db).unwrap();
    let reader = Connection::open(&db).unwrap();
    let most_open = Arc::new(AtomicI64::new(0));
    let wrong = Arc::new(AtomicI64::new(0));
    let (most, bad) = (most_open.clone(), wrong.clone());
    conn.commit_hook(Some(move || {
        // The reader sees the commit before this one.
        let (open, off): (i64, i64) = reader
            .query_row(
                "SELECT (SELECT COUNT(*) FROM dirs WHERE open),
                        (SELECT COUNT(*) FROM scans) +
                        (SELECT COUNT(*) FROM dirs d WHERE total_bytes != own_bytes + COALESCE(
                            (SELECT SUM(total_bytes) FROM dirs c WHERE c.parent = d.id), 0))",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        most.fetch_max(open, Relaxed);
        bad.fetch_add(off, Relaxed);
        false
    }));

    let summary = scan::scan(root, &mut conn, false).unwrap();
    conn.commit_hook(None::<fn() -> bool>);

    assert!(most_open.load(Relaxed) >= 3, "saw at most {} open", most_open.load(Relaxed));
    assert_eq!(wrong.load(Relaxed), 0);
    assert_eq!(summary.scanned_bytes, du(root));
    let open: i64 = conn.query_row("SELECT COUNT(*) FROM dirs WHERE open", [], |r| r.get(0)).unwrap();
    assert_eq!(open, 0);
    assert!(index::scan_info(&conn).unwrap().is_some());
}

/// Takes ten seconds: the time a scan gives the first folder macOS holds.
#[cfg(target_os = "macos")]
#[test]
fn a_folder_macos_holds_is_reported_and_left_out() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    for dir in ["a", "a/held", "b", "b/held", "c"] {
        fs::create_dir(root.join(dir)).unwrap();
        write(&root.join(dir).join("f"), 50_000);
    }
    let db_dir = TempDir::new().unwrap();
    let db = db_dir.path().join("index.db");
    // The binary, not scan::scan: the timer's signal goes to a process's
    // main thread, which is not where a test runs.
    let started = std::time::Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_spacer"))
        .args(["scan", "--db"])
        .arg(&db)
        .arg(&root)
        .env("SPACER_HOLD", "held")
        .output()
        .unwrap();
    let waited = started.elapsed().as_secs_f64();

    assert!(out.status.success());
    assert!((10.0..13.0).contains(&waited), "took {waited} s");
    let said: Vec<String> =
        String::from_utf8(out.stderr).unwrap().lines().map(str::to_owned).collect();
    let (first, second) = (root.join("a/held"), root.join("b/held"));
    assert_eq!(
        said,
        [
            format!("spacer: macOS is asking about {}", first.display()),
            format!("spacer: macOS did not answer about {}", first.display()),
            format!("spacer: macOS did not answer about {}", second.display()),
        ]
    );
    let conn = index::open(&db).unwrap();
    assert_eq!(index::unreadable(&conn).unwrap().len(), 2);
    assert!(index::find(&conn, &root.join("c")).unwrap().is_some());
}

#[test]
fn a_first_scan_that_was_interrupted_is_started_again() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("a")).unwrap();
    write(&root.join("a/f"), 50_000);
    let (_db_dir, mut conn, _) = scan_tree(root);
    // What a first scan leaves when it stops part of the way: some folders,
    // the ones it was inside marked open with their sizes so far, no scan.
    conn.execute_batch(
        "DELETE FROM scans;
         DELETE FROM dirs WHERE parent IS NOT NULL;
         UPDATE dirs SET open = 1, total_bytes = 1;",
    )
    .unwrap();
    assert!(index::scan_info(&conn).unwrap().is_none());

    let summary = scan::scan(root, &mut conn, false).unwrap();

    assert!(summary.full_walk);
    assert!(summary.since_previous.is_none());
    assert_eq!(summary.scanned_bytes, du(root));
    assert_eq!(summary.dirs, 2);
    let open: i64 = conn.query_row("SELECT COUNT(*) FROM dirs WHERE open", [], |r| r.get(0)).unwrap();
    assert_eq!(open, 0);
}

#[test]
fn rescan_replaces_the_index() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("gone")).unwrap();
    write(&root.join("gone/f"), 50_000);
    let db_dir = TempDir::new().unwrap();
    let mut conn = index::open(&db_dir.path().join("index.db")).unwrap();
    scan::scan(root, &mut conn, false).unwrap();

    fs::remove_dir_all(root.join("gone")).unwrap();
    let summary = scan::scan(root, &mut conn, true).unwrap();

    assert_eq!(summary.scanned_bytes, du(root));
    assert_eq!(summary.dirs, 1);
    assert!(index::find(&conn, &root.canonicalize().unwrap().join("gone")).unwrap().is_none());
}

#[test]
fn unreadable_folder_is_flagged_not_dropped() {
    // Root ignores permission bits, so this can only be checked unprivileged.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: running as root");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let locked = root.join("locked");
    fs::create_dir(&locked).unwrap();
    write(&locked.join("hidden.bin"), 100_000);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    let (_db, conn, summary) = scan_tree(root);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();

    assert_eq!(summary.unreadable, vec![locked.canonicalize().unwrap()]);
    let dir = index::find(&conn, &locked.canonicalize().unwrap()).unwrap().unwrap();
    assert!(dir.unreadable);
    assert!(dir.total_bytes < 100_000);
    assert_eq!(index::scan_info(&conn).unwrap().unwrap().unreadable_dirs, 1);
    assert_eq!(index::unreadable(&conn).unwrap(), vec![locked.canonicalize().unwrap()]);
}

#[test]
fn changes_between_scans_are_recorded_per_folder() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    for dir in ["grows", "shrinks", "same", "goes"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    write(&root.join("grows/f"), 10_000);
    write(&root.join("shrinks/f"), 500_000);
    write(&root.join("shrinks/kept"), 1_000);
    write(&root.join("same/f"), 20_000);
    write(&root.join("goes/f"), 80_000);
    let db_dir = TempDir::new().unwrap();
    let mut conn = index::open(&db_dir.path().join("index.db")).unwrap();
    let first = scan::scan(root, &mut conn, false).unwrap();
    assert!(first.since_previous.is_none());
    assert!(index::baseline(&conn, None).unwrap().is_none());
    let (grows, shrinks) = (du(&root.join("grows")), du(&root.join("shrinks")));

    // Nothing is watching while this happens; the next scan has to find it.
    write(&root.join("grows/g"), 300_000);
    fs::remove_file(root.join("shrinks/f")).unwrap();
    fs::remove_dir_all(root.join("goes")).unwrap();
    fs::create_dir(root.join("new")).unwrap();
    write(&root.join("new/f"), 40_000);
    fs::rename(root.join("same"), root.join("renamed")).unwrap();
    let second = scan::scan(root, &mut conn, true).unwrap();

    let gained = second.scanned_bytes as i64 - first.scanned_bytes as i64;
    assert_eq!(second.since_previous.unwrap().1, gained);
    let base = index::baseline(&conn, None).unwrap().unwrap();
    assert_eq!(growth(&conn, root, base.scan), gained);
    assert_eq!(growth(&conn, &root.join("grows"), base.scan), (du(&root.join("grows")) - grows) as i64);
    assert_eq!(growth(&conn, &root.join("shrinks"), base.scan), du(&root.join("shrinks")) as i64 - shrinks as i64);
    assert_eq!(growth(&conn, &root.join("new"), base.scan), du(&root.join("new")) as i64);
    // Renamed, but still the same folder with the same contents.
    assert_eq!(growth(&conn, &root.join("renamed"), base.scan), 0);
    let changed: Vec<String> = index::changed_children(&conn, index::root(&conn).unwrap().unwrap().id, base.scan)
        .unwrap()
        .into_iter()
        .map(|(dir, _)| dir.name)
        .collect();
    assert_eq!(changed, ["shrinks", "grows", "new"]);

    // A third scan with nothing changed: the previous scan shows no change,
    // the first one still shows all of it.
    let third = scan::scan(root, &mut conn, true).unwrap();
    assert_eq!(third.since_previous.unwrap().1, 0);
    let previous = index::baseline(&conn, None).unwrap().unwrap();
    let oldest = index::baseline(&conn, Some(0)).unwrap().unwrap();
    assert_eq!(growth(&conn, root, previous.scan), 0);
    assert_eq!(growth(&conn, root, oldest.scan), gained);

    // Scanning another folder starts its history afresh.
    let other = TempDir::new().unwrap();
    assert!(scan::scan(other.path(), &mut conn, false).unwrap().since_previous.is_none());
    assert!(index::baseline(&conn, None).unwrap().is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn clones_sharing_all_their_data_are_counted_once() {
    use std::os::unix::fs::MetadataExt;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    write(&root.join("a/original.bin"), 1_000_000);
    // Same bytes, written separately, so it shares nothing.
    write(&root.join("a/lookalike.bin"), 1_000_000);
    let cloned = Command::new("cp")
        .arg("-c")
        .arg(root.join("a/original.bin"))
        .arg(root.join("b/clone.bin"))
        .status()
        .unwrap();
    assert!(cloned.success());
    let one_copy = fs::metadata(root.join("a/original.bin")).unwrap().blocks() * 512;

    let (_db, conn, summary) = scan_tree(root);

    // du counts the clone in full although it occupies nothing of its own.
    assert_eq!(summary.scanned_bytes, du(root) - one_copy);
    assert_eq!(total(&conn, &root.join("a")), du(&root.join("a")));
    assert!(total(&conn, &root.join("b")) < 1_000_000);
}

#[test]
fn folders_to_clean_up_are_found_once_each() {
    use disk_spacer_core::cleanup;
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let file = |path: &str, bytes: usize| {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write(&path, bytes);
    };
    const K: usize = 1024;
    file("Library/Developer/Xcode/DerivedData/App/a", 400 * K);
    file("Library/Developer/Xcode/DerivedData/App/node_modules/a", 300 * K); // part of DerivedData
    file("Library/Caches/Yarn/a", 300 * K); // a package cache before it is an app cache
    file("Library/Caches/com.example.app/a", 300 * K);
    file("Library/Caches/small/a", 4 * K); // too small to list
    file("proj/node_modules/a", 300 * K);
    file("proj/node_modules/dep/node_modules/a", 300 * K); // part of the outer one
    file("proj/target/debug/a", 300 * K);
    file("other/target/a", 300 * K); // not a cargo target: no debug or release
    file("unity/Library/a", 300 * K);
    file("unity/Assets/a", K);
    file("unity/ProjectSettings/a", K);
    file("repo/.claude/worktrees/one/src/a", 300 * K);
    file("repo/.claude/worktrees/one/node_modules/a", 500 * K);
    file("Documents/a", 900 * K); // nobody's business

    let (_db, conn, _) = scan_tree(&home);
    let found = cleanup::find(&conn, &home, 200 * K as u64).unwrap();
    let size = |path: &str| du(&home.join(path));
    let got: Vec<_> = found
        .iter()
        .map(|f| (f.group.title, f.group.safe, f.path.strip_prefix(&home).unwrap().to_str().unwrap(), f.bytes))
        .collect();
    let dependencies = "Project dependencies and build output";
    let mut want = vec![
        ("Xcode build output", true, "Library/Developer/Xcode/DerivedData", size("Library/Developer/Xcode/DerivedData")),
        ("Package caches", true, "Library/Caches/Yarn", size("Library/Caches/Yarn")),
        ("App caches", true, "Library/Caches/com.example.app", size("Library/Caches/com.example.app")),
        (dependencies, true, "proj/node_modules", size("proj/node_modules")),
        (dependencies, true, "proj/target", size("proj/target")),
        (dependencies, true, "unity/Library", size("unity/Library")),
        (dependencies, true, "repo/.claude/worktrees/one/node_modules", size("repo/.claude/worktrees/one/node_modules")),
        // The working copy without the node_modules listed above.
        (
            "Working copies made by Claude",
            false,
            "repo/.claude/worktrees/one",
            size("repo/.claude/worktrees/one") - size("repo/.claude/worktrees/one/node_modules"),
        ),
    ];
    want.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.2.cmp(b.2)));
    assert_eq!(got, want);
}
