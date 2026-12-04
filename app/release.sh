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
#
# --macos <dir> stages a macOS build instead: <dir> is what app/build-macos.sh wrote on a Mac
# (the .dmg, the updater's .app.tar.gz and build.json), copied here. The updater file is
# signed here with TAURI_SIGNING_PRIVATE_KEY, bound to the version, and listed for
# darwin-aarch64 and darwin-x86_64 (it is one universal app).
#
# --windows <dir> stages a Windows build: <dir> is what app/build-windows.ps1 wrote on a
# Windows computer (the NSIS installer and build.json), copied here. The installer is both the
# download and the updater's file; it is signed here, bound to the version, and listed for
# windows-x86_64-nsis and windows-x86_64. The key never goes to the Windows computer.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
build=1
macos=""
windows=""
if [ "${1:-}" = "--no-build" ]; then build=0; shift; fi
if [ "${1:-}" = "--macos" ]; then build=0; macos=$2; shift 2; fi
if [ "${1:-}" = "--windows" ]; then build=0; windows=$2; shift 2; fi
[ $# -ge 1 ] || { echo "usage: app/release.sh [--no-build | --macos <dir> | --windows <dir>] <out-dir> [notes]" >&2; exit 2; }
out=$1
notes=${2:-}
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$here/../Cargo.toml")
[ -n "$version" ] || { echo "No version in Cargo.toml [workspace.package]" >&2; exit 1; }
if [ -z "$notes" ] && [ -f "$here/../RELEASES.json" ]; then
  notes=$(python3 - "$here/../RELEASES.json" "$version" <<'PY'
import json, sys
from pathlib import Path
data = json.loads(Path(sys.argv[1]).read_text())
entry = data.get(sys.argv[2])
if isinstance(entry, str):
    print(entry.strip())
elif isinstance(entry, dict):
    lines = []
    summary = (entry.get("summary") or "").strip()
    changes = [str(c).strip() for c in entry.get("changes") or [] if str(c).strip()]
    if changes:
        lines.extend(f"- {c}" for c in changes)
    elif summary:
        lines.append(summary)
    print("\n".join(lines))
PY
  )
fi
if [ -n "$macos$windows" ]; then
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || { echo "Set TAURI_SIGNING_PRIVATE_KEY (and _PASSWORD) to the updater's private key." >&2; exit 1; }
  if [ -n "$macos" ]; then
    updater="$macos/agent-relay_${version}_universal.app.tar.gz"
    [ -f "$updater" ] || { echo "Missing $updater: build version $version on the Mac with app/build-macos.sh" >&2; exit 1; }
  else
    updater="$windows/agent-relay_${version}_x64-setup.exe"
    [ -f "$updater" ] || { echo "Missing $updater: build version $version on Windows with app/build-windows.ps1" >&2; exit 1; }
  fi
  python3 - "$macos" "$windows" "$version" <<'PYTHON'
import hashlib, json, sys
from pathlib import Path

macos, windows, version = sys.argv[1:]
folder = Path(macos or windows)
files = (
    {"dmg": f"agent-relay_{version}_universal.dmg", "app.tar.gz": f"agent-relay_{version}_universal.app.tar.gz"}
    if macos else {"nsis": f"agent-relay_{version}_x64-setup.exe"}
)
built = json.loads((folder / "build.json").read_text())
if built.get("version") != version:
    sys.exit(f"{folder} holds version {built.get('version')}, expected {version}")
for kind, name in files.items():
    with (folder / name).open("rb") as f:
        digest = hashlib.sha256()
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    if built.get("files", {}).get(kind, {}).get("sha256") != digest.hexdigest():
        sys.exit(f"{name} does not match build.json. Copy the build again.")
PYTHON
  [ -x "$here/node_modules/.bin/tauri" ] || (cd "$here" && npm ci --no-audit --no-fund)
  rm -f "$updater.sig"
  "$here/node_modules/.bin/tauri" signer sign --app-version "$version" "$updater" >/dev/null
fi
if [ $build = 1 ]; then
  [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || { echo "Set TAURI_SIGNING_PRIVATE_KEY (and _PASSWORD) to the updater's private key." >&2; exit 1; }
  [ -n "${RELAY_UPDATER_PUBKEY:-}" ] || { echo "Set RELAY_UPDATER_PUBKEY to the updater's public key." >&2; exit 1; }
  "$here/build-linux.sh"
fi
mkdir -p "$out"
python3 - "$here/../target/release/bundle" "$out" "$version" "$notes" "$macos" "$windows" <<'PY'
import datetime, hashlib, json, os, platform, shutil, sys, tarfile
from pathlib import Path

bundle, out, version, notes, macos, windows = (Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], sys.argv[4],
                                               sys.argv[5], sys.argv[6])
generated_cli = None
if windows:
    # One per-user NSIS installer: the download, and the updater's file (Tauri runs it with /UPDATE).
    system, arch = "windows", "x86_64"
    name = f"agent-relay_{version}_x64-setup.exe"
    found = {"nsis": (Path(windows) / name, name)}
    updater_keys = {"nsis": ["windows-x86_64-nsis", "windows-x86_64"]}
    signed = {"nsis"}
elif macos:
    # One universal app: the .dmg to download, the .app.tar.gz for the updater on both arches.
    system, arch = "macos", "universal"
    found = {
        "dmg": (Path(macos) / f"agent-relay_{version}_universal.dmg", f"agent-relay_{version}_universal.dmg"),
        "app": (Path(macos) / f"agent-relay_{version}_universal.app.tar.gz", f"agent-relay_{version}_universal.app.tar.gz"),
    }
    updater_keys = {"app": ["darwin-aarch64", "darwin-x86_64", "darwin-aarch64-app", "darwin-x86_64-app"]}
    signed = {"app"}
else:
    system = "linux"
    arch = {"arm64": "aarch64", "amd64": "x86_64"}.get(platform.machine(), platform.machine())
    debarch = {"aarch64": "arm64", "x86_64": "amd64"}.get(arch, arch)
    # Tauri names the AppImage after the Debian arch on x86_64 (amd64) but not on arm64 (aarch64).
    appimage = next((p for p in (bundle / "appimage" / f"Agent Relay_{version}_{a}.AppImage" for a in (arch, debarch))
                     if p.is_file()), bundle / "appimage" / f"Agent Relay_{version}_{arch}.AppImage")
    found = {
        "appimage": (appimage, f"agent-relay_{version}_{arch}.AppImage"),
        "deb": (bundle / "deb" / f"Agent Relay_{version}_{debarch}.deb", f"agent-relay_{version}_{debarch}.deb"),
    }
    cli_bin = bundle.parent / "relay"
    if cli_bin.is_file():
        cli_name = f"relay_{version}_linux_{arch}.tar.gz"
        cli_tar = out / cli_name
        with tarfile.open(cli_tar, "w:gz") as tf:
            info = tf.gettarinfo(str(cli_bin), arcname="relay")
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mode = 0o755
            with cli_bin.open("rb") as f:
                tf.addfile(info, f)
        generated_cli = cli_tar
        found["cli"] = (cli_tar, cli_name)
    updater_keys = {"appimage": [f"linux-{arch}-appimage", f"linux-{arch}"], "deb": [f"linux-{arch}-deb"]}
    signed = {"appimage", "deb"}
manifest_path = out / "latest.json"
try:
    manifest = json.loads(manifest_path.read_text())
except (OSError, ValueError):
    manifest = {}
if manifest.get("version") != version:  # a new version: other platforms' entries are old
    manifest = {}
platforms = manifest.get("platforms", {})
downloads = [d for d in manifest.get("downloads", []) if not (d.get("os") == system and d.get("arch") == arch)]
for kind, (src, name) in found.items():
    if not src.is_file():
        sys.exit(f"Missing {src}: build first")
    if kind in signed:
        sig = Path(str(src) + ".sig")
        if not sig.is_file():
            sys.exit(f"Missing {sig}: build with TAURI_SIGNING_PRIVATE_KEY and RELAY_UPDATER_PUBKEY set")
        signature = sig.read_text().strip()
        import base64
        trusted = base64.b64decode(signature).decode().splitlines()[2]
        if f"version:{version}" not in trusted:
            sys.exit(f"{sig} was not signed for version {version}: {trusted}")
    if src.resolve() != (out / name).resolve():
        shutil.copyfile(src, out / name)
    data = (out / name).read_bytes()
    for key in updater_keys.get(kind, []):
        platforms[key] = {"url": name, "signature": signature}
    if kind != "app":  # the updater's archive is no download for people
        downloads.append({"os": system, "arch": arch, "kind": kind, "file": name, "size": len(data),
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
