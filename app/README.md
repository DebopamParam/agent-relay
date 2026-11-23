# Agent Relay desktop app

The v2 desktop app (build plan M4). A Tauri 2 window and tray icon around `app/core`: it joins by invite, shares this computer's Codex and Claude Code logins, and runs the local proxy, all in its own process. The `relay` command line comes with it.

| Path | What it is |
| --- | --- |
| `src-tauri/` | The app crate `agent-relay`: `engine.rs` (join, first-run preview, one relay-core session), `logic.rs` (lowering a share, tray state), `zip.rs` (Send logs), `lib.rs` (window, tray, plugins, commands). |
| `ui/` | The window: plain HTML, CSS and ES modules with the same vendored `preact.js` as the dashboard. No build step, no npm packages. |
| `package.json` | The Tauri CLI, a build tool only. Nothing from npm ships in the app. |
| `build-linux.sh` | Builds the `.deb` and `.AppImage`, with signed updater files when a key is given. |

## What a person sees

1. **Join.** Clicking the invite link opens the app (`relay://join/inv_…?gateway=…`). They can also paste the invite link from the admin. The app shows the gateway, their name and what the invite lets this computer do.
2. **First run.** Which logins this computer has, and one slider per agent and window, stopped at the admin's share. They can lower a share, never raise it. "Keep logins fresh" (on by default) and "Start with this computer". Nothing is shared before **Start**.
3. **Tabs.** *This computer*: sharing state, pause, use against each share, logins, served today. *Relay account*: the local proxy, the `relay` command and use today. *Settings*: start at login, keep logins fresh, gateway, version, and **Send logs**, which saves a zip of the app's log to Downloads (uploading it comes later).
4. **Tray.** Four states (sharing, paused, needs attention, offline after a minute without the gateway) and a menu: the current state, Open, Pause or Resume sharing, Quit. Closing the window keeps the app in the tray.

![The four tray states](../docs/design/app-shots/8-tray-states.png)

Screens are in [docs/design/app-shots](../docs/design/app-shots), taken by `tests/app_smoke.py`.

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

### Signed updater files

The updater plugin is built in when a public key is given; checking for and offering updates comes in M5. To try the signing with a throwaway key, kept outside the repository:

```bash
npx tauri signer generate -w /tmp/relay-test/updater.key -p some-password
RELAY_UPDATER_PUBKEY=$(cat /tmp/relay-test/updater.key.pub) \
TAURI_SIGNING_PRIVATE_KEY=$(cat /tmp/relay-test/updater.key) \
TAURI_SIGNING_PRIVATE_KEY_PASSWORD=some-password \
./build-linux.sh                     # also writes a .sig beside each bundle
```

`RELAY_UPDATER_ENDPOINT` sets the manifest URL (default `https://relay.example.com/get/app/latest.json`). Never commit the private key or put it on the gateway's server.

## Test

```bash
cargo test -p agent-relay            # share lowering, tray state, zip, settings before Start
python3 tests/app_smoke.py --shots docs/design/app-shots
```

`app_smoke.py` needs `target/release/relay-gateway` and `target/release/agent-relay`, plus Xvfb, `dbus-run-session`, WebKitWebDriver (`apt install xvfb dbus webkitgtk-webdriver`) and `cargo install tauri-driver`. It starts the Rust gateway with a stand-in provider, makes a real invite through the admin API, opens the app with it as a `relay://` link and walks first run, the tabs, pause, Send logs and going offline, checking each step against the gateway. Everything runs in throwaway homes; it never reads your own logins.

The tray itself does not show under Xvfb (there is no tray host), so the smoke test checks the same state in the window; `logic.rs` tests the tray rules.
