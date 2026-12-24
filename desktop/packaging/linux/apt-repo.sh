#!/usr/bin/env bash
# Makes an apt repository out of a folder of packages, in the flat layout that release assets allow:
#
#   packaging/linux/apt-repo.sh DIR
#
# DIR holds the packages under the names they are downloaded by, and gets `Packages.gz` and `InRelease`.
# Signs with the only secret key of the current GNUPGHOME, which has to be the one that the package
# brings to people's computers (`sellerclaw.asc`): with another one every `apt update` would fail.
# APT_GPG_PASSPHRASE: its password, if it has one. APT_PUBLIC_KEY: another file than `sellerclaw.asc`.

set -euo pipefail

dir="${1:?the folder with the packages}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
public="${APT_PUBLIC_KEY:-$here/sellerclaw.asc}"

# Of the keys themselves, not of their subkeys.
fingerprints() { awk -F: '$1 ~ /^(pub|sec)$/ { key = 1 } $1 == "fpr" && key { print $10; key = 0 }'; }

secret_key="$(gpg --batch --with-colons --list-secret-keys | fingerprints)"
# Two of them while an old key gives way to a new one.
public_keys="$(gpg --batch --with-colons --show-keys "$public" | fingerprints)"
if [ -z "$secret_key" ] || ! grep -qxF "$secret_key" <<<"$public_keys"; then
  echo "The key that signs (${secret_key:-none}) is not among those that people have (${public_keys:-none})" >&2
  exit 1
fi

cd "$dir"
rm -f Packages Packages.gz Release InRelease
apt-ftparchive packages . >Packages
grep -q '^Package: ' Packages || { echo "No packages in $dir" >&2; exit 1; }
gzip -9nk Packages
# `Packages` is listed but not published: apt looks for its name in the list and then takes the .gz.
# The list is written elsewhere first, or it would contain itself.
release="$(mktemp)"
trap 'rm -f "$release"' EXIT
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=SellerClaw \
  -o APT::FTPArchive::Release::Label=SellerClaw \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures=amd64 \
  release . >"$release"
rm Packages
# The password goes through a pipe: arguments are seen by every program of the computer.
gpg --batch --yes --pinentry-mode loopback --passphrase-fd 0 --local-user "$secret_key" \
  --digest-algo SHA512 --clearsign --output InRelease "$release" <<<"${APT_GPG_PASSPHRASE:-}"
