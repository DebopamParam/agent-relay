# Architecture

How the parts fit together, and what happens to one request on its way from a consumer's CLI to the provider. [API.md](API.md) has the wire contract and [SECURITY.md](SECURITY.md) the threat model. This page is the picture.

## Circles

```mermaid
flowchart LR
  CLI[CLI or other app] --> P[Loopback proxy]
  P --> R[Local trust list and sticky routing]
  R <-->|Authenticated QUIC over direct UDP or an iroh relay| D[Friend's admission controller]
  D --> L[Selected local provider login]
  L --> U[Fixed provider endpoint]
```

Each app runs both sides in `app/core/src/circle/`. A circle is a collection of bilateral relationships. No node distributes a roster, forwards jobs, approves on somebody else's behalf or needs to remain online as leader. The one thing friends pass on is the circle's [signed admin documents](API.md#circle-admins): who founded it, up to three co-admins, and a welcome with recommended caps. Each app verifies them against the circle ID, and they grant nothing (`circle/admin.rs`). One app home can keep several circles and gateways, and `active.lock` lets one of them use its logins at a time. The desktop and web commands use the same engine, and terminal commands contact the running owner over authenticated loopback HTTP.

The consumer checks the request, hashes session and prefix marks locally, and ranks fresh offers with `policy::routing::peer_score`. It prefers a healthy session pin, then lower estimated work with prefix reuse and current load. Marks expire after five minutes. An explicit refusal for capacity, pause or a provider limit permits another approved recipient. A lost connection after the upload can mean the provider already started. The proxy ends that request without replaying it.

The donor independently rechecks the full request. A single locked ledger reserves friend and aggregate limits before dispatch, and gives a reservation back when the request certainly cost nothing. The existing `Donor` runs the provider call and scanner with a bounded response channel. QUIC stream cancellation drops that future. The local control stream carries no inference data. See [the protocol](API.md#circle-protocol-v1) and [the trust boundary](SECURITY.md#circles).

Run `cargo test --locked -p relay-core --lib circle::tests::ten_peers -- --nocapture` for ten concurrent endpoints, local provider stand-ins and real streaming. `circle::tests::reliability` covers restarts, failed requests and damaged files, and `circle::tests::governance` the admin documents. The test disables relay services and binds UDP to loopback.

## Gateway components

Every computer runs the same Agent Relay app: the desktop app (`app/src-tauri`, `app/ui`), or `relay` (`app/core`) in a terminal. What it does there, use the pool, share its logins, or both, is the role the admin gave it in the invite.

```mermaid
flowchart LR
  subgraph C["Using computer · Agent Relay app"]
    CLI["codex / claude CLI<br/>relay profile in the app's home"]
    P["local proxy<br/>127.0.0.1"]
    CLI -- "local key" --> P
  end
  subgraph G["Gateway (VPS) · relay-gateway"]
    WS["/v2/ws<br/>device handshake"]
    POL["policy<br/>allowlist, caps, re-encode, budgets"]
    R["router<br/>sticky, fair load, shares"]
    Q[("job queue")]
    DASH["dashboard<br/>/api/state, /api/events"]
    WS --> POL --> R --> Q
  end
  DB[("PostgreSQL 17 · db container<br/>state (compose network only)")]
  G -. "one transaction per save" .-> DB
  subgraph D["Sharing computer · Agent Relay app"]
    W["N slots<br/>(--slots)"]
    L[("~/.codex/auth.json<br/>~/.claude/.credentials.json")]
    W -. "read per request" .-> L
  end
  PR["OpenAI / Anthropic"]

  P -- "one WebSocket over TLS" --> WS
  Q -- "job frames over its WebSocket" --> W
  W -- "the owner's own login" --> PR
  W -- "res_head, body frames, res_end" --> G
```

| Part | Holds | Never holds |
| --- | --- | --- |
| Using computer | its device key (`device.key`, mode 600), the local proxy key (`local.json`), its relay CLI profiles | any provider login of the pool |
| Gateway | device public keys, invite hashes, budgets, routing state (in `state.json`, or in its PostgreSQL `db` container in the compose stacks); in memory only, the access tokens of Gateway-direct logins | any provider login file or refresh token, any private key, prompt bodies on disk, any access token on disk |
| Sharing computer | its provider logins (read in place), its device key | anything about the consumer except the request itself |

Every computer only makes **outbound** connections. The sharing app holds a socket open to the gateway, so it works behind NAT with no open port. One app process can share and use over the same socket.

## Joining

```mermaid
sequenceDiagram
  autonumber
  actor Admin
  participant G as Gateway
  actor Person
  participant A as Agent Relay app
  Admin->>G: Add person: name, computer, shares and/or budget
  G-->>Admin: invite link https://relay.example/join#inv_… (only its hash is stored)
  Admin->>Person: sends the link
  Person->>G: opens /join (the token stays in the # fragment)
  G-->>Person: who it is for, what it allows, the app download
  Person->>A: Open in Agent Relay (relay://join/…)
  A->>A: make an Ed25519 key on the device
  A->>G: POST /v2/join invite, public key, proof signed by the key
  G-->>A: device id, person, roles
  Note over G,A: the invite is now spent. The private key never leaves the device.
  A->>G: GET /v2/ws: challenge, hello signed by the key, welcome
```

## One request, hop by hop

```mermaid
sequenceDiagram
  autonumber
  participant CLI as CLI (using computer)
  participant P as App's local proxy
  participant G as Gateway
  participant D as Sharing app
  participant AI as Provider

  CLI->>P: POST /v1/responses or /anthropic/v1/messages<br/>Authorization: local key
  P->>P: check local key, drop it and hop-by-hop headers, make req_ id
  P->>G: req (id, provider, path, headers, rid) + body frames, on the socket
  G->>G: client check, path allowlist, model family check
  G->>G: parse strictly, field allowlist, caps, re-encode body
  G->>G: budget + parallel slot, then route to a donor or queue
  G-->>D: job (gateway's id, rid, allowlisted headers) + re-encoded body frames
  D->>D: re-check path, fields, model family<br/>read login from disk, build headers
  D->>AI: POST with the owner's login
  AI-->>D: SSE stream + rate-limit headers
  D->>G: res_head (status, quota headers)
  loop each chunk
    D->>G: body frame (acked per 1 MiB window)
    G-->>P: body frame
    P-->>CLI: chunk
  end
  D->>G: res_end (usage)
  G->>G: read usage and quota<br/>update budgets and routing
```

## Is it just swapping the credential?

The swap is the core, but the request is **rebuilt** at the gateway and checked again at the sharing app. Nothing the consumer sends reaches the provider unless it is on a list. Here is what the stand-in provider in the tests records for one Claude Code request:

```mermaid
flowchart LR
  subgraph A["CLI → local proxy"]
    a1["Authorization: Bearer local key"]
    a2["user-agent, anthropic-*, x-app,<br/>x-claude-code-session-id, accept"]
    a3["any other header"]
    a4["JSON body as the CLI wrote it"]
  end
  subgraph B["proxy → gateway (socket)"]
    b1["(dropped)"]
    b2["passed, at most 32"]
    b3["passed"]
    b4["same bytes, as frames"]
  end
  subgraph Cc["gateway → sharing app"]
    c2["only the 6 allowlisted headers"]
    c3["(dropped)"]
    c4["parsed, checked, capped,<br/>re-encoded: new bytes"]
  end
  subgraph Dd["sharing app → provider"]
    d0[("owner's login file<br/>read per request")]
    d1["Authorization: Bearer owner's OAuth token"]
    d2["same 6 headers<br/>anthropic-beta + oauth-2025-04-20"]
    d4["gateway's bytes, unchanged"]
    d6["Content-Type: application/json"]
  end
  a1 --> b1
  a2 --> b2 --> c2 --> d2
  a3 --> b3 --> c3
  a4 --> b4 --> c4 --> d4
  d0 -.-> d1
```

What each hop changes:

| Hop | Changes |
| --- | --- |
| Local proxy | Removes the local key, `Host`, `Content-Length`, `Accept-Encoding` and other hop-by-hop headers. Makes the request id. Body untouched. |
| Gateway | The socket's handshake already proved the device. **Rebuilds**: header allowlist per provider (`crates/policy/src/spec.rs`), body field allowlist, duplicate JSON keys refused, effort and Claude `max_tokens` capped if the operator set `RELAY_MAX_EFFORT` or `RELAY_MAX_OUTPUT_TOKENS` (no caps by default), Codex `store` forced to `false` and `service_tier` dropped, hosted tools other than search refused. Re-encodes the body so the provider gets exactly what was checked. Adds `X-Relay-Adjusted` to the response if it changed anything. |
| Sharing app | Checks path, fields and model family again with the same policy crate (it trusts the gateway no more than it must). Keeps only its own header allowlist. Adds its login: **Codex** `Authorization: Bearer <access_token>` + `ChatGPT-Account-ID`. **Claude** `Authorization: Bearer <OAuth accessToken>` and appends `oauth-2025-04-20` to `anthropic-beta`, which is what lets the API take a subscription token. Sends to the fixed upstream (`chatgpt.com/backend-api/codex` or `api.anthropic.com`). |
| Way back | The sharing app passes the status, the stream and only the quota headers (`x-codex-*`, `anthropic-ratelimit-unified-*`, and `retry-after` for all providers). On an error it scrubs every string of its login from the body first. The gateway reads token usage from the stream and the usage percents from the headers. A missing SSE terminal event or an in-band error aborts the answer without replay. |

What the provider sees, then: the owner's account, coming from the sharing computer's IP (the gateway's for a Gateway-direct login, below), with the consumer's real CLI `user-agent` and session ids, so prompt caching works per session. It never sees the local key, the device key or the consumer's IP.

The app reads the login file on every request, so when the owner's own CLI refreshes a token it picks it up. When a login is about to expire, it runs the agent's own CLI on it to renew it in place, never on a copy. A provider 401 makes it stop offering that login until the file changes.

### Why one socket carries everything

The sharing computer can't receive a connection, so it dials out and keeps one WebSocket open; the gateway sends jobs down it and the answer streams back up as frames, each request with its own 1 MiB window so one slow reader holds up only itself. The same socket carries the app's own requests when it also uses the pool, its `status` every 5 seconds, and the gateway's pings every 10, so proxies such as Cloudflare never see it quiet.

## Where a request goes

```mermaid
flowchart TD
  S["request with session key<br/>consumer + agent + session id + sub-agent id"] --> PIN{"session pinned to a donor<br/>that is still eligible?"}
  PIN -- "yes, warm" --> SLOT{"free slot there?"}
  SLOT -- yes --> GO1["pinned: same donor, cache hits"]
  SLOT -- "no, wait up to 30 s" --> MOVE["move to a free donor"]
  PIN -- "no, or idle more than 5 min" --> E["eligible donors:<br/>share this agent · online · signed in<br/>share left · owner below 90% ceiling<br/>not a computer of the same person"]
  E -- none --> F429["429 no capacity"]
  E --> FREE{"any with a free slot?"}
  FREE -- no --> QUEUE["wait in queue, oldest first<br/>up to RELAY_QUEUE_SECONDS"]
  FREE -- yes --> SCORE["pick lowest<br/>(recent load + this request's cost) / share left"]
  SCORE --> GO2["new / switched / rebalanced"]
  GO1 & GO2 & MOVE --> FAULT{"donor fails before first byte?<br/>limit · 401 · unreachable · socket drops"}
  FAULT -- yes --> E
  FAULT -- no --> STREAM["stream to consumer"]
```

A device can offer multiple logins to one provider over its authenticated sharing socket.
The default logins keep the original donor ID. Each extra login has its own donor record
and can take jobs for its own provider only. The router pins a session to the donor record
that served it and benches that record if its provider limits it. Consumer exclusion uses
the original device donor ID, so it covers every account on that device.

A provider limit benches that agent on that donor only until the window that is full resets: a 5-hour limit does not wait for the weekly reset. Without a full window, the relay uses a numeric `retry-after`, a bounded Codex quota reset hint, or a short, doubling wait, in that order. The bench is saved at once, so a gateway restart keeps it.

The router uses the owner's chosen share or 70% if unset, capped by the admin's maximum. The owner sets theirs in the app (or on the page `relay share` serves), and the app sends it with every `status`:

```mermaid
flowchart LR
  OWN["owner: app window, or<br/>127.0.0.1:47900 page"] -- "pause, lower limits" --> DN2["sharing app<br/>owner.json"]
  DN2 -- "status: owner settings, every 5 s and on change" --> GW3["gateway<br/>share = min(admin, owner)"]
  ADM["admin dashboard"] -- "shares, the hard cap" --> GW3
  GW3 -- "donor_view: shares, use, state" --> DN2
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
    DN["sharing app: second check,<br/>holds the login"]
  end
  CLI2 -- "device proven at the handshake,<br/>content distrusted" --> GW
  GW -- "jobs only to a device with the sharing role" --> DN
```

A consumer can change its client however it likes. All it can send is a request the gateway then reduces to the allowlist, under its budget. The `user-agent` check (`client_allowed`) only keeps honest tools out. The model, path and field checks are what bind a route.

### Gateway-direct logins (optional)

A donor may opt a single login into Gateway-direct on a gateway whose operator enabled it
for that provider. The app then sends only that login's short-lived access token to the
gateway (`hosted_token`, after a single-use challenge); the refresh token stays on the
donor's computer. The gateway keeps the token in memory (`gateway/src/hosted.rs`) and calls
the fixed provider host itself through the shared client in `crates/upstream`, so jobs for
that login never go over the donor's socket.

```mermaid
flowchart LR
  C["consumer"] --> GW["gateway: same policy,<br/>routing and budgets"]
  GW -- "job (Local machine)" --> DN["donor's app<br/>holds the whole login"]
  DN --> P["provider"]
  GW -- "HTTPS with the hosted access token<br/>(Gateway-direct)" --> P
  DN -. "access token only, renewed<br/>while online (hosted_refresh)" .-> GW
```

Routing, owner shares, admin caps, the weekly stop, benches and budgets stay one pipeline:
a hosted login is a donor whose availability comes from its lease (until the token expires
or the offline window ends) instead of its socket, and whose quota comes from the gateway's
own readings. The donor can pause, change shares or Stop & wipe from the app or a private
`/owner#hown_…` link while the computer sleeps. The trade-off: the donor's computer no longer
sees prompts or can fake answers for that login, but the gateway now holds a usable access
token and all hosted calls leave from its address (`docs/SECURITY.md`, 2026-12-17).

## Using the relay as an account in another app

Apps such as T3 Code or herdr don't call `relay codex` or `relay claude`. They start the CLI themselves (Claude through the Agent SDK, Codex as `codex app-server`) with a home folder and environment variables per account. `relay serve` (or the desktop app) keeps the local proxy running on a fixed port so such an account can point at it:

```mermaid
flowchart LR
  subgraph APP["T3 Code / herdr"]
    A1["Claude (personal)<br/>home ~/.claude"]
    A2["Codex (work)<br/>home ~/.codex-work"]
    A3["Claude (relay)<br/>home ~/.config/agent-relay/claude<br/>+ env"]
    A4["Codex (relay)<br/>home ~/.config/agent-relay/codex-serve<br/>+ env"]
  end
  SP["relay serve<br/>127.0.0.1:47800, key from local.json"]
  A3 --> SP
  A4 --> SP
  SP -- "the app's socket" --> GW2["gateway<br/>RELAY_CODEX_CLIENTS=T3 Code"]
```

| Account | Home | Environment |
| --- | --- | --- |
| Claude (relay) | `~/.config/agent-relay/claude` | `ANTHROPIC_BASE_URL=http://127.0.0.1:47800/anthropic`, `ANTHROPIC_AUTH_TOKEN=<local key>`, `ANTHROPIC_API_KEY=` (empty), `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` |
| Codex (relay) | `~/.config/agent-relay/codex-serve`, whose `base_url` points at the fixed port | `AGENT_RELAY_KEY=<local key>` |

`relay serve` prints both rows with the real key (the app's home is `$RELAY_APP_HOME` when set). Two details make Codex work:

- `codex app-server` sends the app's own name as its client name (`originator`). T3 Code sends `T3 Code`. The gateway refuses names other than `codex_*` / `codex-*` unless the operator lists them in `RELAY_CODEX_CLIENTS`.
- The proxy accepts only requests with its local key. The key lives in `local.json` (mode 600), next to the device key, so it opens nothing that folder did not already open. See A9 in [SECURITY.md](SECURITY.md).

Everything after the proxy is the same path as above: allowlists, caps, budgets, routing.

Setting this up differs from app to app, so a coding agent can do it. `relay account --json` gives the rows above as data (with the proxy's state and how to start it), the `agent-relay-account` skill (`skills/agent-relay-account/`, built into the app, which keeps a current copy in its own folder) says where each app keeps its accounts, and `relay account check` proves the result without spending tokens: it walks the join, the proxy and the key, then asks the gateway with `x-relay-check: client` whether it accepts each agent's client name. The app's **Other apps** tab shows the prompt to give the agent (it names the skill's path), the same rows, and the check.
