#!/usr/bin/env bash
# Proves the apt repository against the real apt: installs a package by hand, lets apt update it from
# the repository that the package itself brought, and removes it while two users run the program. The
# packages and the program are stand-ins, the scripts are the ones a release runs and ships.
#
#   sudo packaging/test/apt.sh      on a system that may be thrown away, it installs and removes for real

set -euo pipefail
export DEBIAN_FRONTEND=noninteractive

linux="$(cd "$(dirname "${BASH_SOURCE[0]}")/../linux" && pwd)"
work="$(mktemp -d)"
port=18473
server=
# Apt reads files as a user of its own.
chmod 755 "$work"
trap '[ -z "$server" ] || kill "$server"; pkill -KILL -x sellerclaw-desk || true; rm -rf "$work"' EXIT

fail() { echo "FAIL: $1" >&2; exit 1; }
refuses() { ! "$@" >"$work/refused" 2>&1 || fail "accepted: $*"; }

key() {
  mkdir -m 700 "$work/$1"
  GNUPGHOME="$work/$1" gpg --batch --quiet --pinentry-mode loopback --passphrase "$2" \
    --quick-generate-key 'Test <test@example.com>' rsa3072 sign never
  GNUPGHOME="$work/$1" gpg --batch --armor --export >"$work/$1.asc"
}

package() {
  local root="$work/root"
  rm -rf "$root"
  mkdir -p "$root/DEBIAN" "$root/etc/apt/sources.list.d" "$root/usr/share/keyrings" "$root/usr/bin"
  printf '%s\n' 'Package: sellerclaw-desktop' "Version: $1" 'Architecture: amd64' \
    'Maintainer: Test <test@example.com>' 'Description: stand-in' >"$root/DEBIAN/control"
  sed "s|^URIs:.*|URIs: http://127.0.0.1:$port/|" "$linux/sellerclaw.sources" \
    >"$root/etc/apt/sources.list.d/sellerclaw.sources"
  cp "$work/ours.asc" "$root/usr/share/keyrings/sellerclaw.asc"
  install -m 755 "$linux/prerm" "$root/DEBIAN/"
  # Leaves as the program does: a while after it was asked to, and it needs its files until then.
  printf '%s\n' '#!/bin/sh' "trap 'sleep 3; [ -e \"\$0\" ] && id -un >>\"$work/left\"; exit' TERM" \
    'while :; do sleep 0.2; done' >"$root/usr/bin/sellerclaw-desktop"
  chmod 755 "$root/usr/bin/sellerclaw-desktop"
  dpkg-deb --build --root-owner-group "$root" "$work/$2/sellerclaw-desktop_$1_amd64.deb" >/dev/null
}

publish() { GNUPGHOME="$work/$1" APT_GPG_PASSPHRASE="$2" APT_PUBLIC_KEY="$work/ours.asc" "$linux/apt-repo.sh" "$work/site"; }
only_ours() {
  apt-get "$@" -o Dir::Etc::sourcelist=/dev/null -o Dir::Etc::sourceparts="$work/sources" -o APT::Get::List-Cleanup=false
}
installed() { dpkg-query -W -f '${Version}' sellerclaw-desktop; }
programs() { pgrep -c -x sellerclaw-desk || true; }

key ours 'a passphrase'
key foreign ''
mkdir "$work/site" "$work/old" "$work/sources"
ln -s /etc/apt/sources.list.d/sellerclaw.sources "$work/sources/"
package 0.1.0 old
package 0.2.0 site

refuses publish foreign ''
[ ! -e "$work/site/InRelease" ] || fail "a foreign key signed the repository"
refuses publish ours 'a wrong passphrase'
publish ours 'a passphrase'
[ ! -e "$work/site/Release" ] || fail "a Release without a signature lies in the repository"

python3 -m http.server --bind 127.0.0.1 --directory "$work/site" "$port" >/dev/null 2>&1 &
server=$!
sleep 1

dpkg --install "$work/old/sellerclaw-desktop_0.1.0_amd64.deb" >/dev/null
install -m 666 /dev/null "$work/left"
for user in daemon nobody; do runuser -u "$user" -- sellerclaw-desktop & done
sleep 1
[ "$(programs)" = 2 ] || fail "$(programs) programs run instead of two"
only_ours update --error-on=any
only_ours install --only-upgrade --yes sellerclaw-desktop >/dev/null
[ "$(installed)" = 0.2.0 ] || fail "apt left $(installed)"
echo "updated from the repository: $(installed)"

# The next version, published over the old one as a release does it.
package 0.3.0 site
publish ours 'a passphrase'
only_ours update --error-on=any
only_ours install --only-upgrade --yes sellerclaw-desktop >/dev/null
[ "$(installed)" = 0.3.0 ] || fail "apt left $(installed)"
[ "$(programs)" = 2 ] || fail "an update ended the running program"
echo "updated again: $(installed)"

# Somebody else's list of packages under our signature.
gzip -dc "$work/site/Packages.gz" | sed 's/^SHA256: ./SHA256: 0/' | gzip -9n >"$work/Packages.gz"
mv "$work/Packages.gz" "$work/site/Packages.gz"
rm -rf /var/lib/apt/lists/127.0.0.1*
refuses only_ours update --error-on=any
echo "a changed list is refused"

apt-get remove --yes sellerclaw-desktop >/dev/null
[ "$(sort "$work/left" | xargs)" = "daemon nobody" ] || fail "left properly: $(xargs <"$work/left")"
[ "$(programs)" = 0 ] || fail "a removed program still runs"
for file in /etc/apt/sources.list.d/sellerclaw.sources /usr/share/keyrings/sellerclaw.asc; do
  [ ! -e "$file" ] || fail "$file stayed after the removal"
done
echo "removed under two users who ran it, and the source with it"

dpkg --install "$work/old/sellerclaw-desktop_0.1.0_amd64.deb" >/dev/null
timeout 30 apt-get remove --yes sellerclaw-desktop >/dev/null || fail "the removal waits for nobody"
echo "removed while nobody ran it"
