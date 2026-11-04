# Agent Relay

Agent Relay lets Codex or Claude Code on one device use the login of another device. A gateway on a VPS sits in the middle. The consumer's agent sends a request with a relay key. The gateway keeps each agent session on the same donor, so the provider's prompt cache keeps hitting. The donor swaps the relay key for its own login for that agent, calls the provider, and streams the answer back. The donor only relays; it never runs prompts or tools.

```
 Consumer device               VPS                     Donor device
┌──────────────────┐      ┌──────────────┐       ┌─────────────────────┐  login   ┌───────────┐
│ codex / claude   │ key  │   gateway    │ poll  │ donor agent         ├─────────►│ OpenAI    │
│ (profiles in     ├─────►│ sticky route ├◄──────┤ reads the device's  │◄─────────┤           │
│ ~/.agent-relay)  │◄─────┤  + dashboard │──────►│ Codex / Claude Code ├─────────►│ Anthropic │
└──────────────────┘ SSE  └──────────────┘ stream│ login, swaps key    │◄─────────┤           │
                                                 └─────────────────────┘   SSE    └───────────┘
```

- The donor dials out to the gateway, so it works behind home or office NAT. Only the gateway is public.
- The donor's logins never leave the donor device. The gateway never holds a provider credential.
- The consumer gets separate Codex and Claude Code profiles. Its own `~/.codex` and `~/.claude` logins and settings are not touched.
- One donor can share Codex, Claude Code, or both. Each agent gets its own share of its limits, for example 20% of the 5-hour window and 10% of the week. A session switches donors only when its donor uses up that agent's share or hits the provider's usage limit.
- Each agent only uses its own provider's models: Codex takes OpenAI models, Claude Code takes Claude models. The gateway and the donor both refuse anything else, so a Claude model can never be run through Codex.
- The gateway trusts nothing the consumer's client sends:
  - It accepts only the request fields the real agents send and caps effort and output size.
  - It refuses provider-hosted tools other than search.
  - It holds each consumer to hourly, daily and parallel budgets.
  - Each consumer is bound to one device. The setup key works once, and every request is signed with a device secret that never travels.
  - The dashboard flags anything unusual.
- This demo pool takes one donor account. The routing code handles several, and `tests/test_routing.py` covers that.

Standard library Python 3.9+ only. No packages to install.

Before going past the demo, read [docs/COMPLIANCE.md](docs/COMPLIANCE.md) and [docs/SECURITY.md](docs/SECURITY.md).

## Set up the demo

You need a VPS, one donor device signed in to Codex (with ChatGPT) and/or Claude Code (with a Claude account), and one consumer device with the CLIs installed (`npm install -g @openai/codex @anthropic-ai/claude-code`). The donor and consumer need only `python3` and `curl`; each downloads its one script from the gateway.

### 1. Gateway on the VPS

The gateway listens on 127.0.0.1:8787. A Cloudflare quick tunnel makes it public over HTTPS without opening a port. Install `cloudflared` to `/usr/local/bin` first, then:

```bash
git clone <this repo> agent-relay && cd agent-relay
sudo bash deploy/install-gateway.sh     # prints the admin token once, then the public URL
```

The dashboard and its API need the admin token; relay endpoints need a relay or donor key. A quick tunnel gets a new URL whenever it restarts (`cat /run/agent-relay-url`), so donors and consumers must enroll again after that. For a fixed URL, use a named Cloudflare tunnel or [deploy/Caddyfile](deploy/Caddyfile). Any reverse proxy must not buffer response bodies. For nginx, set `proxy_buffering off`, `proxy_request_buffering off`, and `proxy_read_timeout 20m`.

To try everything on one machine first:

```bash
RELAY_ADMIN_TOKEN=local-admin-token-123 python3 gateway/server.py   # http://127.0.0.1:8787
```

### 2. Donor device

In the dashboard, select **Add donor**, choose a name, pick which agents to share and how much of each one's 5-hour and weekly limits, and copy the commands it shows:

```bash
mkdir -p ~/agent-relay && cd ~/agent-relay
curl -fsSLO https://relay.example/get/donor.py
python3 donor.py enroll --gateway https://relay.example --token dnr_...
python3 donor.py
```

Keep the last command running. It reports which logins it found, and the gateway routes only those agents to it. Add `--stop-at 60` to stop serving an agent once the account's weekly usage for it reaches 60%.

- **Codex:** read from `$CODEX_HOME/auth.json`, or `~/.codex/auth.json`. If Codex stores its login in the OS keychain, set `cli_auth_credentials_store = "file"` in `~/.codex/config.toml` and sign in again.
- **Claude Code:** read from `~/.claude/.credentials.json` (or `$CLAUDE_CONFIG_DIR`), or on macOS from the keychain item `Claude Code-credentials` (macOS may ask once to allow access). The donor does not refresh the login. If it expires, open Claude Code on the donor once.

### 3. Consumer device

In the dashboard, select **Add consumer** and copy the commands:

```bash
mkdir -p ~/agent-relay && cd ~/agent-relay
curl -fsSLO https://relay.example/get/consumer.py
python3 consumer.py setup --gateway https://relay.example --token csm_...
python3 consumer.py codex      # or: python3 consumer.py claude
```

Setup binds the consumer to this device; the setup key works once. To move to another device, select the key icon on the consumer in the dashboard for a new setup key, which revokes the old device.

`codex` starts the normal Codex CLI with `CODEX_HOME=~/.agent-relay/codex`. `claude` starts Claude Code with `CLAUDE_CONFIG_DIR=~/.agent-relay/claude`. Either way the agent talks to a small proxy on 127.0.0.1 that signs each request for the gateway. Anything after the agent name goes to it, for example `python3 consumer.py claude -p "explain this repo"`. Plain `codex` and `claude` on the same device still use the device's own logins. `python3 consumer.py status` checks the profiles and shows the budget used. To remove them, delete `~/.agent-relay`.

## Demo runbook

1. The day before: open Codex and Claude Code once on the donor so their logins are fresh. Do one full request through the relay with each.
2. Before the meeting: start the donor agent, open the dashboard on the presenting screen, and check that the donor shows **Ready** with both agents.
3. Open `/present` for the deck. Arrow keys or space to move through it. The **Live** slide opens the dashboard.
4. On the consumer, run `python3 consumer.py claude` (or `codex`) and give it a small real task. Watch the request cross the diagram to Anthropic (or OpenAI).
5. Ask a follow-up in the same session. The dashboard shows it as **pinned** and the cache-hit rate goes up.
6. Select **Add donor** to show enrollment. The last step explains that this demo pool takes one donor account.
7. Open the **Consumers** tab to show the budget meters. Lower a limit with the sliders icon to show the gateway stopping a consumer, whatever its client sends.
8. If the donor is offline or out of quota, the consumer gets a clear "no capacity" message and the dashboard shows why.

## Layout

| Path | What it is |
| --- | --- |
| `gateway/server.py` | Gateway: consumer auth, model checks, sticky routing, donor queue, dashboard API and event stream. |
| `gateway/web/` | Dashboard, presentation deck, and login page. |
| `donor/donor.py` | Donor agent. Swaps in the device's Codex or Claude Code login and streams answers back. |
| `consumer/consumer.py` | Creates the separate profiles and starts Codex or Claude Code with them. |
| `deploy/` | Installer, systemd units, tunnel script, environment template, Caddyfile. |
| `docs/API.md` | Wire contract between all parts. |
| `docs/SECURITY.md` | Threat model. |
| `docs/COMPLIANCE.md` | Compliance issues and the decision paths. |
| `tests/` | End-to-end and routing tests, plus a dashboard fixture server. |

## Tests

```bash
python3 tests/e2e.py                    # real Codex and Claude Code CLIs through gateway and donor, against local stand-in providers
python3 -m unittest tests/test_routing.py
```

`e2e.py` runs every role as its own process with throwaway homes. It checks that each provider sees only the donor's login, that relay and personal keys never reach it, that the consumer's own `~/.codex` and `~/.claude` are unchanged, that each agent refuses the other provider's models, that sessions stay pinned, and that donation shares and provider limits stop routing per agent. It also checks every bypass a modified client could try: reused setup keys, bad, old or replayed signatures, changed bodies, extra fields, hosted tools, raised caps and budgets.
