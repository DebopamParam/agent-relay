"""Same traffic, two gateways: compares /api/state of gateway/server.py and the Rust gateway.

Starts each gateway in turn on loopback with a throwaway data directory, sends the same
scripted traffic (admin calls, enrollments, refused requests, and relayed requests answered
by a scripted donor: plain answers, a failover, a provider limit, a provider error, a broken
stream), then compares the two snapshots key by key. Ids, times and durations are replaced by
placeholders first; everything else must match. A difference is a bug unless gateway/PARITY.md
explains it.

    cargo build --release -p relay-gateway
    python3 tests/state_diff.py [path/to/relay-gateway]

The binary defaults to $RELAY_GATEWAY_BIN, then target/release/relay-gateway.
"""
from __future__ import annotations

import hashlib
import hmac
import http.client
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PORT = 14830
ADMIN = "test-admin-token-0123456789"
CODEX_CLIENT = {"originator": "codex_exec", "User-Agent": "codex_exec/0.164.0 (test)"}
CLAUDE_CLIENT = {"User-Agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli",
                 "anthropic-version": "2023-06-01"}


def call(port, method, path, body=None, headers=None, timeout=40):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    raw = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode()
    hdrs = dict(headers or {})
    if isinstance(body, dict):
        hdrs.setdefault("Content-Type", "application/json")
    conn.request(method, path, raw, hdrs)
    resp = conn.getresponse()
    data = resp.read()
    conn.close()
    return resp.status, data, resp


class Run:
    """One gateway and the scripted traffic against it."""

    def __init__(self, cmd, tmp):
        self.port = PORT
        self.log = open(tmp / "gateway.log", "w")
        self.proc = subprocess.Popen(cmd, env={
            **os.environ, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(self.port),
            "RELAY_DATA": str(tmp / "data"), "RELAY_MAX_DONORS": "3"}, stdout=self.log)
        for _ in range(100):
            try:
                if call(self.port, "GET", "/health")[0] == 200:
                    break
            except OSError:
                time.sleep(0.1)
        status, _, resp = call(self.port, "POST", "/api/login", {"token": ADMIN})
        assert status == 204, status
        self.admin = {"Cookie": resp.getheader("Set-Cookie").split(";")[0]}
        self.statuses = []

    def stop(self):
        self.proc.terminate()
        self.proc.wait()
        self.log.close()

    def api(self, method, path, body=None):
        status, data, _ = call(self.port, method, path, body if body is not None else {}, self.admin)
        self.statuses.append((method, path.split("/")[2], status))
        return status, json.loads(data) if data else None

    def state(self):
        state = json.loads(call(self.port, "GET", "/api/state", None, self.admin)[1])
        state.pop("v2", None)  # relay-gateway only: v2 devices and invites (gateway/PARITY.md)
        return state

    # Donors

    def beat(self, key, logins, slots, owner=None):
        headers = {"Authorization": "Bearer " + key, "X-Donor-Logins": logins, "X-Donor-Slots": slots}
        if owner is not None:
            headers["X-Donor-Owner"] = json.dumps(owner)
        status = call(self.port, "POST", "/donor/heartbeat", b"", headers)[0]
        assert status == 200, status

    def next_job(self, keys):
        """Polls the donor the waiting request is placed on (so no poll waits out its 25 s)."""
        for _ in range(200):
            state = self.state()
            for donor in state["donors"]:
                if donor["queued"]:
                    status, data, _ = call(self.port, "GET", "/donor/poll", None,
                                           {"Authorization": "Bearer " + keys[donor["name"]]})
                    assert status == 200, status
                    return keys[donor["name"]], json.loads(data)
            time.sleep(0.05)
        raise AssertionError("no request was queued on a donor")

    def part(self, key, job, part, body=b"", status=None, meta=None, more=False, abort=False):
        headers = {"Authorization": "Bearer " + key, "X-Result-Part": str(part),
                   "X-Result-More": "1" if more else "0", "Content-Type": "application/octet-stream"}
        if status is not None:
            headers["X-Upstream-Status"] = str(status)
            headers["X-Upstream-Meta"] = json.dumps(meta or {})
        if abort:
            headers["X-Result-Abort"] = "1"
        return call(self.port, "POST", f"/donor/result/{job['id']}", body, headers)[0]

    # Consumers

    def signed(self, device, path, body, headers, secret=None):
        raw = json.dumps(body).encode()
        stamp, nonce = str(int(time.time())), secrets.token_hex(16)
        base = "\n".join(("POST", path, stamp, nonce, hashlib.sha256(raw).hexdigest())).encode()
        sig = hmac.new((secret or device["secret"]).encode(), base, hashlib.sha256).hexdigest()
        return call(self.port, "POST", path, raw, {
            **headers, "Content-Type": "application/json", "X-Relay-Device": device["device_id"],
            "X-Relay-Time": stamp, "X-Relay-Nonce": nonce, "X-Relay-Signature": sig})

    def codex(self, device, session, model="gpt-5.5", **kw):
        body = {"model": model, "stream": True, "instructions": "be brief",
                "input": [{"role": "user", "content": "hi"}]}
        return self.signed(device, "/v1/responses", body, {"session_id": session, **CODEX_CLIENT}, **kw)

    def claude(self, device, session, path="/anthropic/v1/messages?beta=true", model="claude-opus-5-5"):
        body = {"model": model, "stream": True, "max_tokens": 64, "system": "be brief",
                "messages": [{"role": "user", "content": "hi"}]}
        return self.signed(device, path, body, {"X-Claude-Code-Session-Id": session, **CLAUDE_CLIENT})

    def relayed(self, send, serve):
        """Sends a consumer request in a thread and plays the donor side with serve()."""
        out = {}

        def consumer():
            status, data, resp = send()
            out["status"], out["body"] = status, data
        t = threading.Thread(target=consumer)
        t.start()
        serve()
        t.join(60)
        self.statuses.append(("relay", "", out.get("status")))
        return out


SSE = "text/event-stream"


def codex_events():
    usage = {"input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1024}, "output_tokens": 30}
    return (b'event: response.created\ndata: {"type":"response.created"}\n\n',
            b'event: response.completed\ndata: ' + json.dumps(
                {"type": "response.completed", "response": {"usage": usage}}).encode() + b"\n\n")


def claude_events():
    start = {"type": "message_start", "message": {"usage": {
        "input_tokens": 12, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 1800, "output_tokens": 1}}}
    delta = {"type": "message_delta", "usage": {"output_tokens": 25}}
    return (f"event: message_start\ndata: {json.dumps(start)}\n\n".encode(),
            f"event: message_delta\ndata: {json.dumps(delta)}\n\n".encode())


def script(run: Run):
    """The traffic. Every step is the same for both gateways."""
    t0 = int(time.time())
    codex_meta = {"Content-Type": SSE, "x-codex-primary-used-percent": "12.5",
                  "x-codex-secondary-used-percent": "30", "x-codex-primary-reset-at": str(t0 + 3600),
                  "x-codex-secondary-reset-at": str(t0 + 5 * 86400)}
    claude_meta = {"content-type": SSE, "anthropic-ratelimit-unified-5h-utilization": "0.08",
                   "anthropic-ratelimit-unified-5h-reset": str(t0 + 3600),
                   "anthropic-ratelimit-unified-7d-utilization": "0.21",
                   "anthropic-ratelimit-unified-7d-reset": str(t0 + 86400)}

    _, d1 = run.api("POST", "/api/donors", {"name": "Both", "shares": {
        "codex": {"5h": 40, "week": 60}, "claude": {"5h": "30", "week": 50.5}}})
    _, d2 = run.api("POST", "/api/donors", {"name": "Codex", "shares": {"codex": {"5h": 50, "week": 50}}})
    run.api("POST", "/api/donors", {"name": "Bad", "shares": {"codex": {"5h": 0, "week": 50}}})
    run.api("POST", "/api/donors", {"name": "Bad", "shares": {"gemini": {"5h": 10, "week": 50}}})
    run.api("POST", "/api/donors", {"shares": {"codex": {"5h": 10, "week": 50}}})
    keys = {"Both": d1["token"], "Codex": d2["token"]}
    _, c1 = run.api("POST", "/api/consumers", {"name": "  Desk  "})
    _, c2 = run.api("POST", "/api/consumers", {"name": "Laptop", "budget": {"hour": 200000, "day": 400000, "parallel": 2}})
    _, c3 = run.api("POST", "/api/consumers", {"name": "Linked", "donor_id": d2["donor"]["id"], "budget": None})
    run.api("POST", "/api/consumers", {"name": "Bad", "budget": {"hour": 10, "day": 5}})
    run.api("POST", "/api/consumers", {"name": "Bad", "donor_id": "dnr_nope"})
    run.api("POST", "/api/consumers", {"name": ""})
    run.api("POST", f"/api/consumers/{c2['consumer']['id']}/limits", {"budget": {"hour": 300000}})
    run.api("POST", f"/api/consumers/{c3['consumer']['id']}/limits", {"budget": {"parallel": True}})
    run.api("POST", f"/api/consumers/{c3['consumer']['id']}/limits", {"donor_id": "dnr_nope"})
    run.api("POST", "/api/consumers/csm_nope/limits", {})

    devices = {}
    for name, made in (("desk", c1), ("laptop", c2)):
        status, data, _ = call(run.port, "POST", "/v1/enroll", {"token": made["token"]})
        assert status == 200, (status, data)
        devices[name] = json.loads(data)
    run.statuses.append(("enroll", "again", call(run.port, "POST", "/v1/enroll", {"token": c1["token"]})[0]))
    run.statuses.append(("enroll", "unknown", call(run.port, "POST", "/v1/enroll", {"token": "csm_x"})[0]))
    desk, laptop = devices["desk"], devices["laptop"]

    def beat():
        run.beat(keys["Both"], "codex,claude", "3", {"paused": [], "shares": {"claude": {"5h": 20}}})
        run.beat(keys["Codex"], "codex", "2")
    beat()

    # Refused before routing.
    run.statuses.append(("refused", "sig", run.codex(desk, "s0", secret="wrong")[0]))
    run.statuses.append(("refused", "model", run.codex(desk, "s0", model="claude-opus-5-5")[0]))
    run.statuses.append(("refused", "client", run.signed(desk, "/v1/responses", {"model": "gpt-5.5"},
                                                         {"User-Agent": "curl/8"})[0]))
    run.statuses.append(("refused", "path", run.claude(laptop, "k0", path="/anthropic/v1/complete")[0]))

    def answer(meta, events, status=200):
        def serve():
            key, job = run.next_job(keys)
            assert run.part(key, job, 0, events[0], status=status, meta=meta, more=True) == 204
            assert run.part(key, job, 1, events[1]) == 204
        return serve

    # Served: two turns of one Codex session, one Claude Code turn.
    run.relayed(lambda: run.codex(desk, "s1"), answer(codex_meta, codex_events()))
    beat()
    run.relayed(lambda: run.codex(desk, "s1"), answer(codex_meta, codex_events()))
    run.relayed(lambda: run.claude(laptop, "k1"), answer(claude_meta, claude_events()))
    beat()

    # A provider limit on the only Claude donor: benched, and no capacity left.
    def limited():
        key, job = run.next_job(keys)
        meta = {"content-type": "application/json", "relay-reason": "upstream_limit", "retry-after": "120"}
        run.part(key, job, 0, b'{"type":"error"}', status=429, meta=meta)
    run.relayed(lambda: run.claude(laptop, "k2"), limited)

    # The first donor cannot reach the provider: the request fails over to the other one.
    def failover():
        key, job = run.next_job(keys)
        run.part(key, job, 0, b"", status=502, meta={})
        answer(codex_meta, codex_events())()
    run.relayed(lambda: run.codex(desk, "s2"), failover)
    beat()

    # A provider error passes through; a broken stream counts as failed.
    run.relayed(lambda: run.codex(desk, "s3"), answer({"content-type": "application/json"},
                                                      (b'{"error":', b'"bad"}'), status=400))

    def broken():
        key, job = run.next_job(keys)
        run.part(key, job, 0, codex_events()[0], status=200, meta=codex_meta, more=True)
        run.part(key, job, 1, b"event: resp", more=True, abort=True)
    run.relayed(lambda: run.codex(desk, "s4"), broken)
    beat()

    # Admin changes.
    run.api("POST", f"/api/donors/{d2['donor']['id']}/pause")
    run.api("POST", f"/api/donors/{d2['donor']['id']}/resume")
    run.api("POST", f"/api/donors/{d1['donor']['id']}/pause")
    run.api("POST", "/api/donors/dnr_nope/pause")
    run.api("POST", f"/api/consumers/{c2['consumer']['id']}/reset")
    run.api("DELETE", f"/api/consumers/{c3['consumer']['id']}")
    run.api("DELETE", "/api/consumers/csm_nope")
    beat()
    time.sleep(0.3)
    return run.state()


# Comparison

TIME_KEYS = {"at", "created_at", "last_seen", "bound_at", "started_at", "key_expires", "last_at",
             "read_at", "reset_at", "since", "until", "limited_until"}
MS_KEYS = {"ms", "first_byte_ms", "first_byte_ms_p50"}
ID = re.compile(r"\b(dnr|csm|dev|req)_[0-9a-f]{6}(?:[0-9a-f]{10})?\b")  # request ids: 16 hex in Rust (PARITY.md)


class Normal:
    def __init__(self):
        self.ids = {}

    def id(self, text):
        return ID.sub(lambda m: self.ids.setdefault(m.group(0), f"<{m.group(1)}{len(self.ids)}>"), text)

    def __call__(self, node, key=None):
        if isinstance(node, dict):
            # Sorted, so ids get the same placeholders whatever order each gateway writes keys in.
            return {self.id(k): self(v, k) for k, v in sorted(node.items())}
        if isinstance(node, list):
            items = [self(v, key) for v in node]
            if key == "sessions":
                items.sort(key=lambda s: json.dumps(s, sort_keys=True))
            return items
        timed = key in TIME_KEYS or (key or "").endswith("_at")
        if timed and isinstance(node, (int, float)) and not isinstance(node, bool):
            return "<time>"
        if key in MS_KEYS and isinstance(node, (int, float)):
            return "<ms>"
        if key in ("key", "session") and isinstance(node, str):
            return self.id("<session>")
        if key == "public_url":
            return "<url>"
        if isinstance(node, str):
            return self.id(node)
        return node


def diff(a, b, path="", out=None):
    out = [] if out is None else out
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a or k not in b:
                out.append(f"{path}/{k}: only in {'rust' if k in b else 'python'}")
            else:
                diff(a[k], b[k], f"{path}/{k}", out)
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: {len(a)} items in python, {len(b)} in rust")
        for i, (x, y) in enumerate(zip(a, b)):
            diff(x, y, f"{path}[{i}]", out)
    elif isinstance(a, (int, float)) and isinstance(b, (int, float)) and not isinstance(a, bool) and not isinstance(b, bool):
        if a != b and abs(a - b) > 1e-9 * max(abs(a), abs(b)):
            out.append(f"{path}: python {a!r}, rust {b!r}")
    elif a != b:
        out.append(f"{path}: python {a!r}, rust {b!r}")
    return out


def main():
    binary = (sys.argv[1] if len(sys.argv) > 1 else os.environ.get("RELAY_GATEWAY_BIN")
              or str(ROOT / "target/release/relay-gateway"))
    if not Path(binary).exists():
        sys.exit(f"No Rust gateway at {binary}: cargo build --release -p relay-gateway")
    tmp = Path(tempfile.mkdtemp(prefix="relay-state-diff-"))
    results = {}
    try:
        for name, cmd in (("python", [sys.executable, str(ROOT / "gateway/server.py")]), ("rust", [binary])):
            (tmp / name).mkdir()
            run = Run(cmd, tmp / name)
            try:
                results[name] = (script(run), run.statuses)
            finally:
                run.stop()
        (py, py_status), (rs, rs_status) = results["python"], results["rust"]
        problems = diff(Normal()(py), Normal()(rs))
        if py_status != rs_status:
            problems.append(f"status codes differ:\n  python {py_status}\n  rust   {rs_status}")
        for p in problems:
            print("DIFF", p)
        print(f"{len(py_status)} calls, {len(problems)} differences")
        if os.environ.get("KEEP"):
            print("kept", tmp)
        return 1 if problems else 0
    finally:
        if not os.environ.get("KEEP"):
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
