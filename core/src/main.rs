use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use disk_spacer_core::{cleanup, index, scan, Result};
use rusqlite::Connection;

const USAGE: &str = "\
Usage:
  spacer scan [PATH] [--full] [--db FILE]
      Scan a volume, update the index and record what changed since the
      last scan. PATH defaults to the main volume. On macOS only the
      folders that changed since the last scan are read, unless --full is
      given or the change history cannot be trusted.
  spacer report [PATH] [--depth N] [--top N] [--db FILE]
      Show the largest folders from the last scan. PATH defaults to the
      scanned folder, --depth to 1, --top to 10.
  spacer changes [PATH] [--since AGE] [--depth N] [--top N] [--db FILE]
      Show which folders grew or shrank. Compares the last scan with the
      one before it, or with the scan from AGE ago (30m, 12h, 7d).
  spacer unaccounted [--top N] [--db FILE]
      After a whole-volume scan, show what the scan could not see.
  spacer cleanup [--top N] [--tsv] [--db FILE]
      List folders from the last scan that can be removed to free space,
      grouped by what they are: first those that come back by themselves,
      then those to look at first. Nothing is deleted. --tsv prints one
      folder per line for other programs.";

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
    let mut since = None;
    let mut full = false;
    let mut tsv = false;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--db" => db = Some(PathBuf::from(value()?)),
            "--depth" => depth = value()?.parse()?,
            "--top" => top = value()?.parse()?,
            "--since" => since = Some(parse_age(&value()?)?),
            "--full" => full = true,
            "--tsv" => tsv = true,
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
            let summary = scan::scan(&root, &mut conn, full)?;
            println!(
                "{} {} in {:.1}s: {} ({} bytes) in {} folders",
                if summary.full_walk { "Scanned" } else { "Caught up with" },
                summary.root.display(),
                summary.duration.as_secs_f64(),
                human(summary.scanned_bytes),
                summary.scanned_bytes,
                summary.dirs,
            );
            if let Some((previous, gained)) = summary.since_previous {
                println!(
                    "Since the last scan {} ago: {}",
                    human_age(now()?.saturating_sub(previous)),
                    human_signed(gained),
                );
            }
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
        "changes" => changes(&conn, path.as_deref(), since, depth, top),
        "unaccounted" => unaccounted(&conn, top),
        "cleanup" => clean_up(&conn, top, tsv),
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

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn parse_age(text: &str) -> Result<u64> {
    [("m", 60), ("h", 3600), ("d", 86400)]
        .iter()
        .find_map(|(unit, seconds)| Some(text.strip_suffix(unit)?.parse::<u64>().ok()? * seconds))
        .ok_or_else(|| format!("--since takes an age such as 30m, 12h or 7d, not {text}").into())
}

/// The last scan, or an error telling the user to run one.
fn last_scan(conn: &Connection) -> Result<index::ScanInfo> {
    Ok(index::scan_info(conn)?.ok_or("nothing scanned yet; run `spacer scan` first")?)
}

/// The indexed folder for `path`, or the scan root without one.
fn locate(conn: &Connection, path: Option<&Path>) -> Result<index::Dir> {
    let Some(path) = path else { return Ok(index::root(conn)?.ok_or("the index is empty")?) };
    let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
    let found = match index::find(conn, &path)? {
        Some(dir) => Some(dir),
        None => match alias_under_root(conn, &path)? {
            Some(alias) => index::find(conn, &alias)?,
            None => None,
        },
    };
    Ok(found.ok_or_else(|| format!("{} is not in the index", path.display()))?)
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

fn report(conn: &Connection, path: Option<&Path>, depth: usize, top: usize) -> Result<()> {
    let info = last_scan(conn)?;
    let dir = locate(conn, path)?;
    let age = now()?.saturating_sub(info.started_at);
    println!("Last scan {} ago, took {:.1}s", human_age(age), info.duration_ms as f64 / 1000.0);
    print_volume(conn)?;
    println!();
    println!("{:>9}        {}", human(dir.total_bytes), dir.name);
    print_children(conn, &dir, depth, top, 1)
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

fn changes(
    conn: &Connection,
    path: Option<&Path>,
    since: Option<u64>,
    depth: usize,
    top: usize,
) -> Result<()> {
    let info = last_scan(conn)?;
    let dir = locate(conn, path)?;
    let now = now()?;
    let base = index::baseline(conn, since.map(|age| now.saturating_sub(age)))?
        .ok_or("only one scan so far; scan again later to see what changed")?;
    println!(
        "Last scan {} ago, compared with the scan {} ago",
        human_age(now.saturating_sub(info.started_at)),
        human_age(now.saturating_sub(base.started_at)),
    );
    println!();
    let growth = index::growth(conn, dir.id, base.scan)?;
    println!("{:>10}  {}  (now {})", human_signed(growth), dir.name, human(dir.total_bytes));
    print_changed(conn, &dir, growth, base.scan, depth, top, 1)
}

fn print_changed(
    conn: &Connection,
    dir: &index::Dir,
    growth: i64,
    since: i64,
    depth: usize,
    top: usize,
    level: usize,
) -> Result<()> {
    if depth == 0 {
        return Ok(());
    }
    let indent = "  ".repeat(level);
    let line = |bytes: i64, label: &str| println!("{:>10}  {indent}{label}", human_signed(bytes));
    let children = index::changed_children(conn, dir.id, since)?;
    for (child, grown) in children.iter().take(top) {
        line(*grown, &child.name);
        print_changed(conn, child, *grown, since, depth - 1, top, level + 1)?;
    }
    if children.len() > top {
        let rest: i64 = children[top..].iter().map(|c| c.1).sum();
        line(rest, &format!("(smaller changes in {} more)", children.len() - top));
    }
    let own = growth - children.iter().map(|c| c.1).sum::<i64>();
    if own != 0 && !children.is_empty() {
        line(own, "(files in this folder, and folders removed from it)");
    }
    Ok(())
}

fn unaccounted(conn: &Connection, top: usize) -> Result<()> {
    let info = last_scan(conn)?;
    let root = index::root(conn)?.ok_or("the index is empty")?;
    if !info.is_mount_root {
        return Err(format!(
            "the last scan covered {}, not a whole volume; run `spacer scan` without a path",
            root.name
        )
        .into());
    }
    print_volume(conn)?;
    println!();

    // Grouped a few levels below the root: deep enough to tell a user's
    // Library from the system's, shallow enough to stay a short list.
    let depth = Path::new(&root.name).components().count() + 4;
    let mut counts = std::collections::HashMap::<PathBuf, u64>::new();
    for dir in index::unreadable(conn)? {
        *counts.entry(dir.components().take(depth).collect()).or_default() += 1;
    }
    let mut groups: Vec<_> = counts.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    if groups.is_empty() {
        println!("Every folder could be read.");
    } else {
        println!(
            "{} folders could not be read, so what they hold is part of it. They are under:",
            info.unreadable_dirs
        );
        for (area, count) in groups.iter().take(top) {
            println!("{count:>7}  {}", area.display());
        }
        if groups.len() > top {
            let rest: u64 = groups[top..].iter().map(|g| g.1).sum();
            println!("{rest:>7}  ({} other places)", groups.len() - top);
        }
        #[cfg(target_os = "macos")]
        println!("Give the terminal Full Disk Access and scan again to size them.");
    }

    #[cfg(target_os = "macos")]
    if let Some(dates) = local_snapshots(&root.name) {
        println!();
        match dates.iter().min() {
            None => println!("No local snapshots."),
            Some(oldest) => println!(
                "{} local snapshots, the oldest from {oldest}. They keep deleted files on disk \
                 until they expire; macOS does not say how much.",
                dates.len()
            ),
        }
    }

    println!();
    println!(
        "The rest is space the file system uses for itself, and files deleted while a program \
         still had them open."
    );
    Ok(())
}

/// Dates of the volume's local Time Machine snapshots, or `None` if they
/// cannot be listed.
/// Folders smaller than this are not worth a line.
const CLEANUP_MIN: u64 = 100_000_000;

fn clean_up(conn: &Connection, top: usize, tsv: bool) -> Result<()> {
    last_scan(conn)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let found = cleanup::find(conn, &home, CLEANUP_MIN)?;
    if tsv {
        // ponytail: a tab or line break in a folder's name would garble its line.
        for f in &found {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                f.group.safe as u8,
                f.group.title,
                f.group.what,
                f.how,
                f.bytes,
                f.path.display()
            );
        }
        return Ok(());
    }
    for (safe, heading) in [(true, "Comes back by itself"), (false, "Look before you delete")] {
        let sum = |title: &str| found.iter().filter(|f| f.group.title == title).map(|f| f.bytes).sum::<u64>();
        let mut groups: Vec<_> =
            cleanup::GROUPS.iter().filter(|g| g.safe == safe).map(|g| (sum(g.title), g)).filter(|(bytes, _)| *bytes > 0).collect();
        groups.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
        println!("{heading}: {}", human(groups.iter().map(|(bytes, _)| bytes).sum()));
        for (bytes, group) in groups {
            println!("\n  {}  {}\n  {}", group.title, human(bytes), group.what);
            let folders: Vec<_> = found.iter().filter(|f| f.group.title == group.title).collect();
            for f in folders.iter().take(top) {
                let path = match f.path.strip_prefix(&home) {
                    Ok(rest) => Path::new("~").join(rest),
                    Err(_) => f.path.clone(),
                };
                println!("  {:>10}  {}\n              {}", human(f.bytes), path.display(), f.how);
            }
            if folders.len() > top {
                let rest: u64 = folders[top..].iter().map(|f| f.bytes).sum();
                println!("  {:>10}  in {} more", human(rest), folders.len() - top);
            }
        }
        println!();
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn local_snapshots(volume: &str) -> Option<Vec<String>> {
    let out =
        std::process::Command::new("tmutil").args(["listlocalsnapshotdates", volume]).output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
            .map(str::to_owned)
            .collect()
    })
}

fn print_volume(conn: &Connection) -> Result<()> {
    let (Some(info), Some(root)) = (index::scan_info(conn)?, index::root(conn)?) else {
        return Ok(());
    };
    println!("Volume: {} used of {}", human(info.volume_used), human(info.volume_total));
    if info.is_mount_root {
        // Negative when modified clones are counted in full twice.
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

fn human_signed(bytes: i64) -> String {
    format!("{}{}", if bytes < 0 { "-" } else { "+" }, human(bytes.unsigned_abs()))
}

fn human_age(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}
