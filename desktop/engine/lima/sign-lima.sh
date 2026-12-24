#!/bin/sh
# Signs limactl, which only then may start a virtual machine. Before `tauri build`: Tauri does not sign
# what lies among the resources, and seals it as it finds it.
# Usage: sign-lima.sh [folder of build-lima.sh]. With APPLE_SIGNING_IDENTITY ("Developer ID Application:
# …", its certificate in the keychain) for the release, without it for this Mac and for tests.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
limactl=${1:-$here/../../src-tauri/resources/engine/lima}/bin/limactl
if [ -n "${APPLE_SIGNING_IDENTITY:-}" ] && [ "$APPLE_SIGNING_IDENTITY" != - ]; then
    codesign --force --options runtime --timestamp --entitlements "$here/limactl.entitlements" \
        --sign "$APPLE_SIGNING_IDENTITY" "$limactl"
else
    codesign --force --entitlements "$here/limactl.entitlements" --sign - "$limactl"
fi
codesign --verify --strict --verbose=2 "$limactl"
