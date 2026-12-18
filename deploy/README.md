# Agent Relay on one VM

Five containers from [compose.yaml](compose.yaml), looked after by one script, [relay](relay):

| Service | What it does | Memory limit |
| --- | --- | --- |
| `caddy` | HTTPS on ports 80 and 443, the only published ports. Passes WebSocket and event streams unbuffered. | 128 MB |
| `gateway` | `relay-gateway`: dashboard, invites, the app socket, routing. Built from this checkout ([Dockerfile](Dockerfile)), runs as uid 10001. | 256 MB |
| `db` | PostgreSQL 17 (`postgres:17-alpine`), the gateway's state. No published port: only the gateway reaches it, on the private compose network. | 192 MB |
| `bugsink` | Error reports from the gateway and the apps, at `/bugsink/`. Admin only. | 512 MB |
| `victorialogs` | Every gateway log line, searchable by request id, at `/logs/`. Admin only. | 384 MB |

**Just the gateway?** [compose.standalone.yaml](compose.standalone.yaml) runs `caddy`, `gateway` and `db` only (576 MB of memory limits, about 100 MB in use), with logs in `deploy/relay logs` and no error tracker. Set `RELAY_STACK=standalone` in `deploy/.env` and every `deploy/relay` command below uses it; the Bugsink and VictoriaLogs parts are skipped. [docs/HOSTING.md](../docs/HOSTING.md) is the step-by-step guide for either stack, with a prompt to hand to a coding agent.

All state lives in one folder, `/srv/agent-relay` by default, one subfolder per service. The gateway's own state (people, devices, invites, shares, budgets, usage) is in PostgreSQL (`postgres/`); the gateway's folder keeps app releases and log uploads. A gateway that kept `state.json` before moves it into the empty database on its first start, in one transaction, and renames the file to `state.json.migrated`. The v1 gateway's files (systemd units, installer, tunnel) are in `deprecated/deploy/` for reference; v1 donor and consumer scripts get `410 Gone` from this gateway, and their users join again with an invite.

## 1. The VM

Ubuntu 22.04 or 24.04, 2 GB of RAM and 15 GB of free disk are enough (budget below). Install Docker Engine with the compose plugin, version 2.24 or newer (`docker compose version`), from Docker's own packages, and get this repository:

```bash
curl -fsSL https://get.docker.com | sudo sh     # Docker's apt repository, Engine and the compose plugin
sudo usermod -aG docker "$USER" && newgrp docker
git clone https://github.com/DebopamParam/agent-relay.git && cd agent-relay
```

Nothing else may listen on ports 80 and 443 (`sudo ss -ltnp 'sport = :80 or sport = :443'`). An old v1 gateway on 127.0.0.1:8787 can keep running beside this stack until it is retired: this gateway listens only inside the compose network.

## 2. DNS

Add an `A` record (and `AAAA` for IPv6) for your subdomain, for example `relay.example.com`, pointing at the VM. If the zone is on Cloudflare, start with "DNS only" (grey cloud); section 5 switches to Cloudflare's proxy.

## 3. Settings and first start

```bash
deploy/relay init
```

This writes `deploy/.env` (mode 600) from [.env.example](.env.example) with a new dashboard admin token and database password (`RELAY_DB_PASSWORD`), writes `deploy/bugsink.env` (mode 600, full stack only) with Bugsink's secret key and its admin password, and makes the data folders. It prints the admin token and the Bugsink login; both stay in those files. Then edit `deploy/.env`:

```bash
RELAY_DOMAIN=relay.example.com
RELAY_PUBLIC_URL=https://relay.example.com
```

The other settings are explained in the file; the defaults suit most teams. Start:

```bash
deploy/relay up
```

The first start builds the gateway image (a few minutes), starts the services (the database first; the gateway waits until it is healthy and creates its tables), waits until they are healthy, creates the gateway's project in Bugsink and points the gateway's error reports at it (`RELAY_SENTRY_DSN` in `deploy/.env`). Caddy gets a Let's Encrypt certificate as it starts.

**Check.** `curl https://relay.example.com/health` answers `{"ok": true}`. Log in at `https://relay.example.com/login` with the admin token. **Settings → Observability → Send a test error** should show up in Bugsink within a few seconds. `deploy/relay status` shows the containers, their health, memory and disk.

## 4. Firewall

Allow only SSH, HTTP and HTTPS:

```bash
sudo ufw allow 22/tcp && sudo ufw allow 80/tcp && sudo ufw allow 443/tcp && sudo ufw allow 443/udp && sudo ufw enable
```

Docker publishes Caddy's ports itself, past `ufw`; nothing else is published, so nothing else is reachable. A cloud provider's firewall in front of the VM is better still.

## 5. Cloudflare proxied mode

Behind Cloudflare's proxy (orange cloud) the VM's address stays hidden. One setting switches Caddy to it:

1. In Cloudflare, set **SSL/TLS → Overview** to **Full (strict)**, and make an origin certificate under **SSL/TLS → Origin Server → Create Certificate** for `relay.example.com`.
2. Save it on the VM, readable by root only:
   ```bash
   sudo install -d -m 700 /srv/agent-relay/caddy/data/certs
   sudo install -m 600 /dev/stdin /srv/agent-relay/caddy/data/certs/origin.pem   # paste the certificate, then Ctrl-D
   sudo install -m 600 /dev/stdin /srv/agent-relay/caddy/data/certs/origin.key   # paste the private key, then Ctrl-D
   ```
3. In `deploy/.env` set `RELAY_EDGE=cloudflare` and keep `RELAY_QUEUE_SECONDS` below 100 (Cloudflare ends a request with no answer after 100 seconds). Then `deploy/relay up`.
4. Turn the DNS record to **Proxied**.

In this mode Caddy takes the visitor's address from `CF-Connecting-IP`, and only when the connection comes from one of Cloudflare's published ranges; it drops every other connection, so the origin cannot be reached around Cloudflare (origin lock-down). For a second wall, allow 443 at the firewall from Cloudflare's ranges only (<https://www.cloudflare.com/ips/>); the same ranges are in [Caddyfile](Caddyfile), to refresh when Cloudflare changes them. WebSockets and the dashboard's event stream work through Cloudflare: the gateway pings both well inside Cloudflare's 100-second idle limit.

To go back, set `RELAY_EDGE=auto`, turn the record to **DNS only**, and `deploy/relay up`.

## 6. Errors and logs

- **Bugsink** at `https://relay.example.com/bugsink/`: log in to the dashboard first, then with the Bugsink login from `deploy/bugsink.env`. Errors from the gateway and from the apps (forwarded by the gateway, tagged with the device) arrive scrubbed of headers, bodies, cookies, query strings, users, addresses and anything shaped like a key. Kept 30 days, at most `BUGSINK_MAX_EVENTS` (10,000).
- **VictoriaLogs** at `https://relay.example.com/logs/` (its web UI) for the dashboard admin. Every request has an id (`req_…`, also in the `X-Relay-Request-Id` answer header and in the app's log); `rid:"req_…"` finds all its lines. Kept 30 days and at most 3 GiB.
- **Logs from a device.** On **People**, each computer has **Ask for logs**: the app uploads its own log, scrubbed, as a zip, which the admin downloads there. A person can send theirs with **Send logs** in the app, or `relay send-logs`. Uploads are deleted after 30 days.

- **Slack alerts** (optional): set `RELAY_SLACK_WEBHOOK` (the Slack app's incoming webhook) and `RELAY_SLACK_BOT_TOKEN` for name lookups, or `RELAY_SLACK_BOT_TOKEN` and `RELAY_SLACK_CHANNEL` with the bot invited to the channel, in `deploy/.env` (bot scopes `chat:write` and `users:read`; see the README's "Slack alerts") and run `deploy/relay up`. The gateway then reaches `https://hooks.slack.com/` and `https://slack.com/api/` out of the VM. A message Slack refuses shows in VictoriaLogs as `event:slack_failed` with Slack's error code, such as `not_in_channel` or `invalid_auth`.

Only the dashboard admin reaches Bugsink and VictoriaLogs: Caddy asks the gateway whether the visitor's cookie is an admin login before passing anything on.

## 7. Backup, restore and moving to another VM

```bash
deploy/relay backup                    # writes /srv/agent-relay/backups/agent-relay-<time>.tar.gz
deploy/relay backup /some/other/dir
```

One consistent `.tar.gz` (mode 600) of everything: the gateway's database as a `pg_dump` (`postgres/agent_relay.sql`, one snapshot taken while it runs; it starts the database alone for the dump if the stack is down); the gateway's releases and log uploads (each written by an atomic rename, so the copy is consistent); Bugsink's database through SQLite's online backup; VictoriaLogs' files, taken while it is stopped for a moment (the gateway keeps its log lines in memory meanwhile and sends them after); Caddy's certificates; and `deploy/.env` and `deploy/bugsink.env`. It holds the admin token and every device's key, so keep it like a password. A nightly copy off the VM is a good habit:

```bash
( crontab -l 2>/dev/null; echo '17 3 * * * cd ~/agent-relay && deploy/relay backup >/dev/null && find /srv/agent-relay/backups -name "*.tar.gz" -mtime +14 -delete' ) | crontab -
```

**Restore** goes into an empty data folder, as on a fresh VM:

```bash
deploy/relay restore agent-relay-<time>.tar.gz
```

It restores `deploy/.env` and `deploy/bugsink.env` from the backup unless they exist, puts the data in place with the right owners, starts the database alone and loads the dump into it with `psql`, then starts the stack. A backup from before the database holds `gateway/state.json` instead, which the gateway moves into the new database on its first start. It refuses a data folder that already holds data: stop the stack and move the old folder away first.

**Moving to another VM:** set it up as in sections 1 and 4, copy the backup over, `deploy/relay restore`, then point DNS at the new VM. Devices reconnect by themselves; nobody joins again. `tests/compose_drill.sh` runs this drill end to end on one machine.

## 8. Updates

```bash
git pull
deploy/relay update     # backs up first, then pulls the pinned images, rebuilds the gateway and restarts
```

An older deployment (state in `state.json`) gets a `RELAY_DB_PASSWORD` in `deploy/.env` and a `postgres/` folder on its first `update` or `up`; the gateway then moves `state.json` into the new database and keeps the file as `state.json.migrated`.

The gateway image is built on the server with one compile job at the lowest priority, so a shared server's other services keep their CPU; it takes a few minutes. `up` builds it only when it is missing. On a dedicated machine, `RELAY_BUILD_JOBS=4 deploy/relay update` builds faster.

Image versions are pinned in `compose.yaml`; a newer Caddy, Bugsink or VictoriaLogs arrives with a change to that file. The database follows `postgres:17-alpine`, so `update` brings PostgreSQL 17's minor releases; a new major version is a dump and restore, never an in-place image change. App releases go into `/srv/agent-relay/gateway/releases/` (see `app/README.md`).

Other commands: `deploy/relay down` stops everything (the data stays), `deploy/relay logs [service]` follows logs, `deploy/relay status` shows health, memory and disk.

## 9. Memory and disk budget

| | Limit | Measured by `tests/compose_drill.sh` after its traffic |
| --- | --- | --- |
| caddy | 128 MB | about 60 MB |
| gateway | 256 MB | about 10 MB |
| db | 192 MB | about 30 to 40 MB (`shared_buffers=32MB`, at most 30 connections) |
| bugsink | 512 MB | about 340 MB |
| victorialogs | 384 MB | about 65 MB |
| **All** | **1.45 GB** | about 520 MB |

The standalone stack is `caddy`, `gateway` and `db`: 576 MB of limits, about 100 MB in use.

Bugsink is the largest; it runs one background worker (`SNAPPEA_NUM_WORKERS=1`) to stay within its limit. These are readings after a short drill, not after a day of real traffic: read them again on the VM with `deploy/relay status`.

Disk: VictoriaLogs stops at 3 GiB and drops days past 30; Bugsink keeps at most 10,000 events (a few hundred MB at most); log uploads are at most 50 MB each and go after 30 days; the gateway's state is a few MB. Docker keeps each container's own output to 30 MB. With the images (about 650 MB) and the build cache, plan for 6 GB, plus backups.

## Troubleshooting

- **`deploy/relay up` waits on Bugsink.** Its first start migrates its database, up to a minute. `deploy/relay logs bugsink` shows why it stops.
- **No certificate.** The DNS record must point at the VM, and port 80 must be reachable, for Let's Encrypt. `deploy/relay logs caddy`.
- **The dashboard shows no live updates through a proxy.** It falls back to polling `/api/state`; behind Cloudflare, check that the record is proxied and `RELAY_EDGE=cloudflare`.
- **The gateway restarts with "Cannot reach the database" or "refused the connection".** `deploy/relay logs db`. The password PostgreSQL holds is the one `RELAY_DB_PASSWORD` had when `postgres/` was first made; if `deploy/.env` changed since, set it back, or run `docker compose -f deploy/compose.yaml exec db psql -U relay -d agent_relay -c "ALTER USER relay PASSWORD '<new>'"`.
- **The subnet is taken.** Set `RELAY_SUBNET` and `RELAY_CADDY_IP` in `deploy/.env` to a free range.
