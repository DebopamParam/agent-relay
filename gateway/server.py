#!/usr/bin/env python3
"""Codex Relay gateway.

Consumers send Codex Responses requests here with a relay key. The gateway
pins each Codex session to one donor, queues the request for that donor, and
streams the donor's provider response back. Donors dial out to the gateway, so
they can sit behind NAT. The gateway never holds a provider credential.

Standard library only. See docs/API.md for the wire contract.
"""
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import mimetypes
import os
import queue
import secrets
import sys
import threading
import time
from collections import deque
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Optional

MAX_DONORS = 1  # The demo pool is limited to one donor account.

MAX_BODY = 32 * 1024 * 1024
POLL_SECONDS = 25
PICKUP_SECONDS = 20
DONOR_STALE_SECONDS = 45
EXHAUSTED_FALLBACK_SECONDS = 3600
STREAM_LIMIT_SECONDS = 15 * 60
STREAM_IDLE_SECONDS = 5 * 60
FORWARD_HEADERS = ("user-agent", "openai-beta", "originator", "version", "session_id",
                   "conversation_id", "x-client-request-id", "content-encoding", "accept")
WEB = Path(__file__).resolve().parent / "web"
PAGES = {"/": "index.html", "/present": "present.html", "/login": "login.html"}


def now() -> float:
    return time.time()


def new_id(prefix: str) -> str:
    return f"{prefix}_{secrets.token_hex(3)}"


def digest(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def log(**data):
    # Never log bodies, keys, or provider headers.
    print(json.dumps({"at": round(now(), 3), **data}), flush=True)


# --- Domain -----------------------------------------------------------------

# Codex reports usage for two rolling windows. Each donor gives the relay a share of each.
WINDOWS = {"5h": "primary", "week": "secondary"}


@dataclass
class Donor:
    id: str
    name: str
    token_sha: str
    created_at: float
    share_5h: float = 20.0    # percent of the 5-hour limit the relay may use
    share_week: float = 10.0  # percent of the weekly limit the relay may use
    used_tokens: int = 0
    requests: int = 0
    paused: bool = False
    limited_until: float = 0.0
    # Per window: account usage when the relay first used it ("base"), latest usage, reset time.
    windows: dict = field(default_factory=dict)
    last_seen: float = 0.0
    quota: Optional[dict] = None
    active_jobs: int = 0
    jobs: deque = field(default_factory=deque)

    def share(self, window: str) -> float:
        return self.share_5h if window == "5h" else self.share_week

    def donated(self, window: str, t: float) -> float:
        """Points of this window's limit used since the relay started using it.

        The provider reports usage for the whole account, so the owner's own Codex use
        in the same window counts too. The relay can take less than its share, never more.
        """
        w = self.current(window, t)
        return max(0.0, w["pct"] - w["base"]) if w else 0.0

    def current(self, window: str, t: float) -> Optional[dict]:
        w = self.windows.get(window)
        return None if not w or (w.get("reset_at") and t >= w["reset_at"]) else w

    def headroom(self, t: float) -> float:
        return min(self.share(w) - self.donated(w, t) for w in WINDOWS)

    def note_quota(self, quota: dict, t: float):
        for window, key in WINDOWS.items():
            pct = quota.get(key + "_pct")
            if pct is None:
                continue
            reset = quota.get(key + "_reset_at")
            w = self.current(window, t)
            if w is None or pct < w["pct"] - 1:
                self.windows[window] = {"base": pct, "pct": pct, "reset_at": reset}
            else:
                w["pct"] = max(w["pct"], pct)
                w["reset_at"] = reset or w.get("reset_at")

    def state(self, t: float) -> str:
        if self.paused:
            return "paused"
        if t - self.last_seen > DONOR_STALE_SECONDS:
            return "offline"
        if self.headroom(t) <= 0 or self.limited_until > t:
            return "exhausted"
        return "busy" if self.active_jobs else "ready"

    def eligible(self, t: float) -> bool:
        return self.state(t) in ("ready", "busy")

    def public(self, t: float) -> dict:
        donation = {w: {"share": self.share(w), "donated": round(self.donated(w, t), 2),
                        "base": (self.current(w, t) or {}).get("base")} for w in WINDOWS}
        return {"id": self.id, "name": self.name, "state": self.state(t),
                "donation": donation, "used_tokens": self.used_tokens,
                "quota": self.quota, "last_seen": self.last_seen or None,
                "active_jobs": self.active_jobs, "requests": self.requests}

    def saved(self) -> dict:
        return {"id": self.id, "name": self.name, "token_sha": self.token_sha,
                "created_at": self.created_at, "share_5h": self.share_5h, "share_week": self.share_week,
                "used_tokens": self.used_tokens, "requests": self.requests,
                "paused": self.paused, "limited_until": self.limited_until, "windows": self.windows}


@dataclass
class Consumer:
    id: str
    name: str
    token_sha: str
    created_at: float
    last_seen: Optional[float] = None
    requests: int = 0

    def public(self) -> dict:
        return {"id": self.id, "name": self.name, "created_at": self.created_at,
                "last_seen": self.last_seen, "requests": self.requests}

    def saved(self) -> dict:
        return {"id": self.id, "name": self.name, "token_sha": self.token_sha,
                "created_at": self.created_at, "requests": self.requests}


@dataclass
class Session:
    key: str
    consumer_id: str
    donor_id: str
    turns: int = 0
    input_tokens: int = 0
    cached_tokens: int = 0
    output_tokens: int = 0
    last_at: float = 0.0

    def public(self) -> dict:
        return {"key": self.key[:8], "consumer_id": self.consumer_id, "donor_id": self.donor_id,
                "turns": self.turns, "input_tokens": self.input_tokens,
                "cached_tokens": self.cached_tokens, "output_tokens": self.output_tokens,
                "last_at": self.last_at}


class Job:
    """One consumer request, handed from the consumer thread to a donor thread."""

    def __init__(self, consumer: Consumer, session: str, headers: dict, body: bytes):
        self.id = new_id("req")
        self.consumer = consumer
        self.session = session
        self.headers = headers
        self.body = body
        self.donor: Optional[Donor] = None
        self.route: Optional[str] = None
        self.claimed = False
        self.started = threading.Event()
        self.status = 0
        self.meta: dict = {}
        self.chunks: queue.Queue = queue.Queue(maxsize=256)
        self.next_part = 0
        self.cancelled = threading.Event()


def route(donors: list, pinned: Optional[Donor], t: float):
    """Keep a session on its donor until that donor stops being eligible.

    Returns (donor, how) where how is pinned, new or switched, or (None, None).
    """
    if pinned is not None and pinned.eligible(t):
        return pinned, "pinned"
    candidates = [d for d in donors if d.eligible(t)]
    if not candidates:
        return None, None
    chosen = max(candidates, key=lambda d: (d.headroom(t), -d.active_jobs))
    return chosen, ("switched" if pinned is not None else "new")


def quota_from_meta(meta: dict) -> Optional[dict]:
    def num(name):
        try:
            return float(meta[name])
        except (KeyError, TypeError, ValueError):
            return None
    quota = {"primary_pct": num("x-codex-primary-used-percent"),
             "secondary_pct": num("x-codex-secondary-used-percent"),
             "primary_reset_at": num("x-codex-primary-reset-at"),
             "secondary_reset_at": num("x-codex-secondary-reset-at")}
    return quota if any(v is not None for v in quota.values()) else None


class UsageScanner:
    """Finds the usage block in a Responses SSE stream without keeping the stream."""

    LIMIT = 8 * 1024 * 1024

    def __init__(self):
        self.buffer = b""
        self.usage: Optional[dict] = None

    def feed(self, chunk: bytes):
        self.buffer = (self.buffer + chunk).replace(b"\r\n", b"\n")
        while b"\n\n" in self.buffer:
            block, self.buffer = self.buffer.split(b"\n\n", 1)
            if b"response.completed" in block or b"response.incomplete" in block:
                self._parse(block)
        if len(self.buffer) > self.LIMIT:
            self.buffer = b""

    def _parse(self, block: bytes):
        data = b"\n".join(line[5:].strip() for line in block.split(b"\n") if line.startswith(b"data:"))
        try:
            usage = json.loads(data).get("response", {}).get("usage")
        except ValueError:
            return
        if isinstance(usage, dict):
            self.usage = usage

    def tokens(self) -> tuple:
        u = self.usage or {}
        cached = (u.get("input_tokens_details") or {}).get("cached_tokens") or 0
        return int(u.get("input_tokens") or 0), int(cached), int(u.get("output_tokens") or 0)


# --- State ------------------------------------------------------------------

class Bus:
    def __init__(self):
        self.lock = threading.Lock()
        self.subscribers: list = []

    def subscribe(self) -> queue.Queue:
        q: queue.Queue = queue.Queue(maxsize=500)
        with self.lock:
            self.subscribers.append(q)
        return q

    def unsubscribe(self, q):
        with self.lock:
            if q in self.subscribers:
                self.subscribers.remove(q)

    def publish(self, kind: str, data: dict):
        with self.lock:
            for q in self.subscribers:
                try:
                    q.put_nowait((kind, data))
                except queue.Full:
                    pass


class Relay:
    def __init__(self, path: Path, public_url: str):
        self.path = path
        self.public_url = public_url
        self.started_at = now()
        self.lock = threading.Condition()
        self.donors: dict = {}
        self.consumers: dict = {}
        self.sessions: dict = {}
        self.claimed: dict = {}
        self.recent: deque = deque(maxlen=30)
        self.first_bytes: deque = deque(maxlen=200)
        self.totals = {"requests": 0, "failed": 0, "input_tokens": 0, "cached_tokens": 0,
                       "output_tokens": 0}
        self.bus = Bus()
        self.state_dirty = threading.Event()
        self._load()

    # Persistence keeps keys (hashed), caps and counters across restarts.
    def _load(self):
        if not self.path.exists():
            return
        data = json.loads(self.path.read_text())
        known = set(Donor.__dataclass_fields__)
        for d in data.get("donors", []):
            self.donors[d["id"]] = Donor(**{k: v for k, v in d.items() if k in known})
        for c in data.get("consumers", []):
            self.consumers[c["id"]] = Consumer(**c)
        self.totals.update(data.get("totals", {}))

    def save(self):
        data = {"donors": [d.saved() for d in self.donors.values()],
                "consumers": [c.saved() for c in self.consumers.values()],
                "totals": self.totals}
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(data, indent=1))
        os.chmod(tmp, 0o600)
        tmp.replace(self.path)

    def snapshot(self) -> dict:
        t = now()
        with self.lock:
            fb = sorted(self.first_bytes)
            sessions = sorted(self.sessions.values(), key=lambda s: -s.last_at)[:20]
            return {
                "gateway": {"name": "Codex Relay", "started_at": self.started_at,
                            "max_donors": MAX_DONORS, "public_url": self.public_url},
                "donors": [d.public(t) for d in self.donors.values()],
                "consumers": [c.public() for c in self.consumers.values()],
                "sessions": [s.public() for s in sessions],
                "recent": list(self.recent),
                "totals": {**self.totals, "first_byte_ms_p50": fb[len(fb) // 2] if fb else None},
            }

    def emit(self, job: Job, phase: str, **extra):
        event = {"id": job.id, "phase": phase, "at": round(now(), 3),
                 "consumer_id": job.consumer.id,
                 "donor_id": job.donor.id if job.donor else None,
                 "session": job.session[:8], "route": job.route, "model": None,
                 "input_tokens": None, "cached_tokens": None, "output_tokens": None,
                 "first_byte_ms": None, "ms": None, "status": None, "reason": None, **extra}
        self.bus.publish("request", event)
        if phase in ("done", "failed"):
            with self.lock:
                self.recent.appendleft(event)
            self.state_dirty.set()
        return event

    def authenticate(self, table: dict, header: str, prefix: str):
        if not header.startswith("Bearer " + prefix):
            return None
        sha = digest(header[7:])
        with self.lock:
            for item in table.values():
                if hmac.compare_digest(item.token_sha, sha):
                    return item
        return None

    def add_donor(self, name: str, share_5h: float, share_week: float):
        token = "dnr_" + secrets.token_urlsafe(32)
        with self.lock:
            if len(self.donors) >= MAX_DONORS:
                return None, None
            donor = Donor(new_id("dnr"), name, digest(token), now(), share_5h, share_week)
            self.donors[donor.id] = donor
            self.save()
        self.state_dirty.set()
        return donor, token

    def add_consumer(self, name: str):
        token = "csm_" + secrets.token_urlsafe(32)
        with self.lock:
            consumer = Consumer(new_id("csm"), name, digest(token), now())
            self.consumers[consumer.id] = consumer
            self.save()
        self.state_dirty.set()
        return consumer, token

    def assign(self, job: Job):
        """Pick a donor for the job's session and queue it there."""
        t = now()
        with self.lock:
            session = self.sessions.get(job.session)
            pinned = self.donors.get(session.donor_id) if session else None
            donor, how = route(list(self.donors.values()), pinned, t)
            if donor is None:
                return None
            if session is None:
                session = Session(job.session, job.consumer.id, donor.id)
                self.sessions[job.session] = session
            session.donor_id = donor.id
            job.donor = donor
            job.claimed = False
            donor.jobs.append(job)
            self.lock.notify_all()
            return how

    def withdraw(self, job: Job) -> bool:
        """Take an unclaimed job back. False if a donor already holds it."""
        with self.lock:
            if job.claimed:
                return False
            if job.donor and job in job.donor.jobs:
                job.donor.jobs.remove(job)
            return True

    def poll(self, donor: Donor) -> Optional[Job]:
        deadline = now() + POLL_SECONDS
        with self.lock:
            was = donor.state(now())
            donor.last_seen = now()
            if donor.state(now()) != was:
                self.state_dirty.set()
            while True:
                while donor.jobs and donor.jobs[0].cancelled.is_set():
                    donor.jobs.popleft()
                if donor.jobs and not donor.paused:
                    job = donor.jobs.popleft()
                    job.claimed = True
                    donor.active_jobs += 1
                    self.claimed[job.id] = job
                    return job
                left = deadline - now()
                if left <= 0:
                    return None
                self.lock.wait(min(left, 5))
                donor.last_seen = now()

    def mark_limited(self, donor: Donor, meta: dict):
        reset = quota_from_meta(meta) or {}
        until = max(reset.get("primary_reset_at") or 0, reset.get("secondary_reset_at") or 0)
        with self.lock:
            donor.limited_until = until if until > now() else now() + EXHAUSTED_FALLBACK_SECONDS
            self.save()
        self.state_dirty.set()

    def finish(self, job: Job, usage: tuple, first_byte_ms: Optional[int]):
        inp, cached, out = usage
        t = now()
        with self.lock:
            donor = job.donor
            donor.used_tokens += inp + out
            donor.requests += 1
            job.consumer.requests += 1
            job.consumer.last_seen = t
            s = self.sessions.get(job.session)
            if s:
                s.turns += 1
                s.input_tokens += inp
                s.cached_tokens += cached
                s.output_tokens += out
                s.last_at = t
            self.totals["requests"] += 1
            self.totals["input_tokens"] += inp
            self.totals["cached_tokens"] += cached
            self.totals["output_tokens"] += out
            if first_byte_ms is not None:
                self.first_bytes.append(first_byte_ms)
            self.save()

    def failed(self, job: Job):
        with self.lock:
            self.totals["failed"] += 1
            job.consumer.last_seen = now()

    def release(self, job: Job):
        with self.lock:
            if self.claimed.pop(job.id, None) is not None:
                job.donor.active_jobs = max(0, job.donor.active_jobs - 1)
        self.state_dirty.set()

    def claimed_by(self, donor: Donor, job_id: str) -> Optional[Job]:
        with self.lock:
            job = self.claimed.get(job_id)
        if job is None or job.donor is not donor:
            return None
        return job


def session_key(consumer: Consumer, headers, body: Optional[dict]) -> str:
    # Codex sends one session id per conversation. Fall back to the prompt cache
    # key, then to the consumer, so every request still has a stable key.
    raw = headers.get("session_id") or headers.get("conversation_id")
    if not raw and body:
        raw = body.get("prompt_cache_key")
    return digest(f"{consumer.id}:{raw or 'default'}")


# --- HTTP -------------------------------------------------------------------

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "CodexRelay"
    relay: Relay
    admin_cookie: str
    admin_token: str

    def log_message(self, *args):
        pass

    # Responses

    def send_json(self, code: int, payload=None, headers=None):
        body = b"" if payload is None else json.dumps(payload).encode()
        self.send_response(code)
        if payload is not None:
            self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def api_error(self, code: int, message: str, kind: str = "relay_error"):
        # The request body may be unread, so the connection cannot be reused.
        self.close_connection = True
        self.send_json(code, {"error": {"message": message, "type": kind}}, {"Connection": "close"})

    def security_headers(self):
        self.send_header("Content-Security-Policy",
                         "default-src 'self'; script-src 'self'; "
                         "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; "
                         "font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; "
                         "connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")

    def send_file(self, path: Path):
        try:
            body = path.read_bytes()
        except OSError:
            self.api_error(404, "Not found")
            return
        kind = mimetypes.guess_type(path.name)[0] or "application/octet-stream"
        self.send_response(200)
        self.send_header("Content-Type", kind + ("; charset=utf-8" if kind.startswith("text") or kind.endswith("javascript") else ""))
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-cache")
        self.security_headers()
        self.end_headers()
        self.wfile.write(body)

    def redirect(self, location: str):
        self.send_response(302)
        self.send_header("Location", location)
        self.send_header("Content-Length", "0")
        self.end_headers()

    # Request bodies

    def read_body(self, limit: int = MAX_BODY) -> Optional[bytes]:
        if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
            parts, size = [], 0
            for chunk in self.iter_chunked():
                size += len(chunk)
                if size > limit:
                    return None
                parts.append(chunk)
            return b"".join(parts)
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return None
        if length < 0 or length > limit:
            return None
        return self.rfile.read(length)

    def iter_chunked(self):
        while True:
            line = self.rfile.readline(1024)
            size = int(line.split(b";")[0].strip() or b"0", 16)
            if size == 0:
                while self.rfile.readline(1024) not in (b"\r\n", b"\n", b""):
                    pass
                return
            data = self.rfile.read(size)
            self.rfile.readline(8)
            yield data

    def iter_body(self):
        if "chunked" in self.headers.get("Transfer-Encoding", "").lower():
            yield from self.iter_chunked()
            return
        left = int(self.headers.get("Content-Length", "0"))
        while left > 0:
            data = self.rfile.read1(min(65536, left))
            if not data:
                return
            left -= len(data)
            yield data

    def json_body(self) -> Optional[dict]:
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            self.api_error(415, "JSON required")
            return None
        raw = self.read_body(64 * 1024)
        try:
            data = json.loads(raw or b"{}")
        except ValueError:
            data = None
        if not isinstance(data, dict):
            self.api_error(400, "Body must be a JSON object")
            return None
        return data

    # Admin session

    def is_admin(self) -> bool:
        for part in self.headers.get("Cookie", "").split(";"):
            name, _, value = part.strip().partition("=")
            if name == "relay_admin" and hmac.compare_digest(value, self.admin_cookie):
                return True
        return False

    def secure_cookie(self) -> str:
        https = self.headers.get("X-Forwarded-Proto") == "https" or self.relay.public_url.startswith("https")
        return "; Secure" if https else ""

    # Routing

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        if path == "/health":
            self.send_json(200, {"ok": True})
        elif path == "/donor/poll":
            self.donor_poll()
        elif path == "/v1/whoami":
            consumer = self.relay.authenticate(self.relay.consumers, self.headers.get("Authorization", ""), "csm_")
            if consumer is None:
                self.api_error(401, "Unknown relay key", "invalid_api_key")
            else:
                self.send_json(200, {"consumer": consumer.name, "id": consumer.id})
        elif path == "/login":
            self.send_file(WEB / "login.html")
        elif path.startswith("/assets/") and "/" not in path[8:] and not path[8:].startswith("."):
            self.send_file(WEB / path[8:])
        elif not self.is_admin():
            if path.startswith("/api/"):
                self.api_error(401, "Login required")
            else:
                self.redirect("/login")
        elif path in PAGES:
            self.send_file(WEB / PAGES[path])
        elif path == "/api/state":
            self.send_json(200, self.relay.snapshot())
        elif path == "/api/events":
            self.dashboard_events()
        else:
            self.api_error(404, "Not found")

    def do_POST(self):
        path = self.path.split("?", 1)[0]
        if path == "/v1/responses":
            self.consumer_request()
        elif path.startswith("/donor/result/"):
            self.donor_result(path[len("/donor/result/"):])
        elif path == "/api/login":
            self.login()
        elif not self.is_admin():
            self.api_error(401, "Login required")
        elif path == "/api/logout":
            self.send_json(204, headers={"Set-Cookie": "relay_admin=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"})
        elif path == "/api/donors":
            self.create_donor()
        elif path == "/api/consumers":
            self.create_consumer()
        elif path.startswith("/api/donors/") and path.endswith(("/pause", "/resume")):
            self.toggle_donor(path)
        else:
            self.api_error(404, "Not found")

    def do_DELETE(self):
        path = self.path.split("?", 1)[0]
        if not self.is_admin():
            self.api_error(401, "Login required")
            return
        if not self.headers.get("Content-Type", "").startswith("application/json"):
            self.api_error(415, "JSON required")
            return
        relay = self.relay
        kind, _, item = path.removeprefix("/api/").partition("/")
        table = {"donors": relay.donors, "consumers": relay.consumers}.get(kind)
        with relay.lock:
            removed = table.pop(item, None) if table is not None else None
            if removed is not None:
                relay.sessions = {k: s for k, s in relay.sessions.items()
                                  if item not in (s.donor_id, s.consumer_id)}
                relay.save()
        if removed is None:
            self.api_error(404, "Not found")
            return
        relay.state_dirty.set()
        self.send_json(204)

    # Admin API

    def login(self):
        data = self.json_body()
        if data is None:
            return
        if not hmac.compare_digest(str(data.get("token", "")), self.admin_token):
            time.sleep(1)
            self.api_error(401, "Wrong admin token")
            return
        cookie = f"relay_admin={self.admin_cookie}; Path=/; HttpOnly; SameSite=Strict; Max-Age=43200"
        self.send_json(204, headers={"Set-Cookie": cookie + self.secure_cookie()})

    def commands(self, role: str, token: str) -> list:
        url = self.relay.public_url
        repo = os.environ.get("RELAY_REPO_URL")
        lines = [f"git clone {repo} codex-relay && cd codex-relay"] if repo else ["cd codex-relay"]
        if role == "donor":
            return lines + [f"python3 donor/donor.py enroll --gateway {url} --token {token}",
                            "python3 donor/donor.py"]
        return lines + [f"python3 consumer/consumer.py setup --gateway {url} --token {token}",
                        "python3 consumer/consumer.py run"]

    def create_donor(self):
        data = self.json_body()
        if data is None:
            return
        name = str(data.get("name", "")).strip()[:40]
        try:
            shares = [float(data.get(k, 0)) for k in ("share_5h", "share_week")]
        except (TypeError, ValueError):
            shares = [0, 0]
        if not name or not all(0 < x <= 100 for x in shares):
            self.api_error(400, "Name and shares between 1 and 100 percent are required")
            return
        donor, token = self.relay.add_donor(name, *shares)
        if donor is None:
            self.send_json(409, {"error": "pool_limit",
                                 "message": "For this demo, the pool is limited to one donor account."})
            return
        log(event="donor_added", donor=donor.id)
        self.send_json(201, {"donor": donor.public(now()), "token": token,
                             "commands": self.commands("donor", token)})

    def create_consumer(self):
        data = self.json_body()
        if data is None:
            return
        name = str(data.get("name", "")).strip()[:40]
        if not name:
            self.api_error(400, "Name is required")
            return
        consumer, token = self.relay.add_consumer(name)
        log(event="consumer_added", consumer=consumer.id)
        self.send_json(201, {"consumer": consumer.public(), "token": token,
                             "commands": self.commands("consumer", token)})

    def toggle_donor(self, path: str):
        if self.json_body() is None:
            return
        donor_id, _, action = path.removeprefix("/api/donors/").partition("/")
        relay = self.relay
        with relay.lock:
            donor = relay.donors.get(donor_id)
            if donor is not None:
                donor.paused = action == "pause"
                if action == "resume":
                    donor.limited_until = 0.0
                relay.save()
                relay.lock.notify_all()
        if donor is None:
            self.api_error(404, "Not found")
            return
        relay.state_dirty.set()
        self.send_json(200, {"donor": donor.public(now())})

    def dashboard_events(self):
        q = self.relay.bus.subscribe()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Accel-Buffering", "no")
        self.end_headers()
        self.close_connection = True

        def send(kind, data):
            self.wfile.write(f"event: {kind}\ndata: {json.dumps(data)}\n\n".encode())
            self.wfile.flush()
        try:
            send("hello", self.relay.snapshot())
            while True:
                try:
                    kind, data = q.get(timeout=15)
                except queue.Empty:
                    self.wfile.write(b": ping\n\n")
                    self.wfile.flush()
                    continue
                send(kind, data)
        except OSError:
            pass
        finally:
            self.relay.bus.unsubscribe(q)

    # Consumer relay

    def consumer_request(self):
        relay = self.relay
        consumer = relay.authenticate(relay.consumers, self.headers.get("Authorization", ""), "csm_")
        if consumer is None:
            self.api_error(401, "Unknown relay key", "invalid_api_key")
            return
        body = self.read_body()
        if body is None:
            self.api_error(413, "Request too large")
            return
        parsed = None
        if not self.headers.get("Content-Encoding"):
            try:
                parsed = json.loads(body)
            except ValueError:
                self.api_error(400, "Body must be JSON")
                return
            if not isinstance(parsed, dict):
                self.api_error(400, "Body must be a JSON object")
                return
        forward = {k: v for k, v in ((h, self.headers.get(h)) for h in FORWARD_HEADERS) if v}
        forward.setdefault("accept", "text/event-stream")
        job = Job(consumer, session_key(consumer, self.headers, parsed), forward, body)
        model = parsed.get("model") if parsed else None
        started = time.monotonic()
        relay.emit(job, "received", model=model)

        for _ in range(MAX_DONORS + 1):
            how = relay.assign(job)
            if how is None:
                relay.failed(job)
                relay.emit(job, "failed", model=model, status=429, reason="No donor capacity")
                self.api_error(429, "Codex Relay has no donor capacity right now. Try again later.",
                               "usage_limit_reached")
                return
            job.route = how
            relay.emit(job, "routed", model=model)
            if not job.started.wait(PICKUP_SECONDS):
                if relay.withdraw(job):
                    # Nobody is polling for this donor; treat it as offline and reroute.
                    with relay.lock:
                        job.donor.last_seen = 0.0
                    relay.state_dirty.set()
                    continue
                if not job.started.wait(120):
                    break
            if job.status == 429 and job.meta.get("relay-reason") in ("upstream_limit", "donor_limit"):
                # The donor reached its limit before streaming anything: move the session.
                relay.mark_limited(job.donor, job.meta)
                relay.release(job)
                job.started = threading.Event()
                job.chunks = queue.Queue(maxsize=256)
                job.meta, job.status, job.next_part = {}, 0, 0
                continue
            break
        if not job.started.is_set():
            relay.release(job)
            relay.failed(job)
            relay.emit(job, "failed", model=model, status=503, reason="Donor unreachable")
            self.api_error(503, "No donor picked up the request.", "server_error")
            return

        try:
            self.stream_back(job, model, started)
        finally:
            job.cancelled.set()
            relay.release(job)

    def stream_back(self, job: Job, model, started: float):
        relay = self.relay
        relay.emit(job, "dispatched", model=model)
        quota = quota_from_meta(job.meta)
        if quota:
            with relay.lock:
                job.donor.quota = quota
                job.donor.note_quota(quota, now())
        ok = job.status == 200
        self.send_response(job.status)
        self.send_header("Content-Type", job.meta.get("content-type", "text/event-stream" if ok else "application/json"))
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        scanner = UsageScanner()
        first_byte_ms = None
        complete = False
        deadline = time.monotonic() + STREAM_LIMIT_SECONDS
        try:
            while True:
                chunk = job.chunks.get(timeout=max(0.0, min(STREAM_IDLE_SECONDS, deadline - time.monotonic())))
                if chunk is None:
                    complete = True
                    break
                if chunk is False:
                    break
                if first_byte_ms is None:
                    first_byte_ms = round((time.monotonic() - started) * 1000)
                    relay.emit(job, "streaming", model=model, first_byte_ms=first_byte_ms)
                if ok:
                    scanner.feed(chunk)
                self.wfile.write(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
                self.wfile.flush()
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
        except (OSError, queue.Empty):
            complete = False
        ms = round((time.monotonic() - started) * 1000)
        if ok and complete:
            usage = scanner.tokens()
            relay.finish(job, usage, first_byte_ms)
            relay.emit(job, "done", model=model, status=200, ms=ms,
                       first_byte_ms=first_byte_ms, input_tokens=usage[0],
                       cached_tokens=usage[1], output_tokens=usage[2])
        else:
            relay.failed(job)
            reason = "Stream interrupted" if ok else f"Provider returned {job.status}"
            relay.emit(job, "failed", model=model, status=job.status, ms=ms, reason=reason)

    # Donor side

    def donor_poll(self):
        relay = self.relay
        donor = relay.authenticate(relay.donors, self.headers.get("Authorization", ""), "dnr_")
        if donor is None:
            self.api_error(401, "Unknown donor key")
            return
        job = relay.poll(donor)
        if job is None:
            try:
                self.send_json(204)
            except OSError:
                pass  # The donor stopped waiting.
            return
        self.send_json(200, {"id": job.id, "headers": job.headers,
                             "body_b64": base64.b64encode(job.body).decode()})

    def donor_result(self, job_id: str):
        """Takes one part of a donor's result. Parts arrive in order on one connection.

        Proxies such as Cloudflare hold a streamed request body until it ends, so the
        donor sends each piece of the provider stream as its own short POST.
        """
        relay = self.relay
        donor = relay.authenticate(relay.donors, self.headers.get("Authorization", ""), "dnr_")
        if donor is None:
            self.api_error(401, "Unknown donor key")
            return
        job = relay.claimed_by(donor, job_id)
        if job is None:
            self.api_error(404, "Unknown request")
            return
        try:
            part = int(self.headers.get("X-Result-Part", "0"))
        except ValueError:
            part = -1
        if part != job.next_part:
            self.api_error(409, "Result part out of order")
            return
        job.next_part += 1
        if part == 0:
            try:
                job.status = int(self.headers.get("X-Upstream-Status", "502"))
                job.meta = {k.lower(): v for k, v in json.loads(self.headers.get("X-Upstream-Meta", "{}")).items()}
            except ValueError:
                job.status, job.meta = 502, {}
            job.started.set()
        more = self.headers.get("X-Result-More") == "1"
        intact = self.headers.get("X-Result-Abort") != "1"
        try:
            for chunk in self.iter_body():
                if not job.cancelled.is_set():
                    job.chunks.put(chunk, timeout=60)
        except (OSError, ValueError, queue.Full):
            intact, more = False, False
        if not intact:
            job.chunks.put(False)
        elif not more:
            job.chunks.put(None)
        if not intact or job.cancelled.is_set():
            # Tells the donor to stop sending.
            self.send_json(410)
            self.close_connection = True
        else:
            self.send_json(204)

def state_pusher(relay: Relay):
    """Push snapshots after changes, and every 5 s so offline donors show up."""
    while True:
        relay.state_dirty.wait(timeout=5)
        relay.state_dirty.clear()
        relay.bus.publish("state", relay.snapshot())
        time.sleep(0.5)


def main():
    data_dir = Path(os.environ.get("RELAY_DATA", Path(__file__).resolve().parent.parent / "data"))
    data_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    admin = os.environ.get("RELAY_ADMIN_TOKEN", "")
    if len(admin) < 16:
        sys.exit("Set RELAY_ADMIN_TOKEN to a random value of at least 16 characters.")
    port = int(os.environ.get("RELAY_PORT", "8787"))
    bind = os.environ.get("RELAY_BIND", "127.0.0.1")
    public_url = os.environ.get("RELAY_PUBLIC_URL", f"http://{bind}:{port}").rstrip("/")
    relay = Relay(data_dir / "state.json", public_url)
    Handler.relay = relay
    Handler.admin_token = admin
    Handler.admin_cookie = hmac.new(admin.encode(), b"relay-admin-session", hashlib.sha256).hexdigest()
    threading.Thread(target=state_pusher, args=(relay,), daemon=True).start()
    server = ThreadingHTTPServer((bind, port), Handler)
    server.daemon_threads = True
    log(event="ready", bind=bind, port=port, public_url=public_url)
    server.serve_forever()


if __name__ == "__main__":
    main()
