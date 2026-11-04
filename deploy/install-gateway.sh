#!/usr/bin/env bash
# Installs the gateway on a Debian/Ubuntu VPS as a systemd service on 127.0.0.1:8787.
# Run from the repository root: sudo bash deploy/install-gateway.sh
set -euo pipefail
id codex-relay >/dev/null 2>&1 || useradd --system --home /var/lib/codex-relay --shell /usr/sbin/nologin codex-relay
install -d -o codex-relay -g codex-relay -m 700 /var/lib/codex-relay
rsync -a --delete --exclude .git --exclude data --exclude tests ./ /opt/codex-relay/
if [ ! -f /etc/codex-relay.env ]; then
  token=$(python3 -c "import secrets; print(secrets.token_urlsafe(24))")
  sed "s/^RELAY_ADMIN_TOKEN=.*/RELAY_ADMIN_TOKEN=$token/" deploy/codex-relay.env.example > /etc/codex-relay.env
  chmod 600 /etc/codex-relay.env
  echo "Admin token (dashboard login): $token"
  echo "Edit RELAY_PUBLIC_URL in /etc/codex-relay.env, then: systemctl restart codex-relay"
fi
install -m 644 deploy/codex-relay.service /etc/systemd/system/codex-relay.service
systemctl daemon-reload
systemctl enable codex-relay
systemctl restart codex-relay
systemctl --no-pager status codex-relay | head -5
