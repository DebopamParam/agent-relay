#!/bin/sh
# Builds the Linux .deb and .AppImage of Agent Relay (see app/README.md).
#
# With RELAY_UPDATER_PUBKEY (the public half of the updater key) in the environment, the app is
# built with the updater on and that key in it: it then takes updates from the gateway it
# joined, and installs only those signed with the matching private key. With
# TAURI_SIGNING_PRIVATE_KEY (and TAURI_SIGNING_PRIVATE_KEY_PASSWORD) too, the build also signs
# the bundles (the .sig files app/release.sh puts into latest.json). The private key never
# goes into the repository or onto the gateway's server.
set -eu
cd "$(dirname "$0")"
[ -x node_modules/.bin/tauri ] || npm ci --no-audit --no-fund
if [ -n "${RELAY_UPDATER_PUBKEY:-}" ]; then
  signed=false
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] && signed=true
  config=$(printf '{"bundle":{"createUpdaterArtifacts":%s},"plugins":{"updater":{"pubkey":"%s","requireSignedVersion":true}}}' \
    "$signed" "$RELAY_UPDATER_PUBKEY")
  exec npx tauri build --config "$config" "$@"
fi
exec npx tauri build "$@"
