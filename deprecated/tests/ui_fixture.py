#!/usr/bin/env python3
"""Dev-only fixture for the Agent Relay web UI.

Serves gateway/web at the gateway's routes and fakes the dashboard API from
docs/API.md (snapshot, SSE stream, donors, consumers, login) with a small
simulation that emits realistic request phase sequences every few seconds.

    python3 tests/ui_fixture.py                 # http://127.0.0.1:8765, token relay-dev
    python3 tests/ui_fixture.py --empty         # first run: no donors, no consumers
    python3 tests/ui_fixture.py --donors 2 --max-donors 3 --consumers 3
    python3 tests/ui_fixture.py --quiet         # no simulated traffic
    python3 tests/ui_fixture.py --no-auth       # skip the admin cookie check

Test tooling only. Not part of the gateway.
"""

import argparse
import hashlib
import json
import queue
import random
import secrets
import statistics
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

WEB = Path(__file__).resolve().parent.parent / "gateway" / "web"
PAGES = {"/": "index.html", "/present": "present.html", "/login": "login.html"}
TYPES = {".html": "text/html; charset=utf-8", ".css": "text/css; charset=utf-8",
         ".js": "text/javascript; charset=utf-8", ".svg": "image/svg+xml",
         ".png": "image/png", ".ico": "image/x-icon", ".woff2": "font/woff2"}
CSP = ("default-src 'self'; script-src 'self'; "
       "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; "
       "font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; "
       "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'")

DONOR_NAMES = ["Studio MacBook", "Render box", "Mini at home", "Spare ThinkPad"]
CONSUMER_NAMES = ["Desk PC", "Office iMac", "Travel Air", "Build server"]
MODELS = {"codex": "gpt-6.1-sol", "claude": "claude-opus-5-5"}
AGENTS = {"codex": "Codex", "claude": "Claude Code"}


def rid(prefix):
    return prefix + secrets.token_hex(3)


class Sim:
    def __init__(self, args):
        self.lock = threading.RLock()
        self.args = args
        now = time.time()
        self.gateway = {"name": "Agent Relay", "started_at": int(now - 3 * 3600 - 640),
                        "max_donors": args.max_donors, "public_url": "https://relay.example",
                        "providers": dict(AGENTS),
                        "policy": {"max_effort": "high", "max_output_tokens": 64000, "models": {}, "cache_weight": 0.1,
                                   "cache_seconds": 300},
                        "queued": 0}
        self.donors, self.consumers, self.sessions, self.recent = [], [], [], []
        self.fb = []
        self.totals = {"requests": 0, "failed": 0, "input_tokens": 0, "cached_tokens": 0,
                       "output_tokens": 0, "first_byte_ms_p50": None}
        self.clients = []
        self.last_state = 0.0
        self.state_pending = False
        if not args.empty:
            for i in range(args.donors):
                h, w = [(20, 10), (40, 20), (10, 5)][i % 3]
                name = DONOR_NAMES[i] if i < len(DONOR_NAMES) else "Lab PC %02d" % (i - len(DONOR_NAMES) + 1)
                agents = AGENTS if i < len(DONOR_NAMES) or i % 4 else ["codex"]
                self.donors.append(self.new_donor(name, {p: {"5h": h, "week": w} for p in agents}))
            # With a large pool, a few donors are in the states an operator has to notice.
            for i, state in ((7, "offline"), (11, "paused"), (17, "login_rejected"), (23, "offline")):
                if i < len(self.donors):
                    self.donors[i]["state"] = state
            for i in range(args.consumers):
                c = self.new_consumer(CONSUMER_NAMES[i] if i < len(CONSUMER_NAMES) else "Workstation %02d" % (i - len(CONSUMER_NAMES) + 1))
                c["created_at"] = int(now - 86400 + i * 3600)
                c["device"] = {"id": rid("dev_"), "bound_at": c["created_at"] + 120, "ip": "203.0.113.%d" % (10 + i)}
                self.consumers.append(c)
            self.seed_history()
            if len(self.consumers) > 1:
                # One consumer tried things a modified client would.
                self.consumers[1]["flags"] = [
                    {"at": now - 340, "kind": "refused_model", "detail": "Codex through Agent Relay can only use OpenAI models", "n": 2},
                    {"at": now - 1900, "kind": "replay", "detail": "203.0.113.11", "n": 1}]
                self.consumers[1]["flag_count"] = 3

    # objects

    def new_donor(self, name, shares):
        providers = {p: {"name": AGENTS[p], "state": "ok", "used_tokens": 0, "quota": None,
                         "donation": {w: {"share": share[w], "donated": 0.0, "base": None} for w in ("5h", "week")}}
                     for p, share in shares.items()}
        return {"id": rid("dnr_"), "name": name, "state": "ready", "used_tokens": 0, "providers": providers,
                "logins": sorted(shares), "last_seen": time.time(), "active_jobs": 0, "slots": 2, "queued": 0,
                "requests": 0}

    @staticmethod
    def share_left(d, p):
        a = d["providers"].get(p)
        return min(w["share"] - w["donated"] for w in a["donation"].values()) if a else 0

    @staticmethod
    def settle(d):
        """Overall donor state from its agents, like the gateway's Donor.state."""
        if d["state"] in ("paused", "offline"):
            return
        if all(a["state"] != "ok" for a in d["providers"].values()):
            d["state"] = "exhausted"
        else:
            d["state"] = "busy" if d["active_jobs"] else "ready"

    def new_consumer(self, name, budget=None):
        return {"id": rid("csm_"), "name": name, "created_at": int(time.time()),
                "last_seen": None, "requests": 0, "device": None,
                "budget": budget or {"hour": 5_000_000, "day": 10_000_000, "parallel": 30},
                "used": {"hour": 0, "day": 0}, "active": 0, "flags": [], "flag_count": 0, "last_ip": None}

    @staticmethod
    def parse_budget(raw, base):
        budget = dict(base)
        for k in ("hour", "day", "parallel"):
            if isinstance(raw, dict) and k in raw:
                v = raw[k]
                if isinstance(v, bool) or not isinstance(v, (int, float)) or v < 1:
                    return None
                budget[k] = int(v)
        return budget if budget["hour"] <= budget["day"] and budget["parallel"] <= 1000 else None

    def seed_history(self):
        """A short believable past, built through the same code path as live traffic."""
        if not self.donors or not self.consumers:
            return
        t = time.time() - 900
        for _ in range(14):
            ev = self.plan_request(t)
            if ev is None:
                break
            for phase, at, data in ev["phases"]:
                self.apply(ev, phase, data, at, broadcast=False)
            t += random.uniform(25, 70)

    def snapshot(self):
        with self.lock:
            return {"gateway": dict(self.gateway), "donors": [dict(d) for d in self.donors],
                    "consumers": [dict(c) for c in self.consumers],
                    "sessions": [dict(s) for s in self.sessions[:200]],
                    "recent": [dict(r) for r in self.recent[:30]], "totals": dict(self.totals)}

    # traffic

    def pick_donor(self, session, p):
        live = [d for d in self.donors if d["state"] in ("ready", "busy") and self.share_left(d, p) > 0]
        if session is not None:
            pinned = next((d for d in self.donors if d["id"] == session["donor_id"]), None)
            if pinned in live:
                return pinned, "pinned"
            if live:
                return max(live, key=lambda d: self.share_left(d, p)), "switched"
            return None, None
        if live:
            return min(live, key=lambda d: d["active_jobs"]), "new"
        return None, None

    def plan_request(self, t0):
        with self.lock:
            if not self.consumers:
                return None
            consumer = random.choice(self.consumers)
            offered = sorted({p for d in self.donors for p in d["providers"]}) or ["codex"]
            provider = random.choice(offered)
            mine = [s for s in self.sessions if s["consumer_id"] == consumer["id"] and s["provider"] == provider]
            session = None
            if mine and random.random() < 0.82:
                session = random.choice(mine[:2])
            donor, route = self.pick_donor(session, provider)
            key = session["key"] if session else hashlib.sha256(secrets.token_bytes(8)).hexdigest()[:8]
            turns = session["turns"] if session else 0
            fresh = random.randint(500, 2600)
            input_tokens = 7200 + min(turns, 14) * 1300 + fresh
            cached = 0 if route in ("new", "switched") else max(0, input_tokens - fresh - random.randint(0, 400))
            if route == "switched":
                cached = 0
            output = random.randint(140, 1400)
            base = {"id": rid("req_"), "consumer_id": consumer["id"], "provider": provider, "donor_id": None,
                    "session": key, "route": None, "model": MODELS[provider], "input_tokens": None, "cached_tokens": None,
                    "output_tokens": None, "first_byte_ms": None, "ms": None, "status": None, "reason": None}
            phases = [("received", t0, {})]
            if donor is None:
                phases.append(("failed", t0 + 0.05, {"status": 429, "reason": "No donor capacity", "ms": 50}))
                return {"base": base, "phases": phases}
            t = t0 + random.uniform(0.01, 0.05)
            phases.append(("routed", t, {"donor_id": donor["id"], "route": route}))
            t += random.uniform(0.15, 0.6)
            phases.append(("dispatched", t, {}))
            if random.random() < 0.05:
                reason = random.choice([(502, "Donor unreachable"), (429, "Provider rate limit")])
                t += random.uniform(0.4, 1.2)
                phases.append(("failed", t, {"status": reason[0], "reason": reason[1], "ms": int((t - t0) * 1000)}))
                return {"base": base, "phases": phases}
            fb = random.uniform(0.55, 1.3)
            t += fb
            first_byte_ms = int((t - t0) * 1000)
            phases.append(("streaming", t, {"first_byte_ms": first_byte_ms}))
            t += random.uniform(1.6, 4.8) * (0.6 + output / 1400)
            phases.append(("done", t, {"input_tokens": input_tokens, "cached_tokens": cached,
                                       "output_tokens": output, "status": 200, "ms": int((t - t0) * 1000)}))
            return {"base": base, "phases": phases}

    def apply(self, req, phase, data, at, broadcast=True):
        with self.lock:
            ev = req["base"]
            ev.update(data)
            ev["phase"] = phase
            ev["at"] = round(at, 3)
            donor = next((d for d in self.donors if d["id"] == ev["donor_id"]), None)
            consumer = next((c for c in self.consumers if c["id"] == ev["consumer_id"]), None)
            if phase == "received" and consumer:
                consumer["active"] += 1
            if phase == "dispatched" and donor:
                donor["active_jobs"] += 1
                donor["state"] = "busy"
                donor["last_seen"] = at
            if phase in ("done", "failed"):
                self.totals["requests"] += 1
                if consumer:
                    consumer["requests"] += 1
                    consumer["last_seen"] = int(at)
                    consumer["active"] = max(0, consumer["active"] - 1)
                    if phase == "done":
                        weighted = ev["input_tokens"] - ev["cached_tokens"] * 0.9 + ev["output_tokens"]
                        for w in ("hour", "day"):
                            consumer["used"][w] += int(weighted)
                if donor and req.get("dispatched_counted") is None and any(p[0] == "dispatched" for p in req["phases"]):
                    donor["active_jobs"] = max(0, donor["active_jobs"] - 1)
                    donor["state"] = "busy" if donor["active_jobs"] else ("ready" if donor["state"] == "busy" else donor["state"])
                    donor["requests"] += 1
                    donor["last_seen"] = at
                if phase == "failed":
                    self.totals["failed"] += 1
                else:
                    self.totals["input_tokens"] += ev["input_tokens"]
                    self.totals["cached_tokens"] += ev["cached_tokens"]
                    self.totals["output_tokens"] += ev["output_tokens"]
                    self.fb.append(ev["first_byte_ms"])
                    self.fb = self.fb[-200:]
                    self.totals["first_byte_ms_p50"] = int(statistics.median(self.fb))
                    agent = donor and donor["providers"].get(ev["provider"])
                    if agent:
                        tok = ev["input_tokens"] + ev["output_tokens"]
                        donor["used_tokens"] += tok
                        agent["used_tokens"] += tok
                        start = (3.0, 11.0) if ev["provider"] == "codex" else (6.0, 18.0)
                        q = agent["quota"] or {"primary_pct": start[0], "secondary_pct": start[1],
                                               "primary_reset_at": int(at + 4 * 3600), "secondary_reset_at": int(at + 5 * 86400)}
                        q["primary_pct"] = round(min(100.0, q["primary_pct"] + random.uniform(0.04, 0.12)), 2)
                        q["secondary_pct"] = round(min(100.0, q["secondary_pct"] + random.uniform(0.005, 0.02)), 2)
                        agent["quota"] = q
                        for w, key in (("5h", "primary_pct"), ("week", "secondary_pct")):
                            don = agent["donation"][w]
                            if don["base"] is None:
                                don["base"] = q[key]
                            don["donated"] = round(q[key] - don["base"], 2)
                        if self.share_left(donor, ev["provider"]) <= 0:
                            agent["state"] = "exhausted"
                            self.settle(donor)
                    s = next((s for s in self.sessions if s["key"] == ev["session"]), None)
                    if s is None:
                        s = {"key": ev["session"], "consumer_id": ev["consumer_id"], "donor_id": ev["donor_id"],
                             "provider": ev["provider"],
                             "turns": 0, "input_tokens": 0, "cached_tokens": 0, "output_tokens": 0, "last_at": int(at)}
                    else:
                        self.sessions.remove(s)
                    s["donor_id"] = ev["donor_id"]
                    s["turns"] += 1
                    s["input_tokens"] += ev["input_tokens"]
                    s["cached_tokens"] += ev["cached_tokens"]
                    s["output_tokens"] += ev["output_tokens"]
                    s["last_at"] = int(at)
                    self.sessions.insert(0, s)
                    self.sessions = self.sessions[:20]
                self.recent.insert(0, dict(ev))
                self.recent = self.recent[:30]
            out = dict(ev)
        if broadcast:
            self.broadcast("request", out)
            if phase in ("done", "failed", "dispatched"):
                self.state_changed()

    def state_changed(self):
        with self.lock:
            if self.state_pending:
                return
            wait = max(0.0, 0.5 - (time.time() - self.last_state))
            self.state_pending = True
        threading.Timer(wait, self.flush_state).start()

    def flush_state(self):
        with self.lock:
            self.state_pending = False
            self.last_state = time.time()
        self.broadcast("state", self.snapshot())

    def broadcast(self, event, data):
        msg = f"event: {event}\ndata: {json.dumps(data)}\n\n".encode()
        with self.lock:
            clients = list(self.clients)
        for q in clients:
            q.put(msg)

    def run_request(self, req):
        start = req["phases"][0][1]
        for phase, at, data in req["phases"]:
            delay = at - time.time()
            if delay > 0:
                time.sleep(delay)
            self.apply(req, phase, data, at)
        _ = start

    def loop(self):
        time.sleep(1.5)
        while True:
            req = self.plan_request(time.time())
            if req is not None:
                threading.Thread(target=self.run_request, args=(req,), daemon=True).start()
                if random.random() < 0.22:          # an overlapping second request
                    time.sleep(random.uniform(0.4, 1.2))
                    second = self.plan_request(time.time())
                    if second:
                        threading.Thread(target=self.run_request, args=(second,), daemon=True).start()
            time.sleep(random.uniform(self.args.every * 0.6, self.args.every * 1.4))


class Handler(BaseHTTPRequestHandler):
    sim: Sim = None
    token = "relay-dev"
    cookie = secrets.token_hex(16)
    auth = True
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *a):
        pass

    def is_admin(self):
        if not self.auth:
            return True
        raw = self.headers.get("Cookie", "")
        return f"relay_admin={self.cookie}" in raw.replace(" ", "").split(";")

    def send(self, code, body=b"", ctype="application/json", headers=None):
        self.send_response(code)
        self.send_header("Content-Security-Policy", CSP)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Cache-Control", "no-store")
        if code != 204:
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        if code != 204:
            self.wfile.write(body)

    def json(self, code, data=None, headers=None):
        self.send(code, b"" if data is None else json.dumps(data).encode(), headers=headers)

    def error(self, code, message):
        self.json(code, {"error": {"message": message, "type": "relay_error"}})

    def body(self):
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            self.error(415, "JSON required")
            return None
        n = int(self.headers.get("Content-Length") or 0)
        try:
            return json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            self.error(400, "Bad JSON")
            return None

    def file(self, name):
        p = WEB / name
        if not p.is_file():
            return self.error(404, "Not found")
        self.send(200, p.read_bytes(), TYPES.get(p.suffix, "application/octet-stream"))

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/health":
            return self.json(200, {"ok": True})
        if path == "/login":
            return self.file("login.html")
        if path.startswith("/assets/") and "/" not in path[8:] and not path[8:].startswith("."):
            return self.file(path[8:])
        if not self.is_admin():
            if path.startswith("/api/"):
                return self.error(401, "Login required")
            self.send_response(302)
            self.send_header("Location", "/login")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if path in PAGES:
            return self.file(PAGES[path])
        if path == "/api/state":
            return self.json(200, self.sim.snapshot())
        if path == "/api/events":
            return self.events()
        self.error(404, "Not found")

    def events(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Connection", "keep-alive")
        self.end_headers()
        q = queue.Queue()
        with self.sim.lock:
            self.sim.clients.append(q)
        try:
            self.wfile.write(f"event: hello\ndata: {json.dumps(self.sim.snapshot())}\n\n".encode())
            self.wfile.flush()
            while True:
                try:
                    msg = q.get(timeout=15)
                except queue.Empty:
                    msg = b": ping\n\n"
                self.wfile.write(msg)
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            pass
        finally:
            with self.sim.lock:
                if q in self.sim.clients:
                    self.sim.clients.remove(q)
            self.close_connection = True

    def do_POST(self):
        path = self.path.split("?", 1)[0]
        if path == "/api/login":
            data = self.body()
            if data is None:
                return
            if str(data.get("token", "")) != self.token:
                time.sleep(0.6)
                return self.error(401, "Wrong admin token")
            return self.json(204, headers={"Set-Cookie": f"relay_admin={self.cookie}; Path=/; HttpOnly; SameSite=Strict"})
        if not self.is_admin():
            return self.error(401, "Login required")
        data = self.body()
        if data is None:
            return
        sim = self.sim
        if path == "/api/logout":
            return self.json(204, headers={"Set-Cookie": "relay_admin=; Path=/; Max-Age=0"})
        if path == "/api/donors":
            name = str(data.get("name", "")).strip()[:40]
            raw = data.get("shares") if isinstance(data.get("shares"), dict) else {}
            try:
                shares = {p: {w: float(v[w]) for w in ("5h", "week")} for p, v in raw.items() if p in AGENTS}
            except (KeyError, TypeError, ValueError):
                shares = {}
            if not name or not shares or not all(0 < x <= 100 for v in shares.values() for x in v.values()):
                return self.error(400, "A name, at least one provider, and shares between 1 and 100 percent are required")
            time.sleep(0.5)
            with sim.lock:
                if len(sim.donors) >= sim.gateway["max_donors"]:
                    return self.json(409, {"error": "pool_limit",
                                           "message": "For this demo, the pool is limited to one donor account."})
                d = sim.new_donor(name, shares)
                d["state"] = "offline"
                d["last_seen"] = None
                sim.donors.append(d)
            token = "dnr_" + secrets.token_urlsafe(24)
            sim.state_changed()
            url = sim.gateway['public_url']
            return self.json(201, {"donor": d, "token": token, "commands": [
                "mkdir -p ~/agent-relay && cd ~/agent-relay", f"curl -fsSLO {url}/get/donor.py",
                f"python3 donor.py enroll --gateway {url} --token {token}",
                "python3 donor.py"]})
        def consumer_commands(token):
            url = sim.gateway['public_url']
            return ["mkdir -p ~/agent-relay && cd ~/agent-relay", f"curl -fsSLO {url}/get/consumer.py",
                    f"python3 consumer.py setup --gateway {url} --token {token}",
                    "python3 consumer.py codex   # or: claude"]
        if path == "/api/consumers":
            name = str(data.get("name", "")).strip()[:40]
            budget = sim.parse_budget(data.get("budget"), {"hour": 5_000_000, "day": 10_000_000, "parallel": 30})
            if not name or budget is None:
                return self.error(400, "A name is required, and limits must be positive, with the hourly limit no more than the daily one")
            time.sleep(0.4)
            with sim.lock:
                c = sim.new_consumer(name, budget)
                c["donor_id"] = data.get("donor_id")
                sim.consumers.append(c)
            token = "csm_" + secrets.token_urlsafe(24)
            sim.state_changed()
            return self.json(201, {"consumer": c, "token": token, "commands": consumer_commands(token)})
        if path.startswith("/api/consumers/") and path.endswith(("/limits", "/reset")):
            cid, _, action = path[len("/api/consumers/"):].partition("/")
            with sim.lock:
                c = next((c for c in sim.consumers if c["id"] == cid), None)
                if c is None:
                    return self.error(404, "Not found")
                if action == "limits":
                    budget = sim.parse_budget(data.get("budget"), c["budget"])
                    if budget is None:
                        return self.error(400, "Limits must be positive, with the hourly limit no more than the daily one")
                    c["budget"] = budget
                    c["donor_id"] = data.get("donor_id", c.get("donor_id"))
                else:
                    c["device"] = None
                out = dict(c)
            sim.state_changed()
            if action == "limits":
                return self.json(200, {"consumer": out})
            token = "csm_" + secrets.token_urlsafe(24)
            return self.json(200, {"consumer": out, "token": token, "commands": consumer_commands(token)})
        if path.startswith("/api/donors/") and path.endswith(("/pause", "/resume")):
            donor_id, _, action = path[len("/api/donors/"):].partition("/")
            with sim.lock:
                d = next((d for d in sim.donors if d["id"] == donor_id), None)
                if d is None:
                    return self.error(404, "Not found")
                if action == "pause":
                    d["state"] = "paused"
                else:
                    for p, a in d["providers"].items():
                        a["state"] = "exhausted" if self.sim.share_left(d, p) <= 0 else "ok"
                    d["state"] = "ready"
                    self.sim.settle(d)
                out = dict(d)
            sim.state_changed()
            return self.json(200, {"donor": out})
        self.error(404, "Not found")

    def do_DELETE(self):
        path = self.path.split("?", 1)[0]
        if not self.is_admin():
            return self.error(401, "Login required")
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            return self.error(415, "JSON required")
        kind, _, item = path[len("/api/"):].partition("/")
        sim = self.sim
        with sim.lock:
            table = {"donors": sim.donors, "consumers": sim.consumers}.get(kind)
            found = next((x for x in table or [] if x["id"] == item), None)
            if found is None:
                return self.error(404, "Not found")
            table.remove(found)
            sim.sessions = [s for s in sim.sessions if item not in (s["donor_id"], s["consumer_id"])]
        sim.state_changed()
        self.json(204)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=8765)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--token", default="relay-dev")
    ap.add_argument("--empty", action="store_true", help="start with no donors and no consumers")
    ap.add_argument("--quiet", action="store_true", help="no simulated traffic")
    ap.add_argument("--no-auth", action="store_true")
    ap.add_argument("--donors", type=int, default=1)
    ap.add_argument("--consumers", type=int, default=2)
    ap.add_argument("--max-donors", type=int, default=1)
    ap.add_argument("--every", type=float, default=4.0, help="seconds between simulated requests")
    ap.add_argument("--seed", type=int, default=None)
    args = ap.parse_args()
    if args.seed is not None:
        random.seed(args.seed)
    sim = Sim(args)
    Handler.sim, Handler.token, Handler.auth = sim, args.token, not args.no_auth
    if not args.quiet:
        threading.Thread(target=sim.loop, daemon=True).start()
    srv = ThreadingHTTPServer((args.host, args.port), Handler)
    srv.daemon_threads = True
    print(f"Agent Relay UI fixture on http://{args.host}:{args.port}  (admin token: {args.token})", flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
