# To do

Work that is agreed but not built. Remove an item when it ships.

## Direct mode: no gateway, machines find each other

Decided: use Tailscale for the network. Donors and consumers on one tailnet talk to each other without a gateway in the middle.

- `relay share --listen`: the sharing app accepts requests itself, on its tailnet address only.
- `relay codex|claude --donors <host,host,...>`: the using app picks a donor and moves to another when one is full, limited or gone. The placement rules the gateway uses today (pinned sessions, fair load, the account ceiling, the usage estimate) move into the consumer for this mode.
- The donor must do what the gateway does today before it trusts a request: check the device key, rebuild the body from the allowlist, apply the caps, and hold each consumer to its budget. A consumer is still never trusted.
- Each route still serves only its own provider, for sub-agents too.
- Who may connect is a Tailscale ACL plus the device keys. There is no dashboard and no global view in this mode; each donor keeps its own counts.
- No new crates for it. Tailscale stays outside the code: the app only binds to and dials tailnet addresses.
- Gateway mode stays as it is. Direct mode is a second way to run, not a replacement.

Open questions: how a consumer learns the donor list (a flag, a file, or tailnet tags), and how budgets are shared when several donors each count on their own.

## Dashboard

- Serve the fonts from the gateway instead of Google Fonts.
- `gateway/web/app.css` now styles only the presentation deck and still carries the old dashboard's rules. Cut it down.
- The deck's flow diagram (`flow.js`) still uses the old look.

## Not yet proven against the real providers

- Queueing, failover, the account ceiling and the usage estimate have only run against the stand-in providers.
- Long waits in the queue (up to `RELAY_QUEUE_SECONDS` with no bytes sent) have not been tried with the real CLIs.
- The shared queue is first come, first served. It is not weighted per consumer.
