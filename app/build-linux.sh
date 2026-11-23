#!/bin/sh
# Builds the Linux .deb and .AppImage of Agent Relay (see app/README.md).
#
# With RELAY_UPDATER_PUBKEY (the public half of the updater key) and TAURI_SIGNING_PRIVATE_KEY
# (and TAURI_SIGNING_PRIVATE_KEY_PASSWORD) in the environment, it also writes the signed
# updater artifacts and builds the app with that public key embedded. The private key never
# goes into the repository or onto the gateway's server.
set -eu
cd "$(dirname "$0")"
[ -x node_modules/.bin/tauri ] || npm ci --no-audit --no-fund
if [ -n "${RELAY_UPDATER_PUBKEY:-}" ]; then
  endpoint=${RELAY_UPDATER_ENDPOINT:-https://relay.example.com/get/app/latest.json}
  config=$(printf '{"bundle":{"createUpdaterArtifacts":true},"plugins":{"updater":{"pubkey":"%s","endpoints":["%s"]}}}' \
    "$RELAY_UPDATER_PUBKEY" "$endpoint")
  exec npx tauri build --config "$config" "$@"
fi
exec npx tauri build "$@"
