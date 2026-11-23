# A terminal, or an app that takes a command

Tested in Agent Relay's end-to-end test.

- Terminal: `relay claude` and `relay codex` start the agent on the relay (arguments pass through). Optional aliases in the shell's rc file: `alias claude-relay='relay claude'`.
- An app that takes a binary path: a wrapper script, `chmod 755`, set as the app's Claude Code or Codex binary:

  ```sh
  #!/bin/sh
  exec <absolute path of relay> claude "$@"
  ```

- An app that needs the proxy (it sets its own home): `exec <accounts.<agent>.command> "$@"` in the script instead, `chmod 700` since it holds the key.

Codex's CLI sends its own client name; only apps that run `codex app-server` need `--client-name` in the check.
