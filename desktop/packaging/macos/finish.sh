#!/bin/bash
# Usage: finish.sh SellerClaw.app SellerClaw.dmg
# Notarizes the disk image, which Tauri only signs, and proves that both open on a stranger's Mac:
# Tauri merely logs a line when it had nothing to notarize with.
set -euo pipefail
app=$1 dmg=$2

codesign --verify --deep --strict --verbose=2 "$app"
entitlements=$(codesign --display --entitlements - "$app/Contents/Resources/engine/lima/bin/limactl")
grep com.apple.security.virtualization <<<"$entitlements"
xcrun stapler validate "$app"
spctl --assess --type exec --verbose=4 "$app"

xcrun notarytool submit "$dmg" --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" \
    --issuer "$APPLE_API_ISSUER" --wait
xcrun stapler staple "$dmg"
xcrun stapler validate "$dmg"
spctl --assess --type open --context context:primary-signature --verbose=4 "$dmg"
