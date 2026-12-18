# Zed

For `"gateway": "circle"` in `relay account --json`, keep the same account settings. Check availability with `relay circle peers`. Run `relay circle start` on each computer. If the app sends a custom Codex client name, its real name must be in `RELAY_CODEX_CLIENTS` on both sides. Gateway admin steps below apply only to gateway mode.

From Zed's docs and settings source; not run end to end. Zed runs agents through ACP adapters; `agent_servers` takes extra named agents with their own environment.

Add to `~/.config/zed/settings.json` (Windows: `%APPDATA%\Zed\settings.json`; JSON with comments: edit as text):

```json
"agent_servers": {
  "Claude (relay)": {"type": "custom", "command": "npx",
    "args": ["-y", "@agentclientprotocol/claude-agent-acp"], "env": {<accounts.claude.env>}},
  "Codex (relay)": {"type": "custom", "command": "npx",
    "args": ["-y", "@agentclientprotocol/codex-acp"], "env": {<accounts.codex.env>}}
}
```

Use the absolute path of `npx` if Zed cannot find it. Verify: the agents appear in the agent panel's + menu; `relay account check --json`. If Codex asks for a ChatGPT login or answers 403, use `relay codex` in Zed's terminal instead.
