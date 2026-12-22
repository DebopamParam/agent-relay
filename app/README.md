# Agent Relay desktop app

The v2 desktop app (build plan M4, updates in M5). A Tauri 2 window and tray icon around `app/core`: it joins a Team Gateway or Private P2P Circle, shares this computer's Claude Code, Codex and Antigravity logins, and runs the local proxy, all in its own process. The `relay` command line comes with it.

| Path | What it is |
| --- | --- |
| `src-tauri/` | The app crate `agent-relay`: `engine.rs` (join, first-run preview, one relay-core session), `logic.rs` (setting a share, tray state), `zip.rs` (Send logs), `update.rs` (updates from the gateway), `lib.rs` (window, tray, plugins, commands). |
| `ui/` | The window: plain HTML, CSS and ES modules with the same vendored `preact.js` as the dashboard, and a byte-identical copy of its `board.js` for the Pool tab. Dark only, on the dashboard's colours, type and parts (`gateway/web/ui.css`), with its ring mark. No build step, no npm packages. |
| `package.json` | The Tauri CLI, a build tool only. Nothing from npm ships in the app. |
| `build-linux.sh` | Builds the `.deb` and `.AppImage`, with signed updater files when a key is given. |
| `build-macos.sh` | On a Mac: builds the universal `.app`, `.dmg` and the updater's `.app.tar.gz` (signed later, by `release.sh --macos` on the build machine). |
| `smoke-mac.py` | The smoke run on macOS, through the debug build's test hook (`src-tauri/src/testhook.rs`). |
| `build-windows.ps1` | On Windows: builds the per-user NSIS installer, `agent-relay_<version>_x64-setup.exe`, which is also the updater's file (signed later, by `release.sh --windows` on the build machine). |
| `smoke-windows.py` | The smoke run on Windows, through the debug build's test hook: install, links, sharing, the relay command, uninstall. |
| `src-tauri/windows/hooks.nsh` | The installer's additions: `relay.exe` replaced while it runs, its PATH entry and the app's home removed on uninstall. |
| `release.sh` | Builds, signs and stages a release (installers and `latest.json`) for the gateway's releases folder. |

## What a person sees

1. **Join.** Clicking the invite link opens the app (`relay://join/inv_…?gateway=…`). They can also paste the invite link from the admin. The app shows the gateway, their name and what the invite lets this computer do.
2. **First run.** Which logins this computer has, and one slider per agent and window, starting at 70% or the admin's cap if lower. The owner can choose any share from 0% to the cap. "Keep logins fresh" (on by default) and "Start with this computer". Nothing is shared before **Start**.
3. **Workspaces and tabs.** The sidebar switches between saved **Team Gateways** and **Private Circles** (one active at a time) plus **+ New connection**. *This computer*: sharing state, pause, use against each share, logins (with whose account each is: email and plan, shown only here), served today. *Relay account*: the local proxy, the `relay` command and use today. *Pool*: live traffic map when enabled by the gateway admin. *Circle*: Private Circle pairing, verified admin / recommendations, shared accounts, and live activity. *Other apps* (on a gateway with **Uses** or an active Private Circle): a prompt to give the person's coding agent ("Read the skill at <app home>/skills/agent-relay-account/SKILL.md and follow it to set up Agent Relay as a separate account in <app>", the app picked from chips; the app writes the skill there on start), **Copy skill** for agents that cannot read files, the result of `relay account check` with the line for the relay admin when the gateway refuses the app's Codex client name, and each account's home and environment to set up by hand, the key hidden until **Show key** (Copy copies the real value). *Settings*: start at login, keep logins fresh, workspace info, version, **Updates** (choose Official or gateway update source, check, and install signed updates), and **Diagnostic logs**, which saves a scrubbed zip of the app's log.
4. **Update required.** When the admin's minimum version applies, the gateway closes the app's connection (4426) and the window shows only *Update required*, the version needed, and **Update**, which installs it from the gateway and restarts (or the gateway's download page, in a build without an update key).
5. **Tray.** Four states (sharing, paused, needs attention, offline after a minute without the gateway) and a menu: the current state, Open, Pause or Resume sharing, Quit. Closing the window keeps the app in the tray. On Linux the icon is the ring mark on a small dark tile, with a badge for paused, needs attention and offline; on macOS it is a template icon of the mark in the menu bar, and closing the window hides the Dock icon too; on Windows it is the Linux icon in the notification area.

![The four tray states](../docs/design/app-shots/8-tray-states.png)

![The Other apps tab: the prompt for the person's agent, with the skill's path, and Copy skill](../docs/design/app-shots/10-other-apps.png)

Screens are in [docs/design/app-shots](../docs/design/app-shots), taken by `app/smoke.py`. The Other apps tab's check and setup by hand: [10a](../docs/design/app-shots/10a-other-apps-check.png), [10b](../docs/design/app-shots/10b-other-apps-setup.png).

The device key stays a file only the user can read (mode 600, as for `relay`); on macOS it is an item in the login keychain, and Claude Code's login is read from its keychain item ([docs/design/macos.md](../docs/design/macos.md)); on Windows it is a file whose access list names only the person, SYSTEM and Administrators ([docs/design/windows.md](../docs/design/windows.md)).

## Install on Linux

```bash
sudo apt install ./Agent\ Relay_0.1.0_arm64.deb     # puts agent-relay and relay in /usr/bin, registers relay:// links
```

Or make the `.AppImage` executable and run it. The `.deb` is the one that registers `relay://` links with the desktop; with the AppImage, paste the invite link instead.

## Install on macOS

Open the `.dmg`, drag **Agent Relay** onto **Applications**, and open it from there. It is signed ad hoc and not notarized yet, so macOS asks once: click **Done**, then **System Settings → Privacy & Security → Open Anyway**, **Open Anyway** again and the Mac password. The invite page shows the same steps; [docs/design/macos.md](../docs/design/macos.md) has screenshots. *Install the relay command* (Relay account tab) links `/usr/local/bin/relay` into the app, after the Mac password.

## Install on Windows

Run `agent-relay_<version>_x64-setup.exe`. It installs for you only, into `%LOCALAPPDATA%\Agent Relay`, with no administrator, and registers `relay://` links for you. It is not code-signed yet, so the first time Windows says *Windows protected your PC*: **More info**, then **Run anyway**. The app keeps its home in `%APPDATA%\Agent Relay`. *Install the relay command* (Relay account tab) adds the app's `bin` folder (only `relay.exe` is in it) to your own PATH; terminals opened afterwards find `relay`. Uninstall under **Settings → Apps**, which takes it off the PATH; tick *Delete the application data* to remove the home and device key too. Windows 10 and 11 x64; WebView2 is fetched by the installer if it is missing. Details: [docs/design/windows.md](../docs/design/windows.md).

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

On a Mac (Xcode command line tools, Rust with `rustup target add aarch64-apple-darwin x86_64-apple-darwin`, Node):

```bash
RELAY_UPDATER_PUBKEY=$(cat updater.key.pub) app/build-macos.sh ~/relay-out   # universal .dmg and .app.tar.gz
app/build-macos.sh --no-bundle                                              # just the .app
```

The updater's file is not signed on the Mac: copy `~/relay-out` to the build machine and stage it there with `app/release.sh --macos ~/relay-out ~/relay-release` (below). The private key never goes to the Mac.

On Windows 10 or 11 x64 (Visual Studio Build Tools with the C++ workload and the Windows SDK, Rust for `x86_64-pc-windows-msvc`, Node; all can be installed per user except the Build Tools), in PowerShell:

```powershell
$env:RELAY_UPDATER_PUBKEY = Get-Content updater.key.pub
powershell -ExecutionPolicy Bypass -File app\build-windows.ps1 $HOME\relay-win-out   # installer and build.json
powershell -ExecutionPolicy Bypass -File app\build-windows.ps1 -NoBundle              # just target\release\agent-relay.exe
```

The installer bundles `relay.exe` as `bin\relay.exe`. Copy `relay-win-out` to the build machine and stage it with `app/release.sh --windows <copy> ~/relay-release`; the script refuses to run with `TAURI_SIGNING_PRIVATE_KEY` set, so the key never goes to Windows. A Windows computer with Smart App Control on cannot run the build (Rust's build scripts are unsigned programs); turn it off on the build computer, or build in a VM.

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

`release.sh --macos <dir>` signs a Mac build's `.app.tar.gz` (bound to the version) and adds it as `darwin-aarch64-app`, `darwin-x86_64-app`, `darwin-aarch64` and `darwin-x86_64`, with the `.dmg` as the macOS download. `release.sh --windows <dir>` checks the installer against `build.json`, signs it (bound to the version) and adds it as `windows-x86_64-nsis` and `windows-x86_64`, and as the Windows download (`kind` `nsis`); the Windows updater runs it with `/UPDATE`, which closes the app, installs over it for the person and starts it again. `release.sh` takes the version from `[workspace.package]` in `Cargo.toml` (raise it there first), runs `build-linux.sh` with the key, copies `agent-relay_<version>_<arch>.AppImage` and `.deb` into the folder, checks that each `.sig` names that version, and writes `latest.json` (updater entries for `linux-<arch>-appimage`, `linux-<arch>-deb` and `linux-<arch>`, and the download list with sizes and sha256). Run it on each architecture into the same folder; it merges. `--no-build` stages what is already built. The gateway serves the folder at `/get/app` (download page), `/get/app/latest.json` and `/get/app/<file>`, and offers the newest build on the invite page ([docs/API.md](../docs/API.md#downloads-and-updates)).

A key change needs every computer to install the new build once by hand, since the old app trusts only the old key.

## Test

```bash
cargo test -p agent-relay            # owner shares, tray state, zip, settings before Start, and
                                     # tests/update.rs: signed N -> N+1 installs, bad signatures refused
cargo build --release -p relay-gateway -p relay-tests   # the gateway and the stand-in provider
./build-linux.sh --no-bundle
RELAY_CHROME=/path/to/chrome-headless-shell \
python3 app/smoke.py --shots docs/design/app-shots      # from the repository root
```

`app/smoke.py` is a dev script, the one piece of Python outside `deprecated/`: it drives a browser and the app over WebDriver, which the Rust tests do not. It needs `target/release/relay-gateway`, `target/release/agent-relay` and `target/release/stand-in` (the Rust stand-in provider of the test harness, `tests/src/bin/stand-in.rs`), plus Xvfb, `dbus-run-session`, WebKitWebDriver (`apt install xvfb dbus webkitgtk-webdriver`) and `cargo install tauri-driver`. It starts the Rust gateway with a stand-in provider, makes a real invite through the admin API, renders the invite page in headless Chrome (`RELAY_CHROME`, or `chrome-headless-shell`/`chromium` on the PATH) and checks its Open button carries the same `relay://` link, opens the app with that link and walks first run, the tabs, pause, Send logs, a request through the local proxy served by another person's computer, the Other apps tab (what each Copy button copies, the skill written in the app's folder, the key masked until shown, the check naming `RELAY_CODEX_CLIENTS=T3 Code` on a gateway that does not list it), going offline, and the *Update required* screen after the admin sets a minimum version, checking each step against the gateway. Everything runs in throwaway homes; it never reads your own logins.

On a Mac, `app/smoke-mac.py` does the same through the debug build's test hook (macOS has no WebDriver for the web view): warm and cold `relay://` links, the device key in the keychain, a test Claude Code login read from the keychain, the menu-bar tray, the Other apps tab (the same checks as `smoke.py`), pause and resume, the LaunchAgent, the `relay` link, close to the menu bar, a second launch, quit. Its docstring has the build commands; it uses the account's real `~/Library` folders and refuses to run when the app already has a home there.

On Windows, `app/smoke-windows.py` (Python 3, in the desktop session) installs the debug installer silently for the user and drives the app the same way: the install (no administrator, the `relay://` handler in HKCU, `bin\relay.exe`), the join screen, warm and cold `relay://` links, the home's and `device.key`'s access lists, a test Claude Code login read from a test folder, sharing and the tray, a request served by another person's computer, *Install the relay command* (the user PATH), `relay claude` running an npm-style `claude.cmd` and passing its exit code back, the Other apps tab, pause and resume, start at login (HKCU Run), a second launch, quit, and the uninstaller removing the app, its link, its PATH entry and start at login. It refuses to run when the app is already installed or has a home, and leaves the PATH as it found it.

The tray itself does not show under Xvfb (there is no tray host), so the smoke test checks the same state in the window; `logic.rs` tests the tray rules.
