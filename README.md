# Codex Relay

Codex Relay lets a Codex CLI on one device use the Codex login of another device. A gateway on a VPS sits in the middle. The consumer's Codex sends a request with a relay key. The gateway keeps each Codex session on the same donor, so the provider's prompt cache keeps hitting. The donor swaps the relay key for its own login, calls the provider, and streams the answer back.

```
 Consumer device               VPS                     Donor device
┌──────────────────┐      ┌──────────────┐       ┌─────────────────────┐
│ codex (profile:  │ key  │   gateway    │ poll  │ donor agent         │  login   ┌────────┐
│ ~/.codex-relay)  ├─────►│ sticky route ├◄──────┤ reads ~/.codex/     ├─────────►│ OpenAI │
│                  │◄─────┤  + dashboard │──────►│ auth.json, swaps key│◄─────────┤        │
└──────────────────┘ SSE  └──────────────┘ stream└─────────────────────┘   SSE    └────────┘
```

- The donor dials out to the gateway, so it works behind home or office NAT.
- The donor's login never leaves the donor device. The gateway never holds a provider credential.
- The consumer gets a separate Codex profile. Its own `~/.codex` login and settings are not touched.
- Each donor gives the relay a share of its Codex limits, for example 20% of the 5-hour window and 10% of the week. A session switches donors only when its donor uses up a share or hits the provider's usage limit.
- This demo pool takes one donor account. The routing code handles several, and `tests/test_routing.py` covers that.

Standard library Python 3.9+ only. No packages to install.

Before going past the demo, read [docs/COMPLIANCE.md](docs/COMPLIANCE.md) and [docs/SECURITY.md](docs/SECURITY.md).

## Set up the demo

You need a VPS, one donor device signed in to Codex with ChatGPT, and one consumer device with the Codex CLI installed (`npm install -g @openai/codex`). Each device needs `git` and `python3`.

### 1. Gateway on the VPS

Tailscale keeps the gateway private and gives it HTTPS without opening a port. Install it on the VPS and on both devices, and sign them in to the same tailnet.

```bash
git clone <this repo> codex-relay && cd codex-relay
sudo bash deploy/install-gateway.sh            # prints the admin token once
sudo tailscale serve --bg 8787                 # https://<vps-name>.<tailnet>.ts.net
sudo sed -i "s#^RELAY_PUBLIC_URL=.*#RELAY_PUBLIC_URL=https://$(tailscale status --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["Self"]["DNSName"].rstrip("."))')#" /etc/codex-relay.env
sudo systemctl restart codex-relay
```

Open the public URL in a browser on the tailnet and log in with the admin token.

Without Tailscale, use [deploy/Caddyfile](deploy/Caddyfile) for HTTPS with an IP allowlist. Any other reverse proxy must not buffer request or response bodies. For nginx, set `proxy_buffering off`, `proxy_request_buffering off`, and `proxy_read_timeout 20m`.

To try everything on one machine first:

```bash
RELAY_ADMIN_TOKEN=local-admin-token-123 python3 gateway/server.py   # http://127.0.0.1:8787
```

### 2. Donor device

In the dashboard, select **Add donor**, choose a name and how much of the account's 5-hour and weekly limits to share, and copy the commands it shows. They look like this:

```bash
git clone <this repo> codex-relay && cd codex-relay
python3 donor/donor.py enroll --gateway https://relay.example.ts.net --token dnr_...
python3 donor/donor.py
```

Keep the last command running. Add `--stop-at 60` to stop donating once the account's weekly Codex usage reaches 60%. The donor reads `$CODEX_HOME/auth.json`, or `~/.codex/auth.json` by default. If Codex on this device stores its login in the OS keychain, set `cli_auth_credentials_store = "file"` in `~/.codex/config.toml` and sign in again.

### 3. Consumer device

In the dashboard, select **Add consumer** and copy the commands:

```bash
git clone <this repo> codex-relay && cd codex-relay
python3 consumer/consumer.py setup --gateway https://relay.example.ts.net --token csm_...
python3 consumer/consumer.py run
```

`run` starts the normal Codex CLI with `CODEX_HOME=~/.codex-relay`. Anything after `run` goes to Codex, for example `python3 consumer/consumer.py run exec "explain this repo"`. Plain `codex` on the same device still uses the device's own login. `python3 consumer/consumer.py status` checks the profile. To remove the profile, delete `~/.codex-relay`.

## Demo runbook

1. The day before: run Codex once on the donor so its login is fresh. Do one full request through the relay.
2. Before the meeting: start the donor agent, open the dashboard on the presenting screen, and check that the donor shows **Ready**.
3. Open `/present` for the deck. Arrow keys or space to move through it. The **Live** slide opens the dashboard.
4. On the consumer, run `python3 consumer/consumer.py run` and give Codex a small real task. Watch the request cross the diagram.
5. Ask a follow-up in the same Codex session. The dashboard shows it as **pinned** and the cache-hit rate goes up.
6. Select **Add donor** to show enrollment. The last step explains that this demo pool takes one donor account.
7. If the donor is offline or out of quota, the consumer gets a clear "no donor capacity" message and the dashboard shows why.

## Layout

| Path | What it is |
| --- | --- |
| `gateway/server.py` | Gateway: consumer auth, sticky routing, donor queue, dashboard API and event stream. |
| `gateway/web/` | Dashboard, presentation deck, and login page. |
| `donor/donor.py` | Donor agent. Swaps in the device's Codex login and streams answers back. |
| `consumer/consumer.py` | Creates and runs the separate Codex profile. |
| `deploy/` | Installer, systemd unit, environment template, Caddyfile. |
| `docs/API.md` | Wire contract between all parts. |
| `docs/SECURITY.md` | Threat model. |
| `docs/COMPLIANCE.md` | Compliance issues and the decision paths. |
| `tests/` | End-to-end and routing tests, plus a dashboard fixture server. |

## Tests

```bash
python3 tests/e2e.py                    # real Codex CLI through gateway and donor, against a local stand-in provider
python3 -m unittest tests/test_routing.py
```

`e2e.py` runs every role as its own process with throwaway homes. It checks that the provider sees only the donor's login, that relay and personal keys never reach it, that the consumer's own `~/.codex` is unchanged, that sessions stay pinned, and that donation shares and provider limits stop routing.
