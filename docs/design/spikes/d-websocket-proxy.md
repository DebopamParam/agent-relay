# M0d — WebSocket through Caddy and a Cloudflare quick tunnel

**Decision.** Keep the plan's 10 s WebSocket ping and 5 s `status`, and treat Cloudflare's idle cut as 100 s (125 s was observed): a 15-minute stream with 20 s gaps and an idle-with-pings socket both survived Caddy and the tunnel, while a socket with no frames was cut at 125 s with close code 1006, so reconnect on any close.

## Setup

arm64 Linux. Backend: a Python `websockets` 17.4 server on loopback, with its own pings off. It echoes the first message, then sends one short binary frame every 20 s, 45 times (15 minutes). Client: the same library with automatic pings off; it sends a WebSocket ping every 10 s, checks each pong within 5 s, reads every chunk within 25 s, and closes normally at the end. Scripts: `sockets.py` and `idle.py` in `tunnel-fixed/`.

- Caddy: `caddy:2` (v2.11.9) in Docker on the host network, a plain-HTTP site with a bare `reverse_proxy` to the backend and no WebSocket settings.
- Cloudflare: `cloudflared` 2026.11.1, `tunnel --protocol http2 --url …` with no account, so a quick tunnel (edge location `bom12`), in front of the same Caddy.

## Through Caddy

| Test | Result |
| --- | --- |
| 200 s stream, 10 chunks, 20 s gaps (`ws-caddy.log`) | 19 pongs, max pong 3 ms, close 1000 |
| 15 min stream, 45 chunks (`stream-caddy.log`) | gaps 20.000–20.026 s, 89 pongs, max pong 4 ms, closed with 1000 at 900.1 s |
| 150 s with no frames at all (`idle-caddy.log`) | still open; an echo then worked; close 1000 |

Caddy needed no configuration for any of this.

## Through the Cloudflare quick tunnel

The first attempt (`tunnel-probe.log`) got `HTTP 500` on the upgrade. Passing `--http-host-header` equal to Caddy's site address (`127.0.0.1:28984`) fixed it; I did not confirm the cause, but it is the only change. The client scripts connect to the edge IP that `getent` returns and keep the tunnel host name for TLS and `Host`; I did not check whether the Python client's own name lookup works here.

| Test | Result |
| --- | --- |
| 15 min stream, same as above (`tunnel-fixed/stream.log`) | gaps 19.994–20.012 s, 89 pongs, max pong 69 ms, closed with 1000 at 900.3 s |
| No frames in either direction (`tunnel-fixed/idle.log`) | closed by the peer after **125.006 s**, close code **1006** (no close frame) |
| Same, second run (this note's rerun) | closed after **125.005 s**, close 1006 |
| Ping only, no data frames, ping every 10 s | open at 330.5 s (an earlier 170.9 s run also open), then an echo and close 1000 |
| Ping only, every 30 s | open at 330.2 s, close 1000 |
| Ping only, every 60 s | open at 360.1 s, close 1000 |

One extra run ended at 180 s with close 1006 and is excluded: the earlier script had finished and stopped `cloudflared`, which the retry confirmed with `HTTP 530`. The second idle run and the three 330 s ping-only rows used a fresh tunnel and a fresh backend; the 170.9 s run used the first tunnel.

What Cloudflare did with an idle socket: it dropped it at 125 s, abruptly, with no close frame, in both samples, with the connection otherwise healthy. A WebSocket ping every 10, 30 or 60 s kept a socket with no application data open for the whole test, so control frames count as activity and the cut is an idle timer, not a lifetime limit (the 15-minute stream passed it too).

## Fit with the plan

- The plan says Cloudflare closes idle sockets after about 100 s and uses a 10 s ping plus a 5 s `status`. That is a 10× margin on the observed 125 s, and even 60 s pings sufficed here. Keep 10 s: it also finds a dead peer quickly.
- The idle limit I measured is a quick tunnel's, one sample point twice; a proxied zone on a given plan may differ. Use 100 s as the budget, as the plan does.
- The close arrives as 1006, not 1000, so the app's reconnect (1 s doubling to 30 s) must treat any close as routine, as the plan says.
- Pings in these tests were sent by the client. Server-sent pings, and the app's `status` text frames as the keepalive instead, were not tested. Both should count as activity; M3's proxy test should send both.

## Not covered

- A real proxied (orange-cloud) zone, and TLS to a Cloudflare Origin Certificate; the plan's M3 test through a 100 s-cut proxy covers the cut itself.
- Binary frames near the 256 KiB cap, many sockets at once, throughput, and memory.
- Caddy reloads: I believe a config reload closes proxied WebSockets unless `stream_close_delay` is set; not tested here, and M7's restore and upgrade steps should note it. Reconnect covers it either way.
- The HTTP side of the plan (524 at 100 s, `/api/events` comments) was not tested.
