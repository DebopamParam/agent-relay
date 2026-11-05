# Agent Relay

Use Codex or Claude Code on one device with the login of another. A gateway on a VPS sits in the middle and enforces the rules. The device that shares its login only relays requests; it never runs prompts or tools.

![Dashboard with live traffic: two consumers, one donor serving Codex and Claude Code, sticky sessions and budgets](docs/images/dashboard.png)

> [!WARNING]
> This is a demo. Pooling personal ChatGPT or Claude subscriptions breaks both providers' terms, whatever the gateway enforces. Read [docs/COMPLIANCE.md](docs/COMPLIANCE.md) and [docs/SECURITY.md](docs/SECURITY.md) before going further. For production, run the same gateway in front of company API keys.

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
- **Sessions stick.** The gateway keeps each agent session on the same donor, so the provider's prompt cache keeps hitting. A session moves only when its donor uses up that agent's share or hits the provider's limit.
- **Shares per agent.** One donor can share Codex, Claude Code or both, each with its own slice of the 5-hour and weekly limits, for example 20% and 10%.
- **Separate profiles.** The consumer gets its own Codex and Claude Code profiles. Its personal `~/.codex` and `~/.claude` are not touched.
- **One provider per agent.** Codex takes only OpenAI models and Claude Code only Claude models. The gateway and the donor both refuse anything else.
- **The gateway trusts nothing the consumer's client sends:**
  - It accepts only the request fields the real agents send, and caps effort and output size.
  - It refuses provider-hosted tools other than search.
  - It holds each consumer to hourly, daily and parallel budgets.
  - Each consumer is bound to one device. The setup key works once, and every request is signed with a device secret that never travels.
  - The dashboard flags anything unusual.
- **One donor in the demo pool.** The routing code handles several, and `tests/test_routing.py` covers that.

Standard library Python 3.9+ only. No packages to install.

## Try it on one machine

```bash
git clone https://github.com/DebopamParam/agent-pooling.git && cd agent-pooling
RELAY_ADMIN_TOKEN=local-admin-token-123 python3 gateway/server.py   # http://127.0.0.1:8787
```

Sign in with the token, then follow steps 2 and 3 below with `--gateway http://127.0.0.1:8787`. To see the dashboard with simulated traffic and no real logins, run `python3 tests/ui_fixture.py` and open http://127.0.0.1:8765 (token `relay-dev`).

## Set up the demo

You need a VPS, one donor device signed in to Codex (with ChatGPT) and/or Claude Code (with a Claude account), and one consumer device with the CLIs installed (`npm install -g @openai/codex @anthropic-ai/claude-code`). The donor and consumer need only `python3` and `curl`; each downloads its one script from the gateway.

### 1. Gateway on the VPS

The gateway listens on 127.0.0.1:8787. A Cloudflare quick tunnel makes it public over HTTPS without opening a port. Install `cloudflared` to `/usr/local/bin` first, then:

```bash
git clone https://github.com/DebopamParam/agent-pooling.git agent-relay && cd agent-relay
sudo bash deploy/install-gateway.sh     # prints the admin token once, then the public URL
```

The dashboard and its API need the admin token; relay endpoints need a relay or donor key. A quick tunnel gets a new URL whenever it restarts (`cat /run/agent-relay-url`), so donors and consumers must enroll again after that. For a fixed URL, use a named Cloudflare tunnel or [deploy/Caddyfile](deploy/Caddyfile). Quick tunnels also hold streamed responses until they finish, so answers arrive in one piece and the dashboard falls back to polling. A reverse proxy you run should not buffer response bodies. For nginx, set `proxy_buffering off`, `proxy_request_buffering off`, and `proxy_read_timeout 20m`.

### 2. Donor device

In the dashboard, select **Add donor**, choose a name, pick which agents to share and how much of each one's 5-hour and weekly limits, and copy the commands it shows:

```bash
mkdir -p ~/agent-relay && cd ~/agent-relay
curl -fsSLO https://relay.example/get/donor.py
python3 donor.py enroll --gateway https://relay.example --token dnr_...
python3 donor.py
```

Keep the last command running. It reports which logins it found, and the gateway routes only those agents to it. Add `--stop-at 60` to stop serving an agent once the account's weekly usage for it reaches 60%.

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

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| Donor says a login is `missing` | The login is in a non-default folder. Start the donor with `CODEX_HOME=...` or `CLAUDE_CONFIG_DIR=...` pointing at it. |
| Codex answers, but every command or patch fails with `bwrap: loopback: Failed RTM_NEWADDR` | Codex's sandbox cannot start inside Docker or gVisor. The container is the isolation there, so run `python3 consumer.py codex --sandbox danger-full-access`, or give the container `--cap-add SYS_ADMIN --security-opt seccomp=unconfined`. Keep the sandbox on laptops. |
| `403 This route only serves the Codex client` | The CLI sent a client name the gateway does not know. The gateway log records it as `client_unknown`; add it to `client_allowed` in `gateway/server.py`. |
| `400` naming a field | A newer CLI sent a request field that is not on the allowlist. See "Rules" in [AGENTS.md](AGENTS.md). |
| `429 no capacity` | No donor is online with a share left for that agent. The dashboard shows why. |
| Dashboard shows a donor offline that is running | Reload the page. Behind a quick tunnel the dashboard polls instead of streaming. |

## Develop

[AGENTS.md](AGENTS.md) has the code map, commands and the rules that hold the security model together.

```bash
python3 tests/e2e.py                    # real Codex and Claude Code CLIs through gateway and donor, against local stand-in providers
python3 -m unittest tests/test_routing.py
```

`e2e.py` runs every role as its own process with throwaway homes. It checks that each provider sees only the donor's login, that relay and personal keys never reach it, that the consumer's own `~/.codex` and `~/.claude` are unchanged, that each agent refuses the other provider's models, that sessions stay pinned, and that donation shares and provider limits stop routing per agent. It also checks every bypass a modified client could try: reused setup keys, bad, old or replayed signatures, changed bodies, extra fields, hosted tools, raised caps and budgets.

## Working with coding agents

This repo is set up for AI-assisted development. [AGENTS.md](AGENTS.md) is the brief for any coding agent, and `CLAUDE.md` points Claude Code at it.

Use the **pstack** skills for every change. pstack is vendored in [.agents/plugins/pstack](.agents/plugins/pstack/README.md), so every agent gets the same pinned version without installing anything:

- **Claude Code:** open the repo and accept the prompt to install the `pstack@agent-pooling` plugin, then start a task with `/pstack:poteto-mode`. Run `/pstack:setup-pstack` once to choose models.
- **Codex, OpenCode and others that read `.agents/skills`:** the skills are linked there. Start with `/poteto-mode`.
- **Any other agent:** point it at `.agents/plugins/pstack/skills/poteto-mode/SKILL.md`.

```
/pstack:poteto-mode the donor drops the stream when the provider sends a 529. repro first, then fix and verify.
```

The skill links in `.agents/skills` are symlinks. On Windows, clone with `git clone -c core.symlinks=true`, or point the agent at the plugin folder directly.
