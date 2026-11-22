#!/usr/bin/env bash
# Installs the gateway on a Debian/Ubuntu VPS as a systemd service on 127.0.0.1:8787.
# Run from the repository root: sudo bash deploy/install-gateway.sh
set -euo pipefail
id agent-relay >/dev/null 2>&1 || useradd --system --home /var/lib/agent-relay --shell /usr/sbin/nologin agent-relay
install -d -o agent-relay -g agent-relay -m 700 /var/lib/agent-relay
rsync -a --delete --exclude .git --exclude data --exclude tests ./ /opt/agent-relay/
if [ ! -f /etc/agent-relay.env ]; then
  token=$(python3 -c "import secrets; print(secrets.token_urlsafe(24))")
  sed "s/^RELAY_ADMIN_TOKEN=.*/RELAY_ADMIN_TOKEN=$token/" deploy/agent-relay.env.example > /etc/agent-relay.env
  chmod 600 /etc/agent-relay.env
  echo "Admin token (dashboard login): $token"
  echo "Set RELAY_PUBLIC_URL in /etc/agent-relay.env to https://<your subdomain>, then: systemctl restart agent-relay"
fi
install -m 644 deploy/agent-relay.service /etc/systemd/system/agent-relay.service
systemctl daemon-reload
systemctl enable agent-relay
systemctl restart agent-relay
systemctl --no-pager status agent-relay | head -5
echo "Next: point your subdomain at this server and set it up in Caddy (deploy/Caddyfile)."
# A Cloudflare quick tunnel instead of a domain, for trying it out: AGENT_RELAY_TUNNEL=1. It is
# started once and left running on reinstall, because a restart gives the tunnel a new URL.
if [ "${AGENT_RELAY_TUNNEL:-0}" = 1 ] && [ -x /usr/local/bin/cloudflared ]; then
  install -m 755 deploy/agent-relay-tunnel /usr/local/bin/agent-relay-tunnel
  install -m 644 deploy/agent-relay-tunnel.service /etc/systemd/system/agent-relay-tunnel.service
  systemctl daemon-reload
  systemctl enable --now agent-relay-tunnel
  sleep 8
  echo "Public URL: $(cat /run/agent-relay-url 2>/dev/null || echo 'not ready yet, see /run/agent-relay-tunnel.log')"
fi
