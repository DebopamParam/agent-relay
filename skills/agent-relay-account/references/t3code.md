# T3 Code

Verified with T3 Code 0.1.11 and 0.1.12. Codex's client name: `T3 Code`.

In the app: Settings → Providers → Add provider, once per agent.

- Claude: driver Claude, label `Claude (relay)`, id `claude-relay`, home path `accounts.claude.home`. Then the card's Variables: every `env` entry except `CLAUDE_CONFIG_DIR`; mark `ANTHROPIC_AUTH_TOKEN` Sensitive.
- Codex: driver Codex, label `Codex (relay)`, id `codex-relay`, home path `accounts.codex.home`. Variables: `AGENT_RELAY_KEY` (Sensitive).

Or the file `~/.t3/userdata/settings.json` (`$T3CODE_HOME/userdata/…`): add to `providerInstances` the same entries (`sensitive: true` for the key), unless an instance already points at the proxy URL. Write a temp file and rename it over:

```json
"claude-relay": {"driver": "claudeAgent", "displayName": "Claude (relay)", "enabled": true,
  "environment": [{"name": "<NAME>", "value": "<value>", "sensitive": false}, …],
  "config": {"homePath": "<accounts.claude.home>"}},
"codex-relay": {"driver": "codex", "displayName": "Codex (relay)", "enabled": true,
  "environment": [{"name": "AGENT_RELAY_KEY", "value": "<value>", "sensitive": true}],
  "config": {"homePath": "<accounts.codex.home>"}}
```

Verify: both appear in the model picker; `relay account check --client-name 'T3 Code' --json`.


For Antigravity, add a separate Antigravity provider instance in T3 Code. Choose **Google account** and copy the `accounts.antigravity.env` values from `relay account antigravity --json` into that instance's environment. Those gateway variables use the local Relay key, so the instance can start without signing in. Include the Flash tiers for built-in web search. Run `relay account check antigravity --json` to check that the local proxy and the gateway are reachable through this account.
