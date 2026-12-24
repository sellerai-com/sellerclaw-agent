#!/usr/bin/env bash
# Usage: dmg.sh SellerClaw.dmg
# Looks into the disk image: both processors, the engine's files with their seals, and the folder to
# drag the program into.

set -euo pipefail

mounted="$(mktemp -d)"
hdiutil attach "$1" -nobrowse -readonly -mountpoint "$mounted"
trap 'hdiutil detach "$mounted"' EXIT
app="$mounted/SellerClaw.app"
engine="$app/Contents/Resources/engine/lima"

[ "$(readlink "$mounted/Applications")" = /Applications ]
lipo "$app/Contents/MacOS/"* -verify_arch arm64 x86_64
lipo "$engine/bin/limactl" -verify_arch arm64 x86_64
ls -l "$engine/share/lima/lima-guestagent.Linux-aarch64.gz" "$engine/share/lima/lima-guestagent.Linux-x86_64.gz"
codesign --verify --deep --strict --verbose=2 "$app"
"$engine/bin/limactl" --version
