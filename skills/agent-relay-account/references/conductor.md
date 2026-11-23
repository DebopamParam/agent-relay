# Conductor

From Conductor's docs; not run end to end (macOS app). It has one account per agent, but environment variables per repository: the relay account is a repository setting. Tell the person every chat in that repository uses the relay, and ask which repository.

In that repository's Environment tab (not the global one), add every `env` entry of `accounts.claude` and/or `accounts.codex`. Start a new chat there.

Verify: `relay account check --json`. If Codex answers 403 "only serves the Codex client", the relay admin finds the name as `client_unknown` in the gateway's log and adds it to `RELAY_CODEX_CLIENTS`.
