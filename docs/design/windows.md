# Agent Relay on Windows

The desktop app and the `relay` command on Windows 10 and 11, x64. This note records the decisions, what Windows does at install and first launch, and what was checked. It follows [macos.md](macos.md); where it says nothing, the app behaves as on Linux.

## Build, sign, release

The app is built on a Windows computer and signed for the updater on the build machine that holds the key. The private key never goes to Windows (S5 in [SECURITY.md](../SECURITY.md)); `build-windows.ps1` refuses to run when `TAURI_SIGNING_PRIVATE_KEY` is set.

```powershell
# On Windows (Rust x86_64-pc-windows-msvc, Visual Studio Build Tools with the Windows SDK, Node for the Tauri CLI):
$env:RELAY_UPDATER_PUBKEY = Get-Content updater.key.pub
powershell -ExecutionPolicy Bypass -File app\build-windows.ps1 -Out $HOME\relay-win-out
```

```bash
# Copy relay-win-out to the build machine, then there:
TAURI_SIGNING_PRIVATE_KEY=... TAURI_SIGNING_PRIVATE_KEY_PASSWORD=... \
  app/release.sh --windows <copy of relay-win-out> <releases-dir>
```

- `build-windows.ps1` builds `relay.exe`, then the app with `tauri build --bundles nsis`, using `tauri.windows.conf.json` (merged over `tauri.conf.json` on Windows). It writes `agent-relay_<version>_x64-setup.exe` and `build.json` (version, file, size, SHA-256). `-NoBundle` builds the two programs only.
- **One file for both jobs.** The NSIS installer is the download and the updater's file: Tauri's updater on Windows runs the installer with `/UPDATE`. So there is no separate `.zip`, and `release.sh --windows` signs the `.exe` itself (`tauri signer sign --app-version`, so the signature names the version) and merges into `latest.json`: updater entries `windows-x86_64-nsis` and `windows-x86_64` (the same file), and a download `{os: windows, arch: x86_64, kind: nsis}`. Entries for other systems already in the folder stay.
- The gateway serves the installer at `/get/app` and on the invite page, which shows Windows visitors the first-launch steps below. The minimum version (`RELAY_MIN_APP_VERSION`) applies to Windows as to the others.
- **Not code-signed.** There is no code-signing certificate yet (Authenticode), so SmartScreen asks once (below). A certificate is signed in on the build machine too, when there is one; the updater signature is separate and stays.

## Install and first launch

The installer is per user (`installMode: currentUser`): no administrator, no UAC prompt. It installs to `%LOCALAPPDATA%\Agent Relay` with `relay.exe` at `bin\relay.exe`, adds a Start menu and a desktop shortcut and an entry in *Installed apps*, registers `relay://` under `HKCU\Software\Classes\relay`, and, if WebView2 is missing (it ships with Windows 11 and current Windows 10), fetches Microsoft's bootstrapper and installs it silently.

A file downloaded in a browser carries the *Mark of the Web*, and an unsigned program from the internet meets SmartScreen. The invite page shows these steps to Windows visitors:

1. The browser may say the file *isn't commonly downloaded*: choose **Keep** (in Edge, under **…**, then **Keep anyway**).
2. Open it. *Windows protected your PC*: click **More info**, then **Run anyway**.
3. Follow the installer (no administrator needed). The app opens at the end.

**Smart App Control** (Windows 11, *Windows Security → App & browser control*) blocks unsigned programs outright, with no *Run anyway*. On a computer where it is on, the unsigned build does not run until it is code-signed; the README says so. It also blocks programs built locally, which is why the on-Windows build and smoke below could not run.

Uninstalling (*Settings → Apps → Installed apps → Agent Relay → Uninstall*) removes the program, the Start menu and desktop shortcuts, the `relay://` registration, the autostart entry, and the relay command's `PATH` entry. The app's data (`%APPDATA%\Agent Relay`: device key, settings, logs) stays unless the person ticks *Delete the application data*. The device stays listed on the dashboard until the admin removes it.

## Files and access lists

- **Paths.** Home `%APPDATA%\Agent Relay`, logs `logs\` in it, the `relay` command's log `relay.log` in it, the skill at `skills\agent-relay-account\` in it. `RELAY_APP_HOME` overrides, for tests.
- **Private files (C9 in [SECURITY.md](../SECURITY.md)).** Windows has no mode bits. At the first start the app gives the home an access list of its own: inheritance from `%APPDATA%` removed, full control for the person (by SID), SYSTEM and Administrators, inherited by everything made in it. That is what mode 700 and 600 give on Linux and macOS, root included. It is set with `icacls` and the SID read from `whoami /user`, both by full path from `System32`, with arguments and never a shell line: the workspace forbids `unsafe`, and no crate was added for the Win32 calls (S4).
- **The device key** is a file in the home (`device.key`), under that access list. Credential Manager was not used: reading it needs Win32 calls or a new crate, and its DPAPI protection stops other accounts, which the access list already stops.
- **Roaming.** `%APPDATA%` roams with a roaming profile, so in a domain the home, with the device key, follows the person to their other computers. Two computers would then be one device to the relay. Rare for the people this is for; recorded in C9.

## Logins

Read where the agents keep them on Windows, never written by the app:

- Claude Code: `%USERPROFILE%\.claude\.credentials.json` (or `CLAUDE_CONFIG_DIR`).
- Codex: `%CODEX_HOME%\auth.json`, else `%USERPROFILE%\.codex\auth.json`. A Codex login kept in Credential Manager (`cli_auth_credentials_store = "keyring"`) is not read on Windows, so such a computer shares Codex only with the file store.

Renewal works as on Linux: the app runs the agent's own CLI in place (`claude -p /status`, `codex mcp list`), which renews its own file. The email and plan shown in the app come from the same files. Nothing is copied.

## Launchers and the local proxy

- **Finding the CLI.** npm installs `claude` and `codex` as `.cmd` shims, beside an extensionless shell script Windows cannot run. The launcher looks a bare name up in `PATH` with the extensions of `PATHEXT` in order (`claude.exe`, then `claude.cmd`, …), never the extensionless file, and runs the full path it found.
- **Running a `.cmd` safely.** Rust's `std::process::Command` runs `.cmd` and `.bat` files through `cmd.exe` with its own escaping of each argument (the fix for CVE-2024-24576), and refuses arguments it cannot quote safely. The launcher hands every argument over as it is and never builds a command line itself. The checks pass `"say hi" --print` through the shim and back.
- **Exit codes.** `relay claude …` and `relay codex …` exit with the agent's own code (a `.cmd` shim passes it through), so scripts and other apps see failures.
- **Stopping.** A renewal that hangs is stopped with `taskkill /T /F` on its process tree, since killing the `cmd.exe` of a shim would leave `node` running.
- **No console windows.** Processes the app starts (renewals, `icacls`, `whoami`, PowerShell) get `CREATE_NO_WINDOW`, so nothing flashes on screen.
- **The local proxy** is the same as elsewhere: `127.0.0.1:47800`, its key in the home.
- **The account command for other apps.** The Other apps tab and `relay account` show, on Windows, one PowerShell line that sets the relay's variables, runs the agent and then puts every variable it touched back as it was (`& { $keep = …; try { … claude } finally { … } }`), so pasting it into an open PowerShell leaves no relay variables behind; the exit code passes through.

## The relay command

*Install the relay command* on the Relay account tab adds `%LOCALAPPDATA%\Agent Relay\bin` to the person's own `PATH` (`HKCU\Environment\Path`); no administrator. The installed `relay.exe` is the one the installer keeps up to date, so an update updates the command.

- The value is read and written through Windows PowerShell with .NET's registry API (`GetValue(…, DoNotExpandEnvironmentNames)`, `SetValue` with the value's own kind, `REG_EXPAND_SZ` for a new one), so `%VARIABLES%` in it stay unexpanded. The value travels as base64 of UTF-8 out of PowerShell and in an environment variable into it, never in a command line, so names in any language survive (`reg.exe` would pass them through the console's code page). Only our entry is added or removed; the rest is kept as it was, in order.
- Windows tells running programs through `WM_SETTINGCHANGE`; PowerShell sends it by setting and clearing a user variable. Explorer picks the change up, so terminals opened from then on find `relay`; ones already open need a restart, which the app says.
- The uninstaller runs `relay.exe windows-path remove` first (a hidden subcommand), so the entry leaves with the program. An update (`/UPDATE`) keeps it. A manual reinstall that uninstalls first would drop it, so the app remembers that the person installed the command (`relay_command` in `app.json`) and puts it back at its next start.
- `~/.local/bin` and a `.cmd` shim in a folder already on `PATH` were not chosen: no such folder exists on a fresh Windows, and the `bin` folder of the install keeps one copy.

## The app on Windows

- **Tray.** The icon is in the notification area, one per state as on Linux, with the same menu; a left click opens the window.
- **Window.** Dark (`theme: Dark`), as on the other systems. Closing it hides it; the app stays in the tray. Quit is in the tray menu.
- **One copy.** A second launch hands its arguments and link to the running app and exits; the running one shows its window.
- **Links.** `relay://join/…` is registered per user by the installer. A link opened while the app runs joins in that app (warm, through the single-instance plugin); a link opened while it is not running starts it and joins (cold).
- **Start at login.** `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `Agent Relay`, starting the app with `--hidden`. Windows lists it under *Settings → Apps → Startup*; the uninstaller removes it.
- **Updates.** The updater downloads the signed installer, checks its signature against the app's key, says *updating: the installer takes over* in the log, and runs it with `/UPDATE`; the installer closes the app, replaces it, and starts it again. `relay.exe` may be running in a terminal at that moment: the installer renames the old one to `relay.exe.old` first (Windows allows renaming a running program, not replacing it) and deletes it when it can.

## Checked

| What | Result |
| --- | --- |
| `cargo clippy --locked --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings`, on Linux | clean: every `#[cfg(windows)]` path type-checks (the C build steps are faked; nothing is linked) |
| `cargo test` on Linux | the Windows logic that does not need Windows runs everywhere: `PATHEXT` look-up, the `PATH` entry added once and removed, the PowerShell value parsing (non-ASCII names, wrong kinds), the SID from `whoami`, the scoped PowerShell account line; the gateway's Windows updater and download entries (`releases.rs`, `tests/v2.rs`) |
| The PowerShell `PATH` read and write, on Windows 11 | on a scratch key: kind kept, `%VARIABLES%` not expanded, a non-ASCII entry intact. On the real `HKCU\Environment` only reads |
| The account line, on Windows 11 | in a PowerShell session: the variables are set inside, the previous values back afterwards, exit code 7 passed through |
| `app/release.sh --windows`, on the build machine | signs a stand-in installer: two updater entries and one download; the signature checks against the public key with the right key id and the trusted comment `version:0.1.1` |

## Still for the owner

- **The build and the smoke on Windows.** The Windows computer used for this port has Smart App Control on, which blocks every program built there (`cargo build` fails at its first build script, *An Application Control policy has blocked this file*, os error 4551). Turning it off is for that computer's owner to decide. On a computer without it: `app\build-windows.ps1`, `cargo test -p relay-core -p agent-relay -p relay-gateway`, `cargo test -p agent-relay --test update` (a signed N → N+1 installer runs, unsigned and wrongly signed refused), and `python app\smoke-windows.py` (install, links, sharing and use through stand-in providers, the relay command, autostart, single instance, quit, uninstall).
- **A real Claude Code and Codex on Windows**: the `.cmd` shims from npm, renewal in place, and a request shared from that computer.
- **A code-signing certificate**, for SmartScreen and Smart App Control.
- **The roaming-profile case** (above), if the app goes to computers in a domain.
