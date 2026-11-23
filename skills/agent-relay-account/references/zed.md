# Zed (agent panel)

Checked against Zed's docs (zed.dev/docs/ai/external-agents) and settings source (`crates/settings_content/src/agent.rs`), November 2026, and the ACP registry adapters `@agentclientprotocol/claude-agent-acp` and `@agentclientprotocol/codex-acp`. Not run end to end.

Zed runs Claude Code and Codex through ACP adapters. `agent_servers` in Zed's settings takes extra, separately named agents with their own command and environment, so the relay accounts sit next to the person's own `Claude Code` and `Codex` entries.

Settings file: `~/.config/zed/settings.json` (macOS and Linux), or Zed → Settings → Open Settings. It is JSON with comments: edit it as text, keep the comments, and back it up first.

Add to `agent_servers` (create it at the top level if missing; leave other entries alone):

```json
"agent_servers": {
  "Claude (relay)": {
    "type": "custom",
    "command": "npx",
    "args": ["-y", "@agentclientprotocol/claude-agent-acp"],
    "env": {
      "CLAUDE_CONFIG_DIR": "<env.CLAUDE_CONFIG_DIR>",
      "ANTHROPIC_BASE_URL": "<env.ANTHROPIC_BASE_URL>",
      "ANTHROPIC_AUTH_TOKEN": "<env.ANTHROPIC_AUTH_TOKEN>",
      "ANTHROPIC_API_KEY": "",
      "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"
    }
  },
  "Codex (relay)": {
    "type": "custom",
    "command": "npx",
    "args": ["-y", "@agentclientprotocol/codex-acp"],
    "env": {
      "CODEX_HOME": "<env.CODEX_HOME>",
      "AGENT_RELAY_KEY": "<env.AGENT_RELAY_KEY>"
    }
  }
}
```

If `npx` is not on the PATH Zed sees, use its absolute path (`command -v npx`). The new agents appear in the agent panel's "+" menu.

## Not verified

- Whether `codex-acp` asks for a ChatGPT login although the relay home's `config.toml` names its own provider. If it does, use the Claude account in Zed and Codex in Zed's terminal (`relay codex`).
- Codex's client name through `codex-acp`. If Codex answers 403 "This route only serves the Codex client", the relay admin finds the name as `client_unknown` in the gateway's log and adds it to `RELAY_CODEX_CLIENTS`.
