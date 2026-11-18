# Working on Agent Relay

This file is for coding agents (Codex, Claude Code, Cursor, OpenCode and others) and for people who work with them. [README.md](README.md) explains what the project does and how to run it.

## Use pstack

This repo vendors [pstack](.agents/plugins/pstack/README.md), a set of skills for careful engineering work: reproduce before fixing, verify with evidence, keep changes small, and write plainly. Use it for any change to this repo.

- **Start every task with `poteto-mode`.** It reads the request, picks a playbook (bug fix, feature, refactoring, investigation and more), and runs the other skills as it needs them.
- **Run `setup-pstack` once per machine** to choose models and a reasoning budget.
- **Unsure which skill fits?** Use `poteto-help`.

How each agent finds it:

| Agent | Where pstack comes from | How to invoke |
| --- | --- | --- |
| Claude Code | The plugin `pstack@agent-pooling`. `.claude/settings.json` enables it; accept the prompt to trust the repo and install it. Without the prompt: `/plugin marketplace add ./` then `/plugin install pstack@agent-pooling`. | `/pstack:poteto-mode` |
| Codex, OpenCode, and other agents that read `.agents/skills` | `.agents/skills/<name>`, links into the vendored plugin. | `/poteto-mode`, or ask for the skill by name |
| Any other agent | Read `.agents/plugins/pstack/skills/<name>/SKILL.md` and follow it. | Ask for the skill by name |

The skills use Cursor's tool names. In Claude Code, read [docs/harness/claude-code.md](.agents/plugins/pstack/docs/harness/claude-code.md) once per session for the mapping. Most pstack skills are meant to be started by the user, so an agent will not pick them on its own. When you work without one, still follow what `poteto-mode` asks for: reproduce, fix the root cause, verify, and report what you ran.

Do not edit `.agents/plugins/pstack`. [VENDORED.md](.agents/plugins/pstack/VENDORED.md) says how to update it.

## Map

| Path | What it is |
| --- | --- |
| `gateway/server.py` | The whole gateway: device signatures, request policy, budgets, sticky routing, donor queue, dashboard API and event stream. |
| `gateway/web/` | Dashboard (`index.html`, `app.js`, `wizards.js`, `ui.css`), login page, and the presentation deck (`present.*`, `flow.js`, `app.css`). No build step: `app.js` is an ES module that imports the vendored `preact.js`. |
| `donor/donor.py` | Donor agent. One file, served by the gateway at `/get/donor.py`. |
| `consumer/consumer.py` | Consumer setup, signing proxy and CLI launcher. One file, served at `/get/consumer.py`. |
| `deploy/` | Installer, systemd units, tunnel script, environment template, Caddyfile. |
| `docs/ARCHITECTURE.md` | Diagrams of the parts, one request hop by hop, routing, and use from other apps. |
| `docs/API.md` | Wire contract between all parts. |
| `docs/SECURITY.md` | Threat model. |
| `docs/COMPLIANCE.md` | Provider-terms issues for the decision makers. |
| `tests/` | End-to-end test, sub-agent fan-out test, routing unit tests, stand-in providers, and a dashboard fixture server. |

## Commands

```bash
python3 -m unittest tests/test_routing.py   # routing, policy and budget rules, under a second
python3 tests/e2e.py                        # every role as its own process, about a minute
python3 tests/fanout.py                     # sub-agents of real CLIs over four donors, under a minute
python3 tests/ui_fixture.py                 # dashboard with simulated traffic at http://127.0.0.1:8765 (token relay-dev)
```

`e2e.py` drives the real `codex` and `claude` CLIs (`npm install -g @openai/codex @anthropic-ai/claude-code`) against local stand-in providers, with throwaway homes. It never touches your own logins. Without the CLIs, the checks that need them fail. `fanout.py` works the same way and makes the CLIs spawn sub-agents. All three must pass before you commit.

## Rules

These hold the security model together. A change that breaks one needs an explicit decision, recorded in `docs/SECURITY.md`.

- **Standard library only.** No third-party packages in any role, so there is nothing to install and no supply chain to audit. Python 3.9+. The dashboard page alone vendors one pinned file, `gateway/web/preact.js` (see S3 in `docs/SECURITY.md`); do not add another, a CDN script, or a build step.
- **The donor and consumer stay single files.** Devices download them from the gateway, so each must run on its own.
- **Each route serves only its own provider.** Codex takes OpenAI models and Claude Code takes Claude models. The gateway and the donor both check. This holds for sub-agents too: a sub-agent may use any model of its own provider and is only routed to donors that share its agent.
- **Trust nothing the consumer sends.** Requests are rebuilt from an allowlist of fields, capped, and re-encoded by the gateway. If a new CLI release sends a new field, add it to the provider's `fields` in `gateway/server.py` and to `FIELDS` in `donor/donor.py`, with a test.
- **No secrets or prompt bodies in logs, state or errors.** Logs carry ids, counts and timings. The e2e test checks the gateway log for keys.
- **Keep the docs in step.** A wire change updates `docs/API.md`. A change to what is protected updates `docs/SECURITY.md`. A user-facing change updates `README.md`.

## Gotchas

- The dashboard must work through proxies that buffer streams, such as Cloudflare quick tunnels. It falls back to fetching `/api/state` when the event stream is quiet.
- The dashboard draws traffic per device, never per request, and redraws at most every 250 ms (`REDRAW_MS` in `app.js`). Keep it that way: a request event must not create its own DOM node or animation.
- Codex's own sandbox needs user namespaces. Inside Docker or gVisor, run the consumer with `--sandbox danger-full-access`. See the README.
- Admin `POST` and `DELETE` requests must send `Content-Type: application/json`.
