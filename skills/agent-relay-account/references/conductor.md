# Conductor

For `"gateway": "circle"` in `relay account --json`, keep the same account settings. Check availability with `relay circle peers`. Run `relay circle start` on each computer. If the app sends a custom Codex client name, its real name must be in `RELAY_CODEX_CLIENTS` on both sides. Gateway admin steps below apply only to gateway mode.

From Conductor's docs; not run end to end (macOS app). It has one account per agent, but environment variables per repository: the relay account is a repository setting. Tell the person every chat in that repository uses the relay, and ask which repository.

In that repository's Environment tab (not the global one), add every `env` entry of `accounts.claude` and/or `accounts.codex`. Start a new chat there.

Verify: `relay account check --json`. If Codex answers 403 "only serves the Codex client", the relay admin finds the name as `client_unknown` in the gateway's log and adds it to `RELAY_CODEX_CLIENTS`.
