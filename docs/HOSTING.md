# Hosting an Agent Relay gateway

This guide takes a gateway from an empty Linux server to day-to-day running. It is written
for a coding agent (Claude Code, Codex, Cursor and others) working on the server, and for
the person supervising it. Section 1 is a prompt you can paste into your agent; the rest of
the guide is the reference the agent follows, and that you can follow by hand.

[deploy/README.md](../deploy/README.md) is the shorter operator reference for the same
scripts. [SECURITY.md](SECURITY.md) explains what each part protects.

## What runs

Two Compose stacks, both run with the same script, [`deploy/relay`](../deploy/relay):

| Stack | File | Containers | RAM (limits / in use) |
| --- | --- | --- | --- |
| **Standalone** (`RELAY_STACK=standalone`) | [`deploy/compose.standalone.yaml`](../deploy/compose.standalone.yaml) | `caddy`, `gateway`, `db` | 576 MB / about 100 MB |
| **Full** (`RELAY_STACK=full`, the default) | [`deploy/compose.yaml`](../deploy/compose.yaml) | the same, plus `bugsink` (error reports) and `victorialogs` (searchable logs) | 1.45 GB / about 520 MB |

- **`caddy`** is the only container with published ports (80 and 443). It gets an HTTPS
  certificate by itself, or serves Cloudflare's origin certificate.
- **`gateway`** is `relay-gateway`: the dashboard, invites, the app socket and routing. It
  is built from this checkout and runs as an unprivileged user (uid 10001).
- **`db`** is PostgreSQL 17 (`postgres:17-alpine`), tuned for low RAM
  (`shared_buffers=32MB`, `max_connections=30`, `work_mem=2MB`, 192 MB limit). It holds the
  gateway's state: people, computers, invites, shares, budgets, Gateway-direct grants and
  usage history. **It publishes no port.** Only the gateway reaches it, over the private
  `relay` Docker network, with `RELAY_DATABASE_URL`. Each save is one transaction.
  Gateway-direct access tokens are never written to it: they stay in the gateway's memory.

All data lives under one folder, `RELAY_DATA_DIR` (default `/srv/agent-relay`):

```
/srv/agent-relay/
  postgres/       the database (owned by uid 70, mode 700)
  gateway/        releases/ (app updates), logs/ (log uploads from devices)
  caddy/          certificates
  backups/        deploy/relay backup output
  bugsink/ victorialogs/   full stack only
```

## 1. Prompt for your coding agent

Copy this prompt into your coding agent, running on the server (over SSH) with `sudo`.
Replace the four values in angle brackets first.

````text
You are setting up an Agent Relay gateway on this Linux server. The repository is
https://github.com/DebopamParam/agent-relay. Follow docs/HOSTING.md in it exactly, and its
rules: never print secrets back to me except the dashboard admin token at the end, never
publish the database port, never edit files in deprecated/.

My choices:
- Domain: <relay.example.com>  (its DNS A record already points at this server)
- Stack: <standalone | full>   (standalone = Caddy + gateway + PostgreSQL only, ~100 MB RAM in use;
                                full adds Bugsink and VictoriaLogs)
- Edge: <auto | cloudflare | tunnel>  (auto = Let's Encrypt via Caddy; cloudflare = Cloudflare
                                proxy with an origin certificate; tunnel = Cloudflare Tunnel,
                                no inbound ports)
- Gateway-direct providers: <none | codex | codex,claude | codex,claude,antigravity>

Do this:
1. Check the server: Linux, at least 1 GB RAM free (2 GB for the full stack), 10 GB disk,
   ports 80/443 free (`sudo ss -ltnp 'sport = :80 or sport = :443'`). Install Docker Engine
   with the compose plugin 2.24+ if missing (`curl -fsSL https://get.docker.com | sudo sh`).
2. `git clone https://github.com/DebopamParam/agent-relay.git && cd agent-relay`
3. `deploy/relay init` - this writes deploy/.env (mode 600) and generates RELAY_ADMIN_TOKEN
   and RELAY_DB_PASSWORD. Do not change RELAY_DB_PASSWORD afterwards.
4. Edit deploy/.env:
   RELAY_STACK=<standalone|full>
   RELAY_DOMAIN=<relay.example.com>
   RELAY_PUBLIC_URL=https://<relay.example.com>
   RELAY_EDGE=<auto|cloudflare|local>   (local for a Cloudflare Tunnel, see docs/HOSTING.md)
   If Gateway-direct providers are not "none":
     RELAY_HOSTED_ACCESS_TOKENS=1
     RELAY_HOSTED_PROVIDERS=<the providers>
   If people will use an app that runs `codex app-server` under its own name (for example
   T3 Code), add that exact name: RELAY_CODEX_CLIENTS=<name>
   If you switched to the full stack after init, run `deploy/relay init` again so it
   writes deploy/bugsink.env.
5. For edge=cloudflare, install the origin certificate as in docs/HOSTING.md section 3.
   For edge=tunnel, set up cloudflared as in docs/HOSTING.md section 3.
6. `deploy/relay up` (the first build takes several minutes; RELAY_BUILD_JOBS=<cores>
   speeds it up on a dedicated machine).
7. Firewall: allow only 22, 80, 443 (tcp) and 443/udp (`ufw`), or only 22 with a tunnel.
8. Verify, and show me the output of each:
   - `deploy/relay status` (all containers healthy, "database: OK")
   - `curl -fsS https://<relay.example.com>/health`
   - `docker port $(docker compose -p agent-relay -f deploy/<compose file> ps -q db)` prints
     nothing (the database is not published)
9. Add a nightly backup cron job as in docs/HOSTING.md section 6.
10. Tell me: the dashboard URL (https://<domain>/login), the admin token (from deploy/.env),
    where backups go, and anything that failed.
````

## 2. Before you start

- A Linux VM (Ubuntu 22.04 or 24.04 works well) with 1 GB of RAM for the standalone stack or
  2 GB for the full stack, and 10 to 15 GB of free disk.
- A subdomain, such as `relay.example.com`, with an `A` (and `AAAA` for IPv6) record pointing
  at the VM. With a Cloudflare Tunnel, the tunnel creates the record instead.
- Docker Engine with the compose plugin, version 2.24 or newer:

  ```bash
  curl -fsSL https://get.docker.com | sudo sh
  sudo usermod -aG docker "$USER" && newgrp docker
  git clone https://github.com/DebopamParam/agent-relay.git && cd agent-relay
  ```

## 3. Settings and secrets

```bash
deploy/relay init
```

`init` copies [`deploy/.env.example`](../deploy/.env.example) to `deploy/.env` (mode 600). It
generates:

| Setting | What it is |
| --- | --- |
| `RELAY_ADMIN_TOKEN` | The dashboard login, 32 random characters. It is printed once and stays in `deploy/.env`. |
| `RELAY_DB_PASSWORD` | The database password, 32 letters and digits, so `RELAY_DATABASE_URL` needs no escaping. PostgreSQL stores it the first time it creates its data folder. To change it later, run `ALTER USER` first (see Troubleshooting). |
| `deploy/bugsink.env` | Full stack only: Bugsink's secret key and admin login. |

Then set the site in `deploy/.env`:

```bash
RELAY_STACK=standalone              # or full
RELAY_DOMAIN=relay.example.com
RELAY_PUBLIC_URL=https://relay.example.com
RELAY_EDGE=auto                     # auto | cloudflare | local
```

The compose files build the gateway's `RELAY_DATABASE_URL` themselves, as
`postgres://${RELAY_DB_USER}:${RELAY_DB_PASSWORD}@db:5432/${RELAY_DB_NAME}` (defaults `relay`
and `agent_relay`). Do not set it in `deploy/.env`.

### How visitors reach the gateway

- **`RELAY_EDGE=auto`** (default): Caddy gets a Let's Encrypt certificate. Port 80 must be
  reachable from the internet. If the zone is on Cloudflare, set the record to "DNS only".
- **`RELAY_EDGE=cloudflare`**: Cloudflare's proxy (orange cloud) hides the VM's address. Set
  **SSL/TLS → Full (strict)**, create an origin certificate, and save it on the VM:

  ```bash
  sudo install -d -m 700 /srv/agent-relay/caddy/data/certs
  sudo install -m 600 /dev/stdin /srv/agent-relay/caddy/data/certs/origin.pem   # paste, Ctrl-D
  sudo install -m 600 /dev/stdin /srv/agent-relay/caddy/data/certs/origin.key   # paste, Ctrl-D
  ```

  Keep `RELAY_QUEUE_SECONDS` below 100, because Cloudflare ends requests that have no
  answer after 100 seconds. Caddy then drops every connection that does not come from
  Cloudflare's address ranges.
- **Cloudflare Tunnel** (no inbound ports, no public IP): set `RELAY_EDGE=local`. Bind
  Caddy's ports to loopback only by setting `RELAY_HTTP_PORT=127.0.0.1:8080` and
  `RELAY_HTTPS_PORT=127.0.0.1:8443`. Then run `cloudflared` on the host with an ingress rule
  for your hostname:

  ```yaml
  # /etc/cloudflared/config.yml
  tunnel: <tunnel id>
  credentials-file: /etc/cloudflared/<tunnel id>.json
  ingress:
    - hostname: relay.example.com
      service: https://127.0.0.1:8443
      originRequest:
        originServerName: relay.example.com
        noTLSVerify: true        # Caddy's own CA (RELAY_EDGE=local) on the loopback hop
    - service: http_status:404
  ```

  Caddy sees every visitor as `cloudflared`. The gateway blocks an address for 15 minutes
  after ten wrong admin tokens or invites, so with a tunnel a burst of bad attempts locks
  out everyone for that time. Prefer `cloudflare` mode when the VM can accept inbound 443.
  WebSockets and the dashboard's event stream work through the tunnel.

### Optional settings

```bash
# Gateway-direct: donors may opt a login in, so the gateway calls the provider itself with
# that login's short-lived access token, held in memory only (never in the database).
# Needs an https RELAY_PUBLIC_URL. Enable a provider only where its terms allow this.
RELAY_HOSTED_ACCESS_TOKENS=1
RELAY_HOSTED_PROVIDERS=codex,claude,antigravity
RELAY_HOSTED_MAX_OFFLINE_SECONDS=43200

# Apps that run `codex app-server` under their own client name (exact names, comma-separated).
RELAY_CODEX_CLIENTS=T3 Code

# Pool policy; the defaults suit most teams.
RELAY_ACCOUNT_CEILING=90      # no account is used past this % of its limit
RELAY_QUEUE_SECONDS=90        # how long a request waits for a free donor
RELAY_CODEX_MODELS=           # optional model allowlists (or set them in Settings)
RELAY_CLAUDE_MODELS=
```

Slack alerts (`RELAY_SLACK_*`) are described in the [README](../README.md#slack-alerts-optional).

## 4. Start and verify

```bash
deploy/relay up
```

The first `up` builds the gateway image. This takes several minutes with one compile job.
Use `RELAY_BUILD_JOBS=4 deploy/relay up` on a dedicated machine. Compose then:

1. starts `db` and waits until `pg_isready` passes;
2. starts `gateway`, which connects with retry and backoff (for up to 90 seconds), creates
   its tables if they are missing, and loads its state;
3. starts `caddy` once the gateway is healthy;
4. on the full stack, creates the gateway's project in Bugsink.

Check that:

```bash
deploy/relay status                          # every container healthy, "database: OK", memory
curl -fsS https://relay.example.com/health   # {"ok": true}
docker port "$(docker compose -p agent-relay -f deploy/compose.standalone.yaml ps -q db)"   # prints nothing
```

Firewall: `sudo ufw allow 22/tcp && sudo ufw allow 80/tcp && sudo ufw allow 443/tcp && sudo ufw allow 443/udp && sudo ufw enable`.
With a tunnel, allow 22 only.

**Moving from `state.json`.** A gateway that ran before with `state.json` (an older
deployment, or a `RELAY_DATA` folder copied in) moves it into the empty database on its first
start, in one transaction. It then renames the file to `state.json.migrated`, and
`usage.json` to `usage.json.migrated`. `deploy/relay up` and `update` also add
`RELAY_DB_PASSWORD` to an older `deploy/.env`.

## 5. Running the relay day to day

### Sign in

Open `https://relay.example.com/login` and enter `RELAY_ADMIN_TOKEN`. A sign-in lasts 12
hours; **Log out** ends it. Ten wrong tokens from one address block that address for 15
minutes.

### Invite people

Press **Add person**. Enter the person's name and the computer's name, then choose what that
computer does:

- **Shares**: which agents (Codex, Claude Code, Antigravity), and the most it may give of
  each 5-hour and weekly limit, from 1% to 90% (default 90%). The person can set a lower
  share in the app, but never a higher one.
- **Uses**: a token budget per hour and per day, and the number of requests at once.

You get a one-use invite link, `https://relay.example.com/join#inv_…`. Send it privately. It
expires after 7 days if it is not used (`RELAY_SETUP_KEY_DAYS`). The dialog follows it from
made to opened, joined and connected. Add each of a person's computers the same way.

### Change caps and budgets

**People** lists everyone with their computers, roles, online state, app version and what
they used from and gave to the pool. Open a person to change a computer's share caps
(donor %) or budgets (tokens per hour and per day, requests at once). You can also revoke an
unused invite, ask a computer for its logs, mute their Slack alerts, or remove the computer.
Every change is saved in the database at once.

### The Pool tab

**Settings → Show the pool in the apps** (off by default) gives every joined app a
read-only **Pool** tab. It shows who shares each agent and in what state, what is left of
each share, the person's own budget, and the dashboard's main view. It never shows keys,
logins, invites, addresses or prompts. Turning the setting off hides the tab at once.

### Pause and resume

**Pause relay** in the dashboard's top bar (also under **Settings**) refuses new requests
with 503. Requests already running finish, and the dashboard stays up. Press **Resume relay**
to route again. The pause survives restarts.

### Other settings

**Settings** also sets the minimum app version (now, in 24 hours, or a warning only), shows
the models seen for each agent, limits each agent to a list of models, and shows whether
error reports and Slack are set up. App releases go into
`/srv/agent-relay/gateway/releases/` ([app/README.md](../app/README.md#releases-and-updates)).

### Logs

- `deploy/relay logs gateway` (or `caddy`, `db`) follows a container's output. Gateway lines
  are JSON with an `event` name, and request lines carry the request id as `rid`.
- On the full stack, the admin can also open `https://relay.example.com/logs/` (VictoriaLogs)
  and `https://relay.example.com/bugsink/` (error reports).

## 6. Database, backup and restore

### Look inside the database

```bash
docker compose -p agent-relay -f deploy/compose.standalone.yaml exec db \
  psql -U relay -d agent_relay -c '\dt relay_*'
```

| Table | Rows |
| --- | --- |
| `relay_meta` | totals, minimum version, model allowlists, Slack settings, Pool tab and pause switches, usage history, `schema_version`, `initialized` |
| `relay_donors` | one per sharing role, by id |
| `relay_consumers` | one per using role, by id, with its budget |
| `relay_devices` | one per joined computer, by id |
| `relay_invites` | one per invite, by id (a hash only, never the link) |
| `relay_hosted_grants` | one per Gateway-direct grant (metadata only, never a token) |

Every row is `(key or id, position, data JSONB, updated_at)`. `updated_at` changes only when
that row's data changed. Change state through the dashboard, not with SQL: the gateway
holds the state in memory and overwrites the tables on its next save.

### Backup

```bash
deploy/relay backup                 # /srv/agent-relay/backups/agent-relay-<time>.tar.gz
deploy/relay backup /other/dir
```

The backup is one `.tar.gz` (mode 600). It holds `postgres/agent_relay.sql`, a `pg_dump`
taken from the running database as one consistent snapshot (if the stack is down, the script
starts the database alone for the dump); the gateway's releases and log uploads; Caddy's
certificates; `deploy/.env`; and on the full stack, Bugsink's and VictoriaLogs' data. It
contains the admin token, the database password and every device's public key, so keep it
like a password. A nightly copy:

```bash
( crontab -l 2>/dev/null; echo '17 3 * * * cd ~/agent-relay && deploy/relay backup >/dev/null && find /srv/agent-relay/backups -name "*.tar.gz" -mtime +14 -delete' ) | crontab -
```

Copy backups off the VM as well.

### Restore (or move to a new VM)

```bash
deploy/relay restore agent-relay-<time>.tar.gz
```

Restore needs an empty data folder, as on a fresh VM. It restores `deploy/.env` unless one
exists, makes the folders with the right owners, starts `db` alone, loads the dump with
`psql -v ON_ERROR_STOP=1`, and then starts the stack. A backup from before the database
holds `gateway/state.json`, which the gateway moves in on its first start. To move to a new
VM, restore there and point DNS at it. Devices reconnect by themselves, and nobody needs to
join again.

## 7. Updates

```bash
git pull
deploy/relay update
```

`update` backs up first, pulls the pinned images (Caddy, `postgres:17-alpine` for PostgreSQL
17 minor releases, and on the full stack Bugsink and VictoriaLogs), rebuilds the gateway and
restarts. The gateway creates any new tables itself. To move to a new PostgreSQL major
version, back up, change the image, restore into an empty data folder. Never point a newer
major version at the old `postgres/` folder.

## 8. Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| `docker compose` stops with `run deploy/relay init, or set RELAY_DB_PASSWORD` | `deploy/.env` has no database password (`deploy/relay up` and `update` add one by themselves). Run `deploy/relay init`, which keeps existing values. |
| The gateway restarts with `Cannot reach the database at postgres://relay:[redacted]@db…` | `db` is not healthy. Check `deploy/relay logs db`: the disk may be full, or `postgres/` may have the wrong owner. `deploy/relay up` sets the owner to uid 70 and mode 700 again. |
| `The database at … refused the connection: … password authentication failed` | `RELAY_DB_PASSWORD` changed after the database was created. Put the old value back, or set the new one in the database: `docker compose -p agent-relay -f deploy/<file> exec db psql -U relay -d agent_relay -c "ALTER USER relay PASSWORD '<new>'"`, then `deploy/relay up`. |
| Log lines say `db_save_failed` with a code | The database refused or dropped a write. The gateway keeps the newest state, retries with backoff over a new connection, and logs `db_save_recovered` when a write lands. Codes are SQLSTATE: `53100` means the disk is full, and `57P01` means the database restarted. |
| No certificate | The DNS record must point at the VM, and port 80 must be reachable (`auto`). Check `deploy/relay logs caddy`. |
| The dashboard shows no live updates | A proxy buffers the event stream. The dashboard falls back to polling. With Cloudflare, use `RELAY_EDGE=cloudflare`. |
| `/bugsink/` or `/logs/` answers 502 once signed in | You are on the standalone stack, which has neither service. |
| The subnet is taken | Set `RELAY_SUBNET` and `RELAY_CADDY_IP` in `deploy/.env` to a free range. |
| Memory | `deploy/relay status` reads each container's cgroup. The database uses about 30 to 40 MB at these settings. |

## 9. What protects what

- Only Caddy publishes ports. The gateway and the database listen on the compose network
  alone, and the database connection never leaves it, so it is plain TCP.
- `deploy/.env` (admin token, database password) is mode 600. The data folders are mode
  700, each owned by its service's user.
- The database URL's password is never logged. Error text passes the scrubber in
  `crates/provider/src/scrub.rs` (`url_credentials`), and the gateway logs only SQLSTATE
  codes for database errors.
- Gateway-direct access tokens live only in the gateway's memory. A restart wipes them, and
  the donor's app sends a fresh one.

See [SECURITY.md](SECURITY.md) (D3b, D4, S4, and "2026-12-18 · Gateway state in
PostgreSQL") for the full reasoning.
