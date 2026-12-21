# disk-spacer

Tracks where disk space goes. So far it is a command-line tool: a scanner,
an on-disk index (one row per folder) and reports on what is large, what
changed and what the scan could not see.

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

`scan` takes an optional path (default: the main volume). `report` and
`changes` take an optional folder inside the scanned tree. All of them
accept `--db FILE`.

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
snapshots exist. On macOS, give the terminal Full Disk Access to read
those folders.

## Changes, and what happens while nothing is running

Each scan is compared with the one before, and the difference is stored
per folder. `changes` shows what grew or shrank since the previous scan,
or since the scan from `--since` ago.

Nothing watches the disk in between. A scan finds whatever changed since
the last one, however long ago that was and whether or not anything was
running at the time. An app built on this should scan when it opens: it
can show the last index straight away, with its age, and replace it when
the scan finishes. A scan that is interrupted leaves the previous index
as it was.

Folders are told apart by inode number, so a renamed or moved folder
keeps its history. Scanning a different folder starts a new history.

## Not handled yet

- A clone that has been edited is counted in full, although it still
  shares its unchanged parts with the original.
- Every scan reads the whole tree, a few minutes for a million folders.
- Scan history is kept for ever; nothing prunes it.
- Local snapshots are listed but not sized, and unreadable folders are
  located but not sized.
- Reflinks on Linux (Btrfs, XFS) are each counted in full.
