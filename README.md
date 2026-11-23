# Agent Relay

Use Codex or Claude Code on one device with the login of another. A gateway on a VPS sits in the middle and enforces the rules. The device that shares its login only relays requests; it never runs prompts or tools.

![Dashboard with live traffic: consumers and donors joined through the gateway, one donor selected so only the consumers it serves stay lit, with its shares, relations and activity beside the map](docs/images/dashboard.png)

> [!WARNING]
> This is a demo. Read [docs/SECURITY.md](docs/SECURITY.md) before going further.

## How it works

```
 Consumer device              VPS                         Donor device               Providers
┌──────────────────┐         ┌─────────────────┐         ┌────────────────┐         ┌───────────┐
│ codex / claude   │ signed  │ gateway         │  poll   │ donor agent    │  login  │ OpenAI    │
│ + signing proxy  │────────►│ policy, budgets │◄────────│ swaps in the   │────────►│           │
│ ~/.agent-relay   │◄────────│ sticky routing  │────────►│ device's login │◄────────│ Anthropic │
└──────────────────┘ stream  └─────────────────┘ stream  └────────────────┘ stream  └───────────┘
```

- **Logins stay home.** The donor dials out to the gateway, so it works behind NAT, and its logins never leave the device. The gateway never holds a provider credential.
- **Sessions stick.** The gateway keeps each agent session on the same donor, so the provider's prompt cache keeps hitting. A session moves when its donor uses up that agent's share or hits the provider's limit. A provider limit benches only until the full window resets: a 5-hour limit does not wait for the weekly reset. A session idle for longer than the cache lasts (5 minutes by default) has nothing left to lose, so it may also move, if its donor is at least a quarter more loaded than the least loaded one.
- **Load is shared fairly.** A session that needs a donor goes where the load is lowest for the share that donor still offers. Load is counted in tokens, not sessions, so one long thread weighs more than several small sub-agents, and a donor sharing 40% takes twice the work of one sharing 20%.
- **Shares per agent.** One donor can share Codex, Claude Code or both, each with its own slice of the 5-hour and weekly limits, for example 20% and 10%. Requests still running, and use the provider has not reported yet, count against the share at a deliberately low estimate of tokens per percent point, so many requests at once cannot overshoot it. A donor that runs nothing may always take one request, so a single large one can still pass the share a little.
- **The owner comes first.** No donor takes new work once its account's own total use, in either window, reaches 90% (`RELAY_ACCOUNT_CEILING`), whatever its share. The dashboard shows that agent, and a donor kept out only by it, as **At ceiling**.
- **Busy donors queue, they do not fail.** Each donor serves as many requests at once as it has slots (`--concurrency`, 2 by default). When every donor is full, requests wait for the next free slot, oldest first, up to `RELAY_QUEUE_SECONDS` (240 by default). A session waits for a slot on its own donor, where its cache is, for up to `RELAY_PIN_WAIT_SECONDS` (30) before it moves to a free one. A donor that switches off is noticed within about 15 seconds and its requests go elsewhere.
- **A broken donor login does not reach the consumer.** If the provider rejects a donor's login, or the donor cannot read it or reach the provider, the request goes to another donor and that donor is set aside until its login changes.
- **Separate profiles.** The consumer gets its own Codex and Claude Code profiles. Its personal `~/.codex` and `~/.claude` are not touched.
- **One provider per agent.** Codex takes only OpenAI models and Claude Code only Claude models. The gateway and the donor both refuse anything else.
- **The gateway trusts nothing the consumer's client sends:**
  - It accepts only the request fields the real agents send, and caps effort and output size.
  - It refuses provider-hosted tools other than search.
  - It holds each consumer to hourly, daily and parallel budgets.
  - Each consumer is bound to one device. The setup key works once, and every request is signed with a device secret that never travels.
  - The dashboard flags anything unusual.
- **Sub-agents fan out.** When a thread spawns sub-agents, each one is routed as a session of its own, so one thread's sub-agents spread over the pool and each still stays on its donor. A sub-agent that inherits its parent's history leans toward the parent's donor, where that history is already cached; set `RELAY_CACHE_AFFINITY=0` to spread regardless. A sub-agent can run on another model of the same provider, never on the other provider's.
- **One donor in the demo pool.** Set `RELAY_MAX_DONORS` on the gateway to take more. `tests/test_routing.py` and `tests/fanout.py` cover several.

Standard library Python 3.9+ only. No packages to install.

## Try it on one machine

```bash
git clone https://github.com/DebopamParam/agent-pooling.git && cd agent-pooling
RELAY_ADMIN_TOKEN=local-admin-token-123 python3 gateway/server.py   # http://127.0.0.1:8787
```

Sign in with the token, then follow steps 2 and 3 below with `--gateway http://127.0.0.1:8787`. To see the dashboard with simulated traffic and no real logins, run `python3 tests/ui_fixture.py` and open http://127.0.0.1:8765 (token `relay-dev`).

## Set up

You need a VPS with a subdomain pointed at it, one donor device signed in to Codex (with ChatGPT) and/or Claude Code (with a Claude account), and one consumer device with the CLIs installed (`npm install -g @openai/codex @anthropic-ai/claude-code`). The donor and consumer need only `python3` and `curl`; each downloads its one script from the gateway.

### 1. Gateway on the VPS

**v2:** the Rust gateway runs in Docker with Caddy, Bugsink (error reports) and VictoriaLogs (logs), all state in `/srv/agent-relay`, started and backed up by one script: `deploy/relay init`, `deploy/relay up`. See [deploy/README-v2.md](deploy/README-v2.md) for a fresh Ubuntu VM, DNS, Cloudflare's proxy, backup, restore and the memory budget. v1 devices work against it unchanged. The steps below set up the v1 Python gateway.

The gateway listens on 127.0.0.1:8787. Caddy, on the same server, serves it on your subdomain over HTTPS and gets the certificate by itself.

1. **DNS.** Add an `A` record (and `AAAA` for IPv6) for the subdomain, for example `relay.example.com`, pointing at the server. If the DNS is on Cloudflare, set it to "DNS only": Cloudflare's proxy ends long requests after 100 seconds.
2. **Gateway.**
   ```bash
   git clone https://github.com/DebopamParam/agent-pooling.git agent-relay && cd agent-relay
   sudo bash deploy/install-gateway.sh     # prints the admin token once
   ```
   In `/etc/agent-relay.env`, set `RELAY_PUBLIC_URL=https://relay.example.com`, then `sudo systemctl restart agent-relay`. The other settings are explained in the file.
3. **Caddy.** `sudo apt install caddy`, copy [deploy/Caddyfile](deploy/Caddyfile) to `/etc/caddy/Caddyfile` with your subdomain in it, and `sudo systemctl reload caddy`.
4. **Firewall.** Open only ports 22, 80 and 443, for example `sudo ufw allow 22,80,443/tcp && sudo ufw enable`. Port 8787 stays closed.
5. **Check.** `curl https://relay.example.com/health` answers `{"ok": true}`. Log in at `https://relay.example.com/login` with the admin token.

The dashboard and its API need an admin login. It lasts 12 hours, and logging out ends it. Ten wrong admin tokens or setup keys from one address block that address for 15 minutes. Relay endpoints need a device key. Another reverse proxy works too if it does not buffer response bodies; for nginx, set `proxy_buffering off`, `proxy_request_buffering off`, and `proxy_read_timeout 20m`. To try the relay without a domain, install `cloudflared` and run the installer with `AGENT_RELAY_TUNNEL=1` for a Cloudflare quick tunnel. Its URL changes whenever it restarts (`cat /run/agent-relay-url`), so devices must enroll again after that, and it holds streamed answers until they finish.

### 2. Donor device

In the dashboard, select **Add donor**, choose a name, pick which agents to share and how much of each one's 5-hour and weekly limits, and copy the commands it shows:

```bash
mkdir -p ~/agent-relay && cd ~/agent-relay
curl -fsSLO https://relay.example/get/donor.py
python3 donor.py enroll --gateway https://relay.example --token dnr_...
python3 donor.py
```

Keep the last command running. It reports which logins it found, and the gateway routes only those agents to it. It also prints a link to a page on the device, `http://127.0.0.1:47900/#<key>`, where the owner can pause an agent, or lower its 5-hour and weekly limits below the ones the admin set, and see recent requests. The gateway uses the lower of the two limits, so the admin's is the hard cap. Changes reach the gateway within a second. `--panel-port` moves the page, `--no-panel` turns it off. Add `--stop-at 60` to stop serving an agent once the account's weekly usage for it reaches 60%. `--concurrency 2` (the default) is how many requests the donor serves at once. If the provider rejects a login, the donor stops offering it and offers it again by itself once the login on the device changes, for example after you open Codex or Claude Code there.

- **Codex:** read from `$CODEX_HOME/auth.json`, or `~/.codex/auth.json`. If your login lives elsewhere, start the donor with `CODEX_HOME=<that folder>`. If Codex stores its login in the OS keychain, set `cli_auth_credentials_store = "file"` in `~/.codex/config.toml` and sign in again.
- **Claude Code:** read from `~/.claude/.credentials.json` (or `$CLAUDE_CONFIG_DIR/.credentials.json`), or on macOS from the keychain item `Claude Code-credentials` (macOS may ask once to allow access). The donor does not refresh the login. If it expires, open Claude Code on the donor once.

### 3. Consumer device

In the dashboard, select **Add consumer** and copy the commands:

```bash
mkdir -p ~/agent-relay && cd ~/agent-relay
curl -fsSLO https://relay.example/get/consumer.py
python3 consumer.py setup --gateway https://relay.example --token csm_...
python3 consumer.py codex      # or: python3 consumer.py claude
```

Setup binds the consumer to this device. The setup key works once, and stops working after 7 days if unused (`RELAY_SETUP_KEY_DAYS`). To move to another device, select the consumer in the dashboard, then the key icon, for a new setup key, which revokes the old device.

`codex` starts the normal Codex CLI with `CODEX_HOME=~/.agent-relay/codex`. `claude` starts Claude Code with `CLAUDE_CONFIG_DIR=~/.agent-relay/claude`. Either way the agent talks to a small proxy on 127.0.0.1 that signs each request for the gateway. Anything after the agent name goes to it, for example `python3 consumer.py claude -p "explain this repo"`. Plain `codex` and `claude` on the same device still use the device's own logins. `python3 consumer.py status` checks the profiles and shows the budget used. To remove them, delete `~/.agent-relay`.

#### Use the relay from another app

Apps such as T3 Code start Codex or Claude Code themselves, with an account made of a home folder and environment variables. Give them a relay account:

1. Keep the signing proxy running: `python3 consumer.py serve`. It listens on 127.0.0.1:47800 (`--port` to change) and prints the home folder and environment for each agent. The key it prints stays the same across restarts; `--new-key` replaces it.
2. Add an account in the app with the printed home and environment. Claude Code uses `~/.agent-relay/claude`; Codex uses `~/.agent-relay/codex-serve`, a copy of the relay profile that points at the fixed port.
3. For Codex, the gateway must accept the app's client name. Set it on the gateway, for example `RELAY_CODEX_CLIENTS=T3 Code`, and restart it. A refused app shows in the gateway log as `client_unknown` with the name it sent.

The account works while `serve` runs. Requests through it are signed and checked like any other from this device.

#### Donors who are also consumers

A person can share their machine's account and also use the pool, for example once their own account reaches its limit. The relay profiles live in `~/.agent-relay`, apart from the device's own logins, so the two never mix. When adding or editing that person's consumer, pick their machine under **Their own donor**: the gateway then never sends their requests to their own account.

## Demo runbook

1. The day before: open Codex and Claude Code once on the donor so their logins are fresh. Do one full request through the relay with each.
2. Before the meeting: start the donor agent, open the dashboard on the presenting screen, and check that the donor shows **Ready** with both agents.
3. Open `/present` for the deck. Arrow keys or space to move through it. The **Live** slide opens the dashboard.
4. On the consumer, run `python3 consumer.py claude` (or `codex`) and give it a small real task. Watch the request cross the diagram to Anthropic (or OpenAI).
5. Ask a follow-up in the same session. The dashboard shows it as **pinned** and the cache-hit rate goes up.
6. Select **Add donor** to show enrollment. The last step explains that this demo pool takes one donor account.
7. Open the **Consumers** tab to show the budget meters. Lower a limit with the sliders icon to show the gateway stopping a consumer, whatever its client sends.
8. If the donor is offline or out of quota, the consumer gets a clear "no capacity" message and the dashboard shows why.

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| Donor says a login is `missing` | The login is in a non-default folder. Start the donor with `CODEX_HOME=...` or `CLAUDE_CONFIG_DIR=...` pointing at it. |
| Codex answers, but every command or patch fails with `bwrap: loopback: Failed RTM_NEWADDR` | Codex's sandbox cannot start inside Docker or gVisor. The container is the isolation there, so run `python3 consumer.py codex --sandbox danger-full-access`, or give the container `--cap-add SYS_ADMIN --security-opt seccomp=unconfined`. Keep the sandbox on laptops. |
| `403 This route only serves the Codex client` | The CLI sent a client name the gateway does not know. The gateway log records it as `client_unknown`; add it to `RELAY_CODEX_CLIENTS` on the gateway and restart it. |
| `400` naming a field | A newer CLI sent a request field that is not on the allowlist. See "Rules" in [AGENTS.md](AGENTS.md). |
| `429 no capacity` | No donor is online with a share left for that agent, below the account ceiling and signed in. The dashboard shows why: **Share used** (share or provider limit), **At ceiling** (the owner's own use is near the limit), **Login rejected**, **Provider unreachable**, **Not signed in** or **Offline**. A consumer is never sent to the donor set as its own. If every donor is only busy, the request waits instead; a 429 after a long wait means the queue was full for `RELAY_QUEUE_SECONDS`. |
| A donor shows **Login rejected** | The provider refused its login. Open Codex or Claude Code once on the donor to refresh it; the donor offers it again within seconds. Older donor scripts are retried after 10 minutes. |
| Requests behind a Cloudflare tunnel fail with `524` while the pool is busy | Cloudflare ends a request with no response after 100 seconds. Set `RELAY_QUEUE_SECONDS` below 100, or serve the gateway on your own subdomain with Caddy. |
| Sub-agents fail with `429` and "requests running; that is its limit" | Each sub-agent is a parallel request. Raise the consumer's parallel limit (select the consumer in the dashboard, then the sliders icon) to at least the number of sub-agents plus one. Codex also caps its own threads; raise it with `-c agents.max_threads=16`. |
| All sub-agents land on one donor | The pool has one donor, or only one donor shares that agent. |
| Dashboard shows a donor offline that is running | Reload the page. Behind a quick tunnel the dashboard polls instead of streaming. |

## Develop

[AGENTS.md](AGENTS.md) has the code map, commands and the rules that hold the security model together.

```bash
python3 tests/e2e.py                    # real Codex and Claude Code CLIs through gateway and donor, against local stand-in providers
python3 -m unittest tests/test_routing.py
python3 tests/fanout.py                 # real CLIs spawning sub-agents through a pool of four donors
```

`e2e.py` runs every role as its own process with throwaway homes. It checks that each provider sees only the donor's login, that relay and personal keys never reach it, that the consumer's own `~/.codex` and `~/.claude` are unchanged, that each agent refuses the other provider's models, that sessions stay pinned, and that donation shares and provider limits stop routing per agent. A second pool of two donors checks that a rejected donor login fails over (the consumer gets a 200, never the 401) and comes back once the login changes, and that a donor whose only slot is busy stays online while the next request waits for it. It also checks every bypass a modified client could try: reused setup keys, bad, old or replayed signatures, changed bodies, extra fields, hosted tools, raised caps and budgets.

`fanout.py` runs two consumers, each with one Codex and one Claude Code thread that spawns six sub-agents, against four donors: one sharing only Codex, one only Claude Code, two sharing both. It checks that sub-agents spread over every donor, that each stays on one donor, that a sub-agent can use another model of its own provider, and that no request reaches the other provider or a donor that does not share its agent. It was checked with Codex 0.167.0 and Claude Code 2.1.322.

### Rust gateway (v2, in progress)

`relay-gateway` is a drop-in replacement for `gateway/server.py`, with the same routes, environment and `state.json`. The donor and consumer work against it unchanged. [gateway/PARITY.md](gateway/PARITY.md) lists where it differs on purpose.

```bash
cargo build --release -p relay-gateway
RELAY_ADMIN_TOKEN=... target/release/relay-gateway        # as python3 gateway/server.py
cargo test                                                # the crates and the gateway's own tests
RELAY_GATEWAY_BIN=$PWD/target/release/relay-gateway python3 tests/e2e.py      # same for tests/fanout.py
python3 tests/state_diff.py                               # same traffic against both gateways, /api/state compared
```

It reads a few extra variables: `RELAY_WEB`, the dashboard directory, which defaults to `gateway/web` of the checkout it was built from; `RELAY_RELEASES`, the folder of app releases it serves at `/get/app` (default `releases` in `RELAY_DATA`); `RELAY_SENTRY_DSN` (and `RELAY_SENTRY_ENVIRONMENT`), where scrubbed error reports go, Bugsink or Sentry; `RELAY_LOG_URL`, a VictoriaLogs JSON-lines address that gets every log line too; and `RELAY_TRUSTED_PROXIES`, reverse proxies whose `X-Real-IP` it believes. Behind Cloudflare it also keeps quiet streamed answers alive with `: keep-alive` SSE comments after 30 seconds without a byte.

Every relay request has an id, `req_…`, made by the app's proxy (or the gateway for v1 devices), returned as `X-Relay-Request-Id`, and logged as `rid` by the app, the gateway and the donor, so one search finds a request everywhere. On the dashboard, each computer under **People** has **Ask for logs**, which has the app upload its log (scrubbed, as a zip) for the admin; a person can send theirs with **Send logs** in the app or `relay send-logs`.

```bash
tests/compose_drill.sh      # the compose stack end to end on this machine: join, request, Bugsink, VictoriaLogs, backup and restore
```

### The `relay` app (v2, headless)

`relay` (crate `app/core`) does what `donor.py` and `consumer.py` do, in one binary, over one WebSocket to `relay-gateway`. The admin makes an invite for a person in the dashboard API (`POST /api/invites`, see [docs/API.md](docs/API.md#relay-app-v2)), with the roles it carries: sharing, using, or both.

```bash
cargo build --release -p relay-core                # target/release/relay
relay join 'https://relay.example/join#inv_…'      # once per device; key in ~/.config/agent-relay (mode 600)
relay share                                        # share this device's Codex and Claude Code logins, as donor.py
relay codex …   /   relay claude …                 # run an agent through the pool, as consumer.py
relay serve                                        # local proxy on 127.0.0.1:47800 for apps that start the CLI
relay share --serve                                # both at once, over one socket
relay status                                       # connected, refused or offline; --json for scripts
relay owner pause codex                            # the owner's own limits, also on http://127.0.0.1:47900
relay send-logs                                    # send this device's log to the relay admin
```

It reads logins from `~/.codex/auth.json` and `~/.claude/.credentials.json` (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`), never copies them, and when one expires within 5 minutes renews it in place with the agent's own CLI, reporting "login could not be renewed" when that does not work. On macOS it reads Claude Code's login (and Codex's, when Codex keeps it there) from the login keychain and keeps its own device key there ([docs/design/macos.md](docs/design/macos.md)); Windows comes later. The tests run the same checks with it: `python3 tests/e2e.py --client rust` and `python3 tests/fanout.py --client rust` (or `RELAY_CLIENT=rust`), against the Rust gateway.

### The desktop app (v2, Linux)

**Agent Relay** (`app/src-tauri`, `app/ui`) is `relay` with a window and a tray icon, for people who do not use a terminal. On Linux, install the `.deb` (or run the `.AppImage`):

```bash
sudo apt install ./Agent\ Relay_0.1.0_arm64.deb   # the app, plus relay in /usr/bin
```

**The admin adds a person.** On the dashboard of `relay-gateway`, **Add person** asks for their name and the computer's, then what that computer does: **Shares** (which agents, and what percent of each 5-hour and weekly limit) and/or **Uses** (tokens per hour and per day, requests at once). It makes one invite link, `https://relay.example/join#inv_…`, to send them; the dialog then follows it from made to opened, joined and connected. Add each of a person's computers the same way, under the same person: their own computers never serve their requests. **People** lists everyone with their computers, roles, online state, app version, logins that could not be renewed, and what they used from and gave to the pool in the last hour and day; there the admin changes a computer's shares, revokes an invite or removes a computer. **Settings** sets the minimum app version (now, in 24 hours, or a warning only), shows the models seen per agent, and can limit each agent to a list of models.

**The person joins.** The link opens the invite page, which says who the invite is for and what it lets the computer do, offers the app for their system (Linux `.deb` and `.AppImage`, a macOS `.dmg` for Apple Silicon and Intel with the first-launch steps for an app not notarized yet; Windows later) and, once it is installed, an **Open in Agent Relay** button (a `relay://join/…` link), or the link to paste into the app. The app shows the gateway, their name and what they are invited to do, and lets them lower (never raise) each share before they press **Start**. Nothing is shared before that. From then on the app starts with the computer, sits in the tray (sharing, paused, needs attention, offline) and keeps logins fresh (on by default; **Settings → Keep logins fresh**). Closing the window keeps it running; Quit in the tray menu stops it. Without the app, `relay join '<link>'` does the same in a terminal.

**Updates.** `app/release.sh <dir>` builds the app on the build machine, signs it with the key in `TAURI_SIGNING_PRIVATE_KEY`, and writes the installers and `latest.json` into `<dir>`; copy that to the gateway's releases folder (`$RELAY_DATA/releases`). The invite page and `/get/app` offer the newest installer, and the app updates itself from the gateway after checking the signature against the public key built into it. The private key stays on the build machine, never on the gateway. See [app/README.md](app/README.md#releases-and-updates).

Build steps, the smoke test and screens: [app/README.md](app/README.md), [docs/design/app-shots](docs/design/app-shots).

## Working with coding agents

This repo is set up for AI-assisted development. [AGENTS.md](AGENTS.md) is the brief for any coding agent, and `CLAUDE.md` points Claude Code at it.
