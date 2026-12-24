#!/bin/sh
# Rebuilds cctui-launcher.app on a Mac. macOS ties the Full Disk Access grant to
# these exact bytes: a rebuilt bundle makes every user grant access again, so
# ship one only together with a release note and the new hashes in
# crates/cctui-daemon/src/launcher.rs.
set -eu
cd "$(dirname "$0")"
bundle="${1:?usage: build.sh <output dir>}/cctui-launcher.app"
mkdir -p "$bundle/Contents/MacOS"
cp cctui-launcher.app/Contents/Info.plist "$bundle/Contents/Info.plist"
cc -Wall -Wextra -Os -arch arm64 -mmacosx-version-min=12.0 \
	-o "$bundle/Contents/MacOS/cctui-launcher" cctui-launcher.c
strip "$bundle/Contents/MacOS/cctui-launcher"
codesign --force --sign - --identifier dev.cctui.launcher "$bundle"
codesign --verify --strict "$bundle"
