# VS Code, Cursor

For `"gateway": "circle"` in `relay account --json`, keep the same account settings. Check availability with `relay circle peers`. Run `relay circle start` on each computer. If the app sends a custom Codex client name, its real name must be in `RELAY_CODEX_CLIENTS` on both sides. Gateway admin steps below apply only to gateway mode.

From the extensions' settings; not run end to end. Neither extension has named accounts, so use the editor's terminal: `relay claude` or `relay codex` (see `shell.md`). Tell the person that first.

Only if the person wants the Claude Code extension itself on the relay: it switches every window until undone. Ask first, then in the user `settings.json` (`~/.config/Code/User/`, or `Cursor`; macOS `~/Library/Application Support/…`; Windows `%APPDATA%\Code\User\`):

```json
"claudeCode.environmentVariables": [{"name": "<NAME>", "value": "<value>"}, …],
"claudeCode.disableLoginPrompt": true
```

with every entry of `accounts.claude.env`. Reload the window. The Codex extension has no such setting.
