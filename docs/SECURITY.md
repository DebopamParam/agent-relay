# Security threats

This is the threat model for the Agent Relay demo as built. Each threat lists what is at risk, what the code does about it today, and what a production version would still need. Severity assumes a real deployment with several people, not the one-donor demo.

The three roles:

- **Consumer.** Codex and Claude Code profiles that send requests with a relay key.
- **Gateway.** The VPS service that authenticates consumers, pins sessions, and queues work.
- **Donor.** A device that holds signed-in Codex and/or Claude Code logins and makes the provider call.

## Credentials

| # | Threat | Severity | Today | Still needed |
| --- | --- | --- | --- | --- |
| C1 | **The donor's logins are bearer secrets.** Anyone who reads `~/.codex/auth.json` or `~/.claude/.credentials.json` (or the macOS keychain item) on the donor can use the donor's accounts directly, including the long-lived refresh tokens. | High | The donor agent reads the login on each request and never copies, writes, logs, or sends it, and never refreshes it. Provider error bodies are scanned and any token text is replaced with `[redacted]`. | OS keychain storage, a dedicated OS user for the donor agent, and disk encryption on donor devices. |
| C2 | **A stolen relay key gives free use of the donor's account.** A relay key leaked from a consumer (shell history, dotfiles backup, screen share) works from anywhere that can reach the gateway. | High | Keys are 256-bit random values, stored only as SHA-256 hashes on the gateway, saved with mode 600 on the consumer, and shown once in the dashboard. Deleting a consumer revokes its key at once. The gateway is meant to be reachable only on a private network. | Per-consumer token budgets and rate limits, key expiry, device binding (mTLS or Tailscale identity), and alerts on unusual use. |
| C3 | **A stolen donor key lets an attacker pose as the donor.** It could then receive consumers' prompts and send back forged answers. | High | Donor keys are hashed and stored like relay keys. The gateway only accepts a result from the donor that claimed that request. | mTLS or tailnet identity for donors, and key rotation. |
| C4 | **The admin token opens the dashboard.** It can create keys and see every session. | Medium | The token is set by the operator, at least 16 characters, and compared in constant time. Wrong attempts wait one second. The session cookie is `HttpOnly`, `SameSite=Strict`, and `Secure` behind HTTPS. Admin writes must be JSON, which blocks cross-site form posts. | SSO, per-person admin accounts, and an audit log of admin actions. |
| C5 | **The donor's login expires or is revoked.** Requests then fail, with no warning before it happens. | Low | The donor prints a clear message on 401 and the request fails cleanly. Opening Codex or Claude Code once on the donor refreshes its login. Claude logins past their expiry time are refused before any call. | A health check that warns before expiry. |

## Data in transit and at rest

| # | Threat | Severity | Today | Still needed |
| --- | --- | --- | --- | --- |
| D1 | **The gateway sees prompts and code in plain text.** Every request body, including source code, file contents, and tool output, passes through it. | High | The gateway never logs or stores bodies. It keeps only token counts and an 8-character session hash. TLS ends at Tailscale or Caddy on the VPS. | End-to-end encryption from consumer to donor, so the gateway only routes opaque blobs. A hardened, access-controlled host. |
| D2 | **The donor device sees the consumer's prompts and code.** The donor is another person's machine in a real deployment. | Medium | The donor agent does not write bodies to disk or logs. It prints only request ids, timings, and sizes. | Policy and contracts. There is no technical way to hide a request from the account that sends it. |
| D3 | **Plain HTTP between devices.** Without TLS, anyone on the path can read traffic and steal keys. | High if misdeployed | The gateway binds to `127.0.0.1` by default. The deploy guide puts it behind Tailscale HTTPS or Caddy. | Refuse non-HTTPS `RELAY_PUBLIC_URL` values in production mode. |
| D4 | **Gateway state on disk.** `state.json` holds key hashes, names, and counters. | Low | The file is mode 600 inside a mode 700 directory owned by a dedicated system user. | Encrypted backups, or no backups. |

## Abuse and availability

| # | Threat | Severity | Today | Still needed |
| --- | --- | --- | --- | --- |
| A1 | **The provider suspends the donor's account** for shared or unusual use. This is the most likely real-world failure. | High | Out of scope for code. See [COMPLIANCE.md](COMPLIANCE.md). | Written approval from the provider, or the API-key design described there. |
| A2 | **Runaway spend on one donor.** A buggy agent loop or a misused key drains the donor's allowance. | Medium | Each donor shares a set percent of each agent's 5-hour and weekly limits, chosen at enrollment and measured from the provider's own usage headers. The donor can also refuse work past a weekly usage percent (`--stop-at`). Provider 429s mark the donor exhausted until the provider's reset time. | Per-consumer budgets, and a cap on concurrent requests per consumer. |
| A3 | **A compromised gateway redirects traffic.** It could send consumers' requests to a donor it controls, or change answers. | High | Mitigated only by hosting choices: a private VPS, a dedicated user, a hardened systemd unit, and no public port. | Signed responses from donors, end-to-end encryption (see D1), and infrastructure hardening. |
| A4 | **Malicious or tampered answers.** The donor or gateway could change the model's output, for example to inject a tool call that runs a command on the consumer. | High | Codex's own approval and sandbox settings still apply on the consumer. The relay profile does not loosen them. | Trust only donors you control, and use end-to-end integrity checks. |
| A5 | **Denial of service.** Floods of requests, or very large bodies. | Medium | Bodies are capped at 32 MiB, dashboard JSON at 64 KiB, and streams at 15 minutes. Unknown keys are refused before the body is read. | Rate limits per IP and per key, and a reverse proxy with connection limits. |
| A7 | **A consumer reshapes requests.** A key holder sends a Claude model through Codex, hides the model in a compressed body, adds a second `model` key that the provider reads differently, calls another provider endpoint, injects headers, or drives the relay from a script instead of the agent. | High | Each route accepts only its own provider's models, checked by the gateway and again by the donor. Bodies must be one JSON object without duplicate keys or non-finite numbers, and the provider receives the gateway's re-encoding of what was checked, not the consumer's bytes. Compressed bodies are refused. Only allowlisted paths, query strings and headers pass, and header values must be short printable ASCII. Codex and Claude Code requests must carry their own client headers. | The client headers can be copied by a key holder. Binding a key to one device (mTLS) and per-consumer budgets make that copy less useful. |
| A6 | **A slow or dead donor holds requests.** | Low | A donor that does not pick up a request within 20 seconds is marked offline and the request is rerouted. Donors that stop polling show as offline after 45 seconds. | Health checks and paging. |

## Routing integrity

| # | Threat | Severity | Today | Still needed |
| --- | --- | --- | --- | --- |
| R1 | **Session hijacking across consumers.** One consumer could guess another's session id and land on the same pinned route. | Low | Session keys are hashed together with the consumer id, so two consumers can never share a session entry. Pinning affects only which donor serves a request, never which conversation it reads. | None. |
| R2 | **Cache leakage between consumers on one donor.** The provider's prompt cache is per account, so consumers pinned to the same donor share it. | Low | Cache hits only happen for identical prompt prefixes. They do not expose another user's content through the API. | Confirm with the provider whether cache timing can leak information across users of one account. |

## Supply chain

| # | Threat | Severity | Today | Still needed |
| --- | --- | --- | --- | --- |
| S1 | **Tampered code on a donor or consumer.** Everyone clones and runs this repository. | Medium | Standard library only, with no third-party packages to compromise. The code is small enough to review. | Signed releases and pinned commits. |
| S2 | **A provider changes what the CLIs depend on.** The Codex endpoint is meant for the Codex CLI, not a public API, and Claude subscription logins depend on Anthropic's OAuth beta header and Claude Code's request shape. | Medium | Failures surface as clear upstream errors. | A supported API surface. See [COMPLIANCE.md](COMPLIANCE.md). |
