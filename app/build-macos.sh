#!/bin/sh
# Builds Agent Relay for macOS on a Mac (see app/README.md): one universal app (Apple
# Silicon and Intel) with the `relay` command inside, signed ad hoc (codesign -s -; no
# Apple Developer ID, not notarized).
#
#   RELAY_UPDATER_PUBKEY=... app/build-macos.sh <out-dir>
#
# Writes into <out-dir>:
#   agent-relay_<version>_universal.dmg          the download for people
#   agent-relay_<version>_universal.app.tar.gz   the updater's file, NOT signed yet
#   build.json                                   version, files, sizes
# The updater file is signed on the build machine that holds the key (app/release.sh
# --macos <out-dir>), never on the Mac: the private key does not leave that machine.
#
# Needs Xcode's command line tools, Rust with the aarch64-apple-darwin and
# x86_64-apple-darwin targets, and Node (for the Tauri CLI, a build tool only).
# --no-bundle builds the app (target/universal-apple-darwin/release/bundle/macos) only.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
bundle=1
if [ "${1:-}" = "--no-bundle" ]; then bundle=0; shift; fi
out=${1:-$root/target/macos-release}
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "No version in Cargo.toml [workspace.package]" >&2; exit 1; }
cd "$here"
[ -x node_modules/.bin/tauri ] || npm ci --no-audit --no-fund

# The relay command for both architectures and joined into one file, which Tauri bundles
# as a sidecar (Contents/MacOS/relay) and signs with the app. Tauri builds each
# architecture's app with its own sidecar first, then the universal one.
mkdir -p "$root/target/relay-cli"
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked -p relay-core --bin relay --target "$t" --manifest-path "$root/Cargo.toml"
  cp "$root/target/$t/release/relay" "$root/target/relay-cli/relay-$t"
done
lipo -create -output "$root/target/relay-cli/relay-universal-apple-darwin" \
  "$root/target/aarch64-apple-darwin/release/relay" "$root/target/x86_64-apple-darwin/release/relay"

updater=""
if [ -n "${RELAY_UPDATER_PUBKEY:-}" ]; then
  updater=$(printf ',"plugins":{"updater":{"pubkey":"%s","requireSignedVersion":true}}' "$RELAY_UPDATER_PUBKEY")
fi
config=$(printf '{"build":{"beforeBuildCommand":""},"bundle":{"createUpdaterArtifacts":false,"externalBin":["%s"]}%s}' \
  "$root/target/relay-cli/relay" "$updater")
targets=app,dmg
[ $bundle = 1 ] || targets=app
# CI=true: the .dmg is laid out without scripting Finder (no automation prompt over ssh).
CI=true npx tauri build --target universal-apple-darwin --bundles "$targets" --config "$config"

macos="$root/target/universal-apple-darwin/release/bundle/macos"
app="$macos/Agent Relay.app"
codesign --verify --deep --strict "$app"
codesign -dv "$app" 2>&1 | grep -E '^(Identifier|Signature|CodeDirectory)' || true
for b in agent-relay relay; do echo "$b: $(lipo -archs "$app/Contents/MacOS/$b")"; done
[ $bundle = 1 ] || exit 0

mkdir -p "$out"
dmg="$root/target/universal-apple-darwin/release/bundle/dmg/Agent Relay_${version}_universal.dmg"
cp "$dmg" "$out/agent-relay_${version}_universal.dmg"
# The updater's archive: the app at its top, without macOS's ._ metadata files.
COPYFILE_DISABLE=1 tar -C "$macos" --no-xattrs -czf "$out/agent-relay_${version}_universal.app.tar.gz" "Agent Relay.app"
python3 - "$out" "$version" <<'PY'
import hashlib, json, sys
from pathlib import Path
out, version = Path(sys.argv[1]), sys.argv[2]
files = {}
for kind, name in (("dmg", f"agent-relay_{version}_universal.dmg"), ("app.tar.gz", f"agent-relay_{version}_universal.app.tar.gz")):
    data = (out / name).read_bytes()
    files[kind] = {"file": name, "size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    print(f"{name}  {len(data)} bytes")
(out / "build.json").write_text(json.dumps({"version": version, "files": files}, indent=2) + "\n")
PY
echo "Copy $out to the signing machine and run: app/release.sh --macos <that copy> <releases-dir>"
