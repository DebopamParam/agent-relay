# T3 Code

Verified against T3 Code 0.1.11 and 0.1.12 nightly (source: `packages/contracts/src/providerInstance.ts`, `settings.ts`, `provider/Drivers/ClaudeHome.ts`, `provider/CodexProvider.ts`).

T3 Code supports several accounts per agent ("provider instances"), each with its own home folder and environment. Claude runs through the Claude Agent SDK with the home as `CLAUDE_CONFIG_DIR`; Codex runs as `codex app-server` with the home as `CODEX_HOME`. Codex's client name is `T3 Code`.

## In the app (preferred)

1. Settings → Providers → Add provider.
2. Claude: driver Claude, Label `Claude (relay)`, Instance ID `claude-relay`, home path = `accounts.claude.home`. Create it.
3. Open the new card → Variables → Add variable, once for each entry of `accounts.claude.env` except `CLAUDE_CONFIG_DIR` (the home path sets it). Mark `ANTHROPIC_AUTH_TOKEN` as Sensitive. Add `ANTHROPIC_API_KEY` with an empty value.
4. Codex: driver Codex, Label `Codex (relay)`, Instance ID `codex-relay`, home path = `accounts.codex.home`. Variables: `AGENT_RELAY_KEY` (Sensitive). Leave "shadow home" empty.

If the person asks you to do it for them and cannot use the UI, edit the settings file instead.

## In the settings file

File: `~/.t3/userdata/settings.json` (`$T3CODE_HOME/userdata/settings.json` when set). T3 Code reloads it by itself; no restart.

1. Read it. If `providerInstances` already has an instance whose `environment` points at `127.0.0.1:47800` (or the proxy URL), the account exists: check its values against `relay account --json`, fix only what differs, and skip to the check.
2. Back up the file, then add two keys to `providerInstances` (create the object if missing). Do not change any other key; the default instances are named `claudeAgent` and `codex`, and ids must not repeat.

```json
"claude-relay": {
  "driver": "claudeAgent", "displayName": "Claude (relay)", "enabled": true,
  "environment": [
    {"name": "ANTHROPIC_BASE_URL", "value": "<env.ANTHROPIC_BASE_URL>", "sensitive": false},
    {"name": "ANTHROPIC_AUTH_TOKEN", "value": "<env.ANTHROPIC_AUTH_TOKEN>", "sensitive": true},
    {"name": "ANTHROPIC_API_KEY", "value": "", "sensitive": false},
    {"name": "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "value": "1", "sensitive": false}
  ],
  "config": {"homePath": "<accounts.claude.home>"}
},
"codex-relay": {
  "driver": "codex", "displayName": "Codex (relay)", "enabled": true,
  "environment": [
    {"name": "AGENT_RELAY_KEY", "value": "<env.AGENT_RELAY_KEY>", "sensitive": true}
  ],
  "config": {"homePath": "<accounts.codex.home>"}
}
```

3. Write it to a temporary file in the same folder and rename it over the original (T3 Code watches the folder), then parse it again. A file that does not parse makes T3 Code fall back to defaults until fixed.
4. A sensitive value written by hand stays in the file as plain text (the file is private to the user). Saving the instance once in the UI moves it to T3 Code's secret store.

## Check

- The instances appear in T3 Code's model picker as `Claude (relay)` and `Codex (relay)`. T3 Code shows Claude as "Custom API endpoint" and Codex as ready; it lists models through the relay.
- `relay account check --client-name 'T3 Code' --json`. If `client:codex` fails, the admin needs `RELAY_CODEX_CLIENTS=T3 Code` (step 5 of the skill).
