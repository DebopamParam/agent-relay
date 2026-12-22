# Agent Relay

**Share spare Claude Code, Codex and Antigravity capacity with people you trust.** Choose which logins to share, set limits and pause from the desktop app. When you need capacity, use the relay alongside your personal account. Your coding agent and its tools run on your own computer.

**[Download Agent Relay for macOS, Windows or Linux](https://agent-relay.debopamchowdhury.com)** · [Private circles](#private-circles) · [Team pool](#team-pool) · [Other apps](#other-apps) · [CLI & advanced](#cli--advanced)

[![12-second loop showing the wide desktop app, Alice and Bob pairing, and traffic on the live board](docs/design/app-shots/desktop-demo.gif)](site/video/github-demo/assets/desktop.png)

[Full-size desktop screenshot](site/video/github-demo/assets/desktop.png) · [App and installer screenshots](docs/design/app-shots/) · [Video sources](site/video/)

> [!WARNING]
> This is a demo. Only share logins you have permission to use this way. A friend or gateway handling a request can read your code and prompts and change the response, including tool calls. Keep your agent’s sandbox and approvals enabled. Read the [security model](docs/SECURITY.md) before connecting.

| Choose | What you need | Who sets the limits |
| --- | --- | --- |
| **Private circle** | Two online apps and a private invite. No VPN or server to deploy. | Each friend sets permissions, token caps and slots. |
| **Team pool** | A self-hosted gateway and one invite per computer. | The admin sets caps and budgets. Each owner chooses how much to share within those caps. |

<a id="private-circles"></a>
## Option 1 · Private P2P circles

For a quick start, set aside 30 seconds to pair once both apps are open and you’re on a call. Each computer can pair with up to ten friends. Start from **+ New connection → Private Circle** in the desktop app or `relay web` (you can keep multiple saved circles and Team Gateways in one app home, with one workspace active at a time).

1. **Alice creates a circle.** Enter a circle name and your display name (founder names also appear on invite previews), select **Create circle**, then **Copy a new invite**. Send it privately to Bob and keep the app running. The code works once and expires in ten minutes.
2. **Bob joins.** Paste the code under **Join a friend’s circle**, review the verified admin and recommendations preview, enter your display name, and select **Join circle**. Compare the four words in person or on a call. If any word differs, revoke the pairing.
3. **Both approve.** Check **All four words match**, choose permissions independently and select **Approve friend**. Once both sides approve, each person’s display name appears automatically (and if someone edits their name later under **Manage → Edit name** or `relay circle name`, friends see the updated name alongside who they joined as). To let Bob use Alice’s quota, Alice enables **Contribute to Pool** for Bob. Bob enables **Use Pool** for Alice. Failover can send prompts to any friend with that permission.
4. **Alice turns on sharing.** Under **Shared accounts & limits**, toggle on one or more authorized accounts per agent (including extra login folders via **Add a folder…**), adjust per-account 5-hour and weekly stop-at ceilings, and optionally customize rolling circle-wide token caps under **Advanced pool caps**. Sharing starts off; when one account hits 429 or its stop-at ceiling, requests fail over to other shared accounts for that agent (or to another friend in the circle). **Live usage & activity** shows realtime requests, per-friend usage, and recent activity. Use one sharing device per provider account.

Look for **Ready · Direct** or **Ready · Encrypted relay**. iroh’s public relays help peers meet and carry encrypted traffic when a direct connection fails. QUIC protects both paths end to end. The selected friend and provider see plaintext, peers may learn each other’s IP addresses, and public relay availability and capacity can vary.

**Who runs it.** The circle's ID names its founder's key, so every app can check who the admin is. Alice can name up to three co-admins, hand the role over, and write a welcome with recommended caps. Bob sees who runs the circle before joining. These are recommendations: an admin cannot see, change or turn on anything on somebody else's computer, and Bob's caps change only when Bob chooses to use the recommended ones. A circle made before v0.2.6 has no verified admin until each person picks one.

Pair separately with each friend. Bob and Charlie need their own pairing to keep working together when Alice leaves. **Revoke** disconnects one friend immediately. **Stop circle** disconnects everyone until you start it again.

<a id="team-pool"></a>
## Option 2 · Team pool

**Have an invite?** Open the link, review the gateway and your permissions, then select **Open in Agent Relay** or click **+ New connection → Team Gateway** in the sidebar. Review the shares and press **Start**. Nothing is shared before that. Keep multiple Team Gateways and multiple Private Circles saved side-by-side in the sidebar **Workspaces** switcher — click **Pause active workspace** or switch between independent screens at any time (strictly one workspace runs at a time, or run `relay use gateway [ID] | circle [ID] | pause`). You can skip the hosting steps.

### Host a gateway

Use a Linux server you control with Docker Compose and a domain pointed at it. The containerized Rust gateway routes requests and enforces budgets, backed by an isolated **PostgreSQL 17** container (`db`) on the private Docker network with **no published host ports**.

- **Standalone stack (`RELAY_STACK=standalone`)** — Caddy (HTTPS) + Rust gateway + isolated PostgreSQL 17 container (`deploy/compose.standalone.yaml`, ~100 MB RAM in use, 576 MB limits).
- **Full stack (`RELAY_STACK=full`)** — adds Bugsink (error reports) and VictoriaLogs (logs) via `deploy/compose.yaml`.

See [docs/HOSTING.md](docs/HOSTING.md) for the full agent-first setup & day-2 operations guide, and [deploy/README.md](deploy/README.md) for Compose internals.

### Agent setup prompt

Replace the example domain and paste this into Claude Code, Codex, Antigravity, or another coding agent with access to your server.

```text
Set up a self-hosted Agent Relay team pool for relay.example.com on this server.
Use https://github.com/DebopamParam/agent-relay and follow docs/HOSTING.md,
deploy/README.md, and docs/SECURITY.md.
Check DNS, available ports (80/443), Docker Compose, and existing data before changing anything.
Use the documented HTTPS stack (RELAY_STACK=standalone for Caddy + gateway + isolated
PostgreSQL 17, or RELAY_STACK=full to include Bugsink and VictoriaLogs).
Verify the gateway uses PostgreSQL and the db container publishes zero host ports.
Preserve existing settings and backups. Keep generated credentials in private files
on the server. Never paste tokens or invite links into chat or commit them.
Leave Gateway-direct off unless I explicitly ask for it. Verify deploy/relay status,
HTTPS /health, and /login.
Tell me where to retrieve the admin token locally, how to back up and restore,
and how to invite the first two people from the dashboard.
```

### Invite the team

1. **In the dashboard**, sign in at `https://relay.example.com/login` and select **Add person**. Add Alice’s computer with **Shares** and choose agents and five-hour and weekly caps. Add Bob’s with **Uses** and set hourly, daily and parallel budgets. A device can do both. Group each person’s computers under one name. The gateway excludes their own accounts when routing their requests.
2. **Send each link privately.** A link works once and expires after seven days by default. The dashboard tracks it from creation through connection. Each participant can [download the app](https://agent-relay.debopamchowdhury.com) or use the installer on the gateway’s invite page if the operator has staged releases.
3. **On Alice’s desktop**, open **This computer → Logins**. Turn **Share** on for each login you want to offer. Choose **Adjust shares** to change either window. Each starts at 70% or the admin’s cap, whichever is lower. **Pause sharing** stops new work. Closing the window keeps the tray app running.
4. **On Bob’s desktop**, open **Relay account**. Check for **Connected**, then choose **Set up another app** or copy a terminal command. Open **Pool** to see capacity if the admin enabled **Settings → Show the pool in the apps**.

![Gateway dashboard showing a selected donor, live traffic, share meters and recent activity](docs/images/dashboard.png)

The board shows which computers are serving each other. Select a device to follow its connections. Use **People** to adjust caps, budgets and invites, or **Pause relay** to suspend new requests across the pool.

## Gateway-direct and remote owner control

**Local machine** is the default. Your computer must stay online to serve requests. If the operator enables Gateway-direct for a provider, you can opt in separately for each login.

1. In **This computer → Logins**, choose **Serve requests from → Gateway-direct (access token only)**. Review the trust notice, confirm and select **Enable Gateway-direct**.
2. Choose **Copy remote owner link** and save it on a trusted device. Anyone with this private `/owner` link can pause the login, adjust shares or select **Stop & wipe token**. Wiping stops running requests and disables the grant. To return to local sharing, wipe first and turn **Share** on again.
3. Check the status in the app or board. **Gateway-direct (verified upstream)** means the gateway calls the provider over HTTPS. It holds the short-lived access token in RAM. Your refresh token stays on your device, which renews the login while online. Sharing stops when the token expires or the offline window closes, whichever comes first.

Requests use the gateway’s address. A compromised gateway could copy the access token and use it outside your limits until it expires. Revoke access with the provider if you suspect a copy was made.

<a id="other-apps"></a>
## Use in other coding apps

Keep Agent Relay running. On a gateway computer with **Uses** or an active Private Circle, open **Other apps**, select your editor and copy the setup prompt into a coding agent on that computer. It uses the app’s local setup skill. Review its proposed changes and run the account check, or follow the [manual account steps](#manual-account-setup).

| App | How the relay fits |
| --- | --- |
| [T3 Code](skills/agent-relay-account/references/t3code.md) | Add a separate provider instance for Claude Code, Codex or Antigravity. |
| [Zed](skills/agent-relay-account/references/zed.md) | Add named Claude or Codex agents through ACP. |
| [VS Code and Cursor](skills/agent-relay-account/references/vscode.md) | Use the integrated terminal. Changing the Claude extension’s environment affects every window. |
| [Conductor](skills/agent-relay-account/references/conductor.md) | Set the environment for a repository. All chats in that repository use it. |
| [herdr](skills/agent-relay-account/references/herdr.md) | Open a pane running the relay command. |

## CLI & advanced

### Launch an agent

With the corresponding CLI installed, run one of these commands. Each starts that agent through the relay. Bare `claude`, `codex` and `agy` continue to use your personal accounts.

```sh
relay claude
relay codex
relay agy
```

For Codex and Claude Code, install the CLIs with `npm install -g @openai/codex @anthropic-ai/claude-code`. Use the Antigravity CLI or T3 Code’s bundled binary for Gemini. The app home defaults to `~/.config/agent-relay`, `~/Library/Application Support/Agent Relay` on macOS or `%APPDATA%\Agent Relay` on Windows. Set `RELAY_APP_HOME` to keep memberships separate. Signed desktop app updates default to `https://agent-relay.debopamchowdhury.com` (works for both Private Circles and self-hosted gateways) and can be changed in **Settings → Updates** (Official, Joined gateway, Custom HTTPS URL, or Off) or overridden via `RELAY_UPDATE_URL` (compile-time default: `RELAY_DEFAULT_UPDATE_URL`).

The `.deb` puts `relay` on the PATH. With the AppImage, on a Mac or on Windows, the app's **Install the relay command** button does it: a copy in `~/.local/bin`, a link in `/usr/local/bin` (macOS asks for the password), or on Windows the app's `bin` folder added to your own PATH, which terminals opened after that find (the uninstaller takes it off again). On Windows, `relay claude` and `relay codex` run npm's `claude.cmd` and `codex.cmd`, and the shell line `relay account` prints is for PowerShell. The key and files live in `%APPDATA%\Agent Relay`, readable only by you, SYSTEM and Administrators.

### Commands and headless Linux

`relay` (crate `app/core`, installed with the desktop app or downloaded standalone as `relay_<version>_linux_<arch>.tar.gz` from `/get/app`) runs without a GUI:

```bash
relay join 'https://relay.example.com/join#inv_…'  # once per computer; key in ~/.config/agent-relay (mode 600)
relay use gateway | circle [ID] | pause            # switch active workspace (strictly one runs at a time)
relay leave                                        # disconnect from the joined gateway and clear local device credentials
relay web install                                  # install & start 24/7 systemd user service + web UI on 127.0.0.1:47900
relay web                                          # run the full web app in foreground (forward via ssh -L 47900:127.0.0.1:47900 <host>)
relay web url                                      # show the browser link and SSH command
relay web status                                   # check the user service
relay web uninstall                                # remove the user service
relay share                                        # share this computer's logins; --slots, --stop-at PCT, owner page on 127.0.0.1:47900
relay codex                                        # launch Codex through the pool
relay claude                                       # launch Claude Code through the pool
relay agy                                          # launch Antigravity through the pool
relay serve                                        # local proxy on 127.0.0.1:47800 for apps that start the CLI
relay share --serve                                # both at once, over one socket
relay status                                       # connected, refused or offline, and whose logins these are; --json for scripts
relay owner pause codex                            # the owner's own controls
relay send-logs                                    # send this computer's log to the relay admin
relay ask-donors                                   # ask donors on the relay's Slack channel to come online
relay pool                                         # who shares what is left, when the admin shows the pool in the apps; --json
relay account                                      # the relay account for other apps: home, environment, shell line; --json
relay account check                                # is everything in place? no tokens spent; --json, --client-name
relay skill path                                   # where the skill for your coding agent is (relay skill print: its text)
```

`relay share` prints a link to the local owner page, where the owner can pause agents and set shares up to the admin's caps.

The launchers pass arguments through. Codex and Claude Code use separate relay profiles and connect to the local loopback proxy.

### Private circles from the terminal

On the first computer, run the following commands.

```sh
relay circle create "Friday Club"
relay circle start
```

Leave it running and run `relay circle invite` in a second terminal. On the friend's computer, run `relay circle join` and paste the code on stdin to keep it out of shell history. The positional form `relay circle join <invite-code>` also works. Run `relay circle start` there too. In another terminal on each computer, run `relay circle peers`. Replace the example ID and phrase with the ones you verified.

```sh
# Donor
relay circle approve abcdef123456 --phrase "spider canyon spring raven" --share
relay circle limits --providers codex,claude,antigravity --5h 1000000 --week 4000000 --slots 2

# Consumer, using the donor's ID
relay circle approve 123456abcdef --phrase "spider canyon spring raven" --receive
relay codex
relay claude
relay agy
```

Use both flags to share both ways. Repeating `approve` replaces the permissions. Add `--label "Friend"` to give a friend a local display name, and `--5h 500000 --week 2000000 --slots 1` to change an individual friend's defaults. Use `--providers none` with the same limits command (or `relay circle pause` / `resume`) to stop new spending. Run `relay circle list` to see saved circles, `relay circle create "Name" --new` to add another circle, `relay circle name <name> [--circle ID]` (alias `my_name`, up to 40 characters) to set or update your own display name, `relay use gateway | circle [ID] | pause` to switch active workspaces without deleting memberships, `relay circle revoke <id>` to disconnect a friend, `relay circle clear-invites` to invalidate unused invites, `relay circle stop` to stop a running circle, or `relay circle leave` to remove a circle. Use only one sharing device and app home per provider account.

```sh
relay circle preview                       # read an invite (paste it) before joining; changes nothing
relay circle name "Alice Chen"             # set or update your display name (alias: my_name)
relay circle policy show                   # the admins' welcome and recommended caps
relay circle policy set --welcome "Be kind" --pool-5h 1000000 --pool-week 4000000 --invites admins
relay circle policy apply --pool           # copy the recommended caps into your own limits
relay circle admin show                    # who runs the circle
relay circle admin add <id>                # up to three co-admins; remove <id> takes one off
relay circle admin transfer <id> --confirm # hand the role over; cannot be undone
```

`policy set`, `admin add`, `admin remove` and `admin transfer` are for the circle's admin (a co-admin may set the policy). `create` and `join` take `--my-name NAME` (up to 40 characters), which mutually approved friends see automatically (for founders, that name also appears on invite previews). `join` takes `--use-pool-cap` and `--use-member-cap` to start with the recommended caps, and `--allow-non-admin` for an invite from someone the admins asked not to invite. In a circle from before v0.2.6, `relay circle admin claim` offers you as its admin and `relay circle admin pin <id>` trusts one.

`relay serve` also starts an existing circle. Launchers reuse its loopback proxy or start it for the duration of the CLI. Bare agent commands keep using their own logins. `relay account --json` reports `"gateway": "circle"`. The client check tests local compatibility without spending quota. For an app with a custom Codex client name, set `RELAY_CODEX_CLIENTS` to the actual name on both computers before starting.

Limits count input plus output tokens across selected providers. Admission reserves canonical request bytes plus 128,000 tokens for Codex or 8,192 for Claude and Antigravity. Set caps high enough for at least one reservation. Provider usage replaces the estimate on completion. Interrupted or unmetered work keeps its reservation. These are local admission limits. Provider billing, images and uncapped Codex outputs can differ. See [security decisions](docs/SECURITY.md) for the trade-offs.

### Manual account setup

1. Keep the local proxy running with the app or `relay serve` (127.0.0.1:47800; `--port` to change, and `relay account` finds it). Its key stays the same across restarts; `--new-key` replaces it.
2. `relay account` prints, for each agent, the home folder, the environment and a one-line shell command (`--json` for scripts; schema in [docs/API.md](docs/API.md#relay-account)). The app shows the same under **Other apps → Set it up by hand**, the key hidden until **Show key**. Add an account in the app with them.
3. In a circle, `relay account check` checks local compatibility. In gateway mode, it checks the join, the profiles, the proxy, the key and the gateway, and asks the gateway whether it accepts each agent's client name, without spending tokens. Each failure comes with what to do.
4. In gateway mode, the gateway must accept the app’s Codex client name. Codex's own CLI is always accepted; an app that runs `codex app-server` sends its own name (T3 Code sends `T3 Code`). `relay account check codex --client-name 'T3 Code'` tells you, and prints the line for the relay admin, for example `RELAY_CODEX_CLIENTS=T3 Code`; the admin adds it to the gateway's settings and restarts it. A refused app also shows in the gateway log as `client_unknown` with the name it sent.

<details>
<summary>Set up another app with the bundled skill</summary>

The easy way is to let a coding agent do it. The app keeps the `agent-relay-account` skill in its own folder (`<app home>/skills/agent-relay-account/`, current with the app), and its **Other apps** tab has a prompt to copy that names it, for example:

```text
Read the skill at /home/alice/.config/agent-relay/skills/agent-relay-account/SKILL.md and follow it to set up Agent Relay as a separate account in T3 Code.
```

Give it to Claude Code, Codex, OpenCode or any agent on that computer. The agent reads `relay account --json`, finds the app's settings, backs up each file it edits and shows the diff, adds the account and ends with `relay account check`. Nothing is installed into the agent's own folders. In a terminal, `relay skill path` prints the folder; for an agent that cannot read files, **Copy skill** in the app (or `relay skill print`) gives the whole text. The recipes, and what each was checked against, are in [skills/agent-relay-account/](skills/agent-relay-account/).

</details>

### Hosting and environment variables

See [docs/HOSTING.md](docs/HOSTING.md) and [the environment template](deploy/.env.example) for gateway settings. Setting `RELAY_STACK=standalone` selects `deploy/compose.standalone.yaml` (Caddy, gateway, and isolated PostgreSQL 17 container: 576 MB memory limits, ~100 MB in use). Both Compose stacks pass `RELAY_DATABASE_URL` (`postgres://user:password@db:5432/agent_relay`) over the private Docker network with zero published database ports. Keep `RELAY_DB_PASSWORD` secret. Use `RELAY_TEST_DATABASE_URL` only with a disposable database for `gateway/tests/db.rs`. Without `RELAY_DATABASE_URL`, a local gateway uses `state.json` in `RELAY_DATA`.

The full Docker stack (`deploy/compose.yaml`) also includes Bugsink for error reports and VictoriaLogs for logs. Caddy handles HTTPS. The default data directory is `/srv/agent-relay`. Run the following on a fresh server.

```bash
git clone https://github.com/DebopamParam/agent-relay.git && cd agent-relay
deploy/relay init      # writes deploy/.env (admin token, database password) and deploy/bugsink.env, prints the admin token
# set RELAY_DOMAIN, RELAY_PUBLIC_URL (and optionally RELAY_STACK=standalone) in deploy/.env
deploy/relay up
```

[docs/HOSTING.md](docs/HOSTING.md) walks through hosting and day-2 operations with a ready-to-copy agent prompt. [deploy/README.md](deploy/README.md) covers a fresh Ubuntu VM, DNS, the firewall, Cloudflare's proxy, backup, restore, moving servers, updates and the memory budget. Check with `curl https://relay.example.com/health`, then log in at `https://relay.example.com/login` with the admin token.

The dashboard and its API need an admin login. It lasts 12 hours, and logging out ends it. Ten wrong admin tokens or invites from one address block that address for 15 minutes.

Gateway-direct is off by default. Operators can enable it per provider in `deploy/.env` when `RELAY_PUBLIC_URL` uses HTTPS and the provider’s terms allow this use.

```bash
RELAY_HOSTED_ACCESS_TOKENS=1
RELAY_HOSTED_PROVIDERS=codex            # comma-separated: codex, claude, antigravity
RELAY_HOSTED_MAX_OFFLINE_SECONDS=43200  # how long a login serves after its app went away
```

<details>
<summary>Gateway paths, proxies and observability</summary>

| Variable | Purpose |
| --- | --- |
| `RELAY_WEB` | Dashboard directory. Defaults to `gateway/web` in the build checkout. |
| `RELAY_RELEASES` | Folder served at `/get/app`. Defaults to `releases` under `RELAY_DATA`. |
| `RELAY_SENTRY_DSN`, `RELAY_SENTRY_ENVIRONMENT` | Destination and environment for scrubbed error reports in Bugsink or Sentry. |
| `RELAY_LOG_URL` | VictoriaLogs JSON-lines endpoint that receives a copy of each log line. |
| `RELAY_TRUSTED_PROXIES` | Reverse proxies whose `X-Real-IP` headers the gateway accepts. |
| `RELAY_SLACK_WEBHOOK`, `RELAY_SLACK_BOT_TOKEN`, `RELAY_SLACK_CHANNEL` | Optional Slack alert settings, described below. |
| `RELAY_SLACK_API` | Local stand-in Slack API for tests. Only `http://127.0.0.1:…` is accepted. |

</details>

<details>
<summary>Invites, admin controls and the read-only Pool tab</summary>

On the dashboard, **Add person** asks for their name and the computer's, then what that computer does: **Shares** (which agents, and the maximum share of each 5-hour and weekly limit, from 1% to 90% and defaulting to 90%) and/or **Uses** (tokens per hour and per day, requests at once). It makes one invite link, `https://relay.example.com/join#inv_…`, to send them; it works once, and stops working after 7 days if unused (`RELAY_SETUP_KEY_DAYS`). The dialog then follows it from made to opened, joined and connected. Add each of a person's computers the same way, under the same person.

**People** lists everyone with their computers, roles, online state, app version, logins that could not be renewed, and what they used from and gave to the pool in the last hour and day; there the admin changes a computer's share caps or budgets, revokes an invite, asks a computer for its logs, or removes it. **Settings** sets the minimum app version (now, in 24 hours, or a warning only), shows the models seen per agent, and can limit each agent to a list of models.

**Settings → Show the pool in the apps** (off by default) gives every app a read-only **Pool** tab: who is sharing each agent and in what state, what is left of each share and when it resets, the person's own budget, and below that the dashboard's main view. Each shared account has its own row under its agent, labeled with the person's and computer's names. **Left for you** leaves out all the accounts on your computers. The view omits account emails, login folders, keys, invites, addresses and prompts. `relay pool` prints the same summary in a terminal (`--json` for scripts). The Pool map keeps consumers and donors connected to the gateway in a small window, with smaller cards and meters. Turning it off hides the tab at once.

The admin can also pause or resume the whole relay with **Pause relay / Resume relay** in the dashboard's top bar (or **Settings → Relay**): new consumer requests receive 503 while the dashboard stays reachable so you can turn routing back on any time.

</details>

<details>
<summary>Optional Slack alerts and update reminders</summary>

The gateway can post three kinds of message to one Slack channel, through a Slack bot:

- **Ask donors to come online.** A person whose computer uses the pool presses **Ask donors to come online** on the app's **Relay account** tab (or runs `relay ask-donors`) when no donor is free. The message names them and the agents with no free donor, and mentions the people who could share one of those agents but are not sharing it now; those people's apps also show a notice. The admin has the same button under **Settings → Slack alerts**.
- **Login could not be renewed.** When a computer reports that it could not renew a login and it is still not renewed 10 minutes later, the channel hears which computer and agent, with its owner mentioned, and the computer's app shows it too. At most once per computer and agent every 12 hours.
- **Release announcements & update reminders.** When a new app release lands in `<RELAY_DATA>/releases/latest.json` (whose concise release notes `app/release.sh` reads automatically from `RELEASES.json`), the gateway automatically posts one Slack announcement once the upload settles, listing what changed, mentioning everyone on older versions, and pushing an in-app update notice to connected outdated computers (the gateway persists `announced_release` across restarts). Under **Settings → Updates**, the admin can also press **Notify outdated on Slack** manually (at most once a minute).

Set it up: make a Slack app at api.slack.com/apps, give its bot the scopes `chat:write` and `users:read`, and install it in the workspace. Then, in `deploy/.env`, either set `RELAY_SLACK_WEBHOOK` to the app's incoming webhook for the channel, with `RELAY_SLACK_BOT_TOKEN` (the bot token, `xoxb-…`) so people can be found by their Slack name, or set `RELAY_SLACK_BOT_TOKEN` and `RELAY_SLACK_CHANNEL` (the channel id, `C0123ABCD`) and invite the bot to the channel. Then `deploy/relay up`. **Settings** shows whether Slack is set up. The webhook URL and the token are secrets: never logged, shown or saved in the state file. Messages carry names and counts only, never prompts or logins.

Limits: a person may ask at most once every 12 hours, across all their computers (the app then says when the next ask is possible). The admin's own button is not limited, except one press a minute. In a person's panel on **People**, the admin sets their Slack user (a name as Slack shows it, `@name`, or a member id such as `U0123ABCD`; the gateway looks it up and shows who it found, never an email), and mutes their alerts for 24 hours, 7 days or until turned back on. A muted person's app says that the admin paused their Slack alerts, and until when.

</details>

<details>
<summary>App installation, Windows security prompts and startup</summary>

The link opens the invite page, which says who the invite is for and what it lets the computer do, offers the app for their system (Linux `.deb` and `.AppImage`, a macOS `.dmg` for Apple Silicon and Intel with the first-launch steps for an app not notarized yet, a Windows installer with the SmartScreen step for an installer not signed yet) and, once it is installed, an **Open in Agent Relay** button (a `relay://join/…` link), or the link to paste into the app. The app shows the gateway, their name and what they are invited to do, and starts each share at 70% or the admin's cap if it is lower. The owner can set each share from 0% to that cap before they press **Start**. Nothing is shared before that.

On Windows the installer is for the person only: it needs no administrator and installs into `%LOCALAPPDATA%\Agent Relay`. It is not code-signed yet, so the first time Windows says *Windows protected your PC*: click **More info**, then **Run anyway** (and **Keep** if the browser warns about the download). Updates install without asking. Uninstall it under **Settings → Apps**; its box *Delete the application data* also removes the app's home (`%APPDATA%\Agent Relay`, with the device key). Windows' Smart App Control, when it is on, blocks unsigned programs outright and has no Run anyway; such a computer waits for a signed build. Details: [docs/design/windows.md](docs/design/windows.md).

The app starts with the computer and shows its state in the tray (sharing, paused, needs attention or offline). **Keep logins fresh** is on by default. The owner can pause an agent or change its 5-hour and weekly shares under **This computer**. If the owner has never chosen a share, the device shares 70%, even when an admin's saved cap is higher. A lower cap reduces the default, and the gateway reduces any saved cap above 90% to 90%. Closing the window keeps it running; Quit in the tray menu stops it.

In a wide window, **This computer** shows active logins side by side. Each login shows its last reported usage. Open **Adjust shares** for its controls or **Login details** for its folder and renewal time.

</details>

<details>
<summary>Login discovery, renewal and sharing multiple accounts</summary>

When sharing Codex, Agent Relay checks each enabled login’s usage directly with OpenAI every three minutes, including while sharing is idle or stopped. Errors increase the wait between checks. The Logins card shows the percentages OpenAI last reported and explains when a window has no current reading.

With the Antigravity CLI installed (or T3 Code's bundled Antigravity binary), run `relay agy` to use Gemini through the pool. Your own `agy` keeps using your personal Google sign-in. The admin enables Antigravity share caps on the donor. The donor uses its personal Google sign-in from Antigravity or an Antigravity profile in T3 Code. **This computer → Logins** shows Google's own groups, remaining quota and resets. **Keep logins fresh** asks Antigravity to renew an expired sign-in in place. If the CLI is missing or renewal fails, open Antigravity and sign in on the donor.

The app reads login files in place.

- **Codex:** `$CODEX_HOME/auth.json`, or `~/.codex/auth.json` (on Windows `%USERPROFILE%\.codex\auth.json`). On macOS, a login Codex keeps in the keychain is read there too (macOS asks once; choose **Always Allow**). On Linux and Windows, if Codex stores its login in the OS keychain or Credential Manager, set `cli_auth_credentials_store = "file"` in its `config.toml` and sign in again.
- **Claude Code:** `~/.claude/.credentials.json` (or `$CLAUDE_CONFIG_DIR/.credentials.json`; on Windows `%USERPROFILE%\.claude\.credentials.json`); on macOS, the login keychain, where Claude Code keeps it ([docs/design/macos.md](docs/design/macos.md)).

When a login expires within 5 minutes, the app renews it in place with the agent's own CLI, and reports "login could not be renewed" when that does not work. The app finds the CLI on the PATH of the person's login shell, so this works when it was opened from the Finder or at login.

The app’s Logins rows and `relay status` show the account's email and plan when available. The gateway holds the emails of shared accounts in memory for the admin dashboard and configured renewal alerts. Emails stay out of the Pool tab, logs, disk state and error reports.

### Share a second login

Open **Logins** in the app, turn on **Share** beside each login you want to offer, and set its
5-hour and weekly shares. Each account starts at 70% or the admin's cap for that agent and
window, whichever is lower. You can raise or lower each account's share within that cap.
The app checks the normal CLI homes, environment settings, shell
configuration and nearby login folders. If a login is missing, choose **Add a folder…** and
enter its CLI home. **Copy prompt** gives a coding agent instructions for finding the path.
When multiple folders identify the same account, the app groups folders with a login
file or Keychain item separately from folders with only old account details.

In a terminal, use `relay share --codex-home ~/.codex-work --claude-home ~/.claude-work`.
Use `--antigravity-home` for Antigravity. Repeat any of these flags for more folders. The flags add to the logins the command normally
shares. Each login is renewed in its own folder. Select an email in the app or the admin
dashboard to reveal it, and select it again to hide it.

</details>

<details>
<summary>Build, sign and distribute updates</summary>

`app/release.sh <dir>` builds the app on the build machine, signs it with the key in `TAURI_SIGNING_PRIVATE_KEY`, and writes the installers and `latest.json` into `<dir>`; copy that to the gateway's releases folder (`$RELAY_DATA/releases`). The invite page and `/get/app` offer the newest installer, and the app updates itself from the gateway after checking the signature against the public key built into it. The private key stays on the build machine, never on the gateway. See [app/README.md](app/README.md#releases-and-updates).

</details>

### Try it on one machine

```bash
git clone https://github.com/DebopamParam/agent-relay.git && cd agent-relay
cargo build --locked --release -p relay-gateway -p relay-core
RELAY_ADMIN_TOKEN=local-admin-token-123 RELAY_PUBLIC_URL=http://127.0.0.1:8787 target/release/relay-gateway   # http://127.0.0.1:8787
```

Sign in with the token, select **Add person**, and join with the invite link it makes: `target/release/relay join '<link>'`, then `relay share` or `relay claude`. To see the dashboard with simulated traffic and no real logins, run `cargo run -p relay-tests --bin ui-fixture` and open http://127.0.0.1:8765 (token `relay-dev`).

## Security and architecture

Read the [threat model and security decisions](docs/SECURITY.md), [architecture and request flow](docs/ARCHITECTURE.md), [gateway hosting options](#host-a-gateway) and [API contract](docs/API.md). Agent Relay is available under the [MIT License](LICENSE).

<details>
<summary>How the gateway routes requests, handles failures and protects owners</summary>

```
 Using computer              VPS                          Sharing computer           Providers
┌──────────────────┐         ┌─────────────────┐         ┌────────────────┐         ┌───────────┐
│ coding agent     │  one    │ relay-gateway   │  one    │ Agent Relay    │  login  │ OpenAI    │
│ + Agent Relay    │◄═══════►│ policy, budgets │◄═══════►│ app swaps in   │────────►│ Google    │
│   local proxy    │  WebSocket sticky routing │WebSocket│ the device's   │◄────────│ Anthropic │
└──────────────────┘         └─────────────────┘         │ login          │ stream  └───────────┘
                                                          └────────────────┘
```

Each computer runs the **Agent Relay** app (or its terminal twin, `relay`) and keeps one WebSocket open to the gateway, signed in with a device key made when it joined.

- **Logins stay home.** The sharing app dials out to the gateway, so it works behind NAT, and its logins never leave the computer. If a donor chooses Gateway-direct, the gateway holds that login’s short-lived access token in memory. The refresh token stays on the donor’s computer.
- **Sessions stick.** The gateway keeps each agent session on the same donor, so the provider's prompt cache keeps hitting. A session moves when its donor uses up that agent's share or hits the provider's limit. A provider limit benches only until the provider says to retry, or until the full window resets: a 5-hour limit does not wait for the weekly reset. A session idle for longer than the cache lasts (5 minutes by default) has nothing left to lose, so it may also move, if its donor is at least a quarter more loaded than the least loaded one.
- **Partial answers stay partial.** If a stream ends before its final event or reports an error, the relay marks it failed and stops. It never replays output on another account. Provider outages leave the account eligible. For Codex limits, the relay also checks the provider’s retry and reset times.
- **Load is shared fairly.** A session that needs a donor goes where the load is lowest for the share that donor still offers. Load is counted in tokens, not sessions, so one long thread weighs more than several small sub-agents, and a donor sharing 40% takes twice the work of one sharing 20%.
- **Shares per agent.** One computer can share Codex, Claude Code and Antigravity, each with its own slice of the 5-hour and weekly limits, for example 20% and 10%. Requests still running, and use the provider has not reported yet, count against the share at a deliberately low estimate of tokens per percent point, so many requests at once cannot overshoot it. A donor that runs nothing may always take one request, so a single large one can still pass the share a little.
- **The owner comes first.** No donor takes new work once its account's own total use, in either window, reaches 90% (`RELAY_ACCOUNT_CEILING`), whatever its share. The owner can pause an agent or adjust its shares up to the admin's caps at any time in the app. The dashboard shows that agent, and a donor kept out only by the ceiling, as **At ceiling**.
- **Busy donors queue, they do not fail.** Each donor serves as many requests at once as it has slots (2 by default). When every donor is full, requests wait for the next free slot, oldest first, up to `RELAY_QUEUE_SECONDS` (240 by default). A session waits for a slot on its own donor, where its cache is, for up to `RELAY_PIN_WAIT_SECONDS` (30) before it moves to a free one. A computer that goes offline is noticed within seconds and its requests go elsewhere.
- **A broken donor login does not reach the user.** If the provider rejects a donor's login, or the app cannot read it or reach the provider, the request goes to another donor and that donor is set aside until its login changes. The app keeps logins fresh with the agent's own CLI before they expire.
- **Separate profiles.** The using computer gets its own Codex and Claude Code profiles for the relay. Its personal `~/.codex` and `~/.claude` are not touched.
- **One provider per agent.** Codex takes OpenAI models, Claude Code takes Claude models, and Antigravity takes Gemini models. The gateway and the sharing app both refuse anything else.
- **The gateway trusts nothing the user's client sends:**
  - It accepts only the request fields the real agents send, and caps effort and output size. Antigravity can fall back to a lower effort. If the donor only offers higher tiers, the request returns 404.
  - It refuses provider-hosted tools other than search.
  - It holds each computer to hourly, daily and parallel budgets.
  - Each computer joins once with an invite link, which then stops working, and signs in with a device key that never leaves it.
  - The dashboard flags anything unusual, for a day after it was last seen; the admin can dismiss a computer's flags. A request the agent cancels itself shows as cancelled, not failed.
- **Sub-agents fan out.** When a thread spawns sub-agents, each one is routed as a session of its own, so one thread's sub-agents spread over the pool and each still stays on its donor. A sub-agent that inherits its parent's history leans toward the parent's donor, where that history is already cached; set `RELAY_CACHE_AFFINITY=0` to spread regardless. A sub-agent can run on another model of the same provider, never on the other provider's.
- **A person's own computers never serve them.** All of a person's computers are under one name, and the gateway never sends their requests to their own account.

</details>

## Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| The app says a login is missing | Choose **Add a folder…** under **Logins**, or pass `--codex-home`, `--claude-home` or `--antigravity-home` to `relay share`. |
| Codex answers, but every command or patch fails with `bwrap: loopback: Failed RTM_NEWADDR` | Codex's sandbox cannot start inside Docker or gVisor. The container is the isolation there, so run `relay codex --sandbox danger-full-access`, or give the container `--cap-add SYS_ADMIN --security-opt seccomp=unconfined`. Keep the sandbox on laptops. |
| `403 This route only serves the Codex client` | The CLI sent a client name the gateway does not know. The gateway log records it as `client_unknown`; add it to `RELAY_CODEX_CLIENTS` on the gateway and restart it. |
| `400` naming a field | A newer CLI sent a request field that is not on the allowlist. See "Rules" in [AGENTS.md](AGENTS.md). |
| `429 no capacity` | No donor is online with a share left for that agent, below the account ceiling and signed in. The dashboard shows why: **Share used** (share or provider limit), **At ceiling** (the owner's own use is near the limit), **Login rejected**, **Provider unreachable**, **Not signed in** or **Offline**. A person's own computers never serve them. If every donor is only busy, the request waits instead; a 429 after a long wait means the queue was full for `RELAY_QUEUE_SECONDS`. |
| A computer shows **Login rejected** | The provider refused its login and the app could not renew it. Open the affected CLI and sign in on that computer; the app offers it again within seconds. |
| The app shows **Update required** | The admin set a minimum app version. The app updates itself from the gateway; or download the newest from the invite page. |
| Sub-agents fail with `429` and "requests running; that is its limit" | Each sub-agent is a parallel request. Raise the computer's parallel limit under **People** to at least the number of sub-agents plus one. Codex also caps its own threads; raise it with `-c agents.max_threads=16`. |
| All sub-agents land on one donor | The pool has one donor, or only one donor shares that agent. |
| Dashboard shows a computer offline that is running | Reload the page. Behind a buffering proxy the dashboard polls instead of streaming. |

## Development

<details>
<summary>Demo runbook</summary>

1. The day before: open Codex and Claude Code once on the sharing computer so their logins are fresh. Do one full request through the relay with each.
2. Before the meeting: start the app on the sharing computer, open the dashboard on the presenting screen, and check that the computer shows **Ready** with both agents.
3. Open `/present` for the deck. Arrow keys or space to move through it. The **Live** slide opens the dashboard.
4. On the using computer, run `relay claude` (or `relay codex`) and give it a small real task. Watch the request cross the diagram to Anthropic (or OpenAI).
5. Ask a follow-up in the same session. The dashboard shows it as **pinned** and the cache-hit rate goes up.
6. Select **Add person** to show the invite.
7. Open **People** to show the budget meters. Lower a computer's limit to show the gateway stopping it, whatever its client sends.
8. If the sharing computer is offline or out of quota, the user gets a clear "no capacity" message and the dashboard shows why.

</details>

See [AGENTS.md](AGENTS.md) for the code map and security rules, and [the pre-PR checklist](docs/CHECKS.md) for the required review and test gates.

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
node --test app/ui_quota.test.mjs
cargo test --locked --workspace --exclude relay-tests
cargo test --locked                               # full suite including both CLI tests
cargo test --locked -p relay-tests --test e2e     # just the end-to-end test
cargo test --locked -p relay-tests --test fanout  # just the fan-out test
```

The end-to-end test (`tests/e2e.rs`) runs the release `relay-gateway`, `relay` as sharing and using computers, and the real Codex and Claude Code CLIs, each as its own process with a throwaway home, against local stand-in providers. It checks that each provider sees only the donor's login, that relay and personal keys never reach it, that the user's own `~/.codex` and `~/.claude` are unchanged, that each agent refuses the other provider's models, that sessions stay pinned, and that shares and provider limits (with and without a retry time) stop routing per agent. A second pool checks that a rejected donor login fails over (the user gets a 200, never the 401) and comes back once the login changes, and that a donor whose only slot is busy stays online while the next request waits for it. It also checks every bypass a modified client could try: reused or forged invites and device keys, extra fields, hosted tools, raised caps and budgets, and that the retired v1 routes answer `410 Gone`.

The fan-out test (`tests/fanout.rs`) runs two using computers, each with one Codex and one Claude Code thread that spawns six sub-agents, against four sharing computers: one sharing only Codex, one only Claude Code, two sharing both. It checks that sub-agents spread over every donor, that each stays on one donor, that a sub-agent can use another model of its own provider, and that no request reaches the other provider or a donor that does not share its agent. Run the fan-out test as an unprivileged user. Claude Code rejects the harness’s permission flag under root. Both tests passed with Codex 0.174.0 and Claude Code 2.1.336.

Every relay request has an id, `req_…`, made by the app's proxy, returned as `X-Relay-Request-Id`, and logged as `rid` by the app and the gateway, so one search finds a request everywhere.

```bash
tests/compose_drill.sh      # the compose stack end to end on this machine: join, request, Bugsink, VictoriaLogs, backup and restore
```

The desktop app's build steps, its smoke test and screens: [app/README.md](app/README.md), [docs/design/app-shots](docs/design/app-shots). The v1 Python gateway and scripts this replaced are in [deprecated/](deprecated/README.md), for reference only.

### Working with coding agents

This repo is set up for AI-assisted development. [AGENTS.md](AGENTS.md) is the brief for any coding agent, and `CLAUDE.md` points Claude Code at it.
