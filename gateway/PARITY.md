# Rust gateway: parity with server.py

> **Historical.** This compared `relay-gateway` with the v1 Python gateway (now `deprecated/gateway/server.py`) through M7. Since M8 the gateway serves the app only: the v1 HTTP routes answer `410 Gone`, v1 state entries are dropped on load, and the Python suites named below live in `deprecated/tests/` and are no longer run. `docs/API.md` is the contract now; this file stays as the record of why the Rust rules differ where they do.

`relay-gateway` (milestone M2 of `docs/design/v2-build-plan.md`) replaces `python3 gateway/server.py` on today's HTTP protocol. The Python donor and consumer work against it unchanged, it reads the same environment, it reads and writes the same `state.json`, and it serves `gateway/web/` unchanged. The rules (routing, policy, budgets, signatures) come from the `policy`, `protocol` and `provider` crates; `crates/policy/PORTING.md` lists what differs there. This file lists what differs in the gateway itself, on purpose.

## Run it

```bash
cargo build --release -p relay-gateway
RELAY_ADMIN_TOKEN=... target/release/relay-gateway
```

Same variables as server.py (`RELAY_ADMIN_TOKEN`, `RELAY_PORT`, `RELAY_BIND`, `RELAY_PUBLIC_URL`, `RELAY_DATA`, and every policy variable), plus one:

- `RELAY_WEB`: the dashboard directory. Default `gateway/web` of the checkout the binary was built from. `/get/donor.py` and `/get/consumer.py` are served from `<RELAY_WEB>/../../donor/donor.py` and `.../consumer/consumer.py`, as server.py does from its own directory.

## How it was checked

| Check | Command |
| --- | --- |
| Rust tests: enroll, signature refusal, lockout, state across a restart, event stream pings, consumer hang-up, stream keep-alive | `cargo test -p relay-gateway` |
| Rust tests of the v2 socket (`gateway/tests/v2.rs`): invites, handshake refusals, versions, pings and the frame cap, donor drops, cancel, flow control | `cargo test -p relay-gateway --test v2` |
| The Python suites with the `relay` binary as donor and consumer, including a pool of v1 and v2 donors | `RELAY_GATEWAY_BIN=... python3 tests/e2e.py --client rust` and the same for `tests/fanout.py` |
| The Python suites against the Rust binary | `RELAY_GATEWAY_BIN=target/release/relay-gateway python3 tests/e2e.py` and the same for `tests/fanout.py` |
| `/api/state` key by key, same scripted traffic against both gateways | `python3 tests/state_diff.py` (0 differences) |
| No keys in the log | part of `e2e.py` and `fanout.py` |

`tests/state_diff.py` replaces ids, times and durations with placeholders and compares everything else exactly, plus the status code of every call. Its traffic covers the admin API (good and bad input), enrollment (first use, reuse, unknown key), four refusals before routing, served Codex and Claude Code turns, a pinned second turn, a provider limit, a failover after an unreachable donor, a provider error, a broken stream, pause and resume, a device reset and a removal.

## Cloudflare rules (plan section 3)

- **`/api/events`** sends `: ping` every 15 s whether or not events went out. server.py sends one only after 15 s without an event, which with the 5-second state pushes almost never happens. Browsers ignore comment lines.
- **`/donor/poll`** returns within 25 s (`POLL_SECONDS`), under the 50 s limit.
- **Streamed answers** get `: keep-alive\n\n` after 30 s without a byte from the donor, so a long silent stretch (a model thinking) does not hit Cloudflare's 100 s cut. Only when the answer is a 200 `text/event-stream`, and only between events (the last bytes passed on ended in a blank line), so a comment never lands inside an event. Both CLIs' SSE parsers skip comment lines. The keep-alive bytes are not fed to the usage scanner and do not count as the first byte or reset the gateway's 300 s idle limit.
- **Not done: bytes before the response head.** While a request waits in the queue or for the donor's first part, nothing can be sent: the status code depends on the donor's answer, HTTP/1.1 offers no harmless bytes before the head (hyper sends no informational responses but `100 Continue`, and Python's `http.client` skips only 100), and an early 200 would change the wire. A request queued for more than about 100 s behind Cloudflare therefore still gets a 524, as with server.py. M3's WebSocket protocol removes the wait from the HTTP path.
- **Client address.** As server.py: the socket peer, unless it is loopback, then the last `X-Forwarded-For` entry, then `CF-Connecting-IP`. `http::client_ip` is the one place that reads them. In the M7 compose stack, `RELAY_TRUSTED_PROXIES` names Caddy, whose `X-Real-IP` is then used (below).

## Differences

### Wire

| What | server.py | relay-gateway | Why it is fine |
| --- | --- | --- | --- |
| JSON text | `", "` and `": "` separators, non-ASCII as `\u` escapes, keys in insertion order | compact, UTF-8, keys sorted | Same values; every client parses JSON. |
| Numbers | Python `round()` gives ints (`key_expires: 1795000000`) | floats where the type is a float (`1795000000.0`) | Same value for JSON readers, including the dashboard and the state file loader. |
| Header names | as written | lower case (hyper) | HTTP header names are case-insensitive. |
| `204`/`304` responses | `Content-Length: 0` | no `Content-Length` | A 204 has no body by definition. |
| `Date` header | none | present (hyper) | Harmless. |
| 410 from `/donor/result` | closes the connection silently | adds `Connection: close` | Same effect, stated. |
| Other methods (`PUT`, `PATCH`, ...) | 501 with Python's HTML error page | 501 with the usual JSON error | Nothing calls them. |
| `X-Upstream-Status` outside 100..999 | passed on as is | read as a bad part 0: 502 and empty meta | Only a broken donor sends one. |
| Event stream lag | a reader 500 events behind loses the newest | loses the oldest (tokio broadcast) | The next state push resynchronises the page either way. |
| JSON bodies with non-standard numbers (`NaN`, `Infinity`) on admin routes | accepted by `json.loads` | refused: 400 "Body must be a JSON object" | Not valid JSON; the dashboard never sends them. |
| `donor_id` that is a list or object in an admin body | `TypeError`, connection dropped without a response | 400 "Unknown donor" | Fails closed with an answer. |

### Behaviour

| What | server.py | relay-gateway | Why |
| --- | --- | --- | --- |
| A request queued on, or held by, a donor the admin removes | keeps waiting until the removed donor goes stale (15 or 45 s), then is routed again | routed again on the next one-second check | The removed donor can never answer; waiting helps nobody. A held request is logged as `donor_lost` with `alive: false`. |
| A stream whose donor is removed | ends when the donor goes stale | ends at the next 5 s check | Same reason. |
| `donor_owner` log line on a donor's first poll with an empty `X-Donor-Owner` | logged once (`{}` differs from the parsed empty settings) | not logged (they are equal) | A log line saying nothing changed. |
| List fields in log lines (`donor_owner`'s `paused`, `limited`) | JSON lists | JSON lists | Same; noted because they go through the `_json` field convention in `logging.rs`. |
| Log line keys | insertion order, `at` first | sorted | Every log reader parses JSON. |
| Request flow | a thread per connection, blocking queues | a task per request; the HTTP handler waits for the response head | Hyper drops the handler when the consumer hangs up before the head; the task sees that as server.py's `client_gone` and ends with 499 "Client went away" (tested). |
| Order of sessions with the same `last_at` in `/api/state` | dict order | hash order | Ties only; `state_diff.py` compares sessions as a set. |

### Additions for v2 (M3)

These are not in server.py at all; v1 clients never see them.

- Routes: `GET /v2/ws`, `POST /v2/join`, `POST /api/invites`, `POST /api/min-version`, `DELETE /api/devices/<id>` (docs/API.md, Relay app).
- `/api/state` has a `v2` key (devices, invites, minimum version); `tests/state_diff.py` drops it before comparing.
- `state.json` gains top-level `devices`, `invites` and `min_version` once there is something v2 to keep; a v1-only file stays as server.py writes it. server.py ignores keys it does not know, so the file still loads there, without the v2 devices. A v2 device's donor and consumer are ordinary entries with the token `v2:<device id>`, which no bearer key can match.
- A v2 donor is offline 15 s after its last `status` message, as a v1 donor after its last heartbeat; v1 and v2 donors are routed from one pool.
- v2 requests raise no `bad_signature`, `stale` or `replay` flags: they carry no per-request signature (C2 in docs/SECURITY.md).

### Additions for v2 (M5)

- Routes: `GET /join` and `/get/app` (the invite and download page), `POST /v2/invite` (the page's one call), `GET /get/app/latest.json`, `GET /get/app/<file>` and `GET /v2/update/{target}/{arch}/{version}` (the releases folder, `RELAY_RELEASES`, else `releases` beside the state file), `DELETE /api/invites/<id>`, `POST /api/devices/<id>/shares`, `POST /api/models` (docs/API.md).
- `/api/state` `v2` gains `invite_history`, `usage`, `models` and `release`; still dropped by `tests/state_diff.py`.
- `state.json` gains `model_allowlist` once the admin sets one; it is used over `RELAY_*_MODELS` from then on. Invites keep `opened_at`.
- `usage.json` beside the state file holds request and token counts per consumer and donor id (per minute for a day, per day for 30 days) and the models seen; ids and numbers only. v1 consumers and donors are counted too, but only the v2 dashboard views show it.
- A v2 consumer is never routed to a donor of another computer of the same person.

### Changes and additions for v2 (M6, M7)

These change what v1 clients see, deliberately:

- **Request ids.** The gateway gives every relay request an id, `req_` and 16 hex digits (server.py: `req_` and 6), and returns it as `X-Relay-Request-Id` on every answer to `/v1/responses` and `/anthropic/…`, refusals included; the id appears as `rid` in every log line of the request and as the job id a donor sees. A v2 app's proxy makes the id itself and the gateway keeps it (docs/API.md, Request ids). `tests/state_diff.py` maps both lengths to the same placeholder. v1 donors take the longer id unchanged (they echo it).
- **Request log line.** Each request ends with one `event=request` line (rid, phase, consumer, donor, provider, route, model, status, timings, tokens, reason), beside the lines server.py writes.
- **Client address.** With `RELAY_TRUSTED_PROXIES` set (the compose stack sets Caddy's address), a connection from one of those addresses gives its client as `X-Real-IP`; without it, as server.py.

Additions v1 clients never see:

- Routes: `POST /v2/logs` (log uploads), `GET /auth/admin` (Caddy's `forward_auth`), `POST /api/test-error`, `POST /api/devices/<id>/logs`, `GET` and `DELETE /api/logs/<id>`; socket messages `logs_request`, `logs_offer`, `error_report`, `welcome.errors`, and `rid` on `req` and `job` (docs/API.md).
- `/api/state` `v2` gains `logs` and `errors`; still dropped by `tests/state_diff.py`.
- Log uploads live in `logs/` beside the state file and are deleted after 30 days.
- With `RELAY_SENTRY_DSN` set, errors (a failed state save, a test error, the app's forwarded reports, panics) go to Sentry or Bugsink, scrubbed (D5 in docs/SECURITY.md). With `RELAY_LOG_URL` set, every log line also goes to VictoriaLogs' JSON-lines endpoint, kept in memory while it is down.
- `relay-gateway health` asks the running gateway's `/health` and exits 0 or 1, for container healthchecks.

### Inherited from the M1 crates

See `crates/policy/PORTING.md`. The ones visible on the wire: the model rule (`claude-*` on the Claude Code route, any other well-formed model on the Codex route), and model allowlists (`RELAY_*_MODELS`) take exact names and `prefix*` only; any other glob stops the gateway at start with a message.
