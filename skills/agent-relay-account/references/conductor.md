# Conductor

Checked against Conductor's docs (conductor.build/docs: guides/providers, reference/environment-variables, reference/settings), November 2026. Not run end to end: Conductor is a macOS app.

Conductor has one Claude Code and one Codex account, not named accounts. What it has is environment variables per repository (Settings → Environment for all repositories, or a repository's own Environment tab, which wins for that repository). So the relay account is a repository setting: every chat in that repository uses the relay, and the other repositories keep the person's own login.

Tell the person this trade-off before changing anything, and ask which repository should use the relay.

## Steps (in the app; Conductor keeps these settings in its own store, not in files)

1. Open the repository's Environment tab (not the global Settings → Environment, which would switch every repository).
2. Claude Code: add every entry of `accounts.claude.env`, including `CLAUDE_CONFIG_DIR` and `ANTHROPIC_API_KEY` with an empty value. Conductor's own provider guide uses this same `ANTHROPIC_BASE_URL` + `ANTHROPIC_AUTH_TOKEN` pair and warns not to set a real `ANTHROPIC_API_KEY`.
3. Codex: add `CODEX_HOME` and `AGENT_RELAY_KEY` from `accounts.codex.env`.
4. Start a new chat in that repository's workspace.

To undo: remove those variables from the repository's Environment tab.

## Codex client name

Not verified. If Codex in Conductor answers 403 "This route only serves the Codex client", Conductor sends a name of its own. Ask the relay admin to look for `client_unknown` in the gateway's log: it records the name, and the admin adds it to `RELAY_CODEX_CLIENTS`.
