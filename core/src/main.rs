use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use disk_spacer_core::{index, scan, Result};
use rusqlite::Connection;

const USAGE: &str = "\
Usage:
  spacer scan [PATH] [--db FILE]
      Scan a volume and replace the index. PATH defaults to the main volume.
  spacer report [PATH] [--depth N] [--top N] [--db FILE]
      Show the largest folders from the last scan. PATH defaults to the
      scanned folder, --depth to 1, --top to 10.";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("spacer: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().ok_or(USAGE)?;
    let mut path = None;
    let mut db = None;
    let mut depth = 1;
    let mut top = 10;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--db" => db = Some(PathBuf::from(value()?)),
            "--depth" => depth = value()?.parse()?,
            "--top" => top = value()?.parse()?,
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}").into()),
            _ => path = Some(PathBuf::from(arg)),
        }
    }
    let mut conn = index::open(&match db {
        Some(db) => db,
        None => default_db()?,
    })?;

    match command.as_str() {
        "scan" => {
            let root = path.unwrap_or_else(|| PathBuf::from(DEFAULT_ROOT));
            let summary = scan::scan(&root, &mut conn)?;
            println!(
                "Scanned {} in {:.1}s: {} ({} bytes) in {} folders",
                summary.root.display(),
                summary.duration.as_secs_f64(),
                human(summary.scanned_bytes),
                summary.scanned_bytes,
                summary.dirs,
            );
            print_volume(&conn)?;
            for dir in summary.unreadable.iter().take(10) {
                println!("  unreadable: {}", dir.display());
            }
            if summary.unreadable.len() > 10 {
                println!("  ... and {} more", summary.unreadable.len() - 10);
            }
            Ok(())
        }
        "report" => report(&conn, path.as_deref(), depth, top),
        _ => Err(USAGE.into()),
    }
}

/// On macOS user data lives on its own volume; `/` is the read-only system.
#[cfg(target_os = "macos")]
const DEFAULT_ROOT: &str = "/System/Volumes/Data";
#[cfg(not(target_os = "macos"))]
const DEFAULT_ROOT: &str = "/";

fn default_db() -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set; pass --db")?);
    #[cfg(target_os = "macos")]
    let data = home.join("Library/Application Support");
    #[cfg(not(target_os = "macos"))]
    let data = home.join(".local/share");
    Ok(data.join("disk-spacer/index.db"))
}

fn report(conn: &Connection, path: Option<&Path>, depth: usize, top: usize) -> Result<()> {
    let info = index::scan_info(conn)?.ok_or("nothing scanned yet; run `spacer scan` first")?;
    let dir = match path {
        Some(path) => {
            let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
            let found = match index::find(conn, &path)? {
                Some(dir) => Some(dir),
                None => match alias_under_root(conn, &path)? {
                    Some(alias) => index::find(conn, &alias)?,
                    None => None,
                },
            };
            found.ok_or_else(|| format!("{} is not in the index", path.display()))?
        }
        None => index::root(conn)?.ok_or("the index is empty")?,
    };
    let age = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs().saturating_sub(info.started_at);
    println!("Last scan {} ago, took {:.1}s", human_age(age), info.duration_ms as f64 / 1000.0);
    print_volume(conn)?;
    println!();
    println!("{:>9}        {}", human(dir.total_bytes), dir.name);
    print_children(conn, &dir, depth, top, 1)
}

/// The same folder as `path`, spelled under the scan root. On macOS the data
/// volume's folders also appear at `/`, and that is the spelling canonical
/// paths use, while the index holds them under `/System/Volumes/Data`.
fn alias_under_root(conn: &Connection, path: &Path) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let Some(root) = index::root(conn)? else { return Ok(None) };
    let Ok(rest) = path.strip_prefix("/") else { return Ok(None) };
    let alias = Path::new(&root.name).join(rest);
    let same_folder = matches!(
        (path.metadata(), alias.metadata()),
        (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino()
    );
    Ok(same_folder.then_some(alias))
}

fn print_children(
    conn: &Connection,
    dir: &index::Dir,
    depth: usize,
    top: usize,
    level: usize,
) -> Result<()> {
    if depth == 0 {
        return Ok(());
    }
    let indent = "  ".repeat(level);
    let line = |bytes: u64, label: &str| {
        let percent = if dir.total_bytes == 0 { 0 } else { bytes * 100 / dir.total_bytes };
        println!("{:>9}  {percent:>3}%  {indent}{label}", human(bytes));
    };
    let children = index::children(conn, dir.id)?;
    for child in children.iter().take(top) {
        let note = if child.unreadable { "  (unreadable)" } else { "" };
        line(child.total_bytes, &format!("{}{note}", child.name));
        print_children(conn, child, depth - 1, top, level + 1)?;
    }
    if children.len() > top {
        let rest: u64 = children[top..].iter().map(|c| c.total_bytes).sum();
        line(rest, &format!("({} smaller folders)", children.len() - top));
    }
    if !children.is_empty() {
        line(dir.own_bytes, "(files in this folder)");
    }
    Ok(())
}

fn print_volume(conn: &Connection) -> Result<()> {
    let (Some(info), Some(root)) = (index::scan_info(conn)?, index::root(conn)?) else {
        return Ok(());
    };
    println!("Volume: {} used of {}", human(info.volume_used), human(info.volume_total));
    if info.is_mount_root {
        // Negative when files share blocks, which this scan cannot see yet.
        let unaccounted = info.volume_used as i64 - root.total_bytes as i64;
        let sign = if unaccounted < 0 { "-" } else { "" };
        println!(
            "Unaccounted: {sign}{} ({} folders unreadable)",
            human(unaccounted.unsigned_abs()),
            info.unreadable_dirs,
        );
    }
    Ok(())
}

/// Decimal units, as Finder and macOS Storage settings show them.
fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn human_age(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}
