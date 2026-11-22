# Architecture

How the four parts fit together, and what happens to one request on its way from a consumer's CLI to the provider. [API.md](API.md) has the wire contract and [SECURITY.md](SECURITY.md) the threat model. This page is the picture.

## The parts

```mermaid
flowchart LR
  subgraph C["Consumer device"]
    CLI["codex / claude CLI<br/>own profile in ~/.agent-relay"]
    P["signing proxy<br/>127.0.0.1, inside consumer.py"]
    CLI -- "local key" --> P
  end
  subgraph G["Gateway (VPS) · gateway/server.py"]
    V["verify signature<br/>budgets"]
    POL["policy<br/>allowlist, caps, re-encode"]
    R["router<br/>sticky, fair load, shares"]
    Q[("job queue")]
    DASH["dashboard<br/>/api/state, /api/events"]
    V --> POL --> R --> Q
  end
  subgraph D["Donor device · donor.py"]
    W["N worker threads<br/>(--concurrency)"]
    L[("~/.codex/auth.json<br/>~/.claude/.credentials.json")]
    W -. "read per request" .-> L
  end
  PR["OpenAI / Anthropic"]

  P -- "HMAC-signed HTTPS" --> V
  W -- "long-poll GET /donor/poll" --> Q
  W -- "donor's own login" --> PR
  W -- "POST /donor/result parts" --> G
```

| Part | Holds | Never holds |
| --- | --- | --- |
| Consumer | device id + device secret (`relay.json`), its own CLI profiles | any provider login |
| Gateway | consumer device secrets, donor key hashes, budgets, routing state | any provider login, prompt bodies on disk |
| Donor | its provider logins (read-only), its donor key | anything about the consumer except the request itself |

Both devices only make **outbound** connections. The donor polls, so it works behind NAT with no open port.

## Enrollment

```mermaid
sequenceDiagram
  autonumber
  actor Admin
  participant G as Gateway
  participant D as Donor device
  participant C as Consumer device
  Admin->>G: POST /api/donors name, shares per agent
  G-->>Admin: dnr_ key (only its hash is stored)
  Admin->>D: copy commands
  D->>G: GET /get/donor.py, then enroll (saves gateway + dnr_ key)
  Admin->>G: POST /api/consumers name, budget
  G-->>Admin: csm_ setup key, works once
  Admin->>C: copy commands
  C->>G: POST /v1/enroll csm_ key
  G-->>C: device_id + device secret
  Note over G,C: setup key now spent. The secret never travels again.
```

## One request, hop by hop

```mermaid
sequenceDiagram
  autonumber
  participant CLI as CLI (consumer)
  participant P as Signing proxy
  participant G as Gateway
  participant D as Donor
  participant AI as Provider

  CLI->>P: POST /v1/responses or /anthropic/v1/messages<br/>Authorization: relay-local-xxx
  P->>P: check local key, drop it and hop-by-hop headers
  P->>G: same body + X-Relay-Device / Time / Nonce / Signature
  G->>G: verify HMAC(method, path, time, nonce, sha256 body)<br/>±5 min, nonce unused
  G->>G: client check, path allowlist, model family check
  G->>G: parse strictly, field allowlist, caps, re-encode body
  G->>G: budget + parallel slot, then route to a donor or queue
  D->>G: GET /donor/poll (long poll, 25 s)
  G-->>D: job id, provider, path, allowlisted headers, body (base64)
  D->>D: re-check path, fields, model family<br/>read login from disk, build headers
  D->>AI: POST with the donor's login
  AI-->>D: SSE stream + rate-limit headers
  loop each chunk
    D->>G: POST /donor/result/id  X-Result-Part n
    G-->>CLI: chunk (via proxy)
  end
  G->>G: read usage from the stream and quota from headers<br/>update budgets and routing
```

## Is it just swapping the credential?

The swap is the core, but the request is **rebuilt** at the gateway and again at the donor. Nothing the consumer sends reaches the provider unless it is on a list. Here is what the stand-in provider in the lab recorded for one Claude Code request:

```mermaid
flowchart LR
  subgraph A["CLI → proxy"]
    a1["Authorization: Bearer relay-local-…"]
    a2["user-agent, anthropic-*, x-app,<br/>x-claude-code-session-id, accept"]
    a3["any other header"]
    a4["JSON body as the CLI wrote it"]
  end
  subgraph B["proxy → gateway"]
    b1["(dropped)"]
    b2["passed"]
    b3["passed"]
    b4["same bytes"]
    b5["X-Relay-Device, -Time,<br/>-Nonce, -Signature"]
  end
  subgraph Cc["gateway → donor"]
    c2["only the 6 allowlisted headers"]
    c3["(dropped)"]
    c4["parsed, checked, capped,<br/>re-encoded: new bytes"]
    c5["(dropped: never leaves gateway)"]
  end
  subgraph Dd["donor → provider"]
    d0[("donor's login file<br/>read per request")]
    d1["Authorization: Bearer donor OAuth token"]
    d2["same 6 headers<br/>anthropic-beta + oauth-2025-04-20"]
    d4["gateway's bytes, unchanged"]
    d6["Content-Type: application/json"]
  end
  a1 --> b1
  a2 --> b2 --> c2 --> d2
  a3 --> b3 --> c3
  a4 --> b4 --> c4 --> d4
  b5 --> c5
  d0 -.-> d1
```

What each hop changes:

| Hop | Changes |
| --- | --- |
| Proxy | Removes the local key, `Host`, `Content-Length`, `Accept-Encoding` and other hop-by-hop headers. Adds the 4 signature headers. Body untouched. |
| Gateway | Checks the signature, then **rebuilds**: header allowlist per provider (`PROVIDERS[...]["headers"]`), body field allowlist, duplicate JSON keys refused, effort and Claude `max_tokens` capped if the operator set `RELAY_MAX_EFFORT` or `RELAY_MAX_OUTPUT_TOKENS` (no caps by default), Codex `store` forced to `false` and `service_tier` dropped, hosted tools other than search refused. Re-encodes the body so the provider gets exactly what was checked. Adds `X-Relay-Adjusted` to the response if it changed anything. |
| Donor | Checks path, fields and model family again (it trusts the gateway no more than it must). Keeps only its own header allowlist. Adds its login: **Codex** `Authorization: Bearer <access_token>` + `ChatGPT-Account-ID`. **Claude** `Authorization: Bearer <OAuth accessToken>` and appends `oauth-2025-04-20` to `anthropic-beta`, which is what lets the API take a subscription token. Sends to the fixed upstream (`chatgpt.com/backend-api/codex` or `api.anthropic.com`). |
| Way back | Donor passes the status, the stream and only the quota headers (`x-codex-*`, `anthropic-ratelimit-unified-*`, and Claude's `retry-after`). On an error it scrubs every string of its login from the body first. Gateway reads token usage from the stream and the usage percents from the headers. |

What the provider sees, then: the donor's account, coming from the donor's IP, with the consumer's real CLI `user-agent` and session ids, so prompt caching works per session. It never sees the relay key, the device secret or the consumer's IP.

The donor does not refresh logins. It reads the file on every request, so when the owner's own CLI refreshes a token the donor picks it up. A provider 401 makes the donor stop offering that login until the file changes.

### Why the answer flows back as many POSTs

The donor can't receive a connection, so the stream is inverted: the provider streams to the donor, and the donor sends each piece to the gateway as its own short `POST /donor/result/<id>` with `X-Result-Part: n`. Proxies such as Cloudflare hold a long streamed request body until it ends, so many small posts are what keep tokens arriving live.

## Where a request goes

```mermaid
flowchart TD
  S["request with session key<br/>consumer + agent + session id + sub-agent id"] --> PIN{"session pinned to a donor<br/>that is still eligible?"}
  PIN -- "yes, warm" --> SLOT{"free slot there?"}
  SLOT -- yes --> GO1["pinned: same donor, cache hits"]
  SLOT -- "no, wait up to 30 s" --> MOVE["move to a free donor"]
  PIN -- "no, or idle more than 5 min" --> E["eligible donors:<br/>share this agent · online · signed in<br/>share left · owner below 90% ceiling<br/>not the consumer's own donor"]
  E -- none --> F429["429 no capacity"]
  E --> FREE{"any with a free slot?"}
  FREE -- no --> QUEUE["wait in queue, oldest first<br/>up to RELAY_QUEUE_SECONDS"]
  FREE -- yes --> SCORE["pick lowest<br/>(recent load + this request's cost) / share left"]
  SCORE --> GO2["new / switched / rebalanced"]
  GO1 & GO2 & MOVE --> FAULT{"donor fails before first byte?<br/>limit · 401 · unreachable"}
  FAULT -- yes --> E
  FAULT -- no --> STREAM["stream to consumer"]
```

A provider limit benches that agent on that donor only until the window that is full resets: a 5-hour limit does not wait for the weekly reset. Without a full window, the provider's `retry-after` or a short, doubling wait decides.

The share the router reads is the lower of the admin's and the donor owner's. The owner sets theirs on a page the donor serves on its own device, and the donor sends it with every poll:

```mermaid
flowchart LR
  OWN["owner's page<br/>127.0.0.1:47900 on the donor device"] -- "pause, lower limits" --> DN2["donor.py<br/>owner.json"]
  DN2 -- "X-Donor-Owner on every poll" --> GW3["gateway<br/>share = min(admin, owner)"]
  ADM["admin dashboard"] -- "shares, the hard cap" --> GW3
  GW3 -- "heartbeat answer: shares, use, state" --> DN2
```

Sub-agents get their own session key, so a thread's sub-agents spread over the pool. A sub-agent that shares its parent's history counts that history as already cached on the parent's donor, so it leans there.

## Trust boundaries

```mermaid
flowchart LR
  subgraph U["untrusted: consumer's machine"]
    CLI2["CLI, proxy, any modified client"]
  end
  subgraph T["trusted: gateway"]
    GW["decides everything:<br/>who, what fields, how much, which donor"]
  end
  subgraph O["owner's machine"]
    DN["donor: second check,<br/>holds the login"]
  end
  CLI2 -- "signed, but content distrusted" --> GW
  GW -- "dnr_ key on every call" --> DN
```

A consumer can change its client however it likes. All it can send is a signed request the gateway then reduces to the allowlist, under its budget. The `user-agent` check (`client_allowed`) only keeps honest tools out. The model, path and field checks are what bind a route.

## Using the relay as an account in another app

Apps such as T3 Code or herdr don't call `consumer.py codex` or `consumer.py claude`. They start the CLI themselves (Claude through the Agent SDK, Codex as `codex app-server`) with a home folder and environment variables per account. `consumer.py serve` keeps the signing proxy running on a fixed port so such an account can point at it:

```mermaid
flowchart LR
  subgraph APP["T3 Code / herdr"]
    A1["Claude (deb)<br/>home ~/.claude-deb"]
    A2["Codex (work)<br/>home ~/.codex-work"]
    A3["Claude (relay)<br/>home ~/.agent-relay/claude<br/>+ env"]
    A4["Codex (relay)<br/>home ~/.agent-relay/codex-serve<br/>+ env"]
  end
  SP["consumer.py serve<br/>127.0.0.1:47800, local key from relay.json"]
  A3 --> SP
  A4 --> SP
  SP -- "signed" --> GW2["gateway<br/>RELAY_CODEX_CLIENTS=T3 Code"]
```

| Account | Home | Environment |
| --- | --- | --- |
| Claude (relay) | `~/.agent-relay/claude` | `ANTHROPIC_BASE_URL=http://127.0.0.1:47800/anthropic`, `ANTHROPIC_AUTH_TOKEN=<local key>`, `ANTHROPIC_API_KEY=` (empty), `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` |
| Codex (relay) | `~/.agent-relay/codex-serve`, whose `base_url` points at the fixed port | `AGENT_RELAY_KEY=<local key>` |

`serve` prints both rows with the real key. Two details make Codex work:

- `codex app-server` sends the app's own name as its client name (`originator`). T3 Code sends `T3 Code`. The gateway refuses names other than `codex_*` / `codex-*` unless the operator lists them in `RELAY_CODEX_CLIENTS`.
- The proxy accepts only requests with its local key. The key lives in `relay.json` (mode 600), next to the device secret, so it opens nothing that file did not already open. See A9 in [SECURITY.md](SECURITY.md).

Everything after the proxy is the same path as above: signature, allowlists, caps, budgets, routing.
