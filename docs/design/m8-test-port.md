# M8: the Python test harness ported to Rust

The v1 black-box tests (`tests/e2e.py`, `tests/fanout.py`, `tests/fake_upstream.py`, `tests/ui_fixture.py`) are now in `deprecated/tests/` and are no longer run. Their Rust twins:

| Python | Rust |
| --- | --- |
| `tests/fake_upstream.py` | `tests/src/standin.rs` (`Upstream`), binary `stand-in`. Same behaviour, plus a 429 with `retry-after: 120` (Claude, `user_id` `relay_test:limit-retry`), a slow stream (Codex, `slow-stream`: five deltas 1.5 s apart), and the old 429 without `retry-after` and slow answer. |
| the scripted provider in `tests/fanout.py` | `tests/src/standin.rs` (`Fanout`), `stand-in --fanout` |
| `tests/e2e.py` | `tests/e2e.rs`, `cargo test -p relay-tests --test e2e` |
| `tests/fanout.py` | `tests/fanout.rs`, `cargo test -p relay-tests --test fanout` |
| `tests/ui_fixture.py` | `tests/src/bin/ui-fixture.rs`, `cargo run -p relay-tests --bin ui-fixture` (same flags, plus the `v2` block of the snapshot) |
| `tests/app_smoke.py` | Kept in Python as `app/smoke.py` (a dev script that drives a browser and the app over WebDriver), now on the Rust stand-in. Documented in `app/README.md`. |
| `tests/state_diff.py`, `tests/golden/record.py` | Not ported: they compared the Rust gateway with the Python one, which is retired. The golden JSON stays in `tests/golden/` and is replayed by `crates/policy/tests/golden.rs`. |
| `tests/test_routing.py` | Already ported in M1 (`crates/policy/tests/routing.rs`, all 94 cases). |

The Python tests ran in two client modes: the Python scripts (`donor.py`, `consumer.py`) or `--client rust` (the `relay` binary). The Rust tests cover the `--client rust` mode, against the Rust gateway. A check that only the Python-script mode made is dropped below, with its reason.

**Summary.** 148 distinct Python checks: 135 have a Rust twin and 13 are dropped, each with its reason below. `e2e.py` had 129: 120 ran in `--client rust` mode, of which 116 are kept (110 under the same name, 6 renamed or changed for v2) and 4 dropped (the two script downloads, the two checks of a v1 donor in a v2 pool); the other 9 ran only with the Python scripts and are dropped (setup keys, signatures, v1 donor keys). `fanout.py` had 19, all kept. Rust adds 7 new e2e checks. A run makes 122 e2e checks (some run per donor) and 36 fan-out checks (most run per agent and per thread); both pass.

## tests/e2e.py → tests/e2e.rs

Mode: **both** = ran in both client modes; **rust** = only with `--client rust`; **py** = only with the Python scripts.

### Gateway and dashboard

| Python check | Mode | Rust check |
| --- | --- | --- |
| gateway starts | both | same |
| admin login | both | same |
| dashboard events stream chunked | both | same |
| api refuses without cookie | both | same |
| logging out ends that session, not others | both | same |
| ten wrong admin tokens block that address, and only that one | both | same |
| dashboard redirects to login | both | same |
| scripts download without login | both | **Dropped:** `/get/donor.py` and `/get/consumer.py` are retired. Replaced by *the retired v1 routes answer 410 Gone*. |
| only the two scripts download | both | **Dropped:** there are no scripts to download. Covered by *the retired v1 routes answer 410 Gone*. |
| forms without JSON are refused | both | same, now against `POST /api/invites` |
| share outside 1-100% refused | both | same, against `POST /api/invites` |
| donor needs a known provider | both | same, against `POST /api/invites` |

### Joining

| Python check | Mode | Rust check |
| --- | --- | --- |
| donor invite created | rust | same |
| donor device joins with the invite | rust | same |
| the device key is private | rust | same |
| donor created | py | **Dropped:** `POST /api/donors` (v1 donor keys) is gone; checked by *the v1 donor and consumer forms are gone* (404). |
| second donor blocked by pool limit | both | **Changed:** it called `POST /api/donors`, which is gone; the pool limit is checked at join by *a sharing invite cannot join a full pool*. |
| a sharing invite cannot join a full pool | rust | same |
| consumer created | both | same (an invite with `uses`) |
| donor comes online | both | same |
| donor reports both logins | both | same |
| consumer profile created | both | same (`relay join`) |
| joining trades the invite for a device key | rust | same |
| an invite works on one device only | rust | same |
| the invite cannot send requests | rust | **Changed:** *the invite cannot send requests (the gateway has no request route but the device socket)*: the old route now answers 410 instead of 401. |
| the local proxy refuses a wrong local key | rust | same |
| an unknown device is refused | both | same (a forged `device.json`; `relay status --json` reports it refused) |
| a wrong device key is refused | rust | same |
| setup trades the key for a device secret | py | **Dropped:** setup keys are retired; the v2 twin is *joining trades the invite for a device key*. |
| setup key works on one device only | py | **Dropped:** v2 twin *an invite works on one device only*. |
| the setup key cannot send requests | py | **Dropped:** v2 twin *the invite cannot send requests*. |
| a wrong device secret is refused | py | **Dropped:** no device secrets; v2 twin *a wrong device key is refused*. |
| an old signature is refused | py | **Dropped:** no per-request signatures. The socket handshake's clock window is tested by `hello_clock_skew_of_300_seconds_is_the_limit` (`crates/protocol`) and `the_handshake_refuses_strangers` (`gateway/tests/v2.rs`). |
| a replayed request is refused | py | **Dropped:** no per-request signatures; each socket signs a fresh challenge (`hello_with_a_bad_signature_is_refused`, `crates/protocol`). |
| a changed body breaks the signature | py | **Dropped:** no body signature; TLS protects the socket (C2 in `docs/SECURITY.md`). |

### Requests through the relay

| Python check | Mode | Rust check |
| --- | --- | --- |
| real Codex CLI answers through the relay | both | same |
| real Claude Code CLI answers through the relay | both | same |
| Codex provider saw the donor login | both | same |
| Claude provider saw the donor login | both | same |
| Claude requests carry the OAuth beta | both | same |
| Claude path and query preserved | both | same |
| relay keys, device secret and personal keys never reach the provider | both | **Renamed:** *relay keys, device key and personal keys never reach the provider* (the device key's text is among the secrets looked for) |
| relay signatures stay at the gateway | both | **Renamed:** *relay headers stay at the gateway* (no `x-relay-*` header reaches a provider) |
| consumer's own ~/.codex and ~/.claude untouched | both | same |
| relay profiles are separate | both | same |
| streamed answer reaches consumer | both | same |
| session is pinned across turns | both | same |
| cached tokens are counted | both | same |
| Codex quota comes from provider headers | both | same |
| recent activity recorded | both | same |

### Refusals and caps

All 19 ran in both modes and keep their names. In Rust they go through the app's local proxy and socket instead of signed HTTP.

| Python check | Rust check |
| --- | --- |
| Codex route refuses Claude models | same |
| Claude Code route refuses OpenAI models | same |
| Codex route refuses a request with no model | same |
| duplicate model keys are refused | same |
| non-finite numbers are refused | same |
| compressed bodies are refused | same |
| other Anthropic endpoints and query strings are refused | same |
| Codex route refuses a client that is not Codex | same |
| Claude route refuses a client that is not Claude Code | same |
| fields the agent never sends are refused | same |
| Codex must stream | same |
| provider-hosted code execution is refused | same |
| Codex hosted tools outside search are refused | same |
| extra metadata is refused | same |
| refused requests never reach a provider | same |
| the gateway caps output tokens and effort | same |
| the gateway caps Codex effort, drops priority tier, turns storage off | same |
| a Claude image reaches the provider unchanged | same |
| a Codex image reaches the provider unchanged | same |

### Claude Code, limits, budgets and removal

| Python check | Mode | Rust check |
| --- | --- | --- |
| Claude stream reaches consumer | both | same |
| Claude session is pinned across turns | both | same |
| Claude usage counts cache reads | both | same |
| Claude quota comes from unified rate-limit headers | both | same |
| provider limit returns 429 to consumer | both | same |
| only the limited agent is marked exhausted | both | same |
| exhausted agent refuses new work | both | same |
| other agent keeps serving | both | same |
| Claude limit returns an Anthropic-style 429 | both | same |
| donor exhausted when every agent is limited | both | same |
| resume clears the limit | both | same |
| 5-hour share stops routing | both | same |
| no secrets in the snapshot | both | same |
| gateway stores only key hashes | both | same |
| dashboard shows the bound device, usage and flags | both | same |
| an hourly budget stops the consumer | both | same |
| limits are validated | both | same |
| raised budget lets it through | both | same |
| resetting the device revokes its secret | both | **Changed:** `POST /api/consumers/<id>/reset` is gone; *removing the consumer revokes its device* (`DELETE /api/consumers/<id>`, the app is refused afterwards). |
| a reset v2 device is removed | rust | **Changed:** *a removed device with no other role is removed*. |
| bypass attempts are flagged | both | same (the v1-only kinds `reused_key`, `bad_signature`, `stale`, `replay` were already left out in rust mode) |
| removing a donor removes its device and closes its socket | rust | same |
| removing a donor revokes its key | py | **Dropped:** v1 donor keys are gone; v2 twin *removing a donor removes its device and closes its socket*. |
| gateway log has no keys | both | same |

### Apps that start the CLI (`relay serve`)

| Python check | Mode | Rust check |
| --- | --- | --- |
| serve keeps its local key in the private settings file | both | same |
| serve refuses a wrong local key | both | same |
| serve points a Codex home at its port | both | same |
| Claude Code started by an app answers through serve | both | same |
| Codex app-server named in RELAY_CODEX_CLIENTS answers through serve | both | same |
| a Codex app not named in RELAY_CODEX_CLIENTS is refused | both | same |
| serve keeps the same key after a restart | both | same |

### The second pool (failover, full donors)

| Python check | Mode | Rust check |
| --- | --- | --- |
| second gateway starts | both | same |
| pool donor {name} joins with an invite | rust | same (for Good and Stale) |
| both pool donors come online | both | same |
| donors report their slots | both | same |
| a rejected donor login fails over and the consumer gets a 200 | both | same |
| the rejected login shows as login_rejected | both | same |
| a rejected login gets no more requests | both | same |
| a full donor is not marked offline and the waiting request is served | both | same |
| a rejected donor comes back once its login changes | both | same |
| the pool gateway log has no logins | both | same |
| a v1 donor joins the pool of v2 donors | rust | **Dropped:** no v1 donors can join (their routes answer 410). |
| a v1 and a v2 consumer are both served by the v1 donor | rust | **Dropped:** same reason. The pool's requests now come from a v2 consumer device (*the pool's consumer device joins*). |

### The owner page

All eight ran in both modes and keep their names: *the owner page is served on the device*, *the owner page API needs the key from the page's link*, *the owner page refuses other host names*, *pausing on the device reaches the gateway at once*, *a paused donor gets no requests and another serves them*, *the owner's lower limit becomes the donor's share*, *the owner cannot raise a share past the admin's*, *the owner page shows the gateway's view and recent requests*.

### People (an invite per computer)

These ran in rust mode, after the v1 donor of the mixed pool had joined. They now run with only the v2 donors Good and Stale in the pool; all nine keep their names: *the invite page is served without a login*, *the invite page learns who the invite is for*, *the person's sharing computer joins*, *it comes online as a donor*, *the person's other computer joins*, *a used invite shows as used on the invite page*, *the person's requests are served by another donor, never their own*, *the People view has both computers and the person's usage*, *the models seen are listed per agent*.

### New in Rust

| Rust check | What it adds |
| --- | --- |
| the retired v1 routes answer 410 Gone | `GET`/`POST` on `/v1/enroll`, `/v1/whoami`, `/v1/responses`, `/anthropic/…`, `/donor/poll`, `/donor/heartbeat`, `/donor/result/…`, `/get/donor.py`, `/get/consumer.py` all answer 410 pointing at `/get/app`. |
| the v1 donor and consumer forms are gone | `POST /api/donors`, `POST /api/consumers` and `/api/consumers/<id>/reset` answer 404. |
| a limit without retry-after benches the agent for a minute | The stand-in's 429 without `retry-after`: the bench saved in `state.json` ends 55–70 s later. |
| resume clears the bench | The admin's Resume clears it (and the strikes). |
| a limit with retry-after benches the agent that long | The stand-in's 429 with `retry-after: 120`: the bench ends 115–130 s later. |
| a slow answer streams: its first event arrives long before its end | The slow stream: the CLI-facing proxy passes the first delta about 6 s before the last. |
| the pool's consumer device joins | The second pool's consumer is a v2 device. |

## tests/fanout.py → tests/fanout.rs

All 19 checks keep their names. Every device is the `relay` binary, as in `fanout.py --client rust`.

| Python check | Rust check |
| --- | --- |
| gateway starts | same |
| donor {name} joins with an invite | same (four donors) |
| the pool takes RELAY_MAX_DONORS donors and no more | same: a fifth sharing invite fails at join with "as many sharing devices" |
| every donor comes online | same |
| consumer {name} set up | same (two consumers) |
| {name}: real {agent} CLI finishes a thread with {FANOUT} sub-agents | same (four runs in parallel) |
| {agent}: requests carry only {agent} logins | same |
| {agent}: requests reach only donors that share {agent} | same |
| {agent}: requests go only to its own provider path and models | same |
| {agent}: all {2 * FANOUT} sub-agents ran, each with two turns or more | same |
| {agent}: every sub-agent and main thread stays on one donor | same |
| {agent}: sessions spread over every donor sharing {agent}, none with more than half | same |
| {agent}: the sub-agents of thread {id} use more than one donor | same |
| {agent}: sub-agents can run on another {agent} model | same |
| a Codex sub-agent cannot ask for a Claude model | same |
| a Claude Code sub-agent cannot ask for an OpenAI model | same |
| a Codex client cannot use the Claude route, nor the other way round | same (through `relay serve`) |
| none of those reached a provider | same |
| no login in the gateway log | same |

## Cleaning up

Every Rust test removes its folders and stops its processes when it ends, passed or failed (`Scratch` and `Procs` in `tests/src/lib.rs`, dropped processes first). `RELAY_KEEP_TMP=1` keeps the folders for a look.
