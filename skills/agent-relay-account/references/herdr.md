# herdr

Checked against herdr 0.9.5 docs (herdr.dev/docs/configuration, /docs/agents). Not run end to end.

herdr runs agents in terminal panes; it has no account or provider settings of its own. A relay account in herdr is a pane that starts the agent with the relay account.

## Panes by hand

In a herdr pane, run `relay claude` or `relay codex` (see `shell.md`). Nothing to configure.

## A key that opens a relay pane

Config file: `~/.config/herdr/config.toml` (`$HERDR_CONFIG_PATH` when set). Back it up, then add (keep the person's existing `[[keys.command]]` entries, and pick keys they do not use):

```toml
[[keys.command]]
key = "prefix+alt+c"
type = "pane"
command = "HERDR_AGENT=claude /absolute/path/to/relay claude"
description = "Claude (relay)"

[[keys.command]]
key = "prefix+alt+x"
type = "pane"
command = "HERDR_AGENT=codex /absolute/path/to/relay codex"
description = "Codex (relay)"
```

`HERDR_AGENT` tells herdr which agent runs in the pane, so its status still shows; set it on these commands only. Use the absolute path of `relay` (`command -v relay`).

## Codex client name

`relay codex` runs the Codex CLI, which sends its own client name: nothing for the admin to add.
