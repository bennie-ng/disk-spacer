# disk-spacer

Tracks where disk space goes on a Mac. There are two parts: `spacer`, a
command-line scanner that keeps an on-disk index (one row per folder), and
Disk Spacer, a Mac app that shows what is in that index.

```bash
cargo test
```

```bash
cargo run --release -- scan
```

```bash
cargo run --release -- report --depth 2
```

```bash
cargo run --release -- changes --since 7d --depth 3
```

```bash
cargo run --release -- unaccounted
```

```bash
cargo run --release -- cleanup
```

`scan` takes an optional path (default: the main volume) and `--full`.
`report` and `changes` take an optional folder inside the scanned tree. All
of them accept `--db FILE`.

## What the numbers mean

Sizes are allocated bytes, counted the way `du -x` counts them: symlinks
are not followed, other volumes are not entered, and a file with several
hard links is counted once, in the first folder (by name) that holds it.

On APFS, copies made by cloning (Finder's Duplicate, `cp -c`) share their
data until one of them is edited. Clones that still share everything are
counted once, like hard links, so the total can be lower than
`BLOCKSIZE=512 du -sx PATH` times 512. Without clones the two are equal.

"Unaccounted" is the volume's used space minus what the scan could see.
`unaccounted` lists where the unreadable folders are and whether local
snapshots exist. Full Disk Access lets the scanner read those folders.

## What can be cleaned up

`cleanup` lists the folders of the last scan that are known to be
removable, grouped by what they are and with a way to remove each. It
deletes nothing. The first half comes back by itself when needed: Xcode
build output, package caches, a project's `node_modules`, `target`,
`Pods` or Unity `Library`, and app caches. The second half is to be
looked at first: simulators, working copies made by Claude, `/private/tmp`,
Docker, local AI models, Python environments, Unity editors, Xcode
archives, device backups and the Trash.

The rules are the table in `core/src/cleanup.rs`: fixed places, such as
`~/.npm`, and names found anywhere, such as a `target` that holds a `debug`
or `release` folder. Only folders of 100 MB or more are listed, and no
byte is listed twice. A folder inside a safe one counts as part of it; one
listed inside an unsafe one, such as the `node_modules` of a working copy,
is taken off that one's size. `--tsv` prints one folder per line for other
programs, which is how the app reads it.

The index has no rows for files, so a large file on its own, such as an
old installer or a disk image, is not found this way.

## Changes, and what happens while nothing is running

Each scan is compared with the one before, and the difference is stored
per folder. `changes` shows what grew or shrank since the previous scan,
or since the scan from `--since` ago.

Nothing has to be running between scans. macOS keeps a history of what
changed on each volume (FSEvents), and a scan normally replays it from
where the last scan stopped and reads again only the folders it names. The
result is the same as walking the whole tree, apart from files that are
still open (see below).

How long that takes depends on how long ago the last scan was, not on how
much changed. On one Mac with a million folders it took 2 to 12 seconds
when the last scan was minutes ago, about a minute after four hours and
about two minutes after eight. A walk of the whole volume takes about four
minutes there, so after roughly half a day the walk is quicker; the scan
works that out in its first couple of seconds and walks instead.

A scan also walks the whole tree when:

- it is the first scan, or `--full` is given;
- the history cannot be trusted: the volume keeps none, it has been
  replaced, or it no longer reaches back to the last scan;
- the last full walk was more than a week ago;
- on a whole volume, the unaccounted space has moved by more than 1 GB
  since the last full walk, which means something grew or shrank that the
  history did not show.

A scan that is interrupted leaves the previous index as it was, and the
index can be read while a scan is writing it (SQLite's WAL mode).

The first scan has no previous index to keep, so it writes what it has
found about once a second: the folders it is still inside are marked open
and carry their sizes so far. The reports wait for a finished scan; the
app shows the tree filling in. A first scan that is interrupted is started
again by the next one.

macOS holds the opening of a folder it protects (Desktop, Documents,
another app's data) while it asks whether to allow it, for as long as the
question stays on screen. The scan waits ten seconds for the first such
folder, then a quarter of a second for each later one, and records them as
unreadable. The next scan tries the ones directly in the home folder
again, so an answer given later is picked up then. `spacer` says on stderr
when it starts waiting for a folder and how that ended, and the app shows
it: a notice while the scan waits, and afterwards which folders were left
out. Setting `SPACER_HOLD` to a folder name makes a scan treat folders of
that name as held, which is how this is tested.

Folders are told apart by inode number, so a renamed or moved folder
keeps its history. Scanning a different folder starts a new history.

## Mac app

`app/` holds Disk Spacer, a SwiftUI front end. It shows the last index
straight away with its age, runs the bundled `spacer` in the background to
bring it up to date, and lists the folders at each level by size, with
what each gained or lost since the previous scan. During the first scan it
shows the folders as they are found, with a spinner on the ones still
being read, and they can be opened while the scan runs. Unaccounted space has a
row of its own that explains it and leads to the Full Disk Access setting.
The app only reads: it does not delete or move anything.

Suggest Clean-up in the toolbar is a dashboard of what `spacer cleanup`
finds in the last scan. It leads with how much can be freed and comes
back by itself, shows the volume as one bar (everything else, what comes
back, what to look at first, free), and lists each kind as a name, a bar
and a size. Clicking a kind opens its folders, each with its size, a way
to remove it and a button to show it in Finder; Back or Esc returns.
Nothing leaves the Mac for this.

Ask Claude in that sheet is for a second opinion on what the rules do not
know. It sends the paths and sizes of the 250 largest folders, no file
names and nothing from inside a file, and only after the button on its
page is pressed. The answer is listed the same way, as what comes back by
itself and what to look at first. It goes through Claude Code (`claude -p`, with no tools
and no saved session), so it uses the Claude subscription that Claude Code
is signed in with; without Claude Code, or signed out, the sheet says so.

```bash
cargo build --release
```

```bash
app/build.sh
```

That makes `app/build/Disk Spacer.app`, signed ad hoc, with `spacer`
inside it. `app/build.sh PATH` bundles another `spacer` binary. The app
uses the same index as the CLI,
`~/Library/Application Support/disk-spacer/index.db`.

The icon is drawn in code: `swift app/make-icon.swift` writes
`app/AppIcon.icns` again after a change to the drawing.

To try it against another index, run
`app/build/Disk Spacer.app/Contents/MacOS/DiskSpacer` with `DISK_SPACER_DB`
set to the index, `DISK_SPACER_BIN` to a scanner and, to scan one folder
instead of the volume, `DISK_SPACER_SCAN_PATH`. With
`DISK_SPACER_TIME_NAV=1` it opens a few folders, by itself and with
double-clicks, prints how long each took and quits. `DISK_SPACER_CLAUDE`
names a program to run in place of Claude Code, and `DISK_SPACER_ADVICE=1`
asks it for suggestions at launch and prints them.
`DISK_SPACER_CLEANUP="Package caches"` opens the clean-up sheet at that
kind (any other value: at the dashboard) and prints the kinds.

## Not handled yet

- A file that is still open and growing (a database, a log, a virtual
  machine's disk image) is not seen by a catch-up until it is closed.
  Below the 1 GB mark it waits for the weekly full walk.
- A clone that has been edited is counted in full, although it still
  shares its unchanged parts with the original.
- Scan history is kept for ever; nothing prunes it. The index also lists
  every hard link and clone, which makes it about 180 MB for a million
  folders.
- Local snapshots are listed but not sized, and unreadable folders are
  located but not sized.
- Because the app is signed ad hoc, macOS may ask for Full Disk Access
  again after each rebuild.
- Only macOS has been run. On other systems every scan is a full walk,
  and reflinks (Btrfs, XFS) are each counted in full.
