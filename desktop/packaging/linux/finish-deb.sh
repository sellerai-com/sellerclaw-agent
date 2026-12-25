#!/usr/bin/env bash
# The last touches to the package that Tauri made, and a look at whether it is what we mean to ship:
#
#   packaging/linux/finish-deb.sh IN.deb OUT.deb VERSION with-source|without-source
#
# VERSION as Debian sorts it (`packaging/version.py`): Tauri writes 0.2.0-beta.1, which dpkg takes for
# newer than 0.2.0.
#
# Ubuntu's App Center shows the package's name as the title and `description.md` below the button; its grey
# icon, "Unknown publisher" and the warning are the same for every downloaded file.

set -euo pipefail

in="$1" out="$2" version="$3" source="$4"

folder="$(mktemp -d)"
trap 'rm -rf "$folder"' EXIT
dpkg-deb --raw-extract "$in" "$folder"
control="$folder/DEBIAN/control"
# Tauri names the package after the program's file.
sed -i -e "s/^Version: .*/Version: $version/" -e 's/^Package: .*/Package: sellerclaw/' "$control"
# Everything after the summary is ours. One more space keeps a line of a list on its own, a dot is an empty line.
summary="$(grep '^Description: ' "$control")"
sed -i '/^Description: /,$d' "$control"
{
  echo "$summary"
  sed -e 's/^$/./' -e 's/^\(-\|[0-9]*\.\) / &/' -e 's/^/ /' "$(dirname "$0")/description.md"
} >>"$control"
dpkg-deb --build --root-owner-group -Zxz "$folder" "$out" >/dev/null

field() { dpkg-deb --field "$out" "$1"; }
fail() { echo "$out: $1" >&2; exit 1; }

[ "$(field Package)" = sellerclaw ] || fail "the package is called $(field Package)"
[[ "$(field Description)" == *"$(tail -n 1 "$(dirname "$0")/description.md")" ]] || fail "it says $(field Description)"
[ "$(field Version)" = "$version" ] || fail "the version is $(field Version)"
[[ "$(field Depends)" == *podman* && "$(field Depends)" == *libwebkit2gtk-4.1-0* ]] || fail "it needs $(field Depends)"

files="$(dpkg-deb --contents "$out" | awk '{ print $6 }')"
has() { grep -qxF "./$1" <<<"$files"; }
for file in usr/bin/sellerclaw-desktop usr/share/applications/sellerclaw-desktop.desktop \
  usr/share/icons/hicolor/128x128/apps/sellerclaw-desktop.png; do
  has "$file" || fail "$file is missing"
done
# A source without its key breaks every update of the computer, not only ours.
for file in etc/apt/sources.list.d/sellerclaw.sources usr/share/keyrings/sellerclaw.asc; do
  if [ "$source" = with-source ]; then has "$file" || fail "$file is missing"; else ! has "$file" || fail "$file is there"; fi
done
if [ "$source" = with-source ]; then
  gpg --batch --with-colons --show-keys "$folder/usr/share/keyrings/sellerclaw.asc" | grep '^pub:' >/dev/null || fail "the key is not a key"
fi
echo "$out: $(field Package) $(field Version), $(du -h "$out" | cut -f1)"
