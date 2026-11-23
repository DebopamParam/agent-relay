# Agent Relay desktop app

The v2 desktop app (build plan M4, updates in M5). A Tauri 2 window and tray icon around `app/core`: it joins by invite, shares this computer's Codex and Claude Code logins, and runs the local proxy, all in its own process. The `relay` command line comes with it.

| Path | What it is |
| --- | --- |
| `src-tauri/` | The app crate `agent-relay`: `engine.rs` (join, first-run preview, one relay-core session), `logic.rs` (lowering a share, tray state), `zip.rs` (Send logs), `update.rs` (updates from the gateway), `lib.rs` (window, tray, plugins, commands). |
| `ui/` | The window: plain HTML, CSS and ES modules with the same vendored `preact.js` as the dashboard. No build step, no npm packages. |
| `package.json` | The Tauri CLI, a build tool only. Nothing from npm ships in the app. |
| `build-linux.sh` | Builds the `.deb` and `.AppImage`, with signed updater files when a key is given. |
| `release.sh` | Builds, signs and stages a release (installers and `latest.json`) for the gateway's releases folder. |

## What a person sees

1. **Join.** Clicking the invite link opens the app (`relay://join/inv_…?gateway=…`). They can also paste the invite link from the admin. The app shows the gateway, their name and what the invite lets this computer do.
2. **First run.** Which logins this computer has, and one slider per agent and window, stopped at the admin's share. They can lower a share, never raise it. "Keep logins fresh" (on by default) and "Start with this computer". Nothing is shared before **Start**.
3. **Tabs.** *This computer*: sharing state, pause, use against each share, logins, served today. *Relay account*: the local proxy, the `relay` command and use today. *Settings*: start at login, keep logins fresh, gateway, version, **Updates** (check, and install a newer version from the gateway), and **Send logs**, which saves a zip of the app's log to Downloads (uploading it comes later).
4. **Update required.** When the admin's minimum version applies, the gateway closes the app's connection (4426) and the window shows only *Update required*, the version needed, and **Update**, which installs it from the gateway and restarts (or the gateway's download page, in a build without an update key).
5. **Tray.** Four states (sharing, paused, needs attention, offline after a minute without the gateway) and a menu: the current state, Open, Pause or Resume sharing, Quit. Closing the window keeps the app in the tray.

![The four tray states](../docs/design/app-shots/8-tray-states.png)

Screens are in [docs/design/app-shots](../docs/design/app-shots), taken by `app/smoke.py`.

The device key stays a file only the user can read (mode 600, as for `relay`). TODO: the system keychain on macOS and Windows.

## Install on Linux

```bash
sudo apt install ./Agent\ Relay_0.1.0_arm64.deb     # puts agent-relay and relay in /usr/bin, registers relay:// links
```

Or make the `.AppImage` executable and run it. The `.deb` is the one that registers `relay://` links with the desktop; with the AppImage, paste the invite link instead.

## Build

On Debian or Ubuntu (arm64 and x86_64 alike):

```bash
sudo apt install build-essential curl pkg-config libssl-dev file patchelf \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libsoup-3.0-dev \
  nodejs npm
cd app
./build-linux.sh                     # target/release/bundle/{deb,appimage}/
./build-linux.sh --no-bundle         # just target/release/agent-relay, for the smoke test
```

The build first builds `relay` (`cargo build --release -p relay-core --bin relay`), which the `.deb` puts in `/usr/bin`. `npm ci` runs the first time, for the Tauri CLI only.

### Releases and updates

The app updates itself from the gateway it joined: it asks `<gateway>/v2/update/{target}/{arch}/{version}` at launch, every 6 hours, from Settings, and at once when the admin's minimum version applies. Tauri's updater plugin downloads the file and checks its signature against the public key built into the app, and that the signature names the version offered (`requireSignedVersion`), before it replaces anything. The gateway holds no key (S5 in [docs/SECURITY.md](../docs/SECURITY.md)). A build without `RELAY_UPDATER_PUBKEY` has no updater and sends people to the download page.

The signing key lives on the build machine only, never in the repository and never on the gateway's server. Make it once, outside the checkout, and keep the public half for every build:

```bash
npx tauri signer generate -w ~/relay-signing/updater.key -p '<password>'
export RELAY_UPDATER_PUBKEY=$(cat ~/relay-signing/updater.key.pub)
export TAURI_SIGNING_PRIVATE_KEY=$(cat ~/relay-signing/updater.key)
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD='<password>'
app/release.sh ~/relay-release "What changed"     # build, sign, stage
rsync -a ~/relay-release/ vps:/var/lib/agent-relay/releases/
```

`release.sh` takes the version from `[workspace.package]` in `Cargo.toml` (raise it there first), runs `build-linux.sh` with the key, copies `agent-relay_<version>_<arch>.AppImage` and `.deb` into the folder, checks that each `.sig` names that version, and writes `latest.json` (updater entries for `linux-<arch>-appimage`, `linux-<arch>-deb` and `linux-<arch>`, and the download list with sizes and sha256). Run it on each architecture into the same folder; it merges. `--no-build` stages what is already built. The gateway serves the folder at `/get/app` (download page), `/get/app/latest.json` and `/get/app/<file>`, and offers the newest build on the invite page ([docs/API.md](../docs/API.md#downloads-and-updates)).

A key change needs every computer to install the new build once by hand, since the old app trusts only the old key.

## Test

```bash
cargo test -p agent-relay            # share lowering, tray state, zip, settings before Start, and
                                     # tests/update.rs: signed N -> N+1 installs, bad signatures refused
cargo build --release -p relay-gateway -p relay-tests   # the gateway and the stand-in provider
./build-linux.sh --no-bundle
RELAY_CHROME=/path/to/chrome-headless-shell \
python3 app/smoke.py --shots docs/design/app-shots      # from the repository root
```

`app/smoke.py` is a dev script, the one piece of Python outside `deprecated/`: it drives a browser and the app over WebDriver, which the Rust tests do not. It needs `target/release/relay-gateway`, `target/release/agent-relay` and `target/release/stand-in` (the Rust stand-in provider of the test harness, `tests/src/bin/stand-in.rs`), plus Xvfb, `dbus-run-session`, WebKitWebDriver (`apt install xvfb dbus webkitgtk-webdriver`) and `cargo install tauri-driver`. It starts the Rust gateway with a stand-in provider, makes a real invite through the admin API, renders the invite page in headless Chrome (`RELAY_CHROME`, or `chrome-headless-shell`/`chromium` on the PATH) and checks its Open button carries the same `relay://` link, opens the app with that link and walks first run, the tabs, pause, Send logs, a request through the local proxy served by another person's computer, going offline, and the *Update required* screen after the admin sets a minimum version, checking each step against the gateway. Everything runs in throwaway homes; it never reads your own logins.

The tray itself does not show under Xvfb (there is no tray host), so the smoke test checks the same state in the window; `logic.rs` tests the tray rules.
