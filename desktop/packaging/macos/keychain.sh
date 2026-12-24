#!/bin/bash
# Puts the Developer ID certificate into a keychain of its own, for this build only. Tauri could do it
# from the same variables, but its keychain exists only during its build, and limactl is signed before.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${APPLE_CERTIFICATE:?}" "${APPLE_CERTIFICATE_PASSWORD:?}" "${APPLE_SIGNING_IDENTITY:?}"

keychain=$RUNNER_TEMP/sellerclaw.keychain-db
password=$(openssl rand -hex 24)
certificate=$RUNNER_TEMP/certificate.p12
trap 'rm -f "$certificate"' EXIT
printf '%s' "$APPLE_CERTIFICATE" | openssl base64 -d -A -out "$certificate"

security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$password" "$keychain"
security import "$certificate" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
# Without this codesign asks in a window nobody sees.
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" login.keychain
security find-identity -v -p codesigning "$keychain" | grep -F "$APPLE_SIGNING_IDENTITY"
