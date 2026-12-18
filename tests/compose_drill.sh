#!/usr/bin/env bash
# The deploy/compose.yaml stack on this machine, end to end, the way deploy/README.md runs it:
#
#   deploy/relay init + up (Caddy's own CA, high ports, a throwaway data folder); the gateway's
#      state in the PostgreSQL container, which publishes no port
#   -> two devices join with `relay join` (a donor sharing the stand-in Codex provider and a
#      consumer), and a request goes through Caddy, the gateway and the donor
#   -> the dashboard loads; Bugsink and VictoriaLogs answer the admin only
#   -> the dashboard's event stream stays open for over 2 minutes with pings
#   -> a forced error reaches Bugsink with its request id and no secrets
#   -> the request's log lines are found in VictoriaLogs by request id
#   -> deploy/relay backup (with a pg_dump) -> down -> wipe -> restore (psql) -> up: the same
#      people and devices, and
#      the devices work again
#   -> docker stats memory per service
#
# Needs Docker with compose, curl, jq, and target/release/relay and target/release/stand-in
# (cargo build --release -p relay-core -p relay-tests). No Python.
# Uses its own compose project (agent-relay-drill), subnet and ports, so it runs beside a real
# stack; it removes its containers, network and files when it ends.
#
#   tests/compose_drill.sh            # about 6 minutes
#   KEEP=1 tests/compose_drill.sh     # leave the stack and files up to look at
set -uo pipefail

ROOT="${RELAY_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
RELAY="${RELAY_BIN:-$ROOT/target/release/relay}"
STAND_IN="${RELAY_STAND_IN_BIN:-$ROOT/target/release/stand-in}"
WORK="$(mktemp -d /tmp/relay-drill.XXXXXX)"
DATA="$WORK/data"
HTTP_PORT="${DRILL_HTTP_PORT:-18080}"
HTTPS_PORT="${DRILL_HTTPS_PORT:-18443}"
UP_PORT="${DRILL_UPSTREAM_PORT:-18555}"
PROXY_PORT="${DRILL_PROXY_PORT:-18556}"
BASE="https://localhost:$HTTPS_PORT"
export RELAY_PROJECT=agent-relay-drill RELAY_ENV_FILE="$WORK/env" RELAY_BUGSINK_ENV="$WORK/bugsink.env"
CODEX_CLIENT=(-H "originator: codex_exec" -H "User-Agent: codex_exec/0.164.0 (test)")

FAILED=0
PIDS=()
check() { # name, condition result (0 = pass), detail
	if [[ "$2" == 0 ]]; then printf '  ok    %s\n' "$1"; else printf '  FAIL  %s  %s\n' "$1" "${3:-}"; FAILED=1; fi
}
dc() { docker compose --project-directory "$ROOT/deploy" -f "$ROOT/deploy/compose.yaml" --env-file "$RELAY_ENV_FILE" -p "$RELAY_PROJECT" "$@"; }

cleanup() {
	for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
	wait 2>/dev/null
	if [[ -n "${KEEP:-}" ]]; then
		echo "Left up: $BASE (admin token in $RELAY_ENV_FILE), files in $WORK"
		return
	fi
	dc down -v --remove-orphans >/dev/null 2>&1
	# The data folder belongs to the services' users.
	docker run --rm -v "$WORK:/w" caddy:2.11.9 rm -rf /w/data /w/backups >/dev/null 2>&1
	if ((FAILED)); then echo "Logs kept in $WORK"; else rm -rf "$WORK"; fi
}
trap cleanup EXIT
trap "exit 130" INT TERM

wait_for() { # seconds, command...
	local until=$((SECONDS + $1)); shift
	while ((SECONDS < until)); do "$@" >/dev/null 2>&1 && return 0; sleep 1; done
	return 1
}

[[ -x "$RELAY" && -x "$STAND_IN" ]] || {
	echo "build first: cargo build --release -p relay-core -p relay-tests"
	exit 1
}

echo "== deploy/relay init and up ($WORK)"
sed -e "s|^RELAY_DOMAIN=.*|RELAY_DOMAIN=localhost|" \
	-e "s|^RELAY_PUBLIC_URL=.*|RELAY_PUBLIC_URL=$BASE|" \
	-e "s|^RELAY_EDGE=.*|RELAY_EDGE=local|" \
	-e "s|^RELAY_DATA_DIR=.*|RELAY_DATA_DIR=$DATA|" \
	-e "s|^RELAY_HTTP_PORT=.*|RELAY_HTTP_PORT=$HTTP_PORT|" \
	-e "s|^RELAY_HTTPS_PORT=.*|RELAY_HTTPS_PORT=$HTTPS_PORT|" \
	-e "s|^RELAY_SUBNET=.*|RELAY_SUBNET=172.30.99.0/24|" \
	-e "s|^RELAY_CADDY_IP=.*|RELAY_CADDY_IP=172.30.99.10|" \
	-e "s|^RELAY_SENTRY_ENVIRONMENT=.*|RELAY_SENTRY_ENVIRONMENT=drill|" \
	"$ROOT/deploy/.env.example" >"$RELAY_ENV_FILE"
chmod 600 "$RELAY_ENV_FILE"
"$ROOT/deploy/relay" init >"$WORK/init.log" 2>&1
check "deploy/relay init" $? "$(tail -3 "$WORK/init.log")"
"$ROOT/deploy/relay" up >"$WORK/up.log" 2>&1
check "deploy/relay up (build, start, Bugsink project)" $? "$(tail -5 "$WORK/up.log")"
ADMIN="$(grep '^RELAY_ADMIN_TOKEN=' "$RELAY_ENV_FILE" | cut -d= -f2-)"
DSN="$(grep '^RELAY_SENTRY_DSN=' "$RELAY_ENV_FILE" | cut -d= -f2-)"
check "init made an admin token and up filled in the Bugsink DSN" \
	"$([[ ${#ADMIN} -ge 24 && "$DSN" == http://*@bugsink:8000/* ]]; echo $?)" "$DSN"
DBPW="$(grep '^RELAY_DB_PASSWORD=' "$RELAY_ENV_FILE" | cut -d= -f2-)"
check "init made a database password, and the database publishes no port" \
	"$([[ ${#DBPW} -ge 24 && -z "$(docker port "$(dc ps -q db)")" ]]; echo $?)"
check "the gateway keeps its state in the database" \
	"$(dc exec -T db psql -tA -U relay -d agent_relay -c "SELECT count(*) FROM relay_meta WHERE key = 'initialized'" 2>/dev/null | grep -qx 1; echo $?)"

CA="$DATA/caddy/data/caddy/pki/authorities/local/root.crt"
wait_for 30 test -s "$CA"
cp "$CA" "$WORK/ca.crt"
CA="$WORK/ca.crt"
export SSL_CERT_FILE="$CA" # for the relay binary (system roots + this file)
C=(curl -sS --max-time 20 --cacert "$CA")

wait_for 60 "${C[@]}" -f "$BASE/health"
check "the gateway answers through Caddy over HTTPS" $?
JAR="$WORK/cookies"
"${C[@]}" -c "$JAR" -o /dev/null -H 'Content-Type: application/json' -d "{\"token\":\"$ADMIN\"}" "$BASE/api/login"
A=("${C[@]}" -b "$JAR")

echo "== dashboard and admin-only tools"
page="$("${A[@]}" "$BASE/")"
js="$("${A[@]}" -o /dev/null -w '%{http_code}' "$BASE/assets/app.js")"
check "the dashboard loads (page and app.js)" "$([[ "$page" == *"<html"* && "$js" == 200 ]]; echo $?)" "app.js $js"
gone="$("${C[@]}" -o /dev/null -w '%{http_code}' "$BASE/get/donor.py") $("${C[@]}" -o /dev/null -w '%{http_code}' \
	-H 'Content-Type: application/json' -d '{}' "$BASE/v1/responses")"
check "the retired v1 routes answer 410 Gone" "$([[ "$gone" == "410 410" ]]; echo $?)" "$gone"
anon_b="$("${C[@]}" -o /dev/null -w '%{http_code} %{redirect_url}' "$BASE/bugsink/")"
anon_l="$("${C[@]}" -o /dev/null -w '%{http_code}' "$BASE/logs/select/logsql/query?query=*")"
check "Bugsink and VictoriaLogs refuse a visitor" \
	"$([[ "$anon_b" == 302*"/login"* && "$anon_l" == 302 ]]; echo $?)" "$anon_b / $anon_l"
admin_b="$("${A[@]}" -o /dev/null -w '%{http_code} %{redirect_url}' "$BASE/bugsink/")"
admin_l="$("${A[@]}" -o /dev/null -w '%{http_code}' "$BASE/logs/select/logsql/query?query=*&limit=1")"
check "the admin reaches Bugsink and VictoriaLogs" \
	"$([[ "$admin_b" == 302*"/bugsink/"* || "$admin_b" == 200* ]] && [[ "$admin_l" == 200 ]]; echo $?)" "$admin_b / $admin_l"

echo "== event stream (in the background for 130 s)"
# curl keeps the HttpOnly session cookie on a "#HttpOnly_" line, which cookie-jar readers skip.
SESSION="$(awk '$6 == "relay_admin" {print $7}' "$JAR")"
(
	start=$SECONDS
	curl -sSN --max-time 130 --cacert "$CA" -H "Cookie: relay_admin=$SESSION" "$BASE/api/events" \
		>"$WORK/sse.raw" 2>"$WORK/sse.err"
	echo "open $((SECONDS - start)) s, pings $(grep -c '^: ping' "$WORK/sse.raw"), events $(grep -cE '^(event|data):' "$WORK/sse.raw")"
) >"$WORK/sse.out" 2>&1 &
SSE_PID=$!

echo "== devices join and a request goes through"
"$STAND_IN" "$UP_PORT" >"$WORK/stand-in.log" 2>&1 &
PIDS+=($!)
invite() { "${A[@]}" -H 'Content-Type: application/json' -d "$1" "$BASE/api/invites" | jq -r .link; }
DONOR="$WORK/donor"
CONSUMER="$WORK/consumer"
mkdir -p "$DONOR/.codex" "$CONSUMER"
echo '{"tokens":{"access_token":"drill-donor-login-0123456789"}}' >"$DONOR/.codex/auth.json"
denv=(env HOME="$DONOR" CODEX_HOME="$DONOR/.codex" CLAUDE_CONFIG_DIR="$DONOR/.claude" RELAY_APP_HOME="$DONOR/.relay"
	AGENT_RELAY_CODEX_UPSTREAM="http://127.0.0.1:$UP_PORT")
cenv=(env HOME="$CONSUMER" RELAY_APP_HOME="$CONSUMER/.relay")
link="$(invite '{"person":"Dana","name":"Dana desktop","shares":{"codex":{"5h":50,"week":50}}}')"
"${denv[@]}" "$RELAY" join "$link" >"$WORK/join-donor.log" 2>&1
check "the donor joins with relay join" $? "$(tail -2 "$WORK/join-donor.log")"
link="$(invite '{"person":"Cyd","name":"Cyd laptop","uses":true}')"
"${cenv[@]}" "$RELAY" join "$link" >"$WORK/join-consumer.log" 2>&1
check "the consumer joins with relay join" $? "$(tail -2 "$WORK/join-consumer.log")"
"${denv[@]}" "$RELAY" share --no-panel >"$WORK/donor.log" 2>&1 &
PIDS+=($!)
"${cenv[@]}" "$RELAY" serve --port "$PROXY_PORT" >"$WORK/consumer.log" 2>&1 &
PIDS+=($!)
wait_for 30 test -s "$CONSUMER/.relay/local.json"
KEY="$(jq -r .local_key "$CONSUMER/.relay/local.json")"
ready() { "${A[@]}" "$BASE/api/state" | jq -e '[.donors[] | select(.state == "ready")] | length >= 1'; }
wait_for 60 ready
check "the donor is online" $?

ask() { # session -> prints the response headers file; body in $WORK/answer
	curl -sS --max-time 60 -D "$WORK/headers" -o "$WORK/answer" -w '%{http_code}' \
		-H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' -H "session_id: $1" "${CODEX_CLIENT[@]}" \
		-d '{"model":"gpt-6.1-sol","stream":true,"input":[{"role":"developer","content":"be brief"}]}' \
		"http://127.0.0.1:$PROXY_PORT/v1/responses"
}
wait_for 30 curl -sf -H "Authorization: Bearer $KEY" "http://127.0.0.1:$PROXY_PORT/v1/whoami"
code="$(ask drill-1)"
RID="$(grep -i '^x-relay-request-id:' "$WORK/headers" | tr -d '\r' | awk '{print $2}')"
check "a request through the stand-in provider answers 200 with its request id" \
	"$([[ "$code" == 200 && "$(cat "$WORK/answer")" == *RELAY_OK* && "$RID" == req_* ]]; echo $?)" "$code $RID"
check "the app proxy and the donor log the same request id" \
	"$([[ -n "$RID" ]] && grep -q "$RID" "$WORK/consumer.log" && grep -q "$RID" "$WORK/donor.log"; echo $?)"

echo "== VictoriaLogs finds the request by its id"
vl() { "${A[@]}" --get --data-urlencode "query=rid:\"$RID\"" "$BASE/logs/select/logsql/query"; }
has_request() { vl | jq -se 'map(select(.event == "request" or ._msg == "request")) | length >= 1'; }
wait_for 30 has_request
check "the gateway's request line is in VictoriaLogs under rid $RID" $? "$(vl | head -c 300)"
lines="$(vl | jq -s 'length')"
check "every line VictoriaLogs has for that id carries it ($lines lines)" \
	"$(vl | jq -se --arg r "$RID" 'all(.rid == $r)' >/dev/null; echo $?)"
check "VictoriaLogs holds no admin token or login" \
	"$("${A[@]}" --get --data-urlencode 'query=*' --data-urlencode 'limit=5000' "$BASE/logs/select/logsql/query" |
		grep -qE "$ADMIN|drill-donor-login"; [[ $? == 1 ]]; echo $?)"

echo "== a forced error reaches Bugsink"
err="$("${A[@]}" -H 'Content-Type: application/json' -d '{}' "$BASE/api/test-error")"
ERID="$(jq -r .rid <<<"$err")"
EVENT="$(jq -r .event_id <<<"$err" | tr -d '-')"
bugsink_event() {
	dc exec -T bugsink bugsink-manage shell -c "
import json
from events.models import Event
e = Event.objects.filter(event_id='$EVENT').first()
print('EVENT', json.dumps(e.get_parsed_data()) if e else '')
" 2>/dev/null | grep '^EVENT {'
}
wait_for 60 bugsink_event
check "the test error is stored in Bugsink" $? "$err"
stored="$(bugsink_event)"
check "it carries its request id ($ERID)" "$([[ "$stored" == *"$ERID"* ]]; echo $?)"
check "it carries no admin token, cookie or login" \
	"$([[ "$stored" != *"$ADMIN"* && "$stored" != *"drill-donor-login"* && "$stored" != *relay_admin* ]]; echo $?)"

# The stream must close by itself, before the backup takes the stack down.
echo "== event stream"
wait "$SSE_PID"
sse="$(cat "$WORK/sse.out")"
pings="$(sed -n 's/.*pings \([0-9]*\).*/\1/p' <<<"$sse")"
secs="$(sed -n 's/^open \([0-9]*\) s.*/\1/p' <<<"$sse")"
check "the event stream stayed open over 2 minutes with pings ($sse)" \
	"$([[ "${secs:-0}" -ge 120 && "${pings:-0}" -ge 8 ]]; echo $?)"

echo "== backup, wipe, restore"
people() { "${A[@]}" "$BASE/api/state" | jq -cS '[.v2.devices[] | {id, name, person}] | sort_by(.id)'; }
BEFORE="$(people)"
"$ROOT/deploy/relay" backup "$WORK/backups" >"$WORK/backup.log" 2>&1
check "deploy/relay backup" $? "$(tail -3 "$WORK/backup.log")"
TAR="$(tail -1 "$WORK/backup.log")"
listing="$(tar -tzf "$TAR" 2>&1)"
check "the backup holds the gateway database dump, Bugsink's database, the log store and the settings" \
	"$(for f in postgres/agent_relay.sql bugsink/db.sqlite3 victorialogs/ config/.env; do grep -qx "\./$f" <<<"$listing" || exit 1; done; echo 0)" "$listing"
dc down >/dev/null 2>&1
docker run --rm -v "$WORK:/w" caddy:2.11.9 rm -rf /w/data
check "the data folder is gone" "$([[ ! -e "$DATA" ]]; echo $?)"
"$ROOT/deploy/relay" restore "$TAR" >"$WORK/restore.log" 2>&1
check "deploy/relay restore into a fresh data folder, then up" $? "$(tail -5 "$WORK/restore.log")"
cp "$DATA/caddy/data/caddy/pki/authorities/local/root.crt" "$CA" 2>/dev/null
wait_for 60 "${C[@]}" -f "$BASE/health"
"${C[@]}" -c "$JAR" -o /dev/null -H 'Content-Type: application/json' -d "{\"token\":\"$ADMIN\"}" "$BASE/api/login"
AFTER="$(people)"
check "the same people and devices after the restore" \
	"$([[ "$BEFORE" == "$AFTER" && "$BEFORE" == *Dana* && "$BEFORE" == *Cyd* ]]; echo $?)" "$BEFORE vs $AFTER"
wait_for 90 ready
check "the donor comes back by itself" $?
code="$(ask drill-2)"
check "the consumer's requests work again" "$([[ "$code" == 200 ]]; echo $?)" "$code"
check "Bugsink still has the error from before the backup" "$(wait_for 30 bugsink_event; echo $?)"
check "VictoriaLogs still has the request lines from before the backup" "$(wait_for 30 has_request; echo $?)"

echo "== memory"
docker stats --no-stream --format 'table {{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}' $(dc ps -q)
# Some runtimes (gVisor) report 0B above: read each container's memory cgroup instead (as
# docker stats does, without the inactive file cache).
for svc in caddy gateway db bugsink; do
	bytes="$(dc exec -T "$svc" sh -c 'cd /sys/fs/cgroup; [ -f memory.current ] || cd memory
		u=$(cat memory.current 2>/dev/null || cat memory.usage_in_bytes)
		i=$(awk "\$1 == \"total_inactive_file\" || \$1 == \"inactive_file\" {print \$2; exit}" memory.stat)
		echo $((u - ${i:-0}))' 2>/dev/null)"
	printf '  %-13s %4d MiB\n' "$svc" $((${bytes:-0} / 1048576))
done
vl_rss="$(dc exec -T caddy wget -q -O - http://victorialogs:9428/logs/metrics | awk '/^process_resident_memory_bytes/ {print int($2 / 1048576)}')"
printf '  %-13s %4d MiB (resident)\n' victorialogs "${vl_rss:-0}"
gw_log="$(dc logs gateway 2>&1)"
check "the gateway's log has no admin token or login" \
	"$([[ "$gw_log" != *"$ADMIN"* && "$gw_log" != *drill-donor-login* ]]; echo $?)"

if ((FAILED)); then echo "compose drill: FAILED"; exit 1; fi
echo "compose drill: all checks passed"
