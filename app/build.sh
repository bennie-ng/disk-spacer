#!/bin/sh
# Builds "Disk Spacer.app" into app/build/. Usage: app/build.sh [path-to-spacer]
# The spacer binary defaults to ../target/release/spacer (run `cargo build --release` first).
set -eu
cd "$(dirname "$0")"
SPACER="${1:-../target/release/spacer}"
[ -x "$SPACER" ] || { echo "No spacer binary at $SPACER; pass its path as the first argument." >&2; exit 1; }

swift build -c release
APP="build/Disk Spacer.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp Info.plist "$APP/Contents/Info.plist"
cp AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"  # drawn by make-icon.swift
cp "$(swift build -c release --show-bin-path)/DiskSpacer" "$APP/Contents/MacOS/DiskSpacer"
cp "$SPACER" "$APP/Contents/MacOS/spacer"
# Ad-hoc signing, no App Sandbox: the app has to read the whole disk.
codesign --force --sign - "$APP/Contents/MacOS/spacer"
codesign --force --sign - "$APP"
echo "Built $PWD/$APP"
