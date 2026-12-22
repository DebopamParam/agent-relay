# A terminal, or an app that takes a command

For `"gateway": "circle"` in `relay account --json`, keep the same account settings. Check availability with `relay circle peers`, and update your display name with `relay circle name <name>` (alias `my_name`, up to 40 characters). Start the local proxy with `relay serve`. The launchers `relay codex`, `relay claude` and `relay agy` can also start it for one command.

Tested in Agent Relay's end-to-end test.

- Terminal: `relay claude`, `relay codex`, and `relay agy` start the agent on the relay (arguments pass through). Optional aliases in the shell's rc file: `alias claude-relay='relay claude'`.
- An app that takes a binary path: a wrapper script, `chmod 755`, set as the app's Claude Code or Codex binary:

  ```sh
  #!/bin/sh
  exec <absolute path of relay> claude "$@"
  ```

- An app that needs the proxy (it sets its own home): `exec <accounts.<agent>.command> "$@"` in the script instead, `chmod 700` since it holds the key.
- Windows: `accounts.<agent>.command` is a PowerShell line (it puts the variables back when the agent ends). For an app that takes a binary path, a `claude-relay.cmd` next to nothing else, containing `@"<absolute path of relay.exe>" claude %*`; keep it in the person's own folders.

Codex's CLI sends its own client name; only apps that run `codex app-server` need `--client-name` in the check.
