#!/bin/sh
# Builds Lima for the Mac's program: one limactl for both processors and the agents it puts into the
# guest. Needs Go and, on a Mac, Xcode's command line tools. On Linux, for tests, limactl is for Linux.
# Usage: build-lima.sh [folder], by default the program's own resources.
#
# Why not the released files: 2.3.1 closes descriptors of files that are not its own, and then a start
# hangs or the disk fills with one error (lima-vm/lima#5864). The cure is in the branch of 2.3 only.
# Besides, theirs are built for macOS 26, and nobody tests them on ours.
set -eu
commit=a094b82c023736d0a1f19016c8c0220e8f0e2843 # release/2.3 of 24.12.2026
version=2.3.1-1
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-$here/../../src-tauri/resources/engine/lima}

work=$(mktemp -d)
trap 'chmod -R u+w "$work"; rm -rf "$work"' EXIT
git init -q "$work"
for try in 1 2 3 4 5; do
    git -C "$work" fetch -q --depth 1 https://github.com/lima-vm/lima $commit && break
    sleep $try
done
git -C "$work" checkout -q $commit

# It writes three lines for every connection, and the program makes one every few seconds: 400 MB a
# month on a Mac that is never switched off.
sed -i.bak 's/logrus.SetLevel(logrus.DebugLevel)/logrus.SetLevel(logrus.InfoLevel)/' "$work/cmd/limactl/hostagent.go"
if cmp -s "$work/cmd/limactl/hostagent.go" "$work/cmd/limactl/hostagent.go.bak"; then
    echo "limactl sets the level of its log elsewhere now" >&2
    exit 1
fi

rm -rf "$out"
mkdir -p "$out/bin" "$out/share/lima" "$out/share/doc/lima"
out=$(cd "$out" && pwd)
cd "$work"
export GOTOOLCHAIN=local
# build SYSTEM PROCESSOR FILE PACKAGE. Through env: the shell of macOS keeps a variable set in front of
# a function for all that follows.
build() {
    env GOOS="$1" GOARCH="$2" \
        go build -trimpath -ldflags "-s -w -X github.com/lima-vm/lima/v2/pkg/version.Version=$version" -o "$3" "$4"
}

export CGO_ENABLED=0
for arch in arm64:aarch64 amd64:x86_64; do
    build linux "${arch%:*}" guestagent ./cmd/lima-guestagent
    gzip -9 -n -c guestagent >"$out/share/lima/lima-guestagent.Linux-${arch#*:}.gz"
done

if [ "$(uname)" = Darwin ]; then
    # The oldest macOS that Go supports. Newer parts of the system are looked up when they are used.
    export MACOSX_DEPLOYMENT_TARGET=13.0 CGO_ENABLED=1
    export CC='clang -arch arm64'
    build darwin arm64 limactl-arm64 ./cmd/limactl
    export CC='clang -arch x86_64'
    build darwin amd64 limactl-amd64 ./cmd/limactl
    lipo -create -output "$out/bin/limactl" limactl-arm64 limactl-amd64
else
    build linux "$(go env GOHOSTARCH)" limactl-linux ./cmd/limactl
    cp limactl-linux "$out/bin/limactl"
fi

cp LICENSE NOTICE "$out/share/doc/lima/"
{
    echo
    echo "Built by SellerClaw from https://github.com/lima-vm/lima/tree/$commit."
    echo "Changed: cmd/limactl/hostagent.go, which logs at the level Info instead of Debug."
    echo "These modules of Go are in it:"
    go version -m limactl-* | awk '$1 == "dep" { print "  https://pkg.go.dev/" $2 "@" $3 }' | sort -u
} >>"$out/share/doc/lima/NOTICE"
