# herdr

From herdr 0.9.5's docs; not run end to end. herdr runs agents in panes and has no accounts, so the account is a pane started with `relay claude` or `relay codex`.

For a key that opens one, add to `~/.config/herdr/config.toml` (`$HERDR_CONFIG_PATH`), with keys the person does not use:

```toml
[[keys.command]]
key = "prefix+alt+c"
type = "pane"
command = "HERDR_AGENT=claude <absolute path of relay> claude"
description = "Claude (relay)"
```

Same for Codex (`HERDR_AGENT=codex … codex`). Verify: `relay account check --json`.
