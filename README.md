# disk-spacer

Tracks where disk space goes. Milestone 1 is the core: a scanner, an
on-disk index (one row per folder), and a CLI report.

```bash
cargo test
```

```bash
cargo run --release -- scan
```

```bash
cargo run --release -- report --depth 2
```

`scan` takes an optional path (default: the main volume) and `report` an
optional folder inside the scanned tree. Both accept `--db FILE`.

## What the numbers mean

Sizes are allocated bytes, counted the way `du -x` counts them: symlinks
are not followed, other volumes are not entered, and a file with several
hard links is counted once, in the first folder (by name) that holds it.
The total `scan` prints should equal `BLOCKSIZE=512 du -sx PATH` times 512.

"Unaccounted" is the volume's used space minus what the scan could see.
Folders that could not be listed are reported as unreadable; on macOS,
give the terminal Full Disk Access to read them.

## Not handled yet

- Files sharing blocks (APFS clones) are each counted in full.
- Not yet run on a Mac. In particular, what "unaccounted" contains there
  (local snapshots, swap, other volumes in the APFS container) is untested.
