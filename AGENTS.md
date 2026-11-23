# Working on Agent Relay

This file is for coding agents (Codex, Claude Code, Cursor, OpenCode and others) and for people who work with them. [README.md](README.md) explains what the project does and how to run it.

## How to work

Reproduce a bug before you fix it, fix the root cause, keep changes small, and verify with the commands below before you report. Say what you ran and what it showed.

## Map

| Path | What it is |
| --- | --- |
| `gateway/server.py` | The whole gateway: device signatures, request policy, budgets, sticky routing, donor queue, dashboard API and event stream. |
| `gateway/src/`, `crates/` | v2 in Rust: `relay-gateway`, a drop-in for `server.py` (differences in `gateway/PARITY.md`), on the `policy`, `protocol` and `provider` crates. It also serves the v2 app socket (`/v2/ws`, `POST /v2/join`; `gateway/src/ws.rs`, `devices.rs`). Error reports in `obs.rs` (scrubber in `crates/provider/src/scrub.rs`), log shipping in `logging.rs`, log uploads in `logs.rs`. Its crates are an exception to standard library only (S4 in `docs/SECURITY.md`). |
| `app/core/` | v2 `relay` binary and library: join by invite, sharing (as `donor.py`), the local proxy and CLI launcher (as `consumer.py`), login refresh, owner page, local usage. The other S4 exception. |
| `app/src-tauri/` | v2 desktop app `agent-relay` (Tauri 2): window, tray, deep links, autostart, updates from the gateway, and `app/core`'s session in-process. `engine.rs` does the work, `logic.rs` holds share lowering and tray state, `update.rs` the updater. Build and test steps in `app/README.md`. Also under S4. |
| `app/ui/` | The app's window: plain HTML, CSS and ES modules on a copy of `gateway/web/preact.js`, kept byte-identical. No build step, no npm packages; `app/package.json` is the Tauri CLI only. |
| `gateway/web/` | Dashboard (`index.html`, `app.js`, `wizards.js`, `people.js`, `ui.css`), login page, invite and download page (`join.html`, `join.js`), and the presentation deck (`present.*`, `flow.js`, `app.css`). No build step: `app.js` is an ES module that imports the vendored `preact.js`. |
| `donor/donor.py` | Donor agent. One file, served by the gateway at `/get/donor.py`. |
| `consumer/consumer.py` | Consumer setup, signing proxy and CLI launcher. One file, served at `/get/consumer.py`. |
| `deploy/` | v1: installer, systemd units, tunnel script, environment template, Caddyfile. v2: `compose.yaml` (Caddy, gateway, Bugsink, VictoriaLogs), `Dockerfile`, `Caddyfile.v2`, `.env.v2.example`, and the `relay` script (init, up, backup, restore, update); guide in `deploy/README-v2.md`. |
| `docs/ARCHITECTURE.md` | Diagrams of the parts, one request hop by hop, routing, and use from other apps. |
| `docs/API.md` | Wire contract between all parts. |
| `docs/SECURITY.md` | Threat model. |
| `tests/` | End-to-end test, sub-agent fan-out test, routing unit tests, stand-in providers, and a dashboard fixture server. |

## Commands

```bash
python3 -m unittest tests/test_routing.py   # routing, policy and budget rules, under a second
python3 tests/e2e.py                        # every role as its own process, about a minute
python3 tests/fanout.py                     # sub-agents of real CLIs over four donors, under a minute
cargo test                                  # Rust crates and relay-gateway; cargo fmt --check and cargo clippy --all-targets -- -D warnings too
RELAY_GATEWAY_BIN=$PWD/target/release/relay-gateway python3 tests/e2e.py   # e2e and fanout against the Rust gateway
RELAY_GATEWAY_BIN=$PWD/target/release/relay-gateway python3 tests/e2e.py --client rust   # same, with the relay binary (target/release/relay) as donor and consumer
python3 tests/state_diff.py                 # /api/state of both gateways after the same traffic
python3 tests/ui_fixture.py                 # dashboard with simulated traffic at http://127.0.0.1:8765 (token relay-dev)
python3 tests/app_smoke.py                  # desktop app over WebDriver under Xvfb, after (cd app && ./build-linux.sh --no-bundle); invite page needs headless Chrome (RELAY_CHROME); see app/README.md
cargo test -p agent-relay --test update      # app updates: signed N -> N+1 installs, unsigned or wrongly signed refused
tests/compose_drill.sh                       # deploy/compose.yaml end to end in Docker (own project, ports and data folder; about 6 minutes): join, request, dashboard, event stream over 2 minutes, Bugsink, VictoriaLogs by request id, backup and restore, memory
app/release.sh <dir>                         # build, sign (TAURI_SIGNING_PRIVATE_KEY* from env, build machine only) and stage a release for the gateway
```

`e2e.py` drives the real `codex` and `claude` CLIs (`npm install -g @openai/codex @anthropic-ai/claude-code`) against local stand-in providers, with throwaway homes. It never touches your own logins. Without the CLIs, the checks that need them fail. `fanout.py` works the same way and makes the CLIs spawn sub-agents. All three must pass before you commit.

## Rules

These hold the security model together. A change that breaks one needs an explicit decision, recorded in `docs/SECURITY.md`.

- **Standard library only.** No third-party packages in any role, so there is nothing to install and no supply chain to audit. Python 3.9+. The dashboard page alone vendors one pinned file, `gateway/web/preact.js` (see S3 in `docs/SECURITY.md`); do not add another, a CDN script, or a build step.
- **The donor and consumer stay single files.** Devices download them from the gateway, so each must run on its own.
- **Each route serves only its own provider.** Codex takes OpenAI models and Claude Code takes Claude models. The gateway and the donor both check. This holds for sub-agents too: a sub-agent may use any model of its own provider and is only routed to donors that share its agent.
- **Trust nothing the consumer sends.** Requests are rebuilt from an allowlist of fields, capped, and re-encoded by the gateway. If a new CLI release sends a new field, add it to the provider's `fields` in `gateway/server.py` and to `FIELDS` in `donor/donor.py`, with a test.
- **No secrets or prompt bodies in logs, state or errors.** Logs carry ids, counts and timings, and each request's id as `rid`. Error reports pass the scrubber in `crates/provider/src/scrub.rs` before they leave a gateway or an app; a new error site with new kinds of values needs a test there. The e2e test checks the gateway log for keys, and `gateway/tests/v2.rs` and the compose drill check what reaches Bugsink and VictoriaLogs.
- **Keep the docs in step.** A wire change updates `docs/API.md`. A change to what is protected updates `docs/SECURITY.md`. A user-facing change updates `README.md`.

## Gotchas

- The dashboard must work through proxies that buffer streams, such as Cloudflare quick tunnels. It falls back to fetching `/api/state` when the event stream is quiet.
- The dashboard draws traffic per device, never per request, and redraws at most every 250 ms (`REDRAW_MS` in `app.js`). Keep it that way: a request event must not create its own DOM node or animation.
- Codex's own sandbox needs user namespaces. Inside Docker or gVisor, run the consumer with `--sandbox danger-full-access`. See the README.
- Admin `POST` and `DELETE` requests must send `Content-Type: application/json`.
- Never put an updater private key in the repository or on the gateway's server; the gateway serves signed files and holds no key (S5 in `docs/SECURITY.md`).
- The compose drill uses Docker; run it from a copy (or not at all) while you edit `tests/compose_drill.sh`, since bash reads a script as it runs. Docker under gVisor reports no memory in `docker stats`; the drill reads the containers' memory cgroups instead.
