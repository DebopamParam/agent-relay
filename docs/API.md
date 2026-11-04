# Gateway API

The dashboard, the deck, the donor agent and the consumer profile all talk to one gateway process. This file is the contract between them.

## Objects

**Donor.** A device signed in to Codex, Claude Code, or both, that serves requests with those logins.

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
        "5h": {"share": 20, "donated": 3.5, "base": 8.0},
        "week": {"share": 10, "donated": 1.2, "base": 29.8}
      },
      "quota": {"primary_pct": 12.0, "secondary_pct": 31.0, "primary_reset_at": 1793612400, "secondary_reset_at": 1794000000},
      "used_tokens": 120400
    },
    "claude": { "name": "Claude Code", "state": "exhausted", "donation": { "...": "..." }, "quota": null, "used_tokens": 63820 }
  },
  "logins": ["claude", "codex"],
  "used_tokens": 184220,
  "last_seen": 1793600000.12,
  "active_jobs": 0,
  "requests": 42
}
```

`providers` has one entry per agent the donor shares: `codex` and/or `claude`. Each has its own share, usage and limits.

`state` is one of `ready`, `busy`, `exhausted`, `paused`, `offline`, `no_login`. A donor is `exhausted` when every agent it shares is exhausted, and `no_login` when the device has none of them signed in. Each agent's own `state` is `ok`, `exhausted`, or `no_login`. `logins` is what the donor device last reported it can use, or `null` before it first polls.

`quota` is `null` until the agent has served a request that returned provider rate-limit headers. Percentages are 0 to 100: for Codex from `x-codex-primary/secondary-used-percent`, for Claude from `anthropic-ratelimit-unified-5h/7d-utilization` (times 100).

`donation` has one entry per usage window. `share` is the percent of that window's limit the relay may use. `base` is the account's usage when the relay first used the window, or `null` before then. `donated` is how far usage has risen since. The provider reports usage for the whole account, so the owner's own use in the same window counts too: the relay can take less than its share, never more. The agent is `exhausted` once `donated` reaches `share` in either window, until that window resets. `used_tokens` counts tokens served through the relay.

**Consumer.** A pair of relay profiles (Codex and Claude Code) on some device. One relay key serves both.

```json
{ "id": "csm_81bd02", "name": "Desk PC", "created_at": 1793500000, "last_seen": 1793600000, "requests": 17 }
```

`last_seen` is `null` before the first request.

**Session.** One agent conversation, pinned to one donor so that the provider prompt cache keeps hitting. The key comes from Codex's session id or Claude Code's `X-Claude-Code-Session-Id`.

```json
{
  "key": "8c1e…",
  "consumer_id": "csm_81bd02",
  "donor_id": "dnr_3f2a9c",
  "provider": "codex",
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
  "reason": null
}
```

Phases arrive in this order:

1. `received`. The gateway accepted the consumer's request. `donor_id` and `route` are `null`.
2. `routed`. A donor was chosen. `route` is `pinned` (same donor as the last turn), `new` (first turn of the session), or `switched` (the pinned donor ran out, so the session moved).
3. `dispatched`. The donor picked the request up and is swapping in its own login.
4. `streaming`. The provider's first bytes reached the gateway. `first_byte_ms` is set.
5. `done` or `failed`. Token fields are set on `done`. `failed` sets `status` and a short `reason`.

A request can emit `routed` more than once if a donor ran out mid-flight before streaming started. Token fields are `null` until `done`.

## Dashboard endpoints

All need the admin cookie, except `/login`, `POST /api/login` and `/health`.

| Method and path | Result |
| --- | --- |
| `GET /` | Dashboard page. |
| `GET /present` | Presentation deck. |
| `GET /login` | Login page. |
| `GET /assets/<file>` | Static files from `gateway/web/`. |
| `POST /api/login` | Body `{"token": "..."}`. Sets the `relay_admin` cookie. 204 or 401. |
| `POST /api/logout` | Clears the cookie. 204. |
| `GET /api/state` | Snapshot, described below. |
| `GET /api/events` | Server-sent events, described below. |
| `POST /api/donors` | Body `{"name": "...", "shares": {"codex": {"5h": 20, "week": 10}, "claude": {"5h": 20, "week": 10}}}`. At least one agent; shares in percent, above 0 and at most 100. 201 `{donor, token, commands}`, or 409 `{"error": "pool_limit", "message": "..."}` when the pool is full. |
| `POST /api/donors/<id>/pause` and `/resume` | 200 `{donor}`. |
| `DELETE /api/donors/<id>` | 204. |
| `POST /api/consumers` | Body `{"name": "..."}`. 201 `{consumer, token, commands}`. |
| `DELETE /api/consumers/<id>` | 204. Revokes the profile's key. |

`token` is shown once and never returned again. `commands` is a list of shell lines to paste on the device, for example:

```json
["git clone <RELAY_REPO_URL> agent-relay && cd agent-relay",
 "python3 donor/donor.py enroll --gateway https://relay.example --token dnr_…",
 "python3 donor/donor.py"]
```

Every `POST` and `DELETE` must send `Content-Type: application/json`. The gateway rejects them otherwise, which blocks cross-site form posts.

### Snapshot

```json
{
  "gateway": { "name": "Agent Relay", "started_at": 1793500000, "max_donors": 1, "public_url": "https://relay.example",
               "providers": { "codex": "Codex", "claude": "Claude Code" } },
  "donors": [ "Donor" ],
  "consumers": [ "Consumer" ],
  "sessions": [ "Session, newest first, at most 20" ],
  "recent": [ "Request event with phase done or failed, newest first, at most 30" ],
  "totals": { "requests": 42, "failed": 1, "input_tokens": 512000, "cached_tokens": 431000, "output_tokens": 18000, "first_byte_ms_p50": 790 }
}
```

### Event stream

`GET /api/events` sends:

- `event: hello` with the snapshot, once on connect.
- `event: request` with a request event, on every phase change.
- `event: state` with the snapshot, after a request ends and whenever a donor changes state. At most every 500 ms.
- A `: ping` comment every 15 seconds.

## Relay endpoints

These carry agent traffic. They are not for browsers.

| Method and path | Caller | Auth |
| --- | --- | --- |
| `POST /v1/responses` | Consumer's Codex CLI | `Authorization: Bearer csm_…` |
| `POST /anthropic/v1/messages` (and `/count_tokens`), optionally `?beta=true` | Consumer's Claude Code (`ANTHROPIC_BASE_URL=<gateway>/anthropic`) | `Authorization: Bearer csm_…` or `x-api-key` |
| `GET /v1/whoami` | Consumer setup check | `Authorization: Bearer csm_…` |
| `GET /donor/poll` | Donor agent, long poll up to 25 s | `Authorization: Bearer dnr_…` |
| `POST /donor/result/<request id>` | Donor agent, streams the provider's response | `Authorization: Bearer dnr_…` |

### What a consumer can send

The gateway checks every consumer request before it is queued, and the provider only ever receives what was checked:

- **Model.** The Codex route accepts only OpenAI models (`gpt-…`, `o1…`, `codex-…`), the Claude Code route only Claude models (`claude-…`). Anything else, or no model, is a 400. The donor checks again.
- **Body.** Exactly one JSON object, with no duplicate keys at any depth and no `NaN` or `Infinity`. The gateway forwards its own re-encoding of the parsed object, never the consumer's bytes, so the provider cannot read a different model than the gateway did. Compressed bodies are a 415.
- **Endpoint.** Only the paths and query strings listed above. Anything else is a 404. The donor enforces the same list.
- **Headers.** Only an allowlist per agent reaches the donor (for example `anthropic-beta`, `session-id`), with printable ASCII values under 2 KB. Authorization, cookies and everything else are dropped.
- **Client.** Codex requests need a `codex_*` `originator` matching the `User-Agent`; Claude Code requests need a `claude-cli/` `User-Agent` and `x-app: cli`. Otherwise a 403. A key holder can copy these headers, so this keeps other tools out by default; the model and endpoint checks are what actually bind each route.

Refusals are logged as `request_refused` with the consumer id and the reason, never the body.

### Donor protocol

`/donor/poll` returns 204 when no work arrived, or 200 with `{"id", "provider", "path", "headers", "body_b64"}`. The donor sends `X-Donor-Logins: codex,claude` with each poll, listing the logins it can read; the gateway routes only those agents to it. The donor answers with a series of `POST /donor/result/<id>` requests, one per piece of the provider stream, in order on one connection. Every part sends `X-Result-Part` (0, 1, 2, …), `X-Upstream-Status`, and `X-Upstream-Meta` (JSON of the provider's rate-limit headers: `x-codex-*` or `anthropic-ratelimit-unified-*`). The gateway reads status and meta from part 0. Every part except the last sends `X-Result-More: 1`. A part with `X-Result-Abort: 1` means the provider stream broke. The gateway answers 204 to keep going, 410 when the consumer has gone, and 409 for a part out of order. Short parts are needed because proxies such as Cloudflare hold a streamed request body until it ends.
