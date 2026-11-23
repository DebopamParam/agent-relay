#!/bin/sh
# Builds, signs and stages a release of the Agent Relay app for a gateway (see app/README.md).
#
#   TAURI_SIGNING_PRIVATE_KEY=... TAURI_SIGNING_PRIVATE_KEY_PASSWORD=... \
#   RELAY_UPDATER_PUBKEY=... app/release.sh <out-dir> ["release notes"]
#
# Builds the .deb and .AppImage with the updater's public key built in (build-linux.sh), and
# writes into <out-dir>: the installers, renamed agent-relay_<version>_<arch>.*, and latest.json
# with their signatures, sizes and SHA-256 sums. Upload the folder's files to the gateway's
# releases folder (<RELAY_DATA>/releases, or RELAY_RELEASES); the gateway serves them at
# /get/app and to the apps' updater. The private key stays on this machine: never copy it to
# the gateway's server or into the repository.
#
# --no-build stages the bundles already in target/release/bundle (they must be signed).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
build=1
if [ "${1:-}" = "--no-build" ]; then build=0; shift; fi
[ $# -ge 1 ] || { echo "usage: app/release.sh [--no-build] <out-dir> [notes]" >&2; exit 2; }
out=$1
notes=${2:-}
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$here/../Cargo.toml")
[ -n "$version" ] || { echo "No version in Cargo.toml [workspace.package]" >&2; exit 1; }
if [ $build = 1 ]; then
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || { echo "Set TAURI_SIGNING_PRIVATE_KEY (and _PASSWORD) to the updater's private key." >&2; exit 1; }
  [ -n "${RELAY_UPDATER_PUBKEY:-}" ] || { echo "Set RELAY_UPDATER_PUBKEY to the updater's public key." >&2; exit 1; }
  "$here/build-linux.sh"
fi
mkdir -p "$out"
python3 - "$here/../target/release/bundle" "$out" "$version" "$notes" <<'PY'
import datetime, hashlib, json, os, platform, shutil, sys
from pathlib import Path

bundle, out, version, notes = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4]
arch = {"arm64": "aarch64", "amd64": "x86_64"}.get(platform.machine(), platform.machine())
debarch = {"aarch64": "arm64", "x86_64": "amd64"}.get(arch, arch)
# Tauri names the AppImage after the Debian arch on x86_64 (amd64) but not on arm64 (aarch64).
appimage = next((p for p in (bundle / "appimage" / f"Agent Relay_{version}_{a}.AppImage" for a in (arch, debarch))
                 if p.is_file()), bundle / "appimage" / f"Agent Relay_{version}_{arch}.AppImage")
found = {
    "appimage": (appimage, f"agent-relay_{version}_{arch}.AppImage"),
    "deb": (bundle / "deb" / f"Agent Relay_{version}_{debarch}.deb", f"agent-relay_{version}_{debarch}.deb"),
}
manifest_path = out / "latest.json"
try:
    manifest = json.loads(manifest_path.read_text())
except (OSError, ValueError):
    manifest = {}
if manifest.get("version") != version:  # a new version: other platforms' entries are old
    manifest = {}
platforms = manifest.get("platforms", {})
downloads = [d for d in manifest.get("downloads", []) if not (d.get("os") == "linux" and d.get("arch") == arch)]
for kind, (src, name) in found.items():
    sig = Path(str(src) + ".sig")
    if not src.is_file():
        sys.exit(f"Missing {src}: build first")
    if not sig.is_file():
        sys.exit(f"Missing {sig}: build with TAURI_SIGNING_PRIVATE_KEY and RELAY_UPDATER_PUBKEY set")
    signature = sig.read_text().strip()
    import base64
    trusted = base64.b64decode(signature).decode().splitlines()[2]
    if f"version:{version}" not in trusted:
        sys.exit(f"{sig} was not signed for version {version}: {trusted}")
    shutil.copyfile(src, out / name)
    data = (out / name).read_bytes()
    platforms[f"linux-{arch}-{kind}"] = {"url": name, "signature": signature}
    if kind == "appimage":
        platforms[f"linux-{arch}"] = {"url": name, "signature": signature}
    downloads.append({"os": "linux", "arch": arch, "kind": kind, "file": name, "size": len(data),
                      "sha256": hashlib.sha256(data).hexdigest()})
    print(f"{name}  {len(data)} bytes")
manifest = {
    "version": version,
    "notes": notes or manifest.get("notes", ""),
    "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "platforms": platforms,
    "downloads": downloads,
}
tmp = manifest_path.with_suffix(".tmp")
tmp.write_text(json.dumps(manifest, indent=2) + "\n")
os.replace(tmp, manifest_path)
print(f"{manifest_path}: version {version}, {len(platforms)} updater entries")
PY
echo "Upload: scp $out/* <server>:<RELAY_DATA>/releases/"
