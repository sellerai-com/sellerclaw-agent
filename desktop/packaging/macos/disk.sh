#!/usr/bin/env bash
# Usage: disk.sh FOLDER [publish]
#
# Leaves in FOLDER the pin `image-<processor>.json` of the Mac engine's system disk, for this computer's
# processor: which file the program downloads and what it has to be. A disk that is published already is
# taken as it is, whatever the tree says: nobody may replace it, older programs ask for it. A new
# engine/lima/VERSION is built here, and with `publish` goes out before any program that names it.

set -euo pipefail

folder="$1" publish="${2:-}"
desktop="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
release="desktop-latest"
arch="$(uname -m)"
name="sellerclaw-engine-mac-$(cat "$desktop/engine/lima/VERSION")-$arch.qcow2"
pin="$desktop/engine/lima/image-$arch.json"

# An upload that broke off leaves its name there, with nothing to download behind it.
published() {
  gh api --paginate "repos/{owner}/{repo}/releases" --jq ".[] | select(.tag_name == \"$release\") | .assets[]
    | select(.name == \"$name\" and .state == \"uploaded\")
    | {url: .browser_download_url, size, sha256: (.digest | ltrimstr(\"sha256:\"))}"
}

mkdir -p "$folder"
there="$(published)"
if [ -z "$there" ]; then
  "$desktop/engine/lima/build-image.sh" "$folder"
  if [ "$publish" = publish ]; then
    PYTHONPATH="$desktop/packaging" python3 -c "import publish; publish.rolling('$release')"
    # Releases run one after another, so what --clobber replaces can only be such a leftover.
    gh release upload "$release" "$folder/$name.txt" "$folder/$name" --clobber
    there="$(published)"
    [ -n "$there" ] || { echo "$name is not published" >&2; exit 1; }
  fi
fi
[ -z "$there" ] || printf '%s\n' "$there" >"$pin"
cat "$pin"
cp "$pin" "$folder/"
