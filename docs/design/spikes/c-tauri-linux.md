# M0c — Tauri deep link, single instance and updater on Linux

**Decision.** Keep Tauri 2 with the deep-link, single-instance, autostart and updater plugins, and set `bundle.linux.deb.desktopTemplate` so the generated `.desktop` has `Exec=… %u`; the signed updater refused a missing and a wrongly signed release and installed a valid one on arm64 Linux. x86_64 Linux, macOS and Windows are not covered here: x86_64 Linux is built on the x86 VM, macOS and Windows later.

## Build

A throwaway app (`relay-m0`, identifier `io.agentrelay.m0`, a tray icon and a one-page window) on arm64 Linux, `uname -m` = `aarch64`. Tauri 2.12.7, `@tauri-apps/cli` 2.12.6, plugins deep-link 2.6.3, single-instance 2.5.5 (feature `deep-link`), autostart 2.7.0, updater 2.14.1. Build dependencies came from apt: `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `libsoup-3.0-dev`, `patchelf`, `xvfb`, `xdg-utils`, `desktop-file-utils`.

| Artifact | Size | Notes |
| --- | ---: | --- |
| `relay-m0` binary | 18.1 MiB | release profile |
| `Relay M0_0.1.0_arm64.deb` | 5.77 MiB | `Depends: libayatana-appindicator3-1, libwebkit2gtk-4.1-0, libgtk-3-0` |
| `Relay M0_0.1.x_aarch64.AppImage` | 82.64 MiB | bundles the WebKit libraries; no system dependencies |

Incremental release builds took 11–13 s. Two things went wrong on the way:

- The first build failed with `cannot find serde_json in the list of imported crates` at `tauri::generate_context!()`. Add `serde_json = "1"` to the app's own `Cargo.toml`.
- `tauri build` stopped with "A public key has been found, but no private key" once `plugins.updater.pubkey` was set and `createUpdaterArtifacts` was on. Export `TAURI_SIGNING_PRIVATE_KEY` (and its password) for every bundle build, including test builds. The AppImage bundles in `appimage-0.1.0.log` and `appimage-0.1.1.log` also wrote a `.sig` each. A first AppImage attempt (`build-second.log`) ends at the "Bundling" line with no result, and the environment that produced the later successful builds was not recorded; a rebuild on the build machine needs to be run once to confirm the AppImage step works with no extra setup.

## Deep link and single instance

The test app logs `cold deep link: N URL(s)` when `get_current()` returns URLs at start-up, and `warm deep link: N URL(s), join=true` from `on_open_url` when a second launch forwards its URL. Config: `plugins.deep-link.desktop.schemes = ["relay"]`, and `tauri_plugin_single_instance` first in the plugin list.

Launching the binary with a `relay://join/…` argument (`gui/cold.log` and `gui/second.log`; the launch script was not kept, so this is read from the logs): `cold deep link: 1 URL(s)`. A second launch with a second URL printed `second instance forwarded` in the first process and `warm deep link: 1 URL(s), join=true`. The same run enabled and disabled autostart through the plugin (`autostart enabled: true`, `autostart disabled: true`).

The launch from a link is what a browser does, so I tested it with `gio open relay://join/test-cold` and then `gio open relay://join/test-warm`, under Xvfb, with a private `XDG_DATA_HOME`/`XDG_CONFIG_HOME`, the extracted `.deb` on `PATH`, `update-desktop-database` and `xdg-mime default relay-m0.desktop x-scheme-handler/relay` (`launch-gio.sh`):

| Package | `.desktop` `Exec` | cold `gio open` | warm `gio open` |
| --- | --- | --- | --- |
| stock `.deb` (`gui-stock.log`) | `relay-m0` | app started, no `cold deep link` line | `second instance forwarded`, no `warm deep link` line |
| fixed `.deb` (`gui-fixed.log`) | `relay-m0 %u` | `cold deep link: 1 URL(s)` | `second instance forwarded`, `warm deep link: 1 URL(s), join=true` |

The stock `.desktop` that Tauri generates has `MimeType=x-scheme-handler/relay` (from the deep-link config) but `Exec=relay-m0` with no `%u`, so GLib starts the app and drops the URL. The fix is a custom desktop template, in `src-tauri/tauri.linux.conf.json`:

```json
{"bundle":{"linux":{"deb":{"desktopTemplate":"relay.desktop.hbs"}}}}
```

and `src-tauri/relay.desktop.hbs`, which is the stock entry with `Exec={{exec}} %u`:

```
[Desktop Entry]
Type=Application
Name={{name}}
Exec={{exec}} %u
Icon={{icon}}
Terminal=false
Categories={{categories}}
StartupWMClass={{icon}}
{{#if mime_type}}MimeType={{mime_type}}{{/if}}
```

The setting is under `deb`, but the AppDir inside the 0.1.1 AppImage build shows the same `Exec=relay-m0 %u` in both of its `.desktop` copies, so one template covers both bundles. The AppImage's own scheme registration (the plugin's runtime `register` call on Linux) was not tested; only the `.deb` path was.

## Updater with a signed release

Setup: `plugins.updater.pubkey` holds the public half of a test key made with `tauri signer generate`; the endpoint was a local HTTP server serving `latest.json` and an AppImage. A plain-HTTP endpoint needs `dangerousInsecureTransportProtocol: true`, which production must not set. The manifest names `linux-aarch64` and `linux-aarch64-appimage` (an x86_64 release also needs `linux-x86_64`). Installed version 0.1.0, offered version 0.1.1, started with `RELAY_M0_UPDATE_TEST=1`, which calls `check()` then `download_and_install()` and exits with 0 (installed), 2 (no update) or 3 (error). Server log: `updater/http.log`.

| Case | Manifest | App output | Download? |
| --- | --- | --- | --- |
| Missing signature | no `signature` field (inferred from the error) | `updater error: missing field \`signature\`` | no (`latest.json` only) |
| Wrong signature | 0.1.1 file signed with a second key (`tauri signer sign`) | `update available=0.1.1`, then `updater error: The signature was created with a different key than the one provided` | yes, whole file fetched then rejected |
| Valid signature | signed with the key whose public half is embedded | `update available=0.1.1`, `update installed` | yes |

After the valid case the installed `Relay.AppImage` had the same SHA-256 as the served update file (the original did not), and a relaunch printed `version=0.1.1` (`relaunch.log`). Not run: a correctly signed manifest pointing at a file whose bytes were altered after signing. It should fail the same check, but it was not tried, and the plan's M5 update test should include it.

## Not covered here

- x86_64 Linux: this host is arm64, so only `aarch64` artifacts exist. `docker run --rm --platform linux/amd64 alpine:3.20 uname -m` fails here with `exec /bin/uname: exec format error`; there is no `/proc/sys/fs/binfmt_misc` and no `qemu-x86_64`, so Docker cannot emulate amd64. Build x86_64 on the x86 VM (there is no CI).
- macOS and Windows: deep links (`Info.plist` scheme and the Windows registry entry), the updater and autostart behave differently there, and nothing was run. They are checked by hand when those builds are added.
- A real desktop session: tests ran under Xvfb with no session bus, so tray visibility and a browser-initiated link click were not seen.
