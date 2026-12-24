#!/bin/sh
# Builds the archive of the Windows engine for this machine's processor, with nothing but Docker.
# Usage: build.sh [folder], by default the program's own resources.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here/../../src-tauri/resources/engine}
mkdir -p "$out"
DOCKER_BUILDKIT=1 docker build --build-arg "VERSION=$(cat "$here/VERSION")" --output "type=local,dest=$out" "$here"
cat "$out/NOTICE"
rm "$out/NOTICE"
cd "$out"
ls -l sellerclaw-engine-*.tar.gz
sha256sum sellerclaw-engine-*.tar.gz
