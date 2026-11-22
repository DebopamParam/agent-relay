# M0a — Renewing Codex and Claude logins in place

**Decision.** Ship login refresh on by default for both providers, by running a non-interactive CLI command inside the person's own config directory and never on a copy (`codex mcp list`, `claude -p /status`), and show "login could not be renewed" when the expiry does not move forward. One check on a real login by the owner stays open before the M5 release.

## Scope and method

No real login was used. Both runs used synthetic logins in throwaway config directories, with the CLI's own refresh endpoint pointed at a stand-in server. Versions: `codex-cli 0.170.0`, Claude Code `2.1.327`, `uname -m` = `aarch64`.

- Codex: `CODEX_HOME` set to an empty directory, `auth.json` written with an access token whose `exp` is 10 s after the epoch, `last_refresh` of `2000-01-01`, and a made-up refresh token. `CODEX_REFRESH_TOKEN_URL_OVERRIDE` pointed at a local stand-in; `chatgpt_base_url` and a model provider pointed at the same stand-in; `HTTP(S)_PROXY` set to a dead port so nothing could leave the machine. The script is `codex-fixture/probe.py`.
- Claude: `CLAUDE_CONFIG_DIR` set to an empty directory, `.credentials.json` written with `expiresAt` in the year 2000 and made-up tokens. `HTTPS_PROXY` pointed at a local CONNECT proxy that served a test certificate (`NODE_EXTRA_CA_CERTS`) for `api.anthropic.com`, `claude.ai` and `platform.claude.com`, and answered `/v1/oauth/token` with a new token. Telemetry, error reporting and auto-update were turned off. The script is `claude-fixture/claude-fresh.py`.

Success means the credential file's expiry moved forward and the stand-in saw one refresh request. Exit codes were not used, as shown below.

## Codex

| Command (fixture login, expired) | Exit | Refresh request | `last_refresh` | Other traffic |
| --- | --- | --- | --- | --- |
| `codex login status` | 0 | none | unchanged | none |
| `codex exec --json --ephemeral … "Reply OK."` | 0 | 1 | advanced | one model request, sent with the new token; none with the old one |
| `codex mcp list` | 0 | 1 | advanced | none |
| `codex doctor` | 0 | 1 | advanced | 1 model-list `GET` |
| `codex debug models` | 0 | 1 | advanced | 1 model-list `GET` |
| `codex debug prompt-input hi` | 0 | 1 | advanced | model list plus plugin and settings `GET`s |

The `exec` row is the last run recorded in `codex-fixture/probe.log`; the other rows are from my rerun of the same script with one command each. An earlier fixture (`codex-result.log`) never reached the refresh endpoint: the CLI answered "logged out or signed in to another account" and timed out. That points at a defect in that first fixture, not at Codex, and I did not diagnose it further. Its `login status` result matches the table (no refresh).

With the stand-in answering `401 {"error":{"code":"refresh_token_reused"}}`, `codex mcp list` exited 0, `codex exec` exited 1, and the stored tokens were left in place. So a refresh failure is visible only from the file or from the `exec` exit code, not from `mcp list`.

Source, `manager-0.170.rs` (Codex 0.170 login crate):

- `auth()` is the only place that refreshes proactively (lines 2703–2717). It refreshes when the access token's JWT `exp` is within 5 minutes (`CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES`, line 233). Only when `exp` cannot be parsed does it fall back to `last_refresh` older than 8 days (`TOKEN_REFRESH_INTERVAL`, lines 232 and 3660–3678). Nothing refreshes in the background of an idle process.
- `login status` reads the file and does not call `auth()`. That is why it did not refresh. Any command that needs a token does.
- A failed refresh is logged, and the old auth is returned unchanged (line 2713–2714). A 401, or an `invalid_grant` 400, is classed as permanent (lines 1845–1849), with messages for expired, reused and revoked refresh tokens (lines 235–240).
- Before refreshing, the CLI reloads `auth.json` from disk and skips the refresh if another process already changed it (`refresh_token_if_unchanged`, line 3467 onward). Two Codex processes sharing one directory therefore do not both spend the refresh token.
- The refresh response carries a rotated refresh token, which is written back. A refresh made on a copy of the directory leaves the original's refresh token spent ("refresh token was already used"). That is the reason for the never-on-a-copy rule below.

## Claude Code

Results of `claude-fresh.py`, one command per run, expired fixture login:

| Command | Exit | `expiresAt` | Refresh request | Model request |
| --- | --- | --- | --- | --- |
| `claude auth status --json`, **fresh** config dir (3 runs) | 0 | advanced | 1 | no |
| `claude auth status --json`, **already used** config dir (rerun) | 0 | unchanged | none | no |
| `claude -p ok --tools "" --model haiku …`, fresh dir (2 runs) | 1 (stand-in has no `/v1/messages`) | advanced | 1 | yes |
| `claude -p ok …`, used dir | 1 | advanced | 1 | yes |
| `claude -p /status`, used dir | 0 | advanced | 1 | no |
| `claude mcp list`, used dir | 0 | advanced | 1 | no |
| `claude doctor`, used dir | 0 | advanced | 1 | no |

The first Claude run (`claude-result.log`) showed `auth status` not refreshing, and the finishing run (`claude-fixture/result.log`) showed it refreshing. I reran both cases here: `auth status` refreshes only the first time the CLI starts in a new config directory (probably its first-start setup; not confirmed), and not afterwards. A real login's directory has been used, so `auth status` is not a renewal command.

Refresh window, `claude -p /status` with `expiresAt` set to now plus N minutes: refreshed at 2, 3, 4 and 5 minutes; not at 6, 30 or 120. The window is therefore about 5 minutes, the same as Codex.

Failure shape: with the stand-in answering `400 invalid_grant`, `claude -p /status` exited 0, set `expiresAt` to 0 and kept the tokens. `claude -p ok` exited 1. The exit code does not say whether renewal worked; the file does.

Claude Code's source is not available, so the window and failure behaviour above are observed, not read. Not tested: two Claude processes refreshing one login at once, and macOS, where the login lives in the Keychain and the CLI writes the refreshed token there itself (see M0b).

## Recommendation

Refresh on by default, in place:

1. The app reads the expiry from the person's own login. When the access token is expired or has 5 minutes or less left (the window both CLIs use), it runs one of the commands above with that person's real `CODEX_HOME` or `CLAUDE_CONFIG_DIR`, from an empty working directory, with stdin closed and a 60 s timeout.
2. After the command, read the login again. Success means the expiry moved forward. Anything else (no change, `expiresAt` 0, a timeout) raises the existing `notice` "login could not be renewed", and the dashboard shows the login as needing a person to open the CLI once. Do not retry in a loop: a permanent failure means the refresh token is spent.
3. Never run the command on a copy of a config directory, never copy `auth.json` or `.credentials.json` for any purpose, and never write the files from the app. Refresh tokens rotate, so a refresh anywhere else logs out the original. Running the CLI itself also means the Keychain write on macOS stays the CLI's job.
4. Prefer commands that make no model call: `codex mcp list` and `claude -p /status`. They are the only ones that renewed with no inference and no extra requests, but they are not documented renewal commands, so M3 keeps the fixture scripts as a contract test, run for each new CLI version. If a command stops renewing, the test fails and the fallback is `codex exec` or `claude -p ok --tools ""`, which cost one small model call per renewal.
5. Serialise per login (one renewal at a time, and not while the person's own CLI is running a session, where it can be detected), because Claude's behaviour under concurrent refresh was not tested.

Warn-only for one provider is the fallback if the owner's check below fails for that provider. It needs no new work: the same `notice` path, with the command skipped.

Open: the owner runs the chosen command once against a real login near expiry, in that login's own directory, and confirms the file's expiry moved and the CLI still works afterwards. A real directory may carry user hooks, plugins and MCP servers that these commands load (not tested here; `mcp list` may contact configured servers). Confirm that is acceptable, or prefer `/status` over `mcp list` for Claude.
