# VS Code, Cursor, Windsurf

Checked against the Claude Code extension `anthropic.claude-code` 2.1.330 and the Codex extension `openai.chatgpt` 26.51117 (their `package.json` settings, and code.claude.com/docs/en/vs-code), November 2026. Not run end to end.

## Recommended: the editor's terminal

Neither extension has named accounts, and their settings apply to every window. So the separate account lives in the editor's integrated terminal: `relay claude` or `relay codex` there (see `shell.md`). The extensions keep the person's own logins. Tell the person this first.

## Only if the person wants the Claude Code extension itself on the relay

`claudeCode.environmentVariables` is a machine-wide setting (VS Code ignores it in workspace settings), so it switches the extension to the relay in every window until removed. Say so and ask before doing it.

User settings file: VS Code `~/.config/Code/User/settings.json` (Linux), `~/Library/Application Support/Code/User/settings.json` (macOS); Cursor uses `Cursor` in place of `Code`. JSON with comments: edit as text, back it up first.

```json
"claudeCode.environmentVariables": [
  {"name": "CLAUDE_CONFIG_DIR", "value": "<env.CLAUDE_CONFIG_DIR>"},
  {"name": "ANTHROPIC_BASE_URL", "value": "<env.ANTHROPIC_BASE_URL>"},
  {"name": "ANTHROPIC_AUTH_TOKEN", "value": "<env.ANTHROPIC_AUTH_TOKEN>"},
  {"name": "ANTHROPIC_API_KEY", "value": ""},
  {"name": "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "value": "1"}
],
"claudeCode.disableLoginPrompt": true
```

Paths must be absolute (no `~`). Reload the window. To switch back, remove these two settings.

## Codex extension

The Codex extension has no setting for a home folder or environment (`chatgpt.cliExecutable` exists but is marked for development only). Use `relay codex` in the terminal.
