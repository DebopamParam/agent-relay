#!/usr/bin/env python3
"""Agent Relay donor agent.

Runs on a device that is signed in to Codex, Claude Code, or both. It dials out
to the gateway, takes queued requests, replaces the relay key with this
device's own login for that agent, forwards each request to the provider, and
streams the answer back. It never runs prompts or tools itself.

Logins are read on every request and never written, copied, or sent to the
gateway: Codex from $CODEX_HOME/auth.json, Claude Code from
~/.claude/.credentials.json or the macOS keychain. Standard library only. Python 3.9+.

    python3 donor/donor.py enroll --gateway https://relay.example --token dnr_...
    python3 donor/donor.py [--stop-at 80] [--concurrency 2]
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import http.client
import json
import os
import re
import ssl
import subprocess
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

CONFIG = Path(os.environ.get("AGENT_RELAY_DONOR_HOME", Path.home() / ".agent-relay-donor")) / "config.json"
NAMES = {"codex": "Codex", "claude": "Claude Code"}
UPSTREAM = {"codex": os.environ.get("AGENT_RELAY_CODEX_UPSTREAM", "https://chatgpt.com/backend-api/codex"),
            "claude": os.environ.get("AGENT_RELAY_CLAUDE_UPSTREAM", "https://api.anthropic.com")}
# The provider paths a job may ask for. Anything else is refused.
PATHS = {"codex": {"/responses": ("",)},
         "claude": {"/v1/messages": ("", "beta=true"), "/v1/messages/count_tokens": ("", "beta=true")}}
# Only these request headers reach the provider. The relay key never does.
PASS_HEADERS = {"codex": ("user-agent", "openai-beta", "originator", "version", "session_id", "session-id",
                          "thread-id", "conversation_id", "x-client-request-id", "x-codex-window-id",
                          "x-codex-beta-features", "x-openai-internal-codex-responses-lite", "accept"),
                "claude": ("user-agent", "anthropic-version", "anthropic-beta", "x-app",
                           "x-claude-code-session-id", "accept")}
# Response headers passed back: the usage windows the gateway measures shares against.
META_PREFIX = {"codex": ("x-codex-",), "claude": ("anthropic-ratelimit-unified-", "retry-after")}
WEEKLY = {"codex": ("x-codex-secondary-used-percent", 1), "claude": ("anthropic-ratelimit-unified-7d-utilization", 100)}
CLAUDE_OAUTH_BETA = "oauth-2025-04-20"
# Each login serves only its own provider's models. The gateway checks this too.
MODELS = {"codex": re.compile(r"(gpt-|o\d|codex-)[\w.\-]*"), "claude": re.compile(r"claude-[\w.\-]*")}
# The body fields each agent sends. The gateway enforces the same list.
FIELDS = {"codex": {"model", "instructions", "input", "tools", "tool_choice", "parallel_tool_calls", "reasoning",
                    "store", "stream", "include", "service_tier", "prompt_cache_key", "text", "client_metadata"},
          "claude": {"model", "messages", "system", "tools", "tool_choice", "metadata", "max_tokens", "thinking",
                     "context_management", "output_config", "stream", "temperature", "top_p", "top_k",
                     "stop_sequences"}}
# How often the donor tells the gateway it is alive, so a donor whose slots are all busy
# (and so not polling) is not taken for gone.
HEARTBEAT_SECONDS = 5
DIM, BOLD, GREEN, AMBER, RED, RESET = ("\033[2m", "\033[1m", "\033[32m", "\033[33m", "\033[31m", "\033[0m") \
    if sys.stdout.isatty() else ("",) * 6


def say(colour: str, mark: str, text: str):
    print(f"{DIM}{time.strftime('%H:%M:%S')}{RESET} {colour}{mark}{RESET} {text}", flush=True)


def codex_login():
    """Return (provider headers, every secret string to redact)."""
    path = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "auth.json"
    tokens = json.loads(path.read_text()).get("tokens") or {}
    access = tokens.get("access_token")
    if not isinstance(access, str) or not access:
        raise ValueError("Codex is not signed in with ChatGPT on this device. Run `codex login`.")
    headers = {"Authorization": "Bearer " + access}
    if tokens.get("account_id"):
        headers["ChatGPT-Account-ID"] = tokens["account_id"]
    return headers, [v for v in tokens.values() if isinstance(v, str) and len(v) > 8]


def claude_credentials() -> dict:
    path = Path(os.environ.get("CLAUDE_CONFIG_DIR", Path.home() / ".claude")) / ".credentials.json"
    try:
        return json.loads(path.read_text())
    except FileNotFoundError:
        if sys.platform != "darwin":
            raise
    # Claude Code on macOS keeps the login in the keychain.
    out = subprocess.run(["security", "find-generic-password", "-s", "Claude Code-credentials", "-w"],
                         capture_output=True, text=True, timeout=10)
    if out.returncode != 0:
        raise FileNotFoundError("no Claude Code login in the keychain")
    return json.loads(out.stdout)


def claude_login():
    oauth = claude_credentials().get("claudeAiOauth") or {}
    access = oauth.get("accessToken")
    if not isinstance(access, str) or not access:
        raise ValueError("Claude Code is not signed in with a Claude account on this device. Run `claude` and /login.")
    if oauth.get("expiresAt") and oauth["expiresAt"] / 1000 < time.time():
        raise ValueError("The Claude Code login has expired. Open Claude Code on this device once to refresh it.")
    return {"Authorization": "Bearer " + access}, [v for v in oauth.values() if isinstance(v, str) and len(v) > 8]


LOGINS = {"codex": codex_login, "claude": claude_login}


def unique_keys(pairs):
    if len({k for k, _ in pairs}) != len(pairs):
        raise ValueError("duplicate key")
    return dict(pairs)


def available_logins() -> dict:
    """provider -> a fingerprint of its current login. The fingerprint stays on this device."""
    found = {}
    for provider, read in LOGINS.items():
        try:
            headers, _ = read()
            found[provider] = hashlib.sha256(json.dumps(headers, sort_keys=True).encode()).hexdigest()
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
    return found


def connect(url: str, timeout: float):
    parts = urlsplit(url)
    if parts.scheme == "https":
        return http.client.HTTPSConnection(parts.hostname, parts.port or 443, timeout=timeout,
                                           context=ssl.create_default_context())
    return http.client.HTTPConnection(parts.hostname, parts.port or 80, timeout=timeout)


def path_of(url: str, suffix: str) -> str:
    return urlsplit(url).path.rstrip("/") + suffix


class Donor:
    def __init__(self, gateway: str, token: str, stop_at: float, slots: int = 2):
        self.gateway = gateway.rstrip("/")
        self.token = token
        self.stop_at = stop_at
        self.slots = slots
        self.weekly_pct: dict = {}
        self.logins = (0.0, {})
        self.rejected: dict = {}  # provider -> fingerprint of the login the provider rejected
        self.lock = threading.Lock()

    def auth(self) -> dict:
        return {"Authorization": "Bearer " + self.token}

    def current_logins(self) -> list:
        """The logins this device can serve. A login the provider rejected is left out until
        it changes on the device (signing in again, or the agent refreshing it), so the
        gateway stops routing to it and starts again by itself."""
        with self.lock:
            checked, found = self.logins
            ttl = HEARTBEAT_SECONDS if self.rejected else 30  # look sooner for a renewed login
        if time.monotonic() - checked > ttl:
            found = available_logins()
            with self.lock:
                self.logins = (time.monotonic(), found)
                for provider, mark in list(self.rejected.items()):
                    if found.get(provider) != mark:
                        del self.rejected[provider]
                        if provider in found:
                            say(GREEN, "●", f"the {NAMES[provider]} login changed. Offering it again.")
        with self.lock:
            return [p for p in found if p not in self.rejected]

    def reject(self, provider: str):
        """The provider refused this device's login: stop offering it until it changes."""
        with self.lock:
            mark = available_logins().get(provider)
            if mark:
                self.rejected[provider] = mark
            self.logins = (0.0, {})

    def report(self) -> dict:
        """Headers that tell the gateway what this donor can serve."""
        return {**self.auth(), "X-Donor-Logins": ",".join(self.current_logins()), "X-Donor-Slots": str(self.slots)}

    def heartbeat(self):
        while True:
            try:
                conn = connect(self.gateway, timeout=10)
                try:
                    conn.request("POST", path_of(self.gateway, "/donor/heartbeat"), body=b"", headers=self.report())
                    status = conn.getresponse().status
                finally:
                    conn.close()
                if status == 404:
                    return  # an older gateway; polling alone keeps this donor online there
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(HEARTBEAT_SECONDS)

    def poll(self):
        conn = connect(self.gateway, timeout=40)
        try:
            conn.request("GET", path_of(self.gateway, "/donor/poll"), headers=self.report())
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

    def limited_locally(self, provider: str) -> bool:
        with self.lock:
            pct = self.weekly_pct.get(provider)
        return self.stop_at < 100 and pct is not None and pct >= self.stop_at

    def refuse(self, job_id: str, status: int, meta: dict, message: str, kind: str):
        body = json.dumps({"type": "error", "error": {"message": message, "type": kind}}).encode()
        self.post_result(job_id, status, meta, body)

    def serve(self, job: dict):
        job_id = job["id"]
        provider = job.get("provider", "codex")
        path = job.get("path", "/responses")
        base, _, query = path.partition("?")
        if provider not in LOGINS or query not in PATHS[provider].get(base, ()):
            say(RED, "✗", f"{job_id} refused: {provider} {path} is not a relayed endpoint")
            self.refuse(job_id, 400, {}, "Endpoint not relayed", "invalid_request_error")
            return
        name = NAMES[provider]
        if self.limited_locally(provider):
            say(AMBER, "■", f"weekly {name} usage at {self.weekly_pct[provider]:.0f}%, "
                            f"past --stop-at {self.stop_at:.0f}%. Declining.")
            self.refuse(job_id, 429, {"relay-reason": "donor_limit"}, "Donor limit reached", "rate_limit_error")
            return
        try:
            login, secrets = LOGINS[provider]()
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            say(RED, "✗", f"cannot read the {name} login: {error}")
            with self.lock:
                self.logins = (0.0, {})  # report it missing at once
            self.refuse(job_id, 503, {"relay-reason": "login_unavailable"}, "Donor login unavailable", "api_error")
            return
        headers = {k: v for k, v in job["headers"].items() if k.lower() in PASS_HEADERS[provider]}
        headers["Content-Type"] = "application/json"
        headers.update(login)
        if provider == "claude":
            # Claude subscription logins are OAuth tokens, which the API accepts with this beta flag.
            betas = [b.strip() for b in headers.get("anthropic-beta", "").split(",") if b.strip()]
            headers["anthropic-beta"] = ",".join(betas + [CLAUDE_OAUTH_BETA] * (CLAUDE_OAUTH_BETA not in betas))
            headers.setdefault("anthropic-version", "2023-06-01")
        body = base64.b64decode(job["body_b64"])
        try:
            parsed = json.loads(body, object_pairs_hook=unique_keys)
            model = parsed.get("model")
        except (ValueError, AttributeError, RecursionError):
            parsed, model = {}, None
        extra = sorted(set(parsed) - FIELDS[provider]) if isinstance(parsed, dict) else ["?"]
        if extra:
            say(RED, "✗", f"{job_id} refused: field {extra[0][:40]!r} is not relayed")
            self.refuse(job_id, 400, {}, "Field not relayed", "invalid_request_error")
            return
        if not isinstance(model, str) or not MODELS[provider].fullmatch(model):
            say(RED, "✗", f"{job_id} refused: model {str(model)[:40]!r} is not a {name} model")
            self.refuse(job_id, 400, {}, f"{name} can only use its own provider's models", "invalid_request_error")
            return
        started = time.monotonic()
        stats = {"bytes": 0, "first": None}
        upstream = connect(UPSTREAM[provider], timeout=120)
        try:
            upstream.request("POST", path_of(UPSTREAM[provider], path), body=body, headers=headers)
            resp = upstream.getresponse()
            meta = {k.lower(): v for k, v in resp.getheaders() if k.lower().startswith(META_PREFIX[provider])}
            meta["content-type"] = resp.getheader("Content-Type", "")
            self.note_quota(provider, meta)
            if resp.status != 200:
                raw = resp.read(65536)
                for secret in secrets:
                    raw = raw.replace(secret.encode(), b"[redacted]")
                if resp.status == 429:
                    meta["relay-reason"] = "upstream_limit"
                if resp.status == 401:
                    # The gateway sends this request to another donor; this one stops offering the login.
                    meta["relay-reason"] = "login_rejected"
                    self.reject(provider)
                    say(RED, "✗", f"provider rejected the {name} login. Open {name} once on this device to refresh it.")
                else:
                    say(AMBER, "!", f"{name} provider answered {resp.status}")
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
            pct = self.weekly_pct.get(provider)
            weekly = f"  weekly {pct:.0f}%" if pct is not None else ""
            say(GREEN, "✓", f"{job_id}  {name}  first token {first}  total {time.monotonic() - started:.1f}s"
                            f"  {stats['bytes'] / 1024:.0f} KB{weekly}")
        except (OSError, http.client.HTTPException) as error:
            say(RED, "✗", f"{job_id} transport error: {type(error).__name__}")
            if stats["bytes"]:
                return  # The gateway already has part of the answer and was told it broke.
            try:
                self.refuse(job_id, 502, {"relay-reason": "unreachable"}, "Donor could not reach the provider", "api_error")
            except (OSError, http.client.HTTPException):
                pass
        finally:
            upstream.close()

    def note_quota(self, provider: str, meta: dict):
        header, scale = WEEKLY[provider]
        try:
            pct = float(meta[header]) * scale
        except (KeyError, ValueError):
            return
        with self.lock:
            self.weekly_pct[provider] = pct

    def worker(self):
        backoff = 1
        while True:
            try:
                job = self.poll()
                backoff = 1
                if job is not None:
                    name = NAMES.get(job.get("provider", "codex"), "?")
                    say(BOLD, "→", f"{job['id']}  {name} request received, using this device's {name} login")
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
    print(f"Enrolled with {gateway}.")
    describe_logins()
    print(f"Start donating with: python3 {sys.argv[0]}")
    print("If a login is missing, set CODEX_HOME or CLAUDE_CONFIG_DIR to the folder that holds it.")


def describe_logins() -> list:
    found = []
    for provider, read in LOGINS.items():
        try:
            read()
            found.append(provider)
            print(f"  {NAMES[provider]} login on this device: found")
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            print(f"  {NAMES[provider]} login on this device: missing ({error})")
    return found


def run(args):
    try:
        config = json.loads(CONFIG.read_text())
    except OSError:
        sys.exit("Not enrolled. Run: python3 donor/donor.py enroll --gateway URL --token dnr_...")
    found = describe_logins()
    if not found:
        sys.exit("No Codex or Claude Code login on this device. Sign in to at least one first.")
    donor = Donor(config["gateway"], config["token"], args.stop_at, max(1, args.concurrency))
    names = " + ".join(NAMES[p] for p in found)
    say(GREEN, "●", f"donating {names} through {config['gateway']}  ({args.concurrency} slots"
                    + (f", stops at {args.stop_at:.0f}% weekly usage)" if args.stop_at < 100 else ")"))
    threads = [threading.Thread(target=donor.worker, daemon=True) for _ in range(max(1, args.concurrency))]
    threads.append(threading.Thread(target=donor.heartbeat, daemon=True))
    for t in threads:
        t.start()
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        say(DIM, "■", "stopped")


def main():
    parser = argparse.ArgumentParser(description="Donate Codex or Claude Code capacity to an Agent Relay gateway.")
    sub = parser.add_subparsers(dest="command")
    e = sub.add_parser("enroll", help="save the gateway address and donor key")
    e.add_argument("--gateway", required=True)
    e.add_argument("--token", required=True)
    parser.add_argument("--stop-at", type=float, default=100,
                        help="stop serving an agent when this device's weekly usage for it reaches this percent")
    parser.add_argument("--concurrency", type=int, default=2)
    args = parser.parse_args()
    enroll(args) if args.command == "enroll" else run(args)


if __name__ == "__main__":
    main()
