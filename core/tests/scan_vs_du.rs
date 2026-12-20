//! Checks scan results against `du`, the reference for allocated sizes.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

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
    let summary = scan::scan(root, &mut conn).unwrap();
    (db_dir, conn, summary)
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
fn rescan_replaces_the_index() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("gone")).unwrap();
    write(&root.join("gone/f"), 50_000);
    let db_dir = TempDir::new().unwrap();
    let mut conn = index::open(&db_dir.path().join("index.db")).unwrap();
    scan::scan(root, &mut conn).unwrap();

    fs::remove_dir_all(root.join("gone")).unwrap();
    let summary = scan::scan(root, &mut conn).unwrap();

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
}
