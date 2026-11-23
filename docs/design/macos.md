# Agent Relay on macOS

The desktop app and the `relay` command on macOS 11 and later, one universal build for Apple Silicon and Intel. This note records the decisions, what macOS does at first launch and at the keychain, and what was checked on a Mac (macOS 26.6 on Apple Silicon, a virtual machine with a desktop session).

## Build, sign, release

The app is built on a Mac and signed for the updater on the build machine that holds the key. The private key never goes to the Mac (S5 in [SECURITY.md](../SECURITY.md)).

```bash
# On the Mac (Xcode command line tools, Rust with both darwin targets, Node for the Tauri CLI):
RELAY_UPDATER_PUBKEY="$(cat updater.key.pub)" app/build-macos.sh ~/relay-out
# Copy ~/relay-out to the build machine, then there:
TAURI_SIGNING_PRIVATE_KEY=... TAURI_SIGNING_PRIVATE_KEY_PASSWORD=... \
  app/release.sh --macos <copy of relay-out> <releases-dir>
```

- `build-macos.sh` builds `relay` for both architectures, joins them with `lipo`, and builds one `universal-apple-darwin` app with `relay` inside (`Contents/MacOS/relay`). It writes `agent-relay_<version>_universal.dmg` (the download), `agent-relay_<version>_universal.app.tar.gz` (the updater's file, unsigned) and `build.json`.
- The app is signed **ad hoc** (`signingIdentity: "-"`, flags `adhoc,runtime`): there is no Apple Developer ID yet, so it is not notarized. That is why Gatekeeper asks at first launch (below) and why the keychain is used through `/usr/bin/security` (below).
- `release.sh --macos` signs the `.app.tar.gz` with `tauri signer sign --app-version`, so the signature names the version (`requireSignedVersion`), and merges into `latest.json`: updater entries `darwin-aarch64`, `darwin-x86_64`, `darwin-aarch64-app` and `darwin-x86_64-app` (all the same universal file), and a download `{os: macos, arch: universal, kind: dmg}`. Linux entries already in the folder stay.
- The gateway serves the `.dmg` at `/get/app` and on the invite page. Browsers on a Mac always report an Intel Mac, so the page offers the universal build to every Mac.
- The `.dmg` is laid out without scripting Finder (`CI=true`), so building over `ssh` raises no automation prompt; the window shows the app and an Applications link.

## First launch (Gatekeeper)

An app downloaded in a browser carries the `com.apple.quarantine` attribute. For an ad-hoc signed app, macOS 15 and later no longer offer *Open* in the Control-click menu; the way through is System Settings. On macOS 26.6, with a `.dmg` quarantined as Safari does, these steps worked; the invite page shows them to Mac visitors:

1. Open the `.dmg` and drag **Agent Relay** onto **Applications**.
2. Open Agent Relay. macOS says *“Agent Relay” Not Opened* (*Apple could not verify…*): click **Done**.
3. **System Settings → Privacy & Security**, scroll to *Security*: next to *“Agent Relay” was blocked to protect your Mac* click **Open Anyway**.
4. macOS asks *Open “Agent Relay”?*: click **Open Anyway**, then enter the Mac password and **OK**. The app opens.

After that it opens like any app, with no dialog. Or, in Terminal, `xattr -dr com.apple.quarantine "/Applications/Agent Relay.app"` before the first launch: the app then opens at once (checked).

![The first launch, step by step](app-shots/mac-first-launch.png)

The invite page in Safari on that Mac, serving the release staged from this build (`/get/app` and the invite both offer the universal `.dmg`):

![The invite page on a Mac](app-shots/mac-invite-page.png)

**Drag in Finder; do not copy in Terminal or run from the disk image.** A quarantined app that Finder did not move (copied with `cp` or `ditto`, or opened straight from the mounted `.dmg`) runs *translocated*: from a random read-only folder under `/private/var/folders/…/AppTranslocation/`. From there the updater cannot replace it, and start at login and the `relay` link would point at a folder that goes away. Finder's drag marks the copy (quarantine flags `0183` instead of `0083`) and it runs from `/Applications`. The app checks its own path and, when it runs from `/Volumes/` or a translocated folder, says at the top of the window: *Quit it, drag Agent Relay onto Applications in Finder, and open it from there.*

With a Developer ID and notarization these steps go away; that needs the owner's Apple Developer account.

## Keychain

### What is read and written

| Item | Who writes it | Agent Relay |
| --- | --- | --- |
| Claude Code's login: service `Claude Code-credentials` (with `CLAUDE_CONFIG_DIR` set: `Claude Code-credentials-<first 8 hex of sha256(dir)>`) | Claude Code, with `/usr/bin/security` | reads it, never writes it; the file `.credentials.json` is used when there is no item or the keychain refuses |
| Codex's login, when `cli_auth_credentials_store` is `keyring` (or `auto` found the keychain): service `Codex Auth`, account `cli|<first 16 hex of sha256(CODEX_HOME)>` | Codex, through Security.framework | reads it, never writes it; `auth.json` first, as Codex itself prefers the file when there is one |
| The device's Ed25519 key: service `Agent Relay device key`, account the app's home folder | the app or `relay join` | reads and writes it |

Login renewal stays *run the agent's own CLI in place* (`claude -p /status`, `codex mcp list`): the CLI updates its own keychain item; the app reads it again afterwards. The app never writes a provider's item. For Claude Code the renewal passes `CLAUDE_CONFIG_DIR` only when the person's environment sets it, since setting it, even to `~/.claude`, makes Claude Code use the suffixed item.

The device key moves into the keychain the first time a build with this code starts on a computer that has `device.key`: it is written, read back and compared, and only then is the file removed. If the keychain refuses (no desktop session, or `RELAY_KEY_STORE=file`), the key stays a mode-600 file as on Linux.

### Through `/usr/bin/security`, not Security.framework

A keychain item has an access list of programs that may read it without asking. Programs are identified by code signature. Agent Relay's ad-hoc signature changes with every build, so a grant to the app itself would be asked again after every update. `/usr/bin/security` is signed by Apple and does not change, so the app runs it for every keychain call:

- Claude Code writes its item with `/usr/bin/security`, so the tool is on the item's list already: **no prompt is expected** for Claude Code's login. (The test item in the smoke run is shaped the same way and read without a prompt; a real Claude Code login on a Mac is still to be checked, see below.)
- The device key is written by the tool too, so the app and `relay` read it without a prompt.
- An item another program made with a narrower list, such as Codex's, prompts the first time. The prompt names **security**, not Agent Relay.

Secrets never go on a command line: writes go through `security -i` on stdin, and reads print the secret on the tool's stdout. Every call has a 90-second limit, since a prompt waits for the person.

### The prompt, as seen on macOS 26.6

Reading an item whose list does not include `/usr/bin/security`:

![The keychain prompt](app-shots/mac-keychain-prompt.png)

*security wants to use your confidential information stored in “…” in your keychain. To allow this, enter the “login” keychain password.* Buttons: **Always Allow**, **Deny**, **Allow**.

- **Always Allow** (with the password) adds `/usr/bin/security` to the item's list. Later reads ask nothing, and this held across an app update: the 0.1.0 test build was granted Always Allow, updated itself to 0.1.1, restarted, and read the item again with no prompt.
- **Allow** grants this one read. The app reads a login on each request (cached for 3 seconds), so it would ask again and again: Always Allow is the answer to give.
- **Deny** makes the tool exit with status 128. The app shows *macOS did not let Agent Relay read the Claude Code login from the keychain (denied at the keychain prompt). Allow it when macOS asks.*, falls back to the login file if there is one, and asks again no sooner than 60 seconds later. While one prompt is open, other reads do not open a second one; they report *waiting for an answer at the keychain prompt*.
- While a prompt is open the window waits for it (on the first screen it shows *Starting…*).

**Mitigation.** The prompt is shown only for an item the tool is not yet trusted for, once per item, and the answer survives updates. For Codex the simplest path is to keep Codex's default file store; the app reads `auth.json` without any prompt. What Always Allow means for security is C7 in [SECURITY.md](../SECURITY.md#credentials).

## The app on macOS

- **Paths.** Home `~/Library/Application Support/Agent Relay` (a home at `~/.config/agent-relay` with a `device.json` is kept and used); log `~/Library/Logs/Agent Relay/app.log` (the `relay` command: `relay.log` there). `RELAY_APP_HOME` overrides both, for tests.
- **Menu bar.** The tray icon is a template image in the menu bar (black and alpha, so macOS draws it in the menu bar's colour, which on macOS 26 follows the wallpaper), one per state, all the dashboard's ring mark: sharing, paused and needs attention (a badge cut out of the mark), offline (faded, with a badge). The menu is the same as on Linux.
- **Window and Dock.** Closing the window hides it and the Dock icon; the app stays in the menu bar. *Open* in the tray menu, clicking the Dock icon, opening the app again or a `relay://` link brings the window and the Dock icon back. Quit is in the tray menu and ⌘Q.
- **One copy.** A second launch hands its link to the running app and exits.
- **Links.** `relay://join/…` is registered in `Info.plist`; a link opened while the app runs joins in that app (warm), and a link opened while it is not running starts it and joins (cold).
- **Start at login.** A LaunchAgent (`~/Library/LaunchAgents/Agent Relay.plist`) that starts the app with `--hidden`. macOS shows *App Background Activity: “agent-relay” can run in the background* when it is added; it is listed under *Login Items & Extensions*.
- **The `relay` command.** *Install the relay command* makes `/usr/local/bin/relay` a symbolic link to `Contents/MacOS/relay` inside the app, so an update of the app updates the command. `/usr/local/bin` is on the Terminal's `PATH` (`/etc/paths`) but owned by root on a Mac without Homebrew, so the app asks through macOS's own password prompt (`do shell script … with administrator privileges`; the prompt is titled *osascript* and says *Agent Relay wants to install the relay command.*). Cancel leaves nothing and the app says *Not installed: the password prompt was cancelled.* `~/.local/bin` was not chosen: it is not on a Mac's `PATH`.

## Checked on the Mac

| What | Result |
| --- | --- |
| `cargo test -p agent-relay -p relay-core` | all pass, including the macOS tests: keychain round trip in a throwaway keychain file, logins read from keychain items, the device key moving into the keychain, the `relay` link, and `tests/update.rs` (a signed N → N+1 `.app.tar.gz` installs over the bundle; unsigned and wrongly signed refused) |
| `app/smoke-mac.py` (debug app, Rust gateway, stand-in provider, real invites) | 45 of 45 checks: warm and cold `relay://` links, device key in the keychain and no file, `~/Library` paths, a test Claude Code login read from the keychain, Start, sharing through the menu-bar tray, a request through the local proxy served by another computer, pause and resume (window and tray menu), the LaunchAgent, the `relay` link, close to the menu bar, single instance, offline and back, quit |
| Gatekeeper, first launch | the steps above, with a quarantined `.dmg` and a Finder drag; `xattr -dr` skips them; a Terminal copy runs translocated |
| `relay` command into `/usr/local/bin` | the password prompt, the link, `relay --version`; Cancel |
| Updates with the real app | 0.1.0 joined a local gateway (test builds that allow plain `http`, which release builds refuse). A wrongly signed 0.1.1 was refused (*The update's signature does not match this app's key…*), an unsigned one was not offered by the gateway, and the signed 0.1.1 installed over `/Applications/Agent Relay.app`, restarted, kept its ad-hoc signature, raised no Gatekeeper dialog, and reconnected as 0.1.1 with the same device key from the keychain |
| Keychain prompts | first read of a restricted item: the prompt above; Always Allow: no prompt after, also after the update; Deny: reported as denied |

![The menu-bar icon in each state](app-shots/mac-8-tray-states.png)

The smoke run's screens: [join](app-shots/mac-1-join.png), [first run](app-shots/mac-2-first-run.png), [this computer](app-shots/mac-3-this-computer.png), [relay account](app-shots/mac-4-relay-account.png), [paused](app-shots/mac-5-paused.png), [settings](app-shots/mac-6-settings.png), [offline](app-shots/mac-7-offline.png); and the [`relay` command's password prompt](app-shots/mac-cli-prompt.png).

## Still for the owner

- **A real Claude Code login on a Mac.** Check that `Claude Code-credentials` reads with no prompt, and that renewal (`claude -p /status` in place) moves its expiry. Our checks used test items only; a copy of a real login was never touched.
- **A real Codex login in the keychain** (`cli_auth_credentials_store = "keyring"`): expect one prompt naming *security*; answer Always Allow.
- **An Intel Mac.** The universal build has both architectures (`lipo -archs`), but it ran on Apple Silicon only.
- **Developer ID and notarization**, when there is an Apple Developer account: no Gatekeeper steps, and the app could then hold its own keychain grants.
