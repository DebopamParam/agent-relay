#!/usr/bin/env python3
"""Codex Relay donor agent.

Runs on a device that is signed in to Codex. It dials out to the gateway,
takes queued requests, replaces the relay key with this device's own Codex
login, forwards each request to the provider, and streams the answer back.

The login is read from Codex's auth.json on every request and never written,
copied, or sent to the gateway. Standard library only. Python 3.9+.

    python3 donor/donor.py enroll --gateway https://relay.example --token dnr_...
    python3 donor/donor.py [--stop-at 80] [--concurrency 2]
"""
from __future__ import annotations

import argparse
import base64
import http.client
import json
import os
import ssl
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

CONFIG = Path(os.environ.get("CODEX_RELAY_DONOR_HOME", Path.home() / ".codex-relay-donor")) / "config.json"
UPSTREAM = os.environ.get("CODEX_RELAY_UPSTREAM", "https://chatgpt.com/backend-api/codex")
# Only these request headers reach the provider. The relay key never does.
PASS_HEADERS = ("user-agent", "openai-beta", "originator", "version", "session_id",
                "conversation_id", "x-client-request-id", "content-encoding", "accept")
DIM, BOLD, GREEN, AMBER, RED, RESET = ("\033[2m", "\033[1m", "\033[32m", "\033[33m", "\033[31m", "\033[0m") \
    if sys.stdout.isatty() else ("",) * 6


def say(colour: str, mark: str, text: str):
    print(f"{DIM}{time.strftime('%H:%M:%S')}{RESET} {colour}{mark}{RESET} {text}", flush=True)


def codex_auth_path() -> Path:
    return Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "auth.json"


def read_login():
    """Return (access_token, account_id, every secret string to redact)."""
    data = json.loads(codex_auth_path().read_text())
    tokens = data.get("tokens") or {}
    access = tokens.get("access_token")
    if not isinstance(access, str) or not access:
        raise ValueError("Codex is not signed in with ChatGPT on this device. Run `codex login`.")
    secrets = [v for v in tokens.values() if isinstance(v, str) and len(v) > 8]
    return access, tokens.get("account_id"), secrets


def connect(url: str, timeout: float):
    parts = urlsplit(url)
    if parts.scheme == "https":
        return http.client.HTTPSConnection(parts.hostname, parts.port or 443, timeout=timeout,
                                           context=ssl.create_default_context())
    return http.client.HTTPConnection(parts.hostname, parts.port or 80, timeout=timeout)


def path_of(url: str, suffix: str) -> str:
    return urlsplit(url).path.rstrip("/") + suffix


class Donor:
    def __init__(self, gateway: str, token: str, stop_at: float):
        self.gateway = gateway.rstrip("/")
        self.token = token
        self.stop_at = stop_at
        self.weekly_pct = None
        self.lock = threading.Lock()

    def auth(self) -> dict:
        return {"Authorization": "Bearer " + self.token}

    def poll(self):
        conn = connect(self.gateway, timeout=40)
        try:
            conn.request("GET", path_of(self.gateway, "/donor/poll"), headers=self.auth())
            resp = conn.getresponse()
            body = resp.read()
        finally:
            conn.close()
        if resp.status == 204:
            return None
        if resp.status == 401:
            raise PermissionError("The gateway does not know this donor key. Enroll again.")
        if resp.status != 200:
            raise ConnectionError(f"gateway answered {resp.status}")
        return json.loads(body)

    def post_result(self, job_id: str, status: int, meta: dict, body):
        """Sends the result as short POSTs in order, one per piece of the provider stream.

        Proxies such as Cloudflare hold a streamed request body until it ends, so one
        long chunked POST would deliver the whole answer at once.
        """
        conn = connect(self.gateway, timeout=60)
        path = path_of(self.gateway, f"/donor/result/{job_id}")
        base = {**self.auth(), "X-Upstream-Status": str(status),
                "X-Upstream-Meta": json.dumps(meta), "Content-Type": "application/octet-stream"}
        part = 0

        def send(data: bytes, more: bool = False, abort: bool = False) -> bool:
            nonlocal part
            headers = {**base, "X-Result-Part": str(part)}
            if more:
                headers["X-Result-More"] = "1"
            if abort:
                headers["X-Result-Abort"] = "1"
            conn.request("POST", path, body=data, headers=headers)
            resp = conn.getresponse()
            resp.read()
            part += 1
            return resp.status == 204
        try:
            if isinstance(body, bytes):
                send(body)
                return
            pieces = iter(body)
            while True:
                try:
                    chunk = next(pieces)
                except StopIteration:
                    send(b"")
                    return
                except (OSError, http.client.HTTPException):
                    send(b"", abort=True)
                    raise
                if not send(chunk, more=True):
                    return  # The consumer went away.
        finally:
            conn.close()

    def limited_locally(self) -> bool:
        with self.lock:
            return self.stop_at < 100 and self.weekly_pct is not None and self.weekly_pct >= self.stop_at

    def serve(self, job: dict):
        job_id = job["id"]
        if self.limited_locally():
            say(AMBER, "■", f"weekly usage at {self.weekly_pct:.0f}%, past --stop-at {self.stop_at:.0f}%. Declining.")
            self.post_result(job_id, 429, {"relay-reason": "donor_limit"},
                             json.dumps({"error": {"message": "Donor limit reached", "type": "usage_limit_reached"}}).encode())
            return
        try:
            access, account_id, secrets = read_login()
        except (OSError, ValueError) as error:
            say(RED, "✗", f"cannot read the Codex login: {error}")
            self.post_result(job_id, 503, {}, json.dumps({"error": {"message": "Donor login unavailable", "type": "server_error"}}).encode())
            return
        headers = {k: v for k, v in job["headers"].items() if k.lower() in PASS_HEADERS}
        headers["Content-Type"] = "application/json"
        headers["Authorization"] = "Bearer " + access
        if account_id:
            headers["ChatGPT-Account-ID"] = account_id
        body = base64.b64decode(job["body_b64"])
        started = time.monotonic()
        stats = {"bytes": 0, "first": None}
        upstream = connect(UPSTREAM, timeout=120)
        try:
            upstream.request("POST", path_of(UPSTREAM, "/responses"), body=body, headers=headers)
            resp = upstream.getresponse()
            meta = {k.lower(): v for k, v in resp.getheaders() if k.lower().startswith("x-codex-")}
            meta["content-type"] = resp.getheader("Content-Type", "")
            self.note_quota(meta)
            if resp.status != 200:
                raw = resp.read(65536)
                for secret in secrets:
                    raw = raw.replace(secret.encode(), b"[redacted]")
                if resp.status == 429:
                    meta["relay-reason"] = "upstream_limit"
                if resp.status == 401:
                    say(RED, "✗", "provider rejected the login. Open Codex once on this device to refresh it.")
                else:
                    say(AMBER, "!", f"provider answered {resp.status}")
                self.post_result(job_id, resp.status, meta, raw)
                return
            def stream():
                while True:
                    chunk = resp.read1(16384)
                    if not chunk:
                        return
                    if stats["first"] is None:
                        stats["first"] = time.monotonic() - started
                    stats["bytes"] += len(chunk)
                    yield chunk
            self.post_result(job_id, 200, meta, stream())
            first = f"{stats['first']:.1f}s" if stats["first"] is not None else "-"
            weekly = f"  weekly {self.weekly_pct:.0f}%" if self.weekly_pct is not None else ""
            say(GREEN, "✓", f"{job_id}  first token {first}  total {time.monotonic() - started:.1f}s"
                            f"  {stats['bytes'] / 1024:.0f} KB{weekly}")
        except (OSError, http.client.HTTPException) as error:
            say(RED, "✗", f"{job_id} transport error: {type(error).__name__}")
            if stats["bytes"]:
                return  # The gateway already has part of the answer and was told it broke.
            try:
                self.post_result(job_id, 502, {}, json.dumps({"error": {"message": "Donor could not reach the provider", "type": "server_error"}}).encode())
            except (OSError, http.client.HTTPException):
                pass
        finally:
            upstream.close()

    def note_quota(self, meta: dict):
        try:
            pct = float(meta["x-codex-secondary-used-percent"])
        except (KeyError, ValueError):
            return
        with self.lock:
            self.weekly_pct = pct

    def worker(self):
        backoff = 1
        while True:
            try:
                job = self.poll()
                backoff = 1
                if job is not None:
                    say(BOLD, "→", f"{job['id']}  request received, using this device's Codex login")
                    self.serve(job)
            except PermissionError as error:
                say(RED, "✗", str(error))
                os._exit(2)
            except (OSError, http.client.HTTPException, ConnectionError, ValueError) as error:
                say(AMBER, "!", f"gateway unreachable ({type(error).__name__}), retrying in {backoff}s")
                time.sleep(backoff)
                backoff = min(backoff * 2, 30)


def enroll(args):
    CONFIG.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    gateway = args.gateway.rstrip("/")
    conn = connect(gateway, timeout=15)
    conn.request("GET", path_of(gateway, "/health"))
    if conn.getresponse().status != 200:
        sys.exit("The gateway did not answer /health.")
    fd = os.open(CONFIG, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump({"gateway": gateway, "token": args.token}, f)
    try:
        read_login()
        login = "found"
    except (OSError, ValueError):
        login = "missing. Run `codex login` before starting the donor"
    print(f"Enrolled with {gateway}. Codex login on this device: {login}.")
    print("Start donating with: python3 donor/donor.py")


def run(args):
    try:
        config = json.loads(CONFIG.read_text())
    except OSError:
        sys.exit("Not enrolled. Run: python3 donor/donor.py enroll --gateway URL --token dnr_...")
    try:
        read_login()
    except (OSError, ValueError) as error:
        sys.exit(str(error))
    donor = Donor(config["gateway"], config["token"], args.stop_at)
    say(GREEN, "●", f"donating through {config['gateway']}  ({args.concurrency} slots"
                    + (f", stops at {args.stop_at:.0f}% weekly usage)" if args.stop_at < 100 else ")"))
    threads = [threading.Thread(target=donor.worker, daemon=True) for _ in range(args.concurrency)]
    for t in threads:
        t.start()
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        say(DIM, "■", "stopped")


def main():
    parser = argparse.ArgumentParser(description="Donate Codex capacity to a Codex Relay gateway.")
    sub = parser.add_subparsers(dest="command")
    e = sub.add_parser("enroll", help="save the gateway address and donor key")
    e.add_argument("--gateway", required=True)
    e.add_argument("--token", required=True)
    parser.add_argument("--stop-at", type=float, default=100,
                        help="stop serving when this device's weekly Codex usage reaches this percent")
    parser.add_argument("--concurrency", type=int, default=2)
    args = parser.parse_args()
    enroll(args) if args.command == "enroll" else run(args)


if __name__ == "__main__":
    main()
