# Gateway API

The dashboard, the deck, the donor agent and the consumer profile all talk to one gateway process. This file is the contract between them.

## Objects

**Donor.** A device that holds a signed-in Codex login and serves requests with it.

```json
{
  "id": "dnr_3f2a9c",
  "name": "Studio MacBook",
  "state": "ready",
  "donation": {
    "5h": {"share": 20, "donated": 3.5, "base": 8.0},
    "week": {"share": 10, "donated": 1.2, "base": 29.8}
  },
  "used_tokens": 184220,
  "quota": {
    "primary_pct": 12.0,
    "secondary_pct": 31.0,
    "primary_reset_at": 1793612400,
    "secondary_reset_at": 1794000000
  },
  "last_seen": 1793600000.12,
  "active_jobs": 0,
  "requests": 42
}
```

`state` is one of `ready`, `busy`, `exhausted`, `paused`, `offline`. `quota` is `null` until the donor has served a request that returned provider rate-limit headers. Percentages are 0 to 100.

`donation` has one entry per Codex usage window. `share` is the percent of that window's limit the relay may use. `base` is the account's usage when the relay first used the window, or `null` before then. `donated` is how far usage has risen since. The provider reports usage for the whole account, so the owner's own Codex use in the same window counts too: the relay can take less than its share, never more. The donor is `exhausted` once `donated` reaches `share` in either window, until that window resets. `used_tokens` counts tokens served through the relay.

**Consumer.** A Codex profile on some device that sends requests to the gateway.

```json
{ "id": "csm_81bd02", "name": "Desk PC", "created_at": 1793500000, "last_seen": 1793600000, "requests": 17 }
```

`last_seen` is `null` before the first request.

**Session.** One Codex conversation, pinned to one donor so that the provider prompt cache keeps hitting.

```json
{
  "key": "8c1e…",
  "consumer_id": "csm_81bd02",
  "donor_id": "dnr_3f2a9c",
  "turns": 6,
  "input_tokens": 91233,
  "cached_tokens": 80112,
  "output_tokens": 2210,
  "last_at": 1793600000
}
```

`key` is an 8-character prefix of a hash, not the raw Codex session id.

**Request event.** One phase change of one request as it moves through the relay.

```json
{
  "id": "req_5b0e1d",
  "phase": "done",
  "at": 1793600000.5,
  "consumer_id": "csm_81bd02",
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
| `POST /api/donors` | Body `{"name": "...", "share_5h": 20, "share_week": 10}`, shares in percent, above 0 and at most 100. 201 `{donor, token, commands}`, or 409 `{"error": "pool_limit", "message": "..."}` when the pool is full. |
| `POST /api/donors/<id>/pause` and `/resume` | 200 `{donor}`. |
| `DELETE /api/donors/<id>` | 204. |
| `POST /api/consumers` | Body `{"name": "..."}`. 201 `{consumer, token, commands}`. |
| `DELETE /api/consumers/<id>` | 204. Revokes the profile's key. |

`token` is shown once and never returned again. `commands` is a list of shell lines to paste on the device, for example:

```json
["git clone <RELAY_REPO_URL> codex-relay && cd codex-relay",
 "python3 donor/donor.py enroll --gateway https://relay.example --token dnr_…",
 "python3 donor/donor.py"]
```

Every `POST` and `DELETE` must send `Content-Type: application/json`. The gateway rejects them otherwise, which blocks cross-site form posts.

### Snapshot

```json
{
  "gateway": { "name": "Codex Relay", "started_at": 1793500000, "max_donors": 1, "public_url": "https://relay.example" },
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

These carry Codex traffic. They are not for browsers.

| Method and path | Caller | Auth |
| --- | --- | --- |
| `POST /v1/responses` | Consumer's Codex CLI | `Authorization: Bearer csm_…` |
| `GET /v1/whoami` | Consumer setup check | `Authorization: Bearer csm_…` |
| `GET /donor/poll` | Donor agent, long poll up to 25 s | `Authorization: Bearer dnr_…` |
| `POST /donor/result/<request id>` | Donor agent, streams the provider's response | `Authorization: Bearer dnr_…` |

`/donor/poll` returns 204 when no work arrived, or 200 with `{"id", "headers", "body_b64"}`. The donor answers with a series of `POST /donor/result/<id>` requests, one per piece of the provider stream, in order on one connection. Every part sends `X-Result-Part` (0, 1, 2, …), `X-Upstream-Status`, and `X-Upstream-Meta` (JSON of the provider's `x-codex-*` rate-limit headers). The gateway reads status and meta from part 0. Every part except the last sends `X-Result-More: 1`. A part with `X-Result-Abort: 1` means the provider stream broke. The gateway answers 204 to keep going, 410 when the consumer has gone, and 409 for a part out of order. Short parts are needed because proxies such as Cloudflare hold a streamed request body until it ends.
