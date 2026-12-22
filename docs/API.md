# Agent Relay API

## Circle protocol v1

Circles use ALPN `agent-relay/circle/1` and mutual EndpointId authentication. Each control message is a big-endian u32 byte count followed by at most 64 KiB of UTF-8 JSON. A stream belongs to one authenticated connection. No gateway messages, remote commands or credentials are accepted.

- A code is `circle1_` plus unpadded base64url of a 64-byte Ed25519 signature followed by the exact signed bytes. The message is `agent-relay/circle/1/invite`, a zero byte and JSON containing name, circle ID, inviter EndpointAddr, Unix expiry, random nonce and, from v0.2.6, an optional `governance` ([admin documents](#circle-admins)). A code is at most 4096 characters: the policy is left out first, then all of `governance`. It lives for ten minutes, and the joiner allows clocks to differ by two. The joiner pins that ID. Its first bidirectional stream sends `{"Pair":{"code":"…","addr":…}}`. The inviter checks the joiner's authenticated ID, atomically consumes the in-memory code digest (the same key may use the code again until it expires or the friend is approved, so an attempt that was cut off can be repeated), persists a pending peer and replies with a boolean. Both derive four word indices from four TLS exporter bytes using label `EXPORTER-agent-relay-circle-v1` and SHA-256 of the code as context.
- On reconnect the first stream starts with the JSON string `"Connect"`. Both sides send `{"approved":true,"offers":["codex"],"address":…,"claims":[…]}` every two seconds. `claims` names shared accounts by digest. From v0.2.6 locally approved friends get `gov_have` (`{"handoffs","epoch","seq","digest"}`, the version of the sender's admin documents) and `governance` (the documents, sent only to a friend whose `gov_have` is older or differs, at most every 12 seconds), while optional `name` (up to 40 characters, chosen by the person) and `joined_name` (when renamed, the original name they joined with; each receiver also latches the first observed name immutably as a display hint, never cryptographic identity proof) are sent and accepted only once **both** sides have approved each other (`approved && remote.approved`). Note that a circle founder's name is also embedded in the signed admin grant (`root_name`) and shown in `invite_preview` before pairing so invite recipients can verify who invited them. Unapproved friends get `claims: []` and none of these. Offers are recipient-specific free capacity. An empty list means no work is offered. Stale connections expire after 15 seconds; one that was silent for 8 is replaced when the same friend connects again. A friend that cannot be reached is called again after 2 seconds, doubling to a minute. Addresses carry the endpoint key and default relay hints. Tests use loopback instead.
- QUIC application close codes: `0` offline, `2` revoked (the other side does not have this device as a friend: the app sets `revoked_by_remote` and stops calling), `3` duplicate connection. Apps before v0.2.6 use `1` for both of the last two, so `1` means neither.
- Each later bidirectional stream sends `{"provider":"codex","path":"/responses","headers":[["originator","codex_exec"],["user-agent","codex_exec/1"]],"len":123}`. Only after `"Upload"` does the client send exactly that many body bytes and FIN. Maximum 4 MiB, 15 seconds to assemble, 64 concurrent uploads per node. The donor runs `vet_request` locally. It can return `{"Refused":400}`, `"Busy"`, `"Limited"` or `{"Stream":{"sse":true}}`. Success means HTTP 200 with SSE or JSON. Each response chunk has a big-endian u32 length bounded by the protocol's MAX_CHUNK. Zero ends a successful response. An early EOF or reset interrupts the stream. Provider headers and error bodies never cross the peer boundary.
- The existing local proxy routes and key remain unchanged. `GET /v1/whoami` returns `gateway: "circle"`. CLI management uses loopback `POST /circle` with a loopback Host, JSON and a separate `X-Circle-Key`. An `Origin` header, if there is one, must be the same host and port, here and on the proxy routes. The desktop and authenticated web command `circle` takes `{action: {op: …}}`. Operations are `create`, `start`, `stop`, `invite`, `clear_invites`, `join`, `peers`, `approve`, `revoke`, `limits`, `account`, `pause`, `my_name`, `leave`, `invite_preview` and the [admin operations](#circle-admins). `create`, `join` and `my_name` set the person's display name (`my_name`, up to 40 characters), which mutually approved friends see automatically (renames preserve the immutable original `joined_name`; a founder's name also appears on invite previews). `stop` answers `stopped: false` when another process still runs the circle. Lifecycle operations belong to the process hosting the service. Only an invite action returns a code. Peer settings include `may_consume`, `may_receive_prompts` and `limits` with `five_hours`, `week` and `slots`. The limits action also selects `providers`. `limits`, `account` and `approve` take an optional `expected_revision`, the `revision` of the view that was edited; it counts what a person changes, never usage. An `approve` that withdraws a permission ends the work it allowed; a new name, cap or permission interrupts nothing.

### Circle admins

From v0.2.6. A new circle ID is `c2_` + base64url(24 random bytes) + `_` + base64url(first 16 bytes of SHA-256(`agent-relay/circle/1/admin\0` + founder key + the random bytes)): 58 characters, which older apps take as any other ID. The founder is the *root*.

`governance` is `{"handoffs":[…],"grant":…,"policy":…}`, each document `{"body","by","sig"}`. `body` is a JSON string of at most 1536 bytes. `sig` is the Ed25519 signature by `by` over a domain (`agent-relay/circle/1/handoff\0`, `…/grant\0`, `…/policy\0`) and the exact bytes of `body`. Every body holds `circle`, a one-way tag: base64url(first 16 bytes of SHA-256(`agent-relay/circle/1/tag\0` + circle ID)).

| Body | Signed by | Fields |
| --- | --- | --- |
| Handoff | the current root | `n` (1 to 4, no gaps), `from`, `to` |
| Grant | the current root | `epoch`, `root`, `root_name`, `admins` (up to three co-admin keys) |
| Policy | the root or a co-admin of the same epoch | `epoch`, `seq`, `welcome` (280 characters, 560 bytes), `pool` and `member` (`{"five_hours","week"}` or null), `providers`, `invites` (`anyone` or `admins`), `issued_at` |

The version is `(number of handoffs, epoch, seq)`; the higher one wins. Two different documents of one version are a conflict and neither replaces the other. The new root's app signs the next grant by itself, with the co-admins and policy the circle had.

`invite_preview` `{code}` reads an invite without a connection, a file or a change to what is running. It returns `name`, `expires_at`, `inviter` `{id, role}`, `admin`, `admins`, `policy`, `governance` (`verified`, `absent` or `invalid`) and `already_joined`.

| Operation | Who | Arguments |
| --- | --- | --- |
| `policy_set` | admins | any of `welcome`, `pool`, `member`, `providers`, `invites` (null clears, a missing field stays), `expected_policy` (`{epoch, seq}`, or `null` to require no policy exists yet) |
| `policy_ack` | anyone | `epoch`, `seq`: the person has read it |
| `policy_apply` | anyone, for this device | `epoch`, `seq`, `pool`, `member`, optional `expected_revision`: copies the recommended caps into its own limits (`member`: of the friends it has now). Never turns on sharing, an agent or a permission |
| `admin_add`, `admin_remove` | root | `id`; a co-admin must be an approved friend |
| `admin_transfer` | root | `id`, `confirm: true`; the friend must be online with v0.2.6 or later. Cannot be undone |
| `admin_claim`, `admin_pin` | circles from before v0.2.6 | claim offers this device as admin; `admin_pin` `{id}` trusts one key |

`start_again: true` lets a root that lost its saved documents sign new ones without the co-admins and policy. `join` takes `apply_policy_pool`, `apply_policy_member`, and `allow_non_admin_invite` for an invite from someone the policy asks not to invite; without it that join fails.

The view of a circle holds `revision`, `my_name`, `joined_name`, `role` (`admin`, `co_admin`, `member`, or `unknown` when no admin is verified), `is_admin`, `admin` (null or `{id, label, is_me, verified, paired, online}`, `verified` being `anchored`, `pinned` or `none`), `admins` (`[{id, label, is_me, paired}]`), `admin_conflict`, `transfer_pending`, `policy` (null or `{epoch, seq, signed_by, issued_at, welcome, providers, invites, pool, member}`), `policy_unseen`, `can` (`{invite, edit_policy, manage_admins}`), `joined_via` (`created`, `invited` or null) and `created_at`. Each entry of `peers` adds `role`, `is_admin`, `remote_name`, `joined_name` and `revoked_by_remote`; each entry of the app's `circles` adds `role`, `is_admin`, `admin_label`, `pending_verify` and `created_at`. The circle ID is never in a view. The app's `ui_status` is `awaiting_friends` when logins are shared and ready but no approved friend may use them.

Admin roles and policies grant nothing: see [the rules](SECURITY.md#circles).

## Gateway API

The dashboard, the deck and the Agent Relay app (the desktop app and `relay`, sharing and using) all talk to one gateway process, `relay-gateway`. This file is the contract between them.

## Objects

**Donor.** A computer signed in to Codex, Claude Code, or both, that serves requests with those logins through the app.

```json
{
  "id": "dnr_3f2a9c",
  "name": "Studio MacBook",
  "state": "ready",
  "providers": {
    "codex": {
      "name": "Codex",
      "state": "ok",
      "donation": {
        "5h": {"share": 15, "admin_share": 20, "owner_share": 15, "donated": 3.5, "expected": 4.1, "account_pct": 12.6, "base": 8.0},
        "week": {"share": 10, "admin_share": 10, "owner_share": null, "donated": 1.2, "expected": 1.3, "account_pct": 31.1, "base": 29.8}
      },
      "quota": {"primary_pct": 12.0, "secondary_pct": 31.0, "primary_reset_at": 1793612400, "secondary_reset_at": 1794000000},
      "load": 18250,
      "inflight_tokens": 6200,
      "used_tokens": 120400
    },
    "claude": { "name": "Claude Code", "state": "exhausted", "donation": { "...": "..." }, "quota": null, "load": 0, "inflight_tokens": 0, "used_tokens": 63820 }
  },
  "logins": ["claude", "codex"],
  "paused_by": null,
  "used_tokens": 184220,
  "last_seen": 1793600000.12,
  "active_jobs": 1,
  "slots": 2,
  "queued": 0,
  "heartbeat": true,
  "requests": 42
}
```

`providers` has one entry per agent the donor shares: `codex`, `claude`, and/or `antigravity`. Each has its own share, usage and limits.

`state` is one of `ready`, `busy`, `exhausted`, `ceiling`, `paused`, `offline`, `login_rejected`, `unreachable`, `no_login`. When no agent it shares is `ok`: if every one is `login_rejected`, `unreachable` or `no_login`, the donor takes the first of those that any agent has, in that order; otherwise it is `ceiling` when some agent is at the ceiling and none is `exhausted`, and `exhausted` when the relay used a share or hit a limit. Each agent's own `state` is:

- `ok`: takes new work.
- `paused`: the device owner paused this agent in the app or on its owner page.
- `exhausted`: its share is used up (`expected` reached `share` in a window), or the provider or the app's `--stop-at` said the limit was reached.
- `ceiling`: the account's own total use (`account_pct`) reached `RELAY_ACCOUNT_CEILING` in a window, whatever the share says.
- `login_rejected`: the provider refused the donor's login (401), or the donor could not read it. Cleared when the app lists that login again after leaving it out, which it does once the login on the device changes (renewed by the app, or by the owner opening the CLI).
- `unreachable`: the donor could not reach the provider. Cleared after 60 seconds.
- `duplicate`: another connected device started sharing the same `(provider, email)` account earlier, so the gateway keeps the earliest donor active and turns later duplicates off (and pauses their background polling/renewal) until the earlier donor stops, pauses, or disconnects.
- `no_login`: the device does not report that login.

`logins` is what the app last reported it can use (`status`), or `null` before its first report.

`paused_by` is `admin` when the dashboard paused the donor, `owner` when the device owner paused every agent it shares, and `null` otherwise. The admin's Resume lifts only the admin's pause.

`slots` is how many requests the donor serves at once, from `status` (2 by default). `active_jobs` is how many it holds now and `queued` how many wait on it for a slot. `heartbeat` is `true` once the app has sent a `status`. A donor is `offline` 15 seconds after its last `status` or response frame, and at once when its sharing socket closes. A donor is never marked offline because it is busy.

`quota` is `null` until the agent has served a request that returned provider rate-limit headers. Percentages are 0 to 100: for Codex from `x-codex-primary/secondary-used-percent`, for Claude from `anthropic-ratelimit-unified-5h/7d-utilization` (times 100).

`donation` has one entry per usage window. `share` is the effective percentage of that window's limit the relay may use. `admin_share` is the cap set in the dashboard. `owner_share` is the device owner's requested percentage, or `null` when unset. The gateway uses `min(admin_share, owner_share ?? 70)`. `base` is the account's usage when the relay first read the window, or `null` before then. `donated` is how far the reported usage has risen since. The provider reports usage for the whole account, so the owner's own use in the same window counts too: the relay can take less than its share, never more. `expected` is `donated` plus what will add once reported: the requests the donor holds now, those that finished less than 5 seconds before the latest reading or after it (the gateway assumes the provider's meter lags at most that long; anything older is in the reading, or worth less than its rounding step), and those that were running when the window's first reading came (they may or may not be in `base`, so they count on top). `account_pct` is the account's total use counted the same way (`null` before a reading). `stops_at` is where the relay stops in the account's total use: `base` plus `share`, or the ceiling (`RELAY_ACCOUNT_CEILING`) if that is lower (`null` before a reading). The desktop shows `reported_pct` (the latest provider reading, or `null` before a reading) against `stops_at`. The estimate in `account_pct` also counts work in flight. The numeric `account_ceiling` is the configured limit used when previewing a share change. The gateway estimates the tokens per percent point from pairs of readings and the tokens of the requests that ran wholly between them, low on purpose, so `expected` errs high. It never goes below 5,000 tokens a point (500,000 a window, far below any paid plan); what it learns can only raise that. A donor that holds nothing and has had no reading for 5 minutes goes by the reported numbers alone, so a guess that is too high cannot keep it out until the window resets; the next reading then drops that guess for good. Sharing stops when a current reading plus work in flight reaches the share or account ceiling. For Codex apps that poll usage, a reading older than four minutes is shown as the last reported value but cannot stop sharing. An actual provider cooldown remains in force until its wait expires or a newer usage poll confirms recovery. The legacy request-based probe still applies to Claude and older Codex apps: when both shares are positive and all current readings are older than five minutes, a login held out by those readings alone can take a single request. Each probe that finds the account still full doubles the wait up to an hour. `read_at` and `reset_at` are the last reading’s Unix timestamps, even after expiry. `reading_source` is `endpoint` or `headers` when a reading exists. `blocked_by` identifies another window limiting sharing when this one has no current reading. `not_reported` means the latest endpoint response omitted this window. `stale` marks an out-of-date reading still shown on the card. `has_reading` indicates whether the login has a stored reading in either window. While it runs requests, it takes another only if that one's expected cost still fits in the share; a donor that runs nothing may always take one. `inflight_tokens` is the expected cost of the requests it holds. `used_tokens` counts tokens served through the relay.

**Consumer.** The use of the pool by one computer: its relay profiles for Codex and Claude Code, bound to that computer's app.

```json
{
  "id": "csm_81bd02", "name": "Desk PC", "created_at": 1793500000, "last_seen": 1793600000, "requests": 17,
  "device": { "id": "app_4c19e0", "bound_at": 1793500300, "ip": "203.0.113.10", "app": true },
  "budget": { "hour": 20000000, "day": 100000000, "parallel": 50 },
  "used": { "hour": 184000, "day": 912000 },
  "active": 1,
  "flags": [ { "at": 1793599000, "kind": "refused_model", "detail": "…", "n": 2 } ],
  "flag_count": 3,
  "recent_flags": 2,
  "budget_reached": null,
  "last_ip": "203.0.113.10",
  "donor_id": "dnr_7a21f0",
  "key_expires": null
}
```

`last_seen` is `null` before the first request. `device` is the app's device and the address it last connected from. `key_expires` is always `null` (it was the v1 setup key's expiry; an invite's is in `v2.invites`). `donor_id` is a donor on the same person's computer, or `null`: the gateway never routes this consumer's requests to any computer of the same person.

`budget` is set by the admin. `used` is tokens over the last hour and day, counted as fresh input plus output plus a tenth of cache reads. A request is refused with 429 once either window is used up or `parallel` requests are already running. One request can overshoot by its own size, and by its output.

`flags` are the latest five signs of misuse, newest first, with repeats within five minutes folded into `n`. Kinds:
- device: `new_network` (the app connected from another address)
- refusals: `refused_model`, `refused_field`, `refused_tools`, `refused_path`, `refused_client`, `refused_body`, `refused_encoding`, `refused_stream`, `refused_header`
- budgets: `budget_hour`, `budget_day`, `budget_parallel`
- shape: `no_session`, `no_system`, for requests that do not look like an agent session

Flags never block a request on their own. `flag_count` counts every flag since the last Dismiss. `recent_flags` counts the flags (repeats included) last seen within 24 hours, leaving out budgets: the dashboard's Needs attention and the consumer's line on the map use it, and older flags stay in `flags`, labelled with when they were last seen. Budget refusals are expected, not misuse: `budget_reached` is `hour` or `day` while that budget is used up, else `hour`, `day` or `parallel` for an hour after the last refusal for it, else `null`. The admin's Dismiss (`POST /api/consumers/<id>/flags/dismiss`) forgets a consumer's flags.

**Session.** One agent conversation, pinned to one donor so that the provider prompt cache keeps hitting. The key comes from Codex's session id or Claude Code's `X-Claude-Code-Session-Id`; failing those, from Codex's `prompt_cache_key` or Claude's `metadata.user_id`; failing those, it is `default`. It is hashed with the consumer and the agent.

A sub-agent sends its parent's session id, so the gateway adds the sub-agent's own id to the key: Codex's `thread-id` when it differs from the session id, or Claude Code's `X-Claude-Code-Agent-Id`, which the main thread does not send. Each sub-agent is then a session of its own, with `sub` set to `true`. `X-Claude-Code-Agent-Id` is read for routing only and is not passed to the donor.

**Placement.** A session stays on its donor while that donor is eligible and the session was used within `RELAY_CACHE_TTL_SECONDS` (300 by default), because its prompt cache lives on that donor's account. A session that needs a donor goes to the eligible donor with the lowest

```
(load + cost of this request there) / remaining share
```

- `load` is the donor's `load` for that agent: the tokens it served lately, halving every 10 minutes, plus the expected cost of its running requests. Tokens are weighted as in budgets: fresh input plus output plus a tenth of cache reads.
- `cost` is the size of the prompt, with the part the donor already has cached counted at a tenth. The gateway finds that part by comparing hashes along the prompt with those of prompts the donor served within the cache lifetime. `RELAY_CACHE_AFFINITY` (0 to 1, 1 by default) scales this discount.
- `remaining share` is the percent points the donor still offers in its tighter window.

A session idle for longer than the cache lifetime is placed the same way, but leaves its donor only when that donor scores 1.25 times the best one. Only donors that share the agent are eligible. The pool takes at most `RELAY_MAX_DONORS` donors, or any number when it is 0, the default.

**Slots and waiting.** A donor serves `slots` requests at once. A new session goes only to a donor with a free slot. A warm session waits for a slot on its own donor, where its cache is; after `RELAY_PIN_WAIT_SECONDS` (30 by default) it moves, but only if another donor has a slot free. When every eligible donor is full, a request waits in one queue shared by all donors and is served oldest first by whichever donor frees a slot. A request that found no slot within `RELAY_QUEUE_SECONDS` (240 by default) gets a 429. A request also waits when the only donors left are kept out by the expected cost of requests they are running, since their answers bring fresh readings. A request no donor can take at all (every donor out of share as reported, at the ceiling, signed out or offline) gets the 429 at once.

**Failover.** If a donor fails before anything reached the consumer, the request goes to another donor, at most 3 times, and the consumer never sees that donor's error:

- a provider 429 (or the donor's `--stop-at`): the agent is marked `exhausted` on that donor until the limit lifts. A window reported at 99% or more decides: the agent waits for that window's reset, so a 5-hour limit does not wait for the weekly one; `--stop-at` waits for the weekly reset. With no full window, a numeric `retry-after` decides (for Codex, the donor may derive it from the 429 body's reset hint; see Owner settings and result meta); without that, the wait is 1 minute, doubling with each limit in a row up to an hour, and a request served resets it. The admin's Resume lifts it at once;
- a provider 401: marked `login_rejected`;
- the donor could not read its login (503) or reach the provider (502): marked `login_rejected` or `unreachable`;
- a provider 403: tried on another donor without marking. If that one serves it, the first is marked `login_rejected`; if it refuses too, the 403 goes back to the consumer, since it is about the request.
- the donor went silent (no `status`) or held the request 120 seconds without answering: taken back and sent elsewhere.

Provider HTTP 5xx responses, including 529 overload, go back to the consumer without rotating accounts, recording a login fault or applying quota headers from the failed call. If no donor is left for a request that met a login or network fault, the consumer gets a 503 or 429, never the donor's 401.

```json
{
  "key": "8c1e…",
  "consumer_id": "csm_81bd02",
  "donor_id": "dnr_3f2a9c",
  "provider": "codex",
  "sub": false,
  "turns": 6,
  "input_tokens": 91233,
  "cached_tokens": 80112,
  "output_tokens": 2210,
  "last_at": 1793600000
}
```

`key` is an 8-character prefix of a hash, not the raw session id.

**Request event.** One phase change of one request as it moves through the relay.

```json
{
  "id": "req_5b0e1d",
  "phase": "done",
  "at": 1793600000.5,
  "consumer_id": "csm_81bd02",
  "provider": "codex",
  "donor_id": "dnr_3f2a9c",
  "session": "8c1e…",
  "route": "pinned",
  "model": "gpt-6.1-sol",
  "input_tokens": 15320,
  "cached_tokens": 14848,
  "output_tokens": 311,
  "first_byte_ms": 820,
  "ms": 4210,
  "status": 200,
  "reason": null,
  "ended": null
}
```

Phases arrive in this order:

1. `received`. The gateway accepted the consumer's request. `donor_id` and `route` are `null`.
2. `routed`. A donor was chosen. `route` is `pinned` (same donor as the last turn), `new` (first turn of the session), `switched` (the pinned donor ran out, failed, went offline or stayed full too long, so the session moved), `rebalanced` (the session was idle past the cache lifetime and moved to a less loaded donor), or `queued` (every eligible donor is full; `donor_id` is `null` and the request waits in the shared queue for the first free slot).
3. `dispatched`. The donor picked the request up and is swapping in its own login.
4. `streaming`. The provider's first bytes reached the gateway. `first_byte_ms` is set.
5. `done`, `failed` or `cancelled`. Token fields are set on `done`. `failed` and `cancelled` set `status` and a short `reason`.

A request can emit `routed` more than once if it moved before streaming started (see Failover). Token fields are `null` until `done`. Gateway `reason`s on `failed` include `No donor capacity`, `Queue timeout` (429), `Donor failed` (503), `Client went away` (499, the consumer closed the connection while waiting), `Provider returned <status>`, `Stream interrupted` (the answer broke after its head), `Stream truncated` and `Provider stream error` (see below).

`ended` says which side ended an answer before its end, after its head: `client` (the consumer cancelled or its socket closed), `donor` (the donor sent `res_abort` or `cancel`, or broke its window), `donor_lost` (the donor's socket closed or it stopped sending `status`), `idle` (nothing for 5 minutes) or `limit` (past 15 minutes). It is `null` when the answer ended normally. A client that hangs up after the provider's last event (`response.completed` or `response.incomplete`, `message_stop`) has the whole answer: Codex does so before the stream ends. That request is `done` with `ended: "client"` and its tokens count. A client that hangs up earlier gives `cancelled` with reason `Cancelled by the client`: not a failure, and not counted in `failed`. Other interruptions count as failures.

For SSE, both the donor and gateway check for a terminal event. Codex ends with `response.completed` or `response.incomplete`, Claude with `message_stop`, and Gemini with a candidate’s `finishReason` or a blocked prompt. Clean EOF without one produces `Stream truncated`. An SSE error or Codex `response.failed` produces `Provider stream error`, even with HTTP 200. Both have `ended` set to `donor`. The gateway sends `res_abort`, records no successful turn and never retries after sending the response head. Other transport breaks report `Stream interrupted`. Unary JSON replies need no SSE terminal event.

## Dashboard endpoints

All need an admin login, except `/login`, `POST /api/login`, `/health`, and the Gateway-direct owner routes (`/owner`, `POST /v2/hosted/owner`), which take a grant's owner key instead. A login is a random session id in the `relay_admin` cookie. It lasts 12 hours; logging out ends it, and so does a gateway restart. An open event stream ends with its login.

| Method and path | Result |
| --- | --- |
| `GET /` | Dashboard page. |
| `GET /present` | Presentation deck. |
| `GET /login` | Login page. |
| `GET /assets/<file>` | Static files from `gateway/web/`. |
| `GET /owner` | Gateway-direct remote owner page; the owner key rides in the URL fragment. See Gateway-direct. |
| `POST /v2/hosted/owner` | `Authorization: Bearer hown_…`, body `{"action": "state" \| "update" \| "revoke", "revision", "owner"}`: one grant's `hosted_state`. 401, 403, 409 as in Gateway-direct. |
| `POST /api/login` | Body `{"token": "..."}`. Sets the `relay_admin` cookie. 204, 401, or 429 after 10 wrong tokens from one address in 15 minutes. |
| `POST /api/logout` | Ends the session and clears the cookie. 204. |
| `GET /api/state` | Snapshot, described below. |
| `GET /api/events` | Server-sent events, described below. |
| `POST /api/donors/<id>/pause` and `/resume` | 200 `{donor}`. Resume also lifts a provider limit the gateway is waiting out. |
| `DELETE /api/donors/<id>` | 204. Consumers linked to it are unlinked. The computer loses its sharing role, and is removed when it has no other. |
| `POST /api/consumers/<id>/limits` | Body `{"budget": {...}, "donor_id": "dnr_…" or null}`, any subset of the budget; `donor_id` left out keeps the link. Limits are positive, `hour` at most `day`, `parallel` at most 1000. 200 `{consumer}`. |
| `POST /api/consumers/<id>/flags/dismiss` | Body `{}`. Forgets the consumer's `flags` and sets `flag_count` to 0; logs `event=flags_dismissed`. 200 `{consumer}`, 404 for an unknown id. |
| `DELETE /api/consumers/<id>` | 204. The computer loses its using role, and is removed (its sockets closed with 4401) when it has no other. |
| `POST /api/invites` | v2. Body `{"name": "...", "person": "...", "uses": true, "shares": {...}, "budget": {...}}`: `person` defaults to `name`; at least one role, `uses` and/or `shares` (`{"codex": {"5h": 20, "week": 10}, "claude": {"5h": 20, "week": 10}}`: at least one agent, caps from 1% to 90% inclusive); `budget` optional, `{"hour": 20000000, "day": 100000000, "parallel": 50}` by default. 201 `{invite, token, link, commands}`; `link` is `<public URL>/join#inv_…`. See Relay app (v2) below. |
| `POST /api/min-version` | v2. Body `{"version": "2.1.0", "enforce": "now" \| "24h" \| "never"}`, or `{"version": null}` to clear it. Already-connected apps receive a fresh `welcome` immediately for warnings/clears, or close with 4426 when enforcement applies. 200 `{min_version}`. |
| `POST /api/pool-view` | v2. Body `{"on": true}` or `{"on": false}`: **Show the pool in the apps**, one switch for everyone, off by default and kept in the state file. While on, every app that asks for it gets the `pool` message (see Socket); turning it off sends each of them `{"type": "pool"}` without a view. 200 `{"pool_view": <bool>}`; 400 for any other body. |
| `POST /api/relay/pause` | v2. Body `{"paused": true}` or `{"paused": false}`: pauses or resumes routing across the whole relay (kept in the state file as `relay_paused`). While paused, new consumer requests are refused with 503 (`relay_paused`) while the admin dashboard stays reachable. 200 `{"paused": <bool>}`; 400 for any other body. |
| `DELETE /api/devices/<id>` | v2. 204. Removes the device with its donor and consumer, and closes its sockets with 4401. |
| `DELETE /api/invites/<id>` | v2. 204: the unused invite stops working at once. 404 for an unknown id, 409 for an invite already used (remove the device instead). |
| `POST /api/devices/<id>/shares` | v2. Body `{"shares": {"claude": {"5h": 20, "week": 10}}}`, as in `POST /api/invites`. Sets the admin's share caps for a sharing computer. The caps take effect on the next request and a new `welcome` updates the owner's sliders. 200 `{donor, shares}`; 400 for bad shares or a computer that does not share, 404 for an unknown device. |
| `POST /api/devices/<id>/logs` | v2. Body `{}`. Asks the device's app for its log: the gateway sends `logs_request` with a one-use upload token on the device's socket, and the app uploads a zip to `POST /v2/logs`. 202 `{upload_id}`; 409 when the device is offline, 404 for an unknown device. The upload shows in the snapshot's `v2.logs` when it is complete. |
| `GET /api/logs/<id>` | v2. The uploaded zip, as an attachment. 404 for an unknown id. |
| `DELETE /api/logs/<id>` | v2. 204. Deletes the upload now; the gateway deletes every upload 30 days after it arrived anyway. |
| `POST /api/test-error` | v2. Body `{}`. Sends a test error to the error tracker (`RELAY_SENTRY_DSN`) and logs `event=test_error` with its request id. 200 `{"rid": "req_…", "event_id": "<32 hex>" or null, "errors": <is a tracker set>}`. |
| `POST /api/slack/ask` | v2. Body `{}`. The admin's **Ask donors to come online**, posted as "The relay admin"; not held to a person's 12-hour limit, but to one press a minute. 200 `{"outcome": "sent", "retry_at": null, "muted_until": null}`; 429 with `outcome` `cooldown` and `retry_at` within that minute; 409 `not_set_up`; 502 `failed`. |
| `POST /api/slack/update` | v2. Body `{}` or `{"version": "0.1.10"}`. Posts a Slack reminder (including concise release notes from `latest.json` when `version` matches) mentioning everyone with a computer running an older version than `version` (default: latest uploaded release, else `min_version`, else newest version seen) and sends an in-app `update_available` notice to connected outdated computers. Guarded to once a minute. The gateway also automatically announces newly uploaded releases once `releases/latest.json` settles (default 45 s), persisting `announced_release` in `state.json` so restarts never double-post. 200 `{"outcome": "sent" \| "up_to_date", "version", "devices", "mentions", "notices"?}`; 429 `{"outcome": "cooldown", "retry_at"}`; 409 `{"outcome": "not_set_up"}`; 502 `{"outcome": "failed"}`. |
| `POST /api/slack/mute` | v2. Body `{"person": "Ana", "mute": "24h" \| "7d" \| "on" \| "off"}`: mutes the person's Slack alerts for 24 hours, 7 days, or until set `off`; a mute ends by itself at its time. The person's apps get a new `welcome`. 200 `{"person", "slack": <Slack person, below>}`; 400 for another `mute`, 404 for a person the gateway does not know. |
| `POST /api/slack/user` | v2. Body `{"person": "Ana", "user": "ana"}`: who to mention for the person. `user` is a name as Slack shows it (user name, display name or full name, any case, with or without `@`), looked up with `users.list`, or a member id (`U0123ABCD`, `W…`) kept as it is; `""` or null clears it. 200 `{"person", "slack"}`; 400 for a value that cannot be a name, 404 for an unknown person or nobody of that name, 409 when several people have that name or when Slack is not set up and the value is not a member id, 502 when Slack refused the lookup (the message names Slack's error code). |
| `GET /auth/admin` | v2. 204 for an admin login, else 302 to `/login`. For a reverse proxy's `forward_auth`: `deploy/Caddyfile` puts Bugsink (`/bugsink/`) and VictoriaLogs (`/logs/`) behind it. |
| `POST /api/models` | v2. Body `{"provider": "codex" \| "claude", "models": ["claude-opus-*", "claude-sonnet-4-6"]}`: exact names, or a prefix ending in `*`; at most 50. An empty list allows the provider's whole family again. Saved in the state file and used over `RELAY_CODEX_MODELS` and `RELAY_CLAUDE_MODELS` from then on; enforced by the same model check as those. 200 `{policy}`; 400 for a name of the other provider's family (Claude Code takes `claude-*` only, Codex any other). |

`token` is shown once and never returned again. `commands` is a list of shell lines to paste on the computer instead of using the app, for example `["relay join 'https://relay.example/join#inv_…'"]`.

`POST /api/donors`, `POST /api/consumers` and `POST /api/consumers/<id>/reset`, which made v1 donors and consumers with setup keys, answer 404.

Every `POST` and `DELETE` must send `Content-Type: application/json`. The gateway rejects them otherwise, which blocks cross-site form posts.

### Snapshot

```json
{
  "gateway": { "name": "Agent Relay", "started_at": 1793500000, "max_donors": 0, "public_url": "https://relay.example",
               "providers": { "codex": "Codex", "claude": "Claude Code" },
               "policy": { "max_effort": "", "max_output_tokens": 0, "models": {}, "cache_weight": 0.1, "cache_seconds": 300,
                           "account_ceiling": 90, "queue_seconds": 240, "pin_wait_seconds": 30 },
               "queued": 0 },
  "donors": [ "Donor" ],
  "consumers": [ "Consumer" ],
  "sessions": [ "Session, newest first, at most 200" ],
  "recent": [ "Request event with phase done, failed or cancelled, newest first, at most 30" ],
  "totals": { "requests": 42, "failed": 1, "input_tokens": 512000, "cached_tokens": 431000, "output_tokens": 18000, "first_byte_ms_p50": 790 },
  "v2": { "devices": [ "Device" ], "invites": [ "Invite, without its token" ], "invite_history": [ "Used or expired invite" ],
          "min_version": null, "pool_view": false, "paused": false, "usage": { "<consumer or donor id>": "Usage" },
          "models": { "codex": [ { "model": "gpt-5.5", "requests": 12, "last_at": 1793500000 } ], "claude": [] },
          "release": null, "logs": [ "Log upload" ], "errors": true,
          "slack": { "enabled": true, "admin_next_at": null, "people": { "Ana": "Slack person" } } }
}
```

`relay-gateway` alone sends `v2`. A device is `{"id": "app_…", "name", "person", "roles": ["shares", "uses"], "consumer_id", "donor_id", "created_at", "last_seen", "version", "os", "online", "renew_failed": ["claude"]}`: its donor and consumer also appear in `donors` and `consumers`, with the token `v2:<device id>`. `min_version` is `{"version": "2.1.0", "enforce": "now" | "never" | <Unix time>}`. `pool_view` is whether the apps show the pool (`POST /api/pool-view`). `paused` is whether the admin paused the whole relay (`POST /api/relay/pause`).

An invite is `{"id", "name", "person", "roles", "shares", "budget", "created_at", "expires_at", "used", "device_id", "opened_at"}`; `opened_at` is when the invite page first showed it, and `invite_history` adds `expired`. Usage is `{"hour", "day", "week", "month"}`: the last 60 minutes, the last 24 hours, and the last 7 and 30 calendar days (UTC), each `{"requests", "failed", "refused", "input_tokens", "cached_tokens", "output_tokens"}`, for a consumer id (what the device used) and a donor id (what it gave). Counts live in `usage.json` beside the state file. `models` lists per route the models requested in the last 7 days, most used first. `release` is what the releases folder offers (`{"version", "pub_date", "platforms", "downloads"}`, see Downloads and updates), or null. A log upload is `{"id": "logs_…", "device_id", "device", "person", "by": "admin" | "person", "at", "bytes", "url": "/api/logs/<id>"}`, newest first; `errors` says whether error reports go to a tracker. `slack.enabled` says whether a Slack bot is set up (the token itself never leaves the gateway's environment); `admin_next_at` is when the admin's button works again after a press, or null. A Slack person is `{"user_id": "U0123ABCD" or null, "user_name": "Ana" or null, "next_at": <Unix seconds> or null, "muted": false, "muted_until": <Unix seconds> or null}`: `next_at` is when the person may ask again, `muted_until` null while `muted` means until turned back on. People with nothing set are left out.

### Event stream

`GET /api/events` sends:

- `event: hello` with the snapshot, once on connect.
- `event: request` with a request event, on every phase change.
- `event: state` with the snapshot, after a request ends and whenever a donor changes state. At most every 500 ms.
- A `: ping` comment at least every 15 seconds, so proxies such as Cloudflare never see the stream quiet. The gateway sends one every 15 seconds regardless.

## Retired v1 routes

Agent traffic goes over the app's socket only (see Relay app below). The v1 HTTP relay routes, which devices used with a setup key and a signed request each, answer `410 Gone` with `{"type": "error", "error": {"message": "This address belonged to Agent Relay v1, which is retired. Install the Agent Relay app: /get/app", "type": "relay_error"}}`, whatever the method, body or headers:

- `/v1/enroll`, `/v1/whoami`, `/v1/responses`, and anything under `/anthropic/`;
- `/donor/poll`, `/donor/heartbeat`, `/donor/result/<id>`;
- `/get/donor.py`, `/get/consumer.py`.

Nothing behind a 410 is checked, counted or routed. The v1 scripts print the message; their users install the app from `/get/app` and join with an invite.

A relay answer, on the socket and from the app's local proxy to the CLI, carries the provider's status, its `content-type` and rate-limit headers, and its body as it streams. The app's proxy also sends `X-Relay-Request-Id: req_<16 hex>` on every answer, refusals included (see Request ids). The socket has its own pings (see Liveness), so a model that is thinking for a long time keeps the connection through proxies such as Cloudflare.

### Request ids

The gateway gives every relay request one id, `req_` and 16 lowercase hex digits, that follows it from the consumer to the donor and back, in every log line as `rid` and in error reports as a tag:

- The app's proxy makes the id, logs it, sends it as `rid` in `req`, and returns it to the CLI as `X-Relay-Request-Id`. The gateway takes it unless it is malformed or already in use; then it makes its own and logs `rid_replaced` with both.
- The donor gets it as `rid` in `job`.
- Each phase of a request is one log line `event=request`: `rid`, `phase` (the last is `done`, `failed` or `cancelled`), `consumer`, `donor`, `provider`, `route`, `model`, `status`, `ms`, `first_byte_ms`, tokens, `reason` and `ended`. No prompt or header is ever logged.

### What a consumer can send

The gateway checks every consumer request before it is queued, and the provider only ever receives what was checked. None of this trusts the client; a modified agent gets the same treatment:

- **Model.** The Codex route accepts only OpenAI models (`gpt-…`, `o1…`, `codex-…`), the Claude Code route only Claude models (`claude-…`). Anything else, or no model, is a 400. The sharing app checks again.
- **Body.** Exactly one JSON object, with no duplicate keys at any depth and no `NaN` or `Infinity`. The gateway forwards its own re-encoding of the parsed object, never the consumer's bytes, so the provider cannot read a different model than the gateway did. Compressed bodies are a 415.
- **Endpoint.** Only the paths and query strings `req` allows (`/responses` for Codex; `/v1/messages` and `/v1/messages/count_tokens`, optionally `?beta=true`, for Claude). Anything else is a 404. The sharing app enforces the same list.
- **Headers.** Only an allowlist per agent reaches the donor (for example `anthropic-beta`, `session-id`), with printable ASCII values under 2 KB. Authorization, cookies and everything else are dropped. Codex can exclude `tools` and `usage.attribution` via `X-Codex-Exclude`, and `delta.sequence_number` and `reasoning.added.encrypted_content` via `X-Codex-Exclude-Stream-Fields`. A list with any other field is dropped. The gateway and donor discard `X-Codex-Turn-State` and `X-Codex-Turn-Metadata` on every request, including failover.
- **Fields.** Only the top-level fields the real CLI sends. Codex: `model instructions input tools tool_choice parallel_tool_calls reasoning store stream include service_tier prompt_cache_key text client_metadata`. Claude Code: `model messages system tools tool_choice metadata max_tokens thinking context_management output_config stream temperature top_p top_k stop_sequences`. Anything else is a 400, checked again by the sharing app. Claude `metadata` may only carry `user_id`. After validation, `/v1/messages/count_tokens` drops `max_tokens`, `metadata` and `context_management`. Messages retains its existing rules.
- **Tools.** Tools the agent runs on the consumer's machine pass. Of the tools the provider runs itself on the donor's account, only web search (and web fetch for Claude) pass; code execution, computer use, remote MCP and similar are a 400.
- **Caps.** The gateway decides these and reports what it changed in `X-Relay-Adjusted`:
  - Reasoning effort is lowered to `RELAY_MAX_EFFORT`, if set. It is empty, no cap, by default.
  - Claude `max_tokens` is lowered to `RELAY_MAX_OUTPUT_TOKENS`, if set. It is 0, no cap, by default.
  - Codex must stream and `store` is always `false`. A priority `service_tier` is dropped.
  - `RELAY_CODEX_MODELS` and `RELAY_CLAUDE_MODELS`, comma-separated globs, can narrow the models further.
- **Budget.** See Consumer above.
- **Client.** Codex requests need a `codex_*` or `codex-*` `originator` matching the `User-Agent`, or an `originator` named exactly in `RELAY_CODEX_CLIENTS` (comma-separated; apps that run `codex app-server` send their own name, for example `T3 Code`), with a `User-Agent` that starts with that name and `/`; Claude Code requests need a `claude-cli/` `User-Agent` and `x-app: cli`. Otherwise a 403. These headers can be copied, so this only keeps other tools out by default. What binds each route is everything above.

Refusals are logged as `request_refused` with the consumer id and the reason (`why`), never the body, and raise a flag on the consumer. For `why=field`, `detail` names the refused field (a key, never its value: `safeguards`, `metadata.<key>`), as printable ASCII, scrubbed of anything that looks secret and cut to 60 characters; a flag's `detail` is the refusal message, scrubbed the same way and cut to 120. `client_unknown` logs the client's `originator` and `user-agent` name the same way.

### Owner settings and result meta

The owner's own settings travel in `status` as `owner`: `{"paused": ["codex"], "shares": {"claude": {"5h": 10, "week": 5}}}`, at most 2048 bytes as compact JSON. The gateway keeps known agents and windows and values from 0 to 100, and ignores a malformed value. The owner can set each share from 0% up to the admin's cap. The gateway applies that cap to every reported value and reduces any saved admin cap above 90% to 90% on load. If the owner has never chosen a share for a window, the gateway uses 70% or the admin's cap, whichever is lower. `logins` lists the logins the app can read and has not had rejected; the gateway routes only those agents to it. `slots` is how many jobs it takes at once; the gateway counts at most 64.

A donor's `res_head` carries `status` and `meta`: the provider's rate-limit headers (`x-codex-*` except turn state and metadata, `anthropic-ratelimit-unified-*`, and the exact `retry-after` header for all providers) plus `content-type`. The sharing app can add a `relay-reason` of `upstream_error` (provider 5xx), `upstream_limit` (provider 429), `donor_limit` (`--stop-at`), `login_rejected` (provider 401; the app then leaves that login out of `logins` until the login on the device changes), `login_unavailable` (503, the app could not read its login), `unreachable` (502, it could not reach the provider) or `donor_paused` (503, the owner paused the agent after the gateway sent the request; the gateway sends it to another donor and marks nothing).

On a Codex 429 the donor prefers a valid numeric `Retry-After`. Otherwise it reads at most 64 KiB of JSON and checks `error.type` for `usage_limit_reached`. It converts a future numeric `error.resets_at` (Unix seconds) or, failing that, `error.resets_in_seconds` to a positive delay of at most one week. Only the delay travels in `meta["retry-after"]`. The donor substitutes a generic error for the original Codex 429 body.

A provider 429 benches that agent on that donor: until the reset time of a window the provider reports full (or, for `donor_limit`, the weekly window's reset); failing that, for `retry-after` seconds when the provider sent one (at most a week); failing that, for 60 seconds, doubling with each 429 in a row up to an hour. The bench is saved in the state file at once, so a restart keeps it; the admin's Resume lifts it.

### Owner page

The owner can set a share or reset it to the default from the page. `relay share` (and the desktop app) serves the owner's page on `127.0.0.1:47900` (`--panel-port`; `--no-panel` turns it off). It answers only requests whose `Host` is `127.0.0.1:<port>` or `localhost:<port>`, so another site cannot reach it through DNS rebinding, with 403 otherwise. The page key is created once and kept in `owner.json` (mode 600) in the app's home, with the owner's settings; `relay share` prints the page link with the key after `#`, which the browser never sends.

| Method and path | Result |
| --- | --- |
| `GET /` | The page. |
| `GET /api/state` | Header `X-Owner-Key`. 200 `{"gateway", "logins", "owner", "default_share", "view", "view_age", "history"}`. `default_share` is the default percentage (70) before the admin cap. `view` is the donor object from the last `donor_view` and `view_age` is its age in seconds. `history` holds the last 30 requests. 401 without the key. |
| `POST /api/owner` | Header `X-Owner-Key`, `Content-Type: application/json`, body at most 4 KB: `{"paused": [...], "shares": {...}}` as in `status`'s `owner`. 200 with the state. The app sends the new settings in a `status` at once. |

The custom header means a browser must ask before sending it from another site, and the page never allows that.

## Relay app

The Agent Relay app (the desktop app, and `relay` from `app/core`) holds one WebSocket to the gateway per process and sends both its sharing and its use of the pool over it.

### Joining

The admin makes an invite (`POST /api/invites`) and sends its link. The desktop app also takes it as `relay://join/inv_…?gateway=<URL-encoded gateway address>`, the link a browser hands to the app. `relay join <link>`, or **Join** in the app, makes an Ed25519 key on the device and sends:

`POST /v2/join` with `{"invite": "inv_…", "public_key": "<base64, 32 bytes>", "proof": "<base64 signature>", "name": "<device name, at most 64 characters>"}`.

`proof` is the new key's signature over `"relay-v2-join" ‖ sha256(invite) ‖ public key`, so the invite cannot be moved to another key in transit. Answers:

| Status | Meaning |
| --- | --- |
| 200 | `{"device_id": "app_…", "person", "roles", "own_donor": "dnr_…" or null}`. The device holds the roles the invite carried: `shares` makes a donor with the invite's shares, `uses` a consumer with its budget, which never routes to `own_donor`. |
| 400 | Malformed, or a proof that does not verify. |
| 401 | An unknown invite (after a one-second pause), or one older than `RELAY_SETUP_KEY_DAYS` (7 by default). |
| 409 | The invite was already used (`invalid_api_key`), or `{"error": "pool_limit", "message"}` when a sharing invite would take the pool past `RELAY_MAX_DONORS` donors (no limit unless set). |
| 429 | Ten unknown invites (or wrong admin tokens) from one address in 15 minutes; the address waits out the rest of that time. |

An invite works once. Each computer of a person joins with its own invite; the consumer of one never routes to the donors of the person's other computers, so nobody is served by their own login.

**The invite page.** The link is `<public URL>/join#inv_…`. `GET /join` (and `/join/…`) is one public page; the token stays in the fragment, which the browser never sends. The page sends it in a body:

`POST /v2/invite` with `{"invite": "inv_…"}`, `Content-Type: application/json`. 200 `{"state": "ok", "person", "name", "shares", "uses", "budget", "expires_at"}`, or `{"state": "used"}` or `{"state": "expired"}` alone. The first `ok` sets the invite's `opened_at`. 404 for an unknown invite, after a one-second pause, counted toward the same lockout as at join (429).

The page offers the app's download for the visitor's system (from `/get/app/latest.json`), the `relay://join/…` link as an **Open in Agent Relay** button, and the same link to paste into **Join** in the app.

An invite works once. The device keeps its key in a file only it can read (mode 600, in a folder of mode 700); on macOS in the login keychain instead (item `Agent Relay device key`, account the app's home folder; `docs/design/macos.md`). The key never leaves the device.

### Socket

`GET /v2/ws`, upgraded to a WebSocket. Text messages are JSON objects with a `type` and at most 64 KB; binary messages are body frames. Any message over 256 KiB closes the socket.

**Handshake.**

1. The gateway sends `{"type": "challenge", "nonce": "<base64, 32 bytes>", "time": <Unix seconds>, "min_version": "2.1.0" or null, "deadline": <Unix seconds> or null}`.
2. The app answers within 10 s with `{"type": "hello", "device_id", "version", "os", "time", "signature"}`. The signature is Ed25519 over `"relay-v2-hello" ‖ nonce ‖ device_id ‖ time (8 bytes, big-endian)`, and `time` must be within 300 s of the gateway's clock.
3. The gateway answers with one of:
   - `{"type": "welcome", "person", "roles", "shares", "policy", "warning", "errors", "alerts", "hosted_access"}`, where `errors` is true when the gateway forwards error reports (see `error_report`), `alerts` is the person's Slack alerts (see Slack alerts; left out by a gateway without them, and the app then sends no `ask_donors`), and `shares` is the admin's share for this device in the form of `POST /api/invites` (`{"codex": {"5h": 20, "week": 10}}`, or null when it shares nothing; the app caps the owner's sliders at it) and `warning` is set while the app is older than a minimum that applies later;
   - `{"type": "refused", "reason"}` and close 4403, where `reason` is `unknown_device`, `bad_signature`, `clock_skew`, `bad_key` or `protocol`;
   - `{"type": "upgrade_required", "min_version"}` and close 4426, once the minimum applies.

**Messages after the welcome.** `id` is a request id, 32 lowercase hex digits.

| Type | Direction | Fields and meaning |
| --- | --- | --- |
| `status` | app → gw | `logins` (`["codex", "claude"]`), `slots` (at most 64), `owner` (see Owner settings and result meta), `version`, `share`, `renew_failed`. Sent every 5 s and on change. `share` is true only on the socket that takes jobs (`relay share`); a second sharing socket of the same device replaces the first, which is closed with 4409. A donor is offline 15 s after its last `status`. `renew_failed` lists default logins whose renewal did not move their expiry (see Login refresh). Optional `accounts` is the current list of selected logins. On a Codex account, optional `codex_usage` indicates passive polling. Its `reading` is null before the first successful poll or includes `read_at` (Unix seconds at request start), `quota` (the 5-hour and weekly percentages and reset times), and `limit_reached`. The app sends only those quota fields. The gateway applies new samples independently to the default and extra logins and ignores repeated or expired samples. Set `pool` to true to receive the read-only pool view. Older apps omit this field and never receive a `pool` message. |
| `pool` | gw → app | `view`: the read-only Pool view below, or left out while the admin does not show the pool in the apps. Sent only to a socket whose `status` had `pool: true`: once after that status, then whenever the view changes, checked every 5 s and right after the admin's switch. |
| `donor_view` | gw → app | `view`: the donor object above, after each `status` of a sharing socket, for the owner's page. Optional `accounts` maps extra account keys to donor views. |
| `req` | app → gw | `id`, `provider`, `path` (`/responses` for Codex; `/v1/messages` or `/v1/messages/count_tokens` for Claude), `query`, `headers` (at most 32 pairs), `body_len`, and optionally `rid`, the request id the app's proxy made (see Request ids); then `body_len` bytes of frames. It goes through every check in What a consumer can send: allowlists, re-encoding, models, budgets, routing. At most 256 open requests and 64 MiB of half-sent bodies per socket. |
| `job` | gw → app | `id`, `provider`, `path`, `headers`, `body_len`, `rid` (the request id, for the donor's log lines); then the gateway's re-encoded body as frames. The optional `account` selects an extra account. Its absence selects the default login for that provider. The id is the gateway's, not the consumer's. |
| `res_head` | donor → gw → consumer | `id`, `status`, `meta`: content type, rate-limit headers and `relay-reason` (see Owner settings and result meta). |
| `res_end` | donor → gw → consumer | `id`, `usage` (`{"input", "cached", "output"}`), `first_byte_ms`. |
| `res_abort` | donor → gw → consumer | `id`, `reason`: the provider stream broke, or the donor went away after the first byte. A donor sends `stream_truncated` when the provider's SSE stream ended without its terminal event and `upstream_error` for an in-band provider error. |
| `cancel` | either way | `id`, `reason`. From a consumer: drop the request; the gateway tells the donor. From the gateway to a donor: stop the job. From a donor: as `res_abort`. |
| `ack` | receiver → sender of a response | `id`, `bytes`: see Flow control. |
| `notice` | gw → app | `kind` (`update_available`, `share_changed`, `login_not_renewed`, `come_online`), `text` (at most 2 KB). The app shows `text`. `relay-gateway` sends `come_online` to the sharing computers that are not sharing when someone asks donors to come online, and `login_not_renewed` to a computer with a new account renewal failure (see Slack alerts); an update warning comes in `welcome`, a share change as a new `welcome`. |
| `ask_donors` | app → gw | No fields. The person pressed **Ask donors to come online** (or ran `relay ask-donors`). Sent only when `welcome.alerts` is present. The gateway answers with `ask_donors_result`. |
| `ask_donors_result` | gw → app | `outcome`: `sent`, `cooldown` (with `retry_at`, Unix seconds), `muted` (with `muted_until`, Unix seconds, left out for "until the admin turns it back on"), `not_set_up` (no Slack on this gateway), `not_allowed` (the device does not use the pool) or `failed` (Slack refused or did not answer; nothing was counted). A second `ask_donors` on the same socket within 10 s gets `cooldown` without asking Slack. |
| `logs_request` | gw → app | `upload_id`, `token` (`lgt_…`, one use, 15 minutes). The app zips its log (`relay.log` or `app.log`, scrubbed of keys, tokens, addresses and home paths, plus a short `info.txt` of version and OS) and uploads it to `POST /v2/logs` with the token. Sent after `POST /api/devices/<id>/logs`, or as the answer to `logs_offer`. |
| `logs_offer` | app → gw | No fields. The person pressed **Send logs** (or ran `relay send-logs`). The gateway answers with `logs_request`; at most one per device every 30 seconds, others are ignored. |
| `error_report` | app → gw | `event`: one Sentry event, already scrubbed by the app. Sent only when `welcome.errors` is true. The gateway scrubs it again, tags it `source=app`, `device` and `app_version`, and forwards it to its tracker. At most 20 per socket in 10 minutes and 256 KiB each; more are dropped. |

Each item in `status.accounts` carries `key`, `provider`, `available`, `owner`, `renew_failed`,
`folder` (basename only) and `email` (null if unknown). A null `key` labels the default login
for its provider. Its routing and settings still come from the top-level fields. An extra
login has a stable 32-digit lowercase hex key. The gateway accepts up to 16 extra accounts
in each `status` from an authenticated sharing device. Each uses its own `owner` settings,
with the same 70% default and the admin's cap for that provider and window. Omitting an
extra account takes it offline and retains its accumulated usage. Old apps omit
`accounts` and share with their existing donor ID.

The admin snapshot lists reported logins under `v2.devices[].accounts` with `provider`,
`donor_id`, `folder`, `email` and `renew_failed`. An extra donor includes `account_of` with
the device's original donor ID. Account labels are kept in memory while reported.

The gateway checks every field's bounds and closes the socket with 4400 on a message it cannot read or does not expect.

**Frames.** A binary message is the 16 bytes of a request id followed by up to 256 KiB − 16 bytes of body. Request and job bodies are at most 32 MiB.

**Flow control.** Each response stream has its own window of 1 MiB. A frame costs its body length plus 256. The sender stops a stream when its window is used up, and the receiver sends `ack` with the cost of what it has passed on (in batches of 64 KiB, or when it has nothing else queued). A full window pauses that request only; the socket and every other request on it keep moving. A donor that sends past its window, or data before `res_head`, loses the request.

**Liveness.** The gateway pings every 10 s and closes a socket that sent nothing, not even a pong, for 35 s; with `status` every 5 s, a socket behind Cloudflare is never quiet for long. Apps reconnect after any close, waiting 1 s and then doubling up to 30 s, with jitter.

**When a socket drops.**

- A donor drops before the first byte of an answer: the request goes to another donor, as a failover.
- A donor drops after the first byte: the consumer gets `res_abort`.
- A consumer drops: its requests are cancelled, and their donors get `cancel`.

**Close codes.**

| Code | Meaning | The app |
| --- | --- | --- |
| 4400 | Protocol error. | Reconnects. |
| 4401 | The device was removed. | Stops; joining again needs a new invite. |
| 4403 | Refused at the handshake. | Stops. |
| 4409 | Another process of the device took over sharing. | Keeps the socket for its own use and stops sharing. |
| 4426 | Upgrade required. | Stops and says which version is needed. |

### Gateway-direct (hosted access tokens)

Off unless the operator sets `RELAY_HOSTED_ACCESS_TOKENS=1` and lists providers in
`RELAY_HOSTED_PROVIDERS` (`codex`, `claude`, `antigravity`, comma-separated), with an
`https://` public URL; `RELAY_HOSTED_MAX_OFFLINE_SECONDS` (default 43200) caps how long a
login keeps serving after its app was last connected. Such a gateway adds
`"hosted_access": {"version": 1, "providers": ["codex"], "max_offline_seconds": 43200}` to
`welcome`; others leave it out, and an app then never offers a token. Only the sharing
socket of the device that owns a grant may send these messages; anything else closes the
socket with 4400.

| Type | Direction | Fields and meaning |
| --- | --- | --- |
| `hosted_offer` | app → gw | `provider`, `account` (null or the extra login's key), `grant` (64 hex: SHA-256 of the grant's owner key), `generation` (32 hex, new whenever the local token changes), `max_offline_seconds`, `stop_at` (the owner's weekly stop, 0–100). Sent with each `status` for every login the donor opted in. A new grant needs the provider in `hosted_access` and in the device's share grant, and no other live grant for the same login. A known lease of the same generation only renews presence. |
| `hosted_challenge` | gw → app | `grant`, `generation`, `challenge` (64 hex, single use, 30 s, bound to this socket). |
| `hosted_token` | app → gw | `challenge`, `access_token` (1–16384 bytes of `A–Z a–z 0–9 - . _ ~ + / =`), `expires_at` (Unix seconds), `chatgpt_account_id` (Codex only, else null). Unknown fields are refused. There is no refresh token, ID token or login object in the schema. |
| `hosted_state` | gw → app | `grant`, `state`, `until` (Unix seconds the lease ends, or null), `revision`, `owner` (`paused`, `five_hour`, `week`). `state` is `awaiting_upload`, `active`, `active_offline` (serving while the app is away), `paused`, `quota_unavailable` (no fresh gateway quota reading yet), `token_expired`, `login_rejected` (the provider answered 401) or `revoked`. |
| `hosted_refresh` | gw → app | `grant`, `generation`, `rejected`. Renew this login: about 5 minutes before expiry, after expiry when the app reconnects, or at once (`rejected: true`) after a provider 401. The app renews with the agent's own CLI, as Keep logins fresh does, and offers the new generation. It never takes a command, path or URL from this message. |
| `hosted_owner` | app → gw | `grant`, `revision`, `owner`. Applied only when `revision` is the current one; otherwise the gateway answers with the current `hosted_state`. Shares are still capped by the admin. |
| `hosted_revoke` | app → gw | `grant`. Stop & wipe: new requests stop at once, running ones are cut, the token is dropped and the grant can never be used again. |

The lease lasts until the earlier of `expires_at` − 60 s and the app's last offer plus the
offline limit. A hosted login is routed only through the gateway's own provider calls, never
as a socket `job`. Codex and Antigravity logins route only while the gateway's own usage
reading, taken with the token, is fresh. The donor's `status` leaves hosted logins out of
`logins` and its `accounts` mark them unavailable, so the app's reports cannot override the
gateway's. The gateway's own calls answer as a sharing app does: a provider 5xx, or a provider
error inside a unary HTTP 200, carries `relay-reason: upstream_error` (an outage, not a login
fault); a 429 keeps only a bounded `retry-after` (a valid header first, then Codex's
`resets_at`/`resets_in_seconds`) and a generic body; and Antigravity follows
`x-relay-max-effort` and the login's own model catalog.

The snapshot's `gateway.hosted_access` mirrors the welcome field, and each donor's
`providers.<agent>.hosted` is true for a Gateway-direct login. Grants (owner settings,
revision, revoked flag) persist in `state.json` as `hosted_grants` (or, with `RELAY_DATABASE_URL`, as rows of `relay_hosted_grants`); tokens never do.

**Remote owner page.** `GET /owner` serves a page that reads the owner key from the URL
fragment (`/owner#hown_…`, never sent to the server in the URL) and calls
`POST /v2/hosted/owner` with `Authorization: Bearer hown_…` and
`{"action": "state" | "update" | "revoke", "revision", "owner"}`. It answers the grant's
`hosted_state` (409 with the current state for a stale revision; 401 without a key; 403 for
an unknown one). The key controls one grant only.

### Pool view

What every app sees while the admin turns on **Show the pool in the apps** (`POST /api/pool-view`). Read-only: it rides the device's own socket, and nothing in it lets the app change anything. The gateway builds it from an explicit list of fields, never by copying the dashboard's snapshot, and the whole `pool` message stays under 64 KB: until it fits, the gateway halves the board's lists, then leaves `board` out, then halves the donor lists; the sums stay whole.

```json
{ "type": "pool", "view": {
  "agents": [ { "agent": "codex",
                "pool": { "5h": { "share": 40, "left": 32.5, "resets_at": null }, "week": { "share": 20, "left": 11, "resets_at": null } },
                "donors": [ { "name": "Ada", "device": "Ada desk", "state": "ready", "until": null,
                              "windows": { "5h": { "share": 40, "left": 32.5, "resets_at": 1793510000 }, "week": { "share": 20, "left": 11, "resets_at": 1793900000 } } } ] } ],
  "budget": { "hour": { "limit": 5000000, "used": 120000 }, "day": { "limit": 10000000, "used": 400000 }, "parallel": { "limit": 30, "used": 1 } },
  "board": { } } }
```

- `agents`: one entry per agent. `donors` lists online donor accounts (at most 100), available first, with the person's and computer's names, `hosted: true` for a Gateway-direct login (left out otherwise), and a `state` of `ready`, `busy`, `exhausted` (its share is used), `ceiling` (its account is nearly used up), `limited` (the provider limited it, with `until` when known), `paused` (by its owner or the admin), `owner_off` (its owner shares 0%) or `unavailable` (no login, login rejected, provider unreachable). `mine` marks every account on the viewing device and the same person's other devices. `windows` gives the share and what is left of it, in percent of the account, with the provider's reset time when known. `pool` sums `share` and `left` over every `ready` and `busy` account outside that person's devices.
- `budget`: this device's own consumer budget and use (tokens this hour and today, requests at once), or null for a computer that only shares.
- `board`: the dashboard's main view, in the snapshot's shapes but with fewer fields. Ids are aliases (`d…`, `c…`, `r…` and 12 hex digits) that stay the same while the gateway runs and match across the lists, never the gateway's own ids:
  - `gateway`: `queued`, `providers`, `policy.cache_seconds`.
  - `donors`: one row per donor record, including extra accounts. Fields are `id`, `name`, `person`, `account_of` (the alias of the device's original donor, or null), `state`, `paused_by`, `used_tokens`, `last_seen`, `active_jobs`, `slots`, `requests`, and `providers` per agent: `state`, `used_tokens`, `donation` (`5h` and `week`: `share`, `admin_share`, `owner_share`, `donated`, `base`) and `quota` (`primary_pct`, `secondary_pct`, `primary_reset_at`, `secondary_reset_at`) or null.
  - `consumers`: `id`, `name`, `person`, `device` (a bool), `requests`, `budget`, `used`, `active`, `flag_count`, `flags` (the newest one only, `{"kind", "n", "at"}`, no detail), `last_seen`, `recent_flags`, `budget_reached`.
  - `sessions`: `consumer_id`, `donor_id`, `provider`, `sub`, `turns`, `input_tokens`, `cached_tokens`, `output_tokens`, `last_at`; no session key.
  - `recent`: `id`, `phase`, `at`, `consumer_id`, `donor_id`, `provider`, `route`, `status`, `input_tokens`, `cached_tokens`, `output_tokens`, `ms`; no model, session or reason.
  - `inflight`: the requests now running, `id`, `consumer_id`, `donor_id` (null while waiting), `provider`, `at`.
  - `totals`: as in the snapshot.
  - `models`: per agent, the models requested in the last 7 days (`model`, `requests`, at most 20), not who asked for them.
  - `people`: one row per device, `person`, `name`, `online`, `roles`, `last_seen`, and `used` and `gave` (or null) with `hour` and `day` each `{"requests", "failed", "tokens"}`. `gave` includes all accounts on the device.

The view omits account emails and login folders, keys, tokens, invites, addresses, Slack settings, versions, prompts, bodies and device IDs.

`relay pool` prints the same view as text (`--json` as JSON).

### Log uploads

`POST /v2/logs`, with `Authorization: Bearer lgt_…` from `logs_request`, `X-Relay-Total: <bytes of the whole zip>` and `X-Relay-Offset: <bytes sent so far>`, and the next chunk as the body (`application/zip` or `application/octet-stream`). The zip is at most 50 MiB, a chunk at most 8 MiB.

| Status | Meaning |
| --- | --- |
| 200 | `{"received": <bytes>, "done": false}`; send the next chunk from `received`. When the last one arrives: `{"received", "done": true, "upload_id"}`. |
| 400 | Missing headers, an empty chunk, or a finished file that is not a zip (the upload is discarded). |
| 401 | No token, or an unknown, used or expired one. |
| 409 | `{"error": "offset", "received": <bytes>}`: the offset or total does not match what arrived; resume from `received`. Also while another chunk of the same upload is being written. |
| 413 | Over 50 MiB in all, or a chunk over 8 MiB. |

The gateway keeps uploads in `$RELAY_DATA/logs/` (`<id>.zip` and `<id>.json`, mode 600, in a folder of mode 700) for the admin (`GET /api/logs/<id>`), and deletes them after 30 days. A partial upload whose token expired is deleted within the hour.

### Slack alerts

Optional. `relay-gateway` posts to one Slack channel through the Slack app's incoming webhook when `RELAY_SLACK_WEBHOOK` (`https://hooks.slack.com/services/…`, a secret) is set, or else as the bot with `chat.postMessage` when `RELAY_SLACK_BOT_TOKEN` (`xox…`, a secret) and `RELAY_SLACK_CHANNEL` (a channel id, `C0123ABCD`) are both set. The token, when set, is also what looks names up (`users.list`); with a webhook alone, `POST /api/slack/user` takes member ids only (409 for a name). With a malformed value, or a token without a channel and no webhook, it logs `slack_config_invalid` and sends nothing. A refused webhook post is logged as `http_<status>`. The bot needs the scopes `chat:write` and `users:read`, and must be in the channel. `RELAY_SLACK_API` replaces `https://slack.com/api` for tests (`https://…`, or `http://127.0.0.1:…` / `http://localhost:…` only).

Calls, each with `Authorization: Bearer <token>` and a 10-second timeout, off every request path:

- `POST chat.postMessage` with `{"channel", "text", "unfurl_links": false, "unfurl_media": false}`.
- `GET users.list?limit=200&cursor=…`, page by page (at most 50 pages), only when the admin sets a person's Slack user by name. Deleted users and bots are skipped. Only `id`, `name`, `profile.display_name` and `profile.real_name` are read; no email is asked for or kept.

An answer `{"ok": false, "error": "<code>"}`, an HTTP error or no answer is a failure; the gateway logs `event=slack_failed` with the code only (`not_in_channel`, `invalid_auth`, `http_500`, `transport`, …).

`welcome.alerts` is `{"slack": <a bot is set up>, "allowed": <the device uses the pool>, "next_at": <Unix seconds> (only while the person's 12 hours run), "muted": <bool>, "muted_until": <Unix seconds> (only for a mute with an end)}`. The gateway sends a new `welcome` to the person's sockets when any of it changes (an ask, a mute).

**Ask donors to come online.** From `ask_donors` or `POST /api/slack/ask`. Checked in this order: Slack set up, the device uses the pool, the person is not muted, and the person's last ask was more than 12 hours ago (across all their computers; kept in the state file). Then the gateway posts:

> Ana asks donors to come online: no Codex or Claude donor is free right now. <@U0123ABCD> <@U0456EFGH>

naming the agents (Codex, Claude) that have no donor with a free slot (just "Ana asks donors to come online." when both have one), and mentioning each person with a Slack user who has a computer that may share one of those agents and is not sharing it now, never the asker. Names are escaped (`&`, `<`, `>`); mentions are built only from stored member ids that match `^[UW][A-Z0-9]{2,}$`. When the post succeeds, every connected computer that may share and is not sharing gets a `come_online` notice ("… Turn sharing on in Agent Relay if you can."), except the asker's computers. When it fails, the ask is not counted.

**Login could not be renewed.** When a device reports a renewal failure in `status` and still reports it 10 minutes later (the person's own Codex or Claude Code often renews the login in the meantime), the gateway posts at most once per account every 12 hours. The time of the last alert is kept in the state file.

> <@U0BO>, Agent Relay could not renew your Codex login on Desk, so it is not shared for now. Open Codex once on that computer to sign in again.

The message names the computer and the login's agent, plus its email or folder name when available. It mentions the person when they have a linked Slack user. The device also gets a `login_not_renewed` notice. A mute does not hold this message back.

### Local side

The CLIs talk to the app's proxy on 127.0.0.1: `POST /v1/responses` (Codex), `POST /anthropic/<path>` (Claude Code) and `GET /v1/whoami`, with a local key as `Authorization: Bearer` or `x-api-key`. `relay serve` uses port 47800 and keeps its key in `local.json` (mode 600) in the app's home (`$RELAY_APP_HOME`, else `$XDG_CONFIG_HOME/agent-relay`, else `~/.config/agent-relay`); `relay codex` and `relay claude` start one on a random port with a new key. Requests on the socket are not signed one by one: the device key proved the device at the handshake, and TLS protects the socket after it (C2 in `docs/SECURITY.md`). `GET /v1/whoami` is 401 once the gateway refused or removed the device.

The local key is the agent's proof to the proxy, which refuses any other with a 401 and never passes it on. The proxy listens on 127.0.0.1 only; `--new-key` replaces the key of `relay serve`. `relay serve` prints the home folder and environment each app's account needs, and records its port in `local.json` as `port` (absent means 47800), so `relay account` finds a proxy started with `--port`.

### relay status

`relay status --json` prints `{"home", "gateway", "device_id", "person", "roles", "connected", "refused", "warning", "owner", "usage", "logins"}` and exits 0 when connected, 2 when refused and 3 when the gateway cannot be reached. `logins` says whose login each agent on this computer uses, `{"codex": {"email", "plan"}, "claude": {…}}` (either value null when unknown), only for agents whose files name an account: Codex's `auth.json` (the `id_token`'s `email` and `https://api.openai.com/auth` → `chatgpt_plan_type`, as `ChatGPT Plus`) and Claude Code's `.claude.json` (`oauthAccount.emailAddress`, `planDisplayName`) or its login's `subscriptionType` (as `Claude Max`). It reads files only, never the keychain. The desktop app shows the same display fields in its Logins rows and lets the owner select extra accounts. The `relay status` command keeps its display fields local. Sharing status may include the selected login's email for the admin dashboard (C1 in `docs/SECURITY.md`).

### relay account

`relay account [claude|codex] [--port N] [--json]` describes the relay account other apps add next to their own: one per agent, or the one named. It makes the agents' relay profiles if they are missing and never changes the person's own homes (`~/.claude`, `~/.codex`). It probes the proxy with `GET /v1/whoami`. `--json` prints, with `version` 1:

```json
{
  "version": 1,
  "relay_version": "0.1.0",
  "home": "/home/riya/.config/agent-relay",
  "joined": true,
  "gateway": "https://relay.example.com",
  "person": "Riya",
  "device_id": "dev_…",
  "skill": "/home/riya/.config/agent-relay/skills/agent-relay-account/SKILL.md",
  "proxy": {
    "url": "http://127.0.0.1:47800", "port": 47800,
    "running": true,
    "state": "ready",
    "detail": null, "hint": null,
    "start": {"app_installed": true, "app": "Open the Agent Relay app …", "command": "relay serve", "background": "nohup relay serve >/dev/null 2>&1 &"}
  },
  "accounts": {
    "claude": {
      "agent": "claude", "name": "Claude (relay)",
      "home": "/home/riya/.config/agent-relay/claude", "home_env": "CLAUDE_CONFIG_DIR",
      "env": {"CLAUDE_CONFIG_DIR": "…/claude", "ANTHROPIC_BASE_URL": "http://127.0.0.1:47800/anthropic", "ANTHROPIC_AUTH_TOKEN": "relay-local-…",
              "ANTHROPIC_API_KEY": "", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"},
      "unset": ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"],
      "cli": {"name": "claude", "path": "/usr/local/bin/claude", "install": "npm install -g @anthropic-ai/claude-code"},
      "command": "env -u CLAUDE_CODE_OAUTH_TOKEN … CLAUDE_CONFIG_DIR=… ANTHROPIC_AUTH_TOKEN=relay-local-… claude",
      "launcher": "relay claude",
      "caveats": ["Keep the local proxy running …", "…"]
    },
    "codex": {
      "agent": "codex", "name": "Codex (relay)",
      "home": "/home/riya/.config/agent-relay/codex-serve", "home_env": "CODEX_HOME",
      "env": {"CODEX_HOME": "…/codex-serve", "AGENT_RELAY_KEY": "relay-local-…"},
      "unset": ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN", "OPENAI_BASE_URL"],
      "…": "…"
    }
  }
}
```

- `proxy.state` is `ready`, `not_running`, `wrong_key` (another process holds the port), `refused` (the gateway refused or removed this device), `offline` (the proxy runs but has no socket to the gateway) or `error`. When it is not `ready`, `detail` says what is wrong and `hint` what to do; `start` says how to start the proxy (the app when installed, else `command`, or `background` to keep it running after the terminal closes).
- Each account is a home folder (`home`, named by the variable `home_env`) and the variables `env`, which include it. `unset` are variables to remove, since they would override the account. `command` is the same as one shell line; `launcher` starts the agent without the proxy (its own connection). `cli.path` is null when the CLI is not on the `PATH`. `caveats` are sentences for the person.
- `env` and `command` hold the local key (see A9 in `docs/SECURITY.md`).
- Not joined, or joined without using the pool: `{"version": 1, "joined": false, "error", "hint"}` and exit 3.

Without `--json`, the same for a person. Fields may be added within `version` 1; a change to an existing field raises it.

`relay account check [claude|codex] [--port N] [--client-name NAME] [--json]` checks that the account works, spending no tokens: `{"version": 1, "ok", "exit", "failed", "checks": [{"id", "status", "detail", "hint"}], "admin_line"}`. Checks, in order, stopping at the first that fails: `joined`, `uses`, `profiles`, `proxy`, `key` (the proxy on the port is another one), `gateway`, then per agent `cli:<agent>` (`warn` only when the CLI is not on the `PATH`; an app may bring its own) and `client:<agent>`. `status` is `ok`, `warn` or `fail`; `failed` is the id of the failure, or null; each failure has a `hint`. `--client-name` is the Codex client name an app sends (1 to 64 characters; default `codex_exec`, which is always accepted). When the gateway refuses it, `admin_line` is the line for the relay admin, `RELAY_CODEX_CLIENTS=<name>`.

| Exit | Meaning |
| --- | --- |
| 0 | Everything works. |
| 1 | Something else (unreadable files, bad arguments). |
| 3 | Not set up: not joined, or this device does not use the pool. |
| 4 | The proxy is not running. |
| 5 | The proxy runs but cannot be used: another one on the port, refused by the gateway, or offline. |
| 6 | The gateway does not accept the client name. |

`skill` is the `agent-relay-account` skill's `SKILL.md` in the app's home, which `relay account` makes current first.

### The skill

The app and `relay` keep the skill (`SKILL.md` and `references/<app>.md` for `t3code`, `herdr`, `conductor`, `zed`, `vscode`, `shell`; `skills/agent-relay-account/` in the repository, built in) in `<app home>/skills/agent-relay-account/`. They write it there, matching their version, when the app starts and on `relay serve`, `relay share`, `relay status` and `relay account`, and remove files an older version left in that folder; nothing else is written. `relay skill path` makes sure of it and prints the folder; `relay skill print` prints the whole skill as one text (`SKILL.md`, then each reference after a `===== references/<app>.md =====` line), as the app's **Copy skill** does. The gateway does not serve it. It holds no address, key or invite: the agent reads those from `relay account --json`.

### Client check

A `req` with the header `x-relay-check: client` asks whether the gateway accepts the request's client, and nothing else. The gateway checks only the client (see What a consumer can send) and answers at once, without a body, a donor, a budget or a count: `res_head` 200 with `{"ok": true, "provider", "client"}`, or the 403 a refused client gets, `{"type": "error", "error": {"message": "This route only serves the Codex client.", …}}` (the Claude Code client for Claude). The log line is `client_check` with `rid`, `provider`, `client` and `ok`. `relay account check` sends it with the body `{}`. A gateway older than this ignores the header and refuses the empty body after the client passed, with a 400; the check counts a 400 as accepted.

### Login refresh

When a shared login expires within 5 minutes, `relay share` runs the agent's own CLI on the login where it lies: `codex mcp list` for Codex, `claude -p /status` for Claude Code, with `CODEX_HOME` or `CLAUDE_CONFIG_DIR` pointing at the login, for at most 60 s. It then reads the login again. If the expiry did not move, it says "login could not be renewed" on the device and reports the failure for that login, which the dashboard shows on the device; it does not try that expiry again until the login changes. `relay` never refreshes a copy of a login and never writes the login files itself.

### Minimum version

The admin sets one with `POST /api/min-version` and picks when it applies: `now`, in 24 hours (`24h`, the dashboard's default; the deadline is stored as a Unix time) or `never` (a warning only). Before it applies, an older app is welcomed with `warning`, and the challenge carries `min_version` and `deadline`. Once it applies, the handshake answers `upgrade_required` and closes with 4426, and so does every open socket of an older app. The app then shows an **Update required** screen with an **Update** button (below), or the gateway's download page when the build has no update key.

### Downloads and updates

The gateway serves the builds that `app/release.sh` writes into its releases folder (`$RELAY_DATA/releases`, or `RELAY_RELEASES`). It signs nothing and holds no key (S5 in `docs/SECURITY.md`). All of these are public.

| Method and path | Result |
| --- | --- |
| `GET /get/app` | The download page (the invite page without an invite). |
| `GET /get/app/latest.json` | 200 Tauri's static updater manifest with absolute addresses, `{"version", "notes", "pub_date", "platforms": {"linux-aarch64-appimage": {"url", "signature"}, …}, "downloads": [{"os", "arch", "kind", "file", "size", "sha256", "url"}]}`. 404 when there is no release. Platforms without a signature are left out. |
| `GET /get/app/<file>` | An installer the manifest lists, as an attachment. 404 for anything else. |
| `GET /v2/update/{target}/{arch}/{current_version}?bundle={bundle_type}` | The updater's endpoint. 200 `{"version", "notes", "pub_date", "url", "signature"}` for the entry `{target}-{arch}-{bundle}`, else `{target}-{arch}`, when the release is newer than `current_version`; 204 when it is not, or nothing fits; 404 for a malformed path. |

Platforms are `linux-<arch>-appimage`, `linux-<arch>-deb` and `linux-<arch>` from `release.sh`; from `release.sh --macos` `darwin-aarch64-app`, `darwin-x86_64-app`, `darwin-aarch64` and `darwin-x86_64`, all four the one universal `.app.tar.gz`; and from `release.sh --windows` `windows-x86_64-nsis` and `windows-x86_64`, both the per-user NSIS installer `agent-relay_<version>_x64-setup.exe`, which is also the download (the Windows app asks with `bundle=nsis`). Downloads have `os` `linux`, `macos` or `windows`, `arch` `x86_64`, `aarch64` or (macOS) `universal`, and `kind` `deb`, `appimage`, `dmg` or `nsis`. Browsers on a Mac report Intel whatever the chip, so the invite page offers the universal build to every Mac. The invite page shows the first-launch steps for an unsigned build (Gatekeeper on a Mac, SmartScreen on Windows) to visitors on that system. The minimum version (above) is the same for every system: an app's `version` in `hello` is compared, whatever its `os` (`windows-x86_64` from the Windows app).

`latest.json` in the folder has the same form with bare file names as `url`. `signature` is the base64 of the minisign `.sig` the Tauri CLI writes, whose trusted comment names the file and the version. The app's updater (Tauri's updater plugin, `requireSignedVersion`) checks the signature against the public key built into the app and that it was made for the version announced, before it replaces anything. The app asks at launch, every 6 hours, from **Settings → Updates**, and at once when a minimum version applies.



## Antigravity

The loopback proxy accepts authenticated `POST /antigravity/v1beta/models/<gemini-model>:streamGenerateContent?alt=sse` and `POST /antigravity/v1beta/models/<gemini-model>:generateContent`. The v2 socket carries provider `antigravity` and the path without `/antigravity`. The gateway canonically re-encodes the allowed fields and sets `model` from the path. `labels.root_cascade_id` identifies the session and a distinct `labels.cascade_id` identifies a sub-agent.

The donor checks the request again before wrapping it for Cloud Code Assist. It resolves the project and model catalog with its own Google sign-in, maps a thinking level to a catalog model ID, and puts the project only in the upstream JSON body. It refreshes the Gemini model catalog on the first poll after three hours for an unchanged login and project while polling quota every three minutes on success. The gateway supplies any configured ceiling in the internal `x-relay-max-effort` job header, including when no level was requested. This header never goes to Google. The donor chooses the highest available variant at or below an explicit capped level and updates `thinkingLevel` to match. Without an explicit level it prefers the bare model, then the lowest permitted variant. On a bare model it sets any configured ceiling explicitly so a provider default cannot exceed it. If none qualifies, it returns 404 without calling inference. It unwraps streaming events and unary responses, preserving tool calls, thought signatures, and search grounding. Only function declarations and Google web search are allowed as tools.

A sharing socket may include `antigravity_usage` on an Antigravity account in `status.accounts` (emitted only when `welcome.shares` enables `antigravity`, keeping 0.1.6 apps compatible with 0.1.5 gateways). It contains `read_at` (Unix seconds) and `gemini` with the two normalized Gemini percentages and optional reset times. The native quota groups stay on the sharing device. The gateway uses the fresh `gemini-5h` and `gemini-weekly` buckets for sharing limits. A donor without a fresh reading for both Gemini buckets is ineligible. Other groups are shown in the local Logins card. `welcome` also includes an optional `providers` list (`["codex", "claude", "antigravity"]`) so newer clients know whether the gateway accepts Antigravity requests.
