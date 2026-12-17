# T3 Code

For `"gateway": "circle"` in `relay account --json`, keep the same account settings. Check availability with `relay circle peers`. For Codex, start both the consumer and the selected donor with `RELAY_CODEX_CLIENTS='T3 Code' relay circle start` on POSIX. Run `relay account check codex --client-name 'T3 Code'` on the consumer.

Verified with T3 Code 0.1.11–0.1.14. Codex's client name: `T3 Code`.

In the app: Settings → Providers → Add provider, once per agent.

- Claude: driver Claude, label `Claude (relay)`, id `claude-relay`, home path `accounts.claude.home`. Then the card's Variables: every `env` entry except `CLAUDE_CONFIG_DIR`; mark `ANTHROPIC_AUTH_TOKEN` Sensitive.
- Codex: driver Codex, label `Codex (relay)`, id `codex-relay`, home path `accounts.codex.home`. Variables: `AGENT_RELAY_KEY` (Sensitive).
- Antigravity: driver Antigravity, label `Antigravity (relay)`, id `antigravity-relay`, keep **Google account** mode (no sign-in needed; the gateway variables carry the local Relay key). Variables: every `accounts.antigravity.env` entry (including the Flash tiers for built-in web search); mark `AGY_LLM_GATEWAY_API_KEY` Sensitive.

Or the file `~/.t3/userdata/settings.json` (`$T3CODE_HOME/userdata/…`): add to `providerInstances` all three entries (`sensitive: true` for the key), unless an instance already points at the proxy URL. Write a temp file and rename it over:

```json
"claude-relay": {"driver": "claudeAgent", "displayName": "Claude (relay)", "enabled": true,
  "environment": [{"name": "<NAME>", "value": "<value>", "sensitive": false}, …],
  "config": {"homePath": "<accounts.claude.home>"}},
"codex-relay": {"driver": "codex", "displayName": "Codex (relay)", "enabled": true,
  "environment": [{"name": "AGENT_RELAY_KEY", "value": "<value>", "sensitive": true}],
  "config": {"homePath": "<accounts.codex.home>"}},
"antigravity-relay": {"driver": "antigravity", "displayName": "Antigravity (relay)", "enabled": true,
  "environment": [{"name": "AGY_LLM_GATEWAY_API_KEY", "value": "<value>", "sensitive": true},
    {"name": "<other accounts.antigravity.env entries>", "value": "<value>", "sensitive": false}]}
```

Verify: all three appear in the model picker; `relay account check claude codex antigravity --client-name 'T3 Code' --json`.
