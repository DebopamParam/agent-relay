---
name: agent-relay-account
description: Adds Agent Relay as a separate Claude Code or Codex account in the app the person runs coding agents in (T3 Code, herdr, Conductor, Zed, VS Code or Cursor, a terminal), next to their own accounts, and checks it works. Use when the person asks to set up, add, connect or fix an Agent Relay (relay) account, or to use the relay pool from another app.
---

# Agent Relay as a separate account

Agent Relay gives a person a second Claude Code and Codex account from a shared pool. The `relay` command on this computer runs a local proxy on 127.0.0.1 and describes each account as a home folder plus environment variables. Your job: add that account to the person's app as a new, separate account, then prove it works.

## Rules

- Add, never replace. Do not edit, move, log out or re-point the person's own accounts: `~/.claude`, `~/.claude.json`, `~/.codex`, any `CLAUDE_CONFIG_DIR` or `CODEX_HOME` they already use, the keychain, or the app's existing provider entries.
- Before you edit any config file, copy it to `<file>.bak-agent-relay` (add a number if that exists). After the edit, show the person the diff. Keep the file valid (parse JSON or TOML after writing).
- Every value comes from `relay` output. Never guess an invite link, a gateway address, a key or a path.
- The key in the output (`relay-local-…`) only opens the proxy on this computer. Put it in the app's settings on this computer and nowhere else: not in chat summaries, commits, issues or shared files.
- Do not fake a client name (for example `CODEX_INTERNAL_ORIGINATOR_OVERRIDE`). The relay admin decides which apps may use Codex.
- Claude accounts use Claude models only; Codex accounts use OpenAI models only. The relay refuses others.
- Only Claude Code and Codex themselves can use the relay. An app's own built-in model provider (Cursor's models, Zed's own agent, OpenCode's providers) is refused, so do not point one at the proxy.

## 1. Check the relay app

Run `relay status --json`.

- `relay: command not found`: the person needs the Agent Relay app. Send them to `<gateway>/get/app` (the gateway is the address this skill was read from, if you read it from a URL; otherwise ask the person). On macOS the app's Relay account tab installs the `relay` command; the Linux package puts it in `/usr/bin`. Stop until `relay --version` works.
- "has not joined a relay yet": ask the person for the invite link their relay admin sent and have them open it (it opens the app), or run `relay join '<link>'` with the exact link they give you. Never make one up.
- `roles` without `"uses"`: this computer only shares. The person needs an invite that uses the pool.
- `refused` set: tell the person the message; it is for their relay admin.

## 2. Get the account

Run `relay account --json` (add `claude` or `codex` for one agent). It creates the relay homes if needed and prints:

```
version            1
gateway, person    the relay this computer joined
proxy.url          http://127.0.0.1:47800
proxy.running      true when the proxy answers with this computer's key
proxy.state        ready | not_running | wrong_key | refused | offline | error
proxy.hint         what to do when it is not ready
proxy.start        app_installed, app, command, background
accounts.<agent>   name, home, home_env, env {NAME: value}, unset [NAME], cli {path, install},
                   command (one shell line), launcher (relay claude|codex), caveats
```

If `proxy.running` is false:
- `proxy.start.app_installed` true: ask the person to open the Agent Relay app and leave it running. It keeps the proxy on and starts with the computer.
- Otherwise start it yourself with `proxy.start.background`, and tell the person it must keep running (it stops at logout; the app is the lasting fix).
- Then run `relay account --json` again until `proxy.state` is `ready`. For any other state, follow `proxy.hint`.

## 3. Find the app

Ask which app the person wants the account in, unless they already said. Then read its recipe in `references/` (next to this file; if you read this skill from a URL, the same path under that URL, for example `<gateway>/get/skill/references/t3code.md`):

| App | Recipe |
| --- | --- |
| T3 Code | `references/t3code.md` |
| herdr | `references/herdr.md` |
| Conductor | `references/conductor.md` |
| Zed (agent panel) | `references/zed.md` |
| VS Code, Cursor, Windsurf (Claude Code or Codex extension) | `references/vscode.md` |
| A terminal, or any app not listed | `references/shell.md` |

For an app not listed: find how it defines accounts or providers for Claude Code or Codex (its docs, settings screen, config files). If it takes a home folder and environment variables per account, use `home` and `env`. If it only takes a command or binary path, use the wrapper from `references/shell.md`. Tell the person the recipe is untested for their app.

## 4. Add the account

Follow the recipe. Name the accounts `Claude (relay)` and `Codex (relay)` unless the app needs an id; then `claude-relay` and `codex-relay`. Use the full `env` from the JSON, including empty values (`ANTHROPIC_API_KEY` must be empty, not missing). If the app has a separate home setting, put `home` there and the rest in its environment.

## 5. Codex in apps: the client name

Apps that run `codex app-server` send their own name as Codex's client name (T3 Code sends `T3 Code`). The gateway refuses names its admin has not listed. Check the name:

```
relay account check codex --client-name '<name>' --json
```

If `client:codex` fails, give the person `admin_line` from the output to send their relay admin, exactly, for example `RELAY_CODEX_CLIENTS=T3 Code`. The admin adds it (comma-separated with names already there) and restarts the gateway. Until then, Codex in that app answers 403 "This route only serves the Codex client"; the Claude account and Codex in a terminal work regardless.

## 6. Check and report

Run `relay account check --json` (with `--client-name '<name>'` for Codex in an app). It spends no tokens. Exit codes: 0 all good; 3 not joined or not using the pool; 4 proxy not running; 5 proxy refused (other key, device refused, gateway unreachable); 6 the gateway refuses the client name. Each failed step has a `hint`; follow it or pass it on.

Tell the person, in a few lines: which accounts you added and where, the backup files, what the check showed for each agent, and anything only they or their admin can do (open the app, send `admin_line`). If the app can, have them start one short chat with the new account to see it answer.
