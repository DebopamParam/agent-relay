# Pre-PR Checks

Run every check below before opening any pull request on Agent Relay.

## 1. Whole-repo sweep with a small, fast model (required before every PR)

Before creating **any** PR, delegate a read-only audit of the branch diff **against the whole repository** to a small, fast model (e.g., Claude Haiku, Luna, Gemini Hydrogen, or Gemini Flash).

Give the reviewer the full `git diff main...HEAD` (or `git diff` against the base branch) and ask it to search the entire repository for anything left out of sync:

- **Skills (`skills/agent-relay-account/`):** Did the change affect CLI commands, aliases, `relay account` / `relay account check`, environment variables, model/tier config, provider setup, or login-folder discovery? Verify `SKILL.md` and every relevant file in `references/*.md` (`t3code.md`, `shell.md`, `herdr.md`, `conductor.md`, `zed.md`, `vscode.md`) are updated with exact, copy-pasteable config/JSON (never prose-only when sibling providers have concrete snippets).
- **CLI & UI copy:** Check `app/core/src/main.rs` (`HELP` and subcommand dispatch), `app/ui/app.js`, `gateway/web/`, and `app/core/src/account.rs` (`caveats`, `to_json`, `check`) for stale commands, missing aliases, or contradictory text.
- **Provider parity:** Check whether a change made for one provider (`claude`, `codex`, `antigravity`) leaves another provider behind (e.g., missing from `relay account`, `t3code.md`, `SKILL.md`, `shell.md`, UI cards, or tests).
- **Docs:** Check `README.md`, `RELEASES.json` (when bumping a version), `docs/API.md`, `docs/SECURITY.md`, and `docs/ARCHITECTURE.md` for outdated paths, endpoints, flags, env vars, or behavior descriptions.
- **Tests & smoke scripts:** Check `app/core/tests/`, `gateway/tests/`, `tests/`, `app/ui_quota.test.mjs`, `app/smoke.py`, `app/smoke-mac.py`, and `app/smoke-windows.py` for stale selectors, outdated assertions, or missing regression tests.
- **Shared web assets:** Confirm `app/ui/preact.js` and `app/ui/board.js` remain byte-identical to `gateway/web/preact.js` and `gateway/web/board.js`.

Read every finding yourself, verify it against the code, and fix valid misses before opening the PR.

## 2. Provider & CLI invariants

- **Every `relay <agent>` command and alias routes through the relay pool** (`relay claude`, `relay codex`, `relay antigravity`, `relay agy`). Bare `claude`, `codex`, and `agy` stay on the user's own local account.
- **Antigravity gateway tiers match `MODELS`:** every `AGY_LLM_GATEWAY_TIER_*` value in `app/core/src/antigravity.rs` must appear in `MODELS` (`crates/provider/src/antigravity.rs`), otherwise `antigravity acp` emits duplicate models and drops `thought_level` effort options in T3 Code.
- **Probe real CLI/ACP behavior when changing provider env/model config:** test against a local throwaway mock HTTP server (never real credentials) to verify the exact `availableModels`, `configOptions`, HTTP paths, and request bodies the CLI sends.
- **No secrets or prompt bodies** in logs, state files, error reports, or skill files.

## 3. Automated checks

Run and confirm passing before committing or opening the PR:

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
node --test app/ui_quota.test.mjs
cargo test --locked --workspace --exclude relay-tests
```

When changing gateway routing, proxy behavior, request policy, or CLI launching, also run:

```bash
cargo test --locked -p relay-tests --test e2e
cargo test --locked -p relay-tests --test fanout
```

When touching the desktop UI or updater, check `app/smoke.py` (or `smoke-mac.py` / `smoke-windows.py`) and `cargo test --locked -p agent-relay --test update`.
