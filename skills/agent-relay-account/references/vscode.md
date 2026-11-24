# VS Code, Cursor

From the extensions' settings; not run end to end. Neither extension has named accounts, so use the editor's terminal: `relay claude` or `relay codex` (see `shell.md`). Tell the person that first.

Only if the person wants the Claude Code extension itself on the relay: it switches every window until undone. Ask first, then in the user `settings.json` (`~/.config/Code/User/`, or `Cursor`; macOS `~/Library/Application Support/…`; Windows `%APPDATA%\Code\User\`):

```json
"claudeCode.environmentVariables": [{"name": "<NAME>", "value": "<value>"}, …],
"claudeCode.disableLoginPrompt": true
```

with every entry of `accounts.claude.env`. Reload the window. The Codex extension has no such setting.
