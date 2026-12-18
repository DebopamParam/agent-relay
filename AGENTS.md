# Working on Agent Relay

This file is for coding agents (Codex, Claude Code, Cursor, OpenCode and others) and for people who work with them. [README.md](README.md) explains what the project does and how to run it.

## How to work

Reproduce a bug before you fix it, fix the root cause, keep changes small, and verify with the commands below before you report. Say what you ran and what it showed.

## Map

| Path | What it is |
| --- | --- |
| `gateway/src/` | `relay-gateway`: device keys and the app socket (`/v2/ws`, `POST /v2/join`; `ws.rs`, `devices.rs`), request policy, budgets, sticky routing, the 429 bench (`relay.rs`, `donor.rs`, `consumer.rs`), dashboard API and event stream (`admin.rs`, `http.rs`), state on disk (`store.rs`) or in PostgreSQL when `RELAY_DATABASE_URL` is set (`db.rs`; `gateway/tests/db.rs` runs against a real one with `RELAY_TEST_DATABASE_URL`). Error reports in `obs.rs`, log shipping in `logging.rs`, log uploads in `logs.rs`. Gateway-direct (opt-in hosted access tokens): the RAM-only vault, grants and remote owner API in `hosted.rs`, its provider calls and quota polls in `hosted/execute.rs`. |
| `crates/` | `policy` (allowlist re-encode, routing, budgets), `protocol` (socket frames, handshake, versions), `provider` (provider calls, scanner, the scrubber in `scrub.rs`), `upstream` (the HTTPS client, Codex usage and Antigravity catalog reads the app and the gateway share). |
| `app/core/` | The `relay` binary and library: join by invite, sharing, the local proxy and CLI launcher, login refresh, owner page, local usage, and Gateway-direct consent and token upload (`hosted.rs`). |
| `app/src-tauri/` | The desktop app `agent-relay` (Tauri 2): window, tray, deep links, autostart, updates from the gateway, and `app/core`'s session in-process. `engine.rs` does the work, `logic.rs` holds owner shares and tray state, `update.rs` the updater; `windows/hooks.nsh` and `tauri.windows.conf.json` the Windows installer. Build and test steps in `app/README.md`. |
| `app/ui/` | The app's window: plain HTML, CSS and ES modules on copies of `gateway/web/preact.js` and `gateway/web/board.js`, kept byte-identical (`gateway/tests/gateway.rs` checks). No build step, no npm packages; `app/package.json` is the Tauri CLI only. |
| `gateway/web/` | Dashboard (`index.html`, `app.js`, `board.js` for the main view the app's Pool tab shares, `wizards.js`, `people.js`, `ui.css`), login page, invite and download page (`join.html`, `join.js`), the Gateway-direct remote owner page (`owner.html`, `owner.js`), and the presentation deck (`present.*`, `flow.js`, `app.css`). No build step: `app.js` is an ES module that imports the vendored `preact.js`. |
| `deploy/` | `compose.yaml` (Caddy, gateway, PostgreSQL `db`, Bugsink, VictoriaLogs), `compose.standalone.yaml` (Caddy, gateway, `db` only), `Dockerfile`, `Caddyfile`, `.env.example`, and the `relay` script (init, up, backup, restore, update; `RELAY_STACK` picks the stack); guides in `deploy/README.md` and `docs/HOSTING.md`. |
| `tests/` | The black-box harness (`relay-tests`): stand-in providers (`src/standin.rs`, binary `stand-in`), the end-to-end test (`e2e.rs`) and sub-agent fan-out test (`fanout.rs`) on the real `relay-gateway`, `relay`, `codex` and `claude`, a dashboard fixture server (binary `ui-fixture`), the compose drill, and the golden files the `policy` crate replays (`golden/`). |
| `skills/agent-relay-account/` | The skill that tells a coding agent how to add the relay as a separate account in another app (`SKILL.md` and a short recipe per app; keep them concise). Built into the app and `relay` by `app/core/src/skill.rs`, which keeps a copy in the app's home; the Other apps tab's prompt names its path. |
| `docs/ARCHITECTURE.md` | Diagrams of the parts, one request hop by hop, routing, and use from other apps. |
| `docs/API.md` | Wire contract between all parts. |
| `docs/SECURITY.md` | Threat model and decisions log. |
| `docs/HOSTING.md` | Hosting and running a gateway, agent-first: a prompt for a coding agent, the compose stacks with PostgreSQL, secrets, day-2 admin, backup, updates, troubleshooting. |
| `docs/CHECKS.md` | Pre-PR checklist: small-model whole-repo sweep, skill/doc/UI sync, provider invariants, and test gates. |
| `deprecated/` | The v1 Python (gateway, donor and consumer scripts, their tests and deployment files), kept for reference. See the rule below. |

## Commands

```bash
cargo fmt --check                            # formatting
cargo clippy --all-targets -- -D warnings    # lints, warnings are errors
cargo test                                   # every crate, the gateway, the app, and the e2e and fan-out tests (they build the release gateway and relay first; a few minutes)
cargo test -p relay-tests --test e2e         # every role as its own process, the real CLIs on stand-in providers, a few minutes
cargo test -p relay-tests --test fanout      # sub-agents of real CLIs over four donors, under a minute
cargo run -p relay-tests --bin ui-fixture    # dashboard with simulated traffic at http://127.0.0.1:8765 (token relay-dev); --help for options
cargo run -p relay-tests --bin stand-in -- 9900   # a stand-in provider on its own (--fanout for the scripted sub-agent one)
cargo test -p agent-relay --test update      # app updates: signed N -> N+1 installs, unsigned or wrongly signed refused
python3 app/smoke-mac.py                     # on a Mac: the app through its debug test hook (build steps in its docstring; docs/design/macos.md)
app/build-macos.sh                           # on a Mac: the universal .app, .dmg and updater archive, signed afterwards on the build machine (app/README.md)
python app\smoke-windows.py                  # on Windows, in the desktop session: install, links, sharing, the relay command and uninstall through the debug test hook (docstring; docs/design/windows.md)
app\build-windows.ps1                        # on Windows: the per-user NSIS installer (also the updater's file) and build.json, signed afterwards with app/release.sh --windows
python3 app/smoke.py                         # desktop app over WebDriver under Xvfb, after (cd app && ./build-linux.sh --no-bundle) and cargo build --release -p relay-gateway -p relay-tests; invite page needs headless Chrome (RELAY_CHROME); see app/README.md
tests/compose_drill.sh                       # deploy/compose.yaml end to end in Docker (own project, ports and data folder; about 6 minutes): join, request, dashboard, event stream over 2 minutes, Bugsink, VictoriaLogs by request id, backup and restore, memory
app/release.sh <dir>                         # build, sign (TAURI_SIGNING_PRIVATE_KEY* from env, build machine only) and stage a release for the gateway
```

The e2e and fan-out tests drive the real `codex` and `claude` CLIs (`npm install -g @openai/codex @anthropic-ai/claude-code`) against local stand-in providers, with throwaway homes. They never touch your own logins, and remove their folders and processes when they end (set `RELAY_KEEP_TMP=1` to keep the folders). Without the CLIs, the checks that need them fail. Set `RELAY_GATEWAY_BIN` and `RELAY_BIN` together to test binaries built elsewhere. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass before you commit.

## Rules

These hold the security model together. A change that breaks one needs an explicit decision, recorded in `docs/SECURITY.md`.

- **Rust, checked.** `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` pass. No `unsafe` (`unsafe_code = "forbid"` for the whole workspace). `Cargo.lock` is committed and builds use `--locked`; dependencies are pinned and kept few, and each crate's dependencies follow S4 in `docs/SECURITY.md`. A new dependency is a decision for that log, not a convenience.
- **The web pages have no build step.** The dashboard and the app's window vendor one pinned file, `preact.js` (S3 in `docs/SECURITY.md`); do not add another, a CDN script, or npm packages.
- **Each route serves only its own provider.** Codex takes OpenAI models and Claude Code takes Claude models. The gateway and the sharing app both check. This holds for sub-agents too: a sub-agent may use any model of its own provider and is only routed to donors that share its agent.
- **Trust nothing the consumer sends.** Requests are rebuilt from an allowlist of fields, capped, and re-encoded by the gateway. If a new CLI release sends a new field, add it to the provider's `fields` in `crates/policy/src/spec.rs` (the sharing app checks with the same crate), with a test.
- **No secrets or prompt bodies in logs, state or errors.** Logs carry ids, counts and timings, and each request's id as `rid`. Error reports pass the scrubber in `crates/provider/src/scrub.rs` before they leave a gateway or an app; a new error site with new kinds of values needs a test there. The e2e test checks the gateway log for keys, and `gateway/tests/v2.rs` and the compose drill check what reaches Bugsink and VictoriaLogs.
- **`deprecated/` is never edited, run or imported.** Nothing outside it may import, run, build or serve a file in it; tests do not depend on it. Read it to answer a question about how v1 behaved, nothing more.
- **Keep skills and docs in step.** Any change to CLI commands/aliases, env vars, provider setup, `relay account`, or login discovery must update `skills/agent-relay-account/` (`SKILL.md` and `references/*.md`, with concrete JSON/config snippets matching sibling providers), `README.md`, CLI `HELP`, and smoke tests. A wire change updates `docs/API.md`; a change to what is protected updates `docs/SECURITY.md`.
- **Pre-PR whole-repo sweep (`docs/CHECKS.md`).** Before creating any PR, run `docs/CHECKS.md` — including having a small, fast model (e.g., Haiku, Luna, Gemini Hydrogen / Flash) audit the diff against the entire repo to catch any missed skill, doc, UI, CLI, or test updates.

## Gotchas

- The dashboard must work through proxies that buffer streams, such as Cloudflare quick tunnels. It falls back to fetching `/api/state` when the event stream is quiet.
- The dashboard draws traffic per device, never per request, and redraws at most every 250 ms (`REDRAW_MS` in `app.js`). Keep it that way: a request event must not create its own DOM node or animation.
- Codex's own sandbox needs user namespaces. Inside Docker or gVisor, launch Codex with `--sandbox danger-full-access`. See the README.
- Admin `POST` and `DELETE` requests must send `Content-Type: application/json`.
- Never put an updater private key in the repository or on the gateway's server; the gateway serves signed files and holds no key (S5 in `docs/SECURITY.md`).
- The compose drill uses Docker; run it from a copy (or not at all) while you edit `tests/compose_drill.sh`, since bash reads a script as it runs. Docker under gVisor reports no memory in `docker stats`; the drill reads the containers' memory cgroups instead.
- Never copy and refresh a real login to test with: refreshing a copy logs out the original. The tests use throwaway homes and stand-in providers only.
