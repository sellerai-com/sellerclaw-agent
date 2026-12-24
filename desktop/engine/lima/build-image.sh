#!/bin/sh
# Builds the system's disk of the Mac's virtual machine for this computer's processor, with nothing
# but Docker, and writes down which one the program has to download.
# Usage: build-image.sh [folder], by default target/engine.
#
# The program downloads what image-<processor>.json names. After a change in image/ VERSION has to be
# raised; packaging/macos/disk.sh then publishes the new disks. A published one is never replaced or
# deleted: older programs still ask for it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here/../../target/engine}
version=$(cat "$here/VERSION")
arch=$(uname -m)
[ "$arch" != arm64 ] || arch=aarch64
name=sellerclaw-engine-mac-$version-$arch.qcow2

mkdir -p "$out"
DOCKER_BUILDKIT=1 docker build --build-arg "VERSION=$version" --output "type=local,dest=$out" "$here/image"
mv "$out/disk.qcow2" "$out/$name"
mv "$out/NOTICE" "$out/$name.txt"
sha256=$(openssl dgst -sha256 -r "$out/$name" | cut -d' ' -f1)
cat >"$here/image-$arch.json" <<EOF
{
  "url": "https://github.com/sellerai-com/sellerclaw-agent/releases/download/desktop-latest/$name",
  "size": $(wc -c <"$out/$name" | tr -d ' '),
  "sha256": "$sha256"
}
EOF
cat "$here/image-$arch.json"
