# Agent Relay v2: build plan

Status: M0–M9 done; macOS build in progress; Windows x64 port in (code, installer config, build, release and smoke scripts, `docs/design/windows.md`), its on-Windows build and smoke run waiting on a Windows machine without Smart App Control. M9 (Slack alerts through a bot, `gateway/src/slack.rs`) is in. M0–M7 done (notes in `docs/design/spikes/`, crates in `crates/`, Rust gateway in `gateway/`, headless app in `app/core/`, desktop app in `app/src-tauri/` and `app/ui/`, screens in `docs/design/app-shots/`, releases by `app/release.sh`, the compose stack in `deploy/` with `tests/compose_drill.sh`); M5 built Linux only, macOS and Windows builds still to come. M8's code is in: the test harness in Rust (`tests/`, checklist in `docs/design/m8-test-port.md`), the v1 HTTP protocol removed from the gateway (its routes answer 410), the v1 Python in `deprecated/`, the deploy files renamed, the docs v2 only. The new stack is live; the old service is stopped and disabled, its files kept on the server. Decisions come from the v2 architecture notes; this file orders the work.

## 1. Goal

Replace `donor.py` and `consumer.py` with one signed desktop app (Tauri, Rust) for macOS, Windows and Linux, and the Python gateway with a Rust gateway that talks to apps over one WebSocket each.
Keep every behaviour that protects donors and the pool today: allowlist re-encode, per-provider routes, budgets, shares and ceiling, sticky routing, the 429 bench, own-donor exclusion, no secrets or bodies in logs.
Make joining one invite link, run everything on one server as one docker compose, and make moving servers backup, restore, DNS.

## 2. Repo layout after v2

```
Cargo.toml                 workspace
crates/protocol/           wire types (serde), message framing, Ed25519 join/challenge, version compare
crates/policy/             pure logic, no I/O, no clock (time is a parameter):
                           provider table (paths, headers, fields, tools, models), canonical body + caps,
                           budgets, donor shares/headroom/ceiling, route() + pinning + cache affinity,
                           bench (FULL_PCT, retry-after, 60 s doubling to 3600 s), donor_fault, Job::may_use
crates/provider/           shared by gateway and app: usage scanner for SSE streams, quota header parsing,
                           error-body redaction
gateway/                   axum + tokio binary: WebSocket hub, legacy HTTP routes (until M8), admin API,
                           SSE /api/events, state store, static files
gateway/web/               dashboard, unchanged files plus Add person / versions / models / usage views
app/                       Tauri app: src-tauri/ (Rust), ui/ (vendored preact, same rule as the dashboard)
app/core/                  headless library + `relay` binary: sharing (donor), relay account (signing proxy
                           on 127.0.0.1), login reading and refresh, local usage, CLI shim
deploy/                    compose.yaml, Caddyfile, .env template, relay-backup / relay-restore scripts
tests/                     until M8: Python black-box harness (e2e.py, fanout.py, fake_upstream.py, ui_fixture.py);
                           from M8: Rust e2e and fan-out tests with Rust stand-in providers and a UI fixture binary
tests/golden/              JSON cases recorded from the Python policy functions, replayed by crates/policy
deprecated/                from M8: v1 Python code, kept for reference, never run, tested or shipped
```

Old Python files: `gateway/server.py`, `donor/donor.py`, `consumer/consumer.py` are frozen at the start of M1 (bug fixes only). They stay as the parity oracle through M7. The v1 code is never deleted. In M8, after cutover and two weeks without a fallback, it moves with `git mv` (history kept) into a top-level `deprecated/` folder: `deprecated/gateway/server.py`, `deprecated/donor/`, `deprecated/consumer/`, `deprecated/tests/` (test_routing.py, e2e.py, fanout.py, fake_upstream.py, ui_fixture.py) and the v1 systemd units and tunnel script under `deprecated/deploy/`. `deprecated/README.md` says in a few lines that this is v1, kept for reference only, not run, not tested and not shipped. The gateway stops serving `/get/donor.py` and `/get/consumer.py` at the same time.

## 3. Wire protocol sketch

One WebSocket per app at `wss://relay.example.com/v2/ws`. Text frames are JSON control messages; binary frames carry bodies and streams, prefixed with a 16-byte request id. Max frame 256 KiB; bodies above that are split.

| Message | Direction | Content and rules |
| --- | --- | --- |
| `POST /v2/join` (HTTP) | app → gw | Invite token + new Ed25519 public key + device name. Invite works once, expires after 7 days, same lockout as setup keys (10 bad tries / 15 min / IP). Returns `device_id`, person, roles, own-donor link. |
| `challenge` | gw → app | Sent on connect: 32-byte nonce, server time, minimum version and its deadline. |
| `hello` | app → gw | `device_id`, app version, OS, Ed25519 signature over `"relay-v2-hello" ‖ nonce ‖ device_id ‖ time`. Clock skew limit 300 s. |
| `welcome` / `refused` | gw → app | Welcome carries person, roles, admin shares, policy. Refused carries a reason; the socket closes. |
| `upgrade_required` | gw → app | The 426 equivalent: close code 4426 with the minimum version. Sent at hello when the admin chose "now", or after the 24 h deadline. Before the deadline the app gets `welcome` plus a warning. |
| `status` | app → gw | Every 5 s and on change: logins, slots (≤64), owner settings (pause, lower shares), app version. Replaces heartbeat headers. Offline after 15 s without one. WS ping/pong every 10 s for dead sockets. |
| `req` + binary body | app (relay account) → gw | Request id, provider, path, query, allowlisted headers, body length. The gateway runs the full policy and re-encodes; nothing is trusted. |
| `job` + binary body | gw → app (sharing) | Request id, provider, path, headers, re-encoded body. Donor checks path, fields and model again. |
| `res_head` | donor → gw → consumer | Upstream status, quota meta, `relay-reason` (same values as today). |
| binary stream chunks | donor → gw → consumer | In order per request id. Bounded queue per request (1 MiB); a full queue pauses that request's reads, never the socket. |
| `res_end` / `res_abort` | donor → gw → consumer | Usage tokens, first byte ms; abort when the provider stream broke. |
| `cancel` | either way | Consumer CLI went away → gateway cancels the job → donor drops the provider call. Gateway also cancels on the 15 min stream limit and 5 min idle limit. |
| `notice` | gw → app | Update available, share changed by admin, login could not be renewed, "please come online". |
| `logs_request` / log upload | gw → app → `POST /v2/logs` | Only after a person or admin presses "Send logs". |

Reconnect rules: the app reconnects with jittered backoff (1 s doubling to 30 s). A donor socket that drops returns its jobs that sent no bytes to the queue (as today's claim timeout, failover count applies); jobs already streaming end with `res_abort`. A consumer socket that drops cancels its in-flight jobs and frees its parallel slots. The CLI then sees a broken stream and retries as it does today. No resume of a half-sent stream.

The local side stays HTTP: the CLIs talk to the app's proxy on 127.0.0.1 with a local key, exactly as with `consumer.py serve` today. Because the socket is authenticated with the device key and protected by TLS, per-request HMAC signatures are dropped for app traffic; legacy signed HTTP stays until M8. Record this in `docs/SECURITY.md` (C2).

Behind a Cloudflare proxy (must work, so the DNS record can be switched to proxied later):

- WebSocket: Cloudflare closes sockets idle for about 100 s; the 10 s ping and 5 s `status` keep them busy. Clients reconnect on any close, and Cloudflare restarts its edge now and then, so reconnecting is routine, not an error.
- HTTP: no response may go more than about 90 s without a byte (Cloudflare returns 524 at 100 s). `/api/events` sends a comment line every 15 s; legacy v1 long polls end within 50 s; v1 streamed answers send keep-alive bytes while waiting for the provider.
- Bodies stay under Cloudflare's 100 MB limit: request size caps are far below it, and log uploads are chunked.
- Client address: trust `CF-Connecting-IP` only when the peer is a Cloudflare address (Caddy `trusted_proxies` with Cloudflare's published ranges), otherwise `X-Forwarded-For` from loopback as today. Lockouts and logs use that address.
- Certificates: proxied mode uses a Cloudflare Origin Certificate in Caddy with SSL mode Full (strict), or DNS-01 via a Cloudflare API token. Both are documented in deploy/, selected by one setting.
- Origin lock-down (optional): allow 443 only from Cloudflare ranges once proxied, so the VM's address can't bypass the proxy.
- A test runs the e2e suite through a proxy that enforces the 100 s idle cut and buffers nothing.

## 4. Milestones

Order change from the first draft: the Rust gateway first speaks today's HTTP protocol (M2) and only then adds WebSocket (M3). That lets the unchanged Python e2e and fanout tests, driving the real Python donor and consumer, prove the gateway at parity before any client exists, and lets old devices keep working against the new gateway during cutover.

| # | Deliverable | Verified by | Size | Depends on |
| --- | --- | --- | --- | --- |
| M0 | Spikes, each a throwaway branch plus a one-page note in `docs/design/`: (a) which command renews a Claude login, and a Codex one, on a real login, without opening an interactive session; (b) read the Claude Code keychain item from Rust on macOS and see which prompts appear, signed vs unsigned build; (c) Tauri deep link (`relay://join/...`) and updater with a signed test release on Linux; (d) WebSocket through Caddy and through a Cloudflare quick tunnel, 15 min stream, idle and ping behaviour; (e) memory of Bugsink and VictoriaLogs with limits set. | Each note states what was run and the result. (a) decides whether login refresh ships on by default or is cut to "warn only". | M | none |
| M1 | `crates/protocol` and `crates/policy` (and `crates/provider`), ported from `server.py` and `donor.py` function by function. Model rule changes here: `claude-*` to Claude, other well-formed names to Codex, optional allowlist. | All 94 `test_routing.py` cases ported to Rust tests; golden JSON cases recorded from the Python functions (`apply_policy`, `canonical_body`, `route`, `bench`, `donor_fault`, quota parsing, usage scanner) replayed and matched; property tests for canonical body (duplicate keys, NaN, depth). | L | none (M0 in parallel) |
| M2 | Rust gateway at parity on the legacy HTTP API: enroll, signed requests, `/donor/poll`, `/donor/heartbeat`, `/donor/result`, admin API, `AdminSessions`, `Attempts`, setup-key expiry, `/api/state`, `/api/events`, serving `gateway/web/` unchanged. Reads and writes `state.json` v1, writes atomically, mode 600. | `e2e.py` and `fanout.py` pass with `RELAY_GATEWAY_BIN` pointing at the Rust binary, unchanged otherwise. `/api/state` diffed key-by-key against the Python gateway on the same scripted traffic. Dashboard checked by hand against `ui_fixture.py`. Log scan for keys passes. | L | M1 |
| M3 | WebSocket endpoint and `app/core` headless: sharing, relay account proxy, `relay` CLI shim (`relay claude`, `relay codex`, `relay serve` for T3 Code and herdr), join by invite, Ed25519 key in the OS keystore, login reading (files and macOS keychain), local usage store. | e2e and fanout harness gain a `--client rust` mode that runs `relay` binaries instead of the Python scripts; both modes pass. New tests: reconnect mid-request, donor drop before and after first byte, cancel propagation, slow consumer backpressure, version refusal. | L | M2 |
| M4 | Tauri UI: first run (join, roles, lower share before start), tabs (This computer, Relay account, Settings, as drawn in the deck), tray with pause/resume, autostart, "Send logs". | Linux UI smoke run on the build machine (WebDriver via tauri-driver); screenshots in the PR. macOS and Windows builds come later. | M | M3 |
| M5 | Admin "Add person" (roles shares/uses/both, one invite link, own-donor link made automatically), people view, models-seen list, usage per person. Releases: the build machine builds Linux arm64 and x86_64 (x86_64 on the VM) and signs with the Tauri updater key; macOS and Windows ship unsigned later, with a video on allowing them; gateway serves `/get/app` and the update manifest; admin minimum version now / 24 h / never. Login refresh on by default (if M0a allows). | Unit tests for invite single use and expiry; e2e: invite → join → request; update test: app at version N updates to N+1 signed, refuses an unsigned or wrongly signed manifest; minimum version refuses after the deadline. `docs/API.md` updated. | L | M4, signing material (section 7) |
| M6 | Observability: Sentry SDK in gateway and app pointed at Bugsink with a scrubber (no headers, bodies, tokens); structured logs to VictoriaLogs; one request id from local proxy to gateway to donor; 30 days retention, ~3 GB cap. | Test that a forced error reaches Bugsink with the request id and with no secret strings (reuse the e2e key scan on Bugsink and VictoriaLogs exports). | M | M3 (can overlap M4/M5) |
| M7 | `deploy/compose.yaml` (caddy, gateway, bugsink, victorialogs) with memory limits, all state under `/srv/agent-relay`, `relay backup` / `relay restore`. Run on the VM alongside the old service on a second hostname. | Restore drill: backup on the VM, restore into a fresh local VM or container host, dashboard shows the same people and devices. Memory and disk read after a day of traffic stay within budget. | M | M2, M6 |
| M8 | Cutover: DNS to the new stack, re-invite or migrate people, keep the old service stopped but installed for two weeks. Before the move: port e2e, fanout, the stand-in providers and the UI fixture to Rust, so the test suite no longer needs the Python harness. Then `git mv` the v1 code and Python tests into `deprecated/` with its README, remove the legacy HTTP routes from the Rust gateway, and update AGENTS.md (no more stdlib-only rule; `deprecated/` is not to be edited or run), README, ARCHITECTURE, API, SECURITY. | The Rust e2e and fan-out tests cover every check the Python ones made (checklist in the PR, case by case) and pass; the test suite runs no Python; nothing outside `deprecated/` imports or runs a file in it. | L | M5, M7 |
| M9 | Slack, optional: "ask donors to come online" (app button, `relay ask-donors`, the admin's button) and "login could not be renewed" message, through a Slack bot (`chat.postMessage`; people mentioned by the Slack user the admin sets, looked up with `users.list`). A person may ask once per 12 hours; the admin can mute a person. Done. | `gateway/tests/v2.rs` (`slack_alerts_*`, `without_slack_*`) against a stand-in Slack API: message text and mentions, escaping, cooldown, mute, admin bypass, renewal dedupe, no token in logs, state or `/api/state`. | S | M5 |

Rough total: M0 about a week; M1–M3 are the bulk; M4–M7 can partly overlap once M3 is done.

## 5. Test strategy

| Today | v2 replacement |
| --- | --- |
| `tests/test_routing.py` (policy, budgets, routing) | Rust unit tests in `crates/policy`, one per Python case, plus golden JSON cases recorded from the Python code before it is frozen. Run in under a second with `cargo test -p policy`. The Python file moves to `deprecated/tests/` in M8. |
| `tests/e2e.py` (every role as a process, real CLIs, stand-in providers) | Kept in Python as a black-box harness until M8. Two axes: gateway (Python, Rust) and client (Python scripts, `relay` binaries); all four combinations pass. In M8 it is ported to a Rust test with the same checks, and the Python file moves to `deprecated/tests/`. |
| `tests/fanout.py` (sub-agents over four donors) | Same as e2e: gains `--client rust`, ported to Rust in M8, then moved to `deprecated/tests/`. Its Rust twin stays the check that sub-agents never cross providers. |
| `tests/fake_upstream.py` | Kept until M8, then a Rust stand-in with the same behaviour. Add a stand-in that returns 429 with and without `retry-after`, and a slow stream for cancel and backpressure tests. |
| `tests/ui_fixture.py` | Until M8, the dashboard's contract: a schema check compares its `/api/state` and `/api/events` shapes with the Rust gateway's. In M8, a Rust `ui-fixture` binary replaces it. |
| none | Protocol tests in `crates/protocol` (handshake, framing, version compare); app core integration tests against an in-process gateway; restore drill script for M7. |

Parity rule: until M8, any behaviour difference between the Python and Rust gateway on e2e, fanout or golden cases is a bug in the Rust side unless a decision says otherwise, written in the PR.

Builds and checks (decided: no hosted CI, Linux only for now): `scripts/check` runs `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` and, until M8, the Python harness (e2e, fanout with the CLIs installed) on the build machine before every commit. App releases are built here (arm64) and on the x86 VM (x86_64), signed with the Tauri updater key, which never stays on the VM. macOS and Windows builds come later, unsigned, with a short video on how to allow them.

## 6. Risks and open items

| Risk | Mitigation |
| --- | --- |
| Full rewrite of a working system drifts in behaviour. | Port, don't redesign: same constants, same function boundaries, golden cases and the existing e2e/fanout as oracle. Legacy HTTP in the Rust gateway first (M2), so the old clients prove it. |
| Provider stream handling (SSE parsing, usage tokens, quota headers, error redaction) breaks when moved. | One `crates/provider` used by both gateway and app; golden cases from recorded stand-in streams; keep raw bytes passthrough, parse only on the side. |
| No confirmed command renews a Claude login. | M0a before any UI work. If none is safe, ship refresh for Codex only and show "open Claude Code once" as today, with the Slack message. |
| macOS Keychain prompts on every read or after each update. | M0b on a signed build; keep a stable signing identity so "Always allow" survives updates; fall back to reading via `security` CLI if that prompts less. |
| Windows untested until later; macOS untestable from the dev sandbox. | Built later; manual Windows run over SSH and a macOS run by the owner before those releases; first release to two or three test people only. |
| VM headroom: ~1.9 GB RAM free, ~9.6 GB disk, shared with other services, old stack still running. | Memory limits per container (gateway 256 MB, caddy 128 MB, VictoriaLogs 384 MB, Bugsink 512 MB as a start), measured in M0e and M7; 3 GB log cap; old service stopped at M8 (its code kept in `deprecated/`, not run). If short, drop Bugsink to errors-only in VictoriaLogs. |
| Ports 80/443 on the VM. | Checked on 2026-11-22: nothing listens on 80 or 443 on the host, so Caddy can take them. Check again before M7. |
| Code signing setup has lead time (Apple enrolment, Windows certificate validation). | Start in week one, in parallel with M0–M2. Unsigned Linux builds and ad-hoc local builds until then. |
| Signing key leak or loss. | Key never on the VM; updater key and certificates held as described in section 7; a second updater public key embedded so a key can be rotated. |
| Socket is a single point: one bad frame or slow request stalls others. | Per-request queues, bounded; frame size cap; a misbehaving request is cancelled, not the socket. |
| State migration from `state.json` v1. | Rust gateway reads v1 in M2. At cutover, donors and consumers keep their names and limits; devices join again by invite (old HMAC secrets are not carried into the app). |
| Scope creep in the app UI. | M4 ships three tabs and the tray only; anything more waits for after M8. |

## 7. What the owner must provide

- No Apple or Windows signing for now (decided: no spend); unsigned builds plus a video on allowing them.
- The Tauri updater private key lives on the build machine, never the VM.
- A DNS record for `relay.example.com` (and a temporary second hostname for running alongside the old stack in M7).
- A Slack bot token (scopes `chat:write`, `users:read`) and a channel id, only if M9 is wanted.
- Access to a real Claude and Codex login for M0a, and later a Windows machine reachable over SSH for manual checks.
