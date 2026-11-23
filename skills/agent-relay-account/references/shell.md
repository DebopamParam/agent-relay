# A terminal, or any app that takes a command

Works everywhere `relay` is installed. Tested with Claude Code and Codex in the Agent Relay end-to-end test.

## Plain terminal

`relay claude` and `relay codex` already start the agent with the relay account (arguments pass through) and need no running proxy. Shorter names, if the person wants them: add to their shell's rc file (`~/.zshrc`, `~/.bashrc`; back it up first):

```sh
alias claude-relay='relay claude'
alias codex-relay='relay codex'
```

Plain `claude` and `codex` keep using the person's own logins.

## An app that takes a binary or command path

Make wrapper scripts, so the app starts the agent with the relay account. Use the absolute path of `relay` (`command -v relay`): apps started from a desktop often lack the terminal's `PATH`.

`~/.local/bin/claude-relay`:

```sh
#!/bin/sh
exec /absolute/path/to/relay claude "$@"
```

`~/.local/bin/codex-relay`:

```sh
#!/bin/sh
exec /absolute/path/to/relay codex "$@"
```

`chmod 755` both, then set the app's Claude Code or Codex binary to the script. Each start opens its own connection to the relay, so the app does not depend on the proxy.

If the app must reach a fixed address instead (it runs the CLI with its own home or environment), use `accounts.<agent>.command` from `relay account --json`, which sets the environment and starts the CLI, and keep the proxy running:

```sh
#!/bin/sh
exec <accounts.claude.command> "$@"
```

That line holds the local key, so make the script `chmod 700`.

## Codex client name

`codex` and `codex exec` send Codex's own client name and need nothing. If the app runs `codex app-server`, it sends its own name; see step 5 of the skill.
