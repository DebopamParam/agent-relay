#!/usr/bin/env python3
"""Agent Relay gateway.

Consumers send Codex (Responses) or Claude Code (Messages) requests here with a
relay key. The gateway pins each agent session to one donor, queues the request
for that donor, and streams the donor's provider response back. Donors dial out to the gateway, so
they can sit behind NAT. The gateway never holds a provider credential.

Standard library only. See docs/API.md for the wire contract.
"""
from __future__ import annotations

import base64
import fnmatch
import hashlib
import hmac
import json
import mimetypes
import os
import queue
import re
import secrets
import select
import socket
import sys
import threading
import time
from collections import deque
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Optional

# How many donor accounts the pool takes. 0, the default, means no limit.
MAX_DONORS = max(0, int(os.environ.get("RELAY_MAX_DONORS", "0")))
# How long a provider keeps a prompt cache alive after its last use. A session idle for
# longer has nothing cached on its donor, so it can move to a less loaded one for free.
CACHE_TTL_SECONDS = float(os.environ.get("RELAY_CACHE_TTL_SECONDS", "300"))
# How much a cached prompt start draws a new session toward the donor holding it: 1 weighs
# the cache at what it saves, 0 ignores it and spreads by load alone.
CACHE_AFFINITY = min(1.0, max(0.0, float(os.environ.get("RELAY_CACHE_AFFINITY", "1"))))
# A donor's recent load fades with this half-life, so placement follows the last minutes.
LOAD_HALF_LIFE_SECONDS = 600
# Every request counts as at least this many tokens of load while it runs.
MIN_REQUEST_TOKENS = 1000
# An idle session moves only when its donor is this much more loaded than the best one.
REBALANCE_MARGIN = 1.25

# No donor takes new work for a provider once the account's own reported use, in either
# window, is at or above this percent, whatever its share says. Keeps the owner's account usable.
ACCOUNT_CEILING = min(100.0, max(1.0, float(os.environ.get("RELAY_ACCOUNT_CEILING", "90"))))
# How long a request may wait for a free donor slot before the consumer gets a 429.
QUEUE_SECONDS = max(1.0, float(os.environ.get("RELAY_QUEUE_SECONDS", "240")))
# How long a warm session waits for a slot on its own donor, where its cache is, before it
# takes a free slot on another donor. It only moves if another donor has a slot free.
PIN_WAIT_SECONDS = max(0.0, float(os.environ.get("RELAY_PIN_WAIT_SECONDS", "30")))
# Slots assumed for a donor that does not report its own (donor scripts older than X-Donor-Slots).
DEFAULT_SLOTS = 2
# Assume one percent of any window is at least this many weighted tokens (500,000 a window),
# far below any paid plan, so a cold donor still limits how much runs on it at once. What the
# relay learns from readings raises the estimate above this; it lowers it only once a bound
# spans STRONG_POINTS points, as a bound from a step or two can be far below the real rate.
COLD_TOKENS_PER_PCT = 5000.0
STRONG_POINTS = 5
# An assumption about the provider's meter: a request that finished more than this long before
# a reading is in that reading's percent (or, if the percent did not move, worth less than the
# rounding step). Only requests that finished later still count as not yet reported. Longer is
# safer if the meter lags, but every busy second inside it is counted twice (once reported,
# once as a guess), which on a busy donor costs a point or more of share.
METER_LAG_SECONDS = 5
# An idle donor's guess about tokens not yet in a reading lapses after this long, so a guess
# that is too high cannot keep it out until its window resets: the next answer brings a reading.
GUESS_SECONDS = 300
# How often a failed request may move to another donor because of a donor-side fault.
MAX_FAILOVERS = 3
# A donor whose login the provider rejected is tried again after this long, if it never
# reports a changed login. A current donor stops listing the login, so it is not retried.
LOGIN_RETRY_SECONDS = 600
# A donor that could not reach its provider gets no new work for this long.
UNREACHABLE_SECONDS = 60

MAX_BODY = 32 * 1024 * 1024
POLL_SECONDS = 25
# A donor that sends heartbeats is offline once none arrived for this long. One that does
# not (an older script) is offline once it has not polled or sent a result part for DONOR_STALE_SECONDS.
HEARTBEAT_STALE_SECONDS = 15
DONOR_STALE_SECONDS = 45
# A donor that holds a request without answering it for this long, while alive, gives it up.
CLAIM_SECONDS = 120
# A provider limit with no full window and no retry-after benches the provider on that donor
# for LIMIT_BACKOFF_SECONDS, doubling with each limit in a row, up to EXHAUSTED_FALLBACK_SECONDS.
LIMIT_BACKOFF_SECONDS = 60
EXHAUSTED_FALLBACK_SECONDS = 3600
# A window at or above this percent is full: the limit lifts when that window resets.
FULL_PCT = 99.0
STREAM_LIMIT_SECONDS = 15 * 60
STREAM_IDLE_SECONDS = 5 * 60
WEB = Path(__file__).resolve().parent / "web"
PAGES = {"/": "index.html", "/present": "present.html", "/login": "login.html"}
# The donor and consumer scripts are standalone, so devices can fetch them here instead of cloning.
CLIENTS = {"/get/donor.py": WEB.parent.parent / "donor" / "donor.py",
           "/get/consumer.py": WEB.parent.parent / "consumer" / "consumer.py"}

# Each provider reports usage for two rolling windows. A donor gives the relay a share of each.
WINDOWS = {"5h": "primary", "week": "secondary"}
PROVIDERS = {
    "codex": {
        "name": "Codex",
        # Only these consumer headers travel to the donor.
        "headers": ("user-agent", "openai-beta", "originator", "version", "session_id", "session-id",
                    "thread-id", "conversation_id", "x-client-request-id", "x-codex-window-id",
                    "x-codex-beta-features", "x-openai-internal-codex-responses-lite", "accept"),
        # quota field -> (response header, multiplier to percent)
        "quota": {"primary_pct": ("x-codex-primary-used-percent", 1),
                  "secondary_pct": ("x-codex-secondary-used-percent", 1),
                  "primary_reset_at": ("x-codex-primary-reset-at", 1),
                  "secondary_reset_at": ("x-codex-secondary-reset-at", 1)},
        "errors": {"limit": "usage_limit_reached", "auth": "invalid_api_key", "server": "server_error"},
        # Codex gives each sub-agent its own thread id. The main thread's equals its session id.
        "subagent": "thread-id",
        # Each agent may only use its own provider's models: no Claude models through Codex.
        "models": re.compile(r"(gpt-|o\d|codex-)[\w.\-]*"),
        "family": "OpenAI",
        # The provider paths this agent may reach, with the query strings it may send.
        "paths": {"/responses": ("",)},
        # The body fields the Codex CLI sends. Anything else is refused.
        "fields": {"model", "instructions", "input", "tools", "tool_choice", "parallel_tool_calls",
                   "reasoning", "store", "stream", "include", "service_tier", "prompt_cache_key",
                   "text", "client_metadata"},
    },
    "claude": {
        "name": "Claude Code",
        "headers": ("user-agent", "anthropic-version", "anthropic-beta", "x-app",
                    "x-claude-code-session-id", "accept"),
        # Read for routing only, never sent on: the id Claude Code gives each sub-agent.
        "subagent": "x-claude-code-agent-id",
        "quota": {"primary_pct": ("anthropic-ratelimit-unified-5h-utilization", 100),
                  "secondary_pct": ("anthropic-ratelimit-unified-7d-utilization", 100),
                  "primary_reset_at": ("anthropic-ratelimit-unified-5h-reset", 1),
                  "secondary_reset_at": ("anthropic-ratelimit-unified-7d-reset", 1)},
        "errors": {"limit": "rate_limit_error", "auth": "authentication_error", "server": "api_error"},
        "models": re.compile(r"claude-[\w.\-]*"),
        "family": "Claude",
        "paths": {"/v1/messages": ("", "beta=true"), "/v1/messages/count_tokens": ("", "beta=true")},
        "fields": {"model", "messages", "system", "tools", "tool_choice", "metadata", "max_tokens",
                   "thinking", "context_management", "output_config", "stream", "temperature",
                   "top_p", "top_k", "stop_sequences"},
    },
}

# What the gateway decides, whatever the client sends. A modified client can ask for more; it gets this.
EFFORTS = ("minimal", "low", "medium", "high", "xhigh", "max")
# Both are off by default: budgets count every token, effort and output included.
MAX_EFFORT = os.environ.get("RELAY_MAX_EFFORT", "")
MAX_OUTPUT_TOKENS = int(os.environ.get("RELAY_MAX_OUTPUT_TOKENS", "0"))
# Optional model allowlists, comma-separated globs, for example "claude-sonnet-*,claude-haiku-*".
MODEL_GLOBS = {p: [g.strip() for g in os.environ.get(f"RELAY_{p.upper()}_MODELS", "").split(",") if g.strip()]
               for p in PROVIDERS}
# Provider-hosted tools run on the provider with the donor's account, not on the consumer's machine.
# Only the ones the agents use for search and fetch may pass.
HOSTED_TOOLS = {"codex": ("web_search",), "claude": ("web_search_", "web_fetch_")}
LOCAL_TOOLS = {"codex": ("function", "custom", "namespace", "local_shell"),
               "claude": ("custom", "bash_", "text_editor_")}
# Apps that drive Codex through `codex app-server` send their own name as the originator, for
# example "T3 Code". Comma-separated exact names. Every other check still applies to them.
CODEX_CLIENTS = frozenset(n.strip() for n in os.environ.get("RELAY_CODEX_CLIENTS", "").split(",") if n.strip())

# Per-consumer budgets. Cache reads cost a tenth of fresh input, so they count a tenth.
CACHE_WEIGHT = 0.1
DEFAULT_BUDGET = {"hour": 5_000_000, "day": 10_000_000, "parallel": 30}
BUDGET_WINDOWS = {"hour": 3600, "day": 86400}
SIGNATURE_SKEW = 300  # seconds a signed request may be early or late
# A consumer's setup key stops working if no device used it within this many days.
SETUP_KEY_SECONDS = float(os.environ.get("RELAY_SETUP_KEY_DAYS", "7")) * 86400
# An admin login lasts this long. Logging out ends it at once; a restart ends every login.
ADMIN_SESSION_SECONDS = 12 * 3600
# Wrong admin tokens or setup keys from one address: after this many in the window, refuse for the window.
MAX_FAILED_ATTEMPTS = 10
FAILED_WINDOW_SECONDS = 15 * 60
MAX_FLAGS = 20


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

@dataclass
class Donor:
    id: str
    name: str
    token_sha: str
    created_at: float
    # Per provider, the percent of each window the relay may use: {"codex": {"5h": 20, "week": 10}}.
    shares: dict = field(default_factory=dict)
    used_tokens: int = 0
    requests: int = 0
    paused: bool = False
    limited_until: dict = field(default_factory=dict)  # provider -> time the provider said to wait until
    limit_strikes: dict = field(default_factory=dict)  # provider -> limits in a row without a full window, in memory only
    # Per provider and window: account usage when the relay first used it ("base"), latest usage, reset time.
    windows: dict = field(default_factory=dict)
    tokens: dict = field(default_factory=dict)  # provider -> tokens relayed
    logins: Optional[list] = None  # providers signed in on the donor device, as it last reported
    last_seen: float = 0.0
    quota: dict = field(default_factory=dict)
    active_jobs: int = 0
    jobs: deque = field(default_factory=deque)
    # Kept in memory only: what the donor reports about itself, and what the relay saw it do.
    slots: int = DEFAULT_SLOTS   # requests it serves at once, from X-Donor-Slots
    beats: bool = False          # sends heartbeats, so it is alive while every slot is busy
    inflight: dict = field(default_factory=dict)  # provider -> expected tokens of requests it holds
    faults: dict = field(default_factory=dict)    # provider -> {"state", "until", "dropped"}
    samples: dict = field(default_factory=dict)   # (provider, window) -> readings and finished requests
    # Load, per provider, in the weighted tokens budgets use. Kept in memory only.
    recent: dict = field(default_factory=dict)   # provider -> [tokens served, fading, as of time]
    pending: dict = field(default_factory=dict)  # provider -> tokens expected from requests now running
    warm: dict = field(default_factory=dict)     # provider -> {prompt prefix hash: time this login last sent it}
    # The device owner's own settings, sent with every poll and heartbeat (X-Donor-Owner):
    # {"paused": [provider], "shares": {provider: {window: percent}}}. They only lower the admin's.
    owner: dict = field(default_factory=dict)

    def load(self, provider: str, t: float) -> float:
        """Tokens this donor served lately, fading over time, plus what its running requests should cost."""
        value, at = self.recent.get(provider, (0.0, t))
        return value * 0.5 ** (max(0.0, t - at) / LOAD_HALF_LIFE_SECONDS) + self.pending.get(provider, 0.0)

    def note_load(self, provider: str, tokens: float, t: float):
        self.recent[provider] = [self.load(provider, t) - self.pending.get(provider, 0.0) + tokens, t]

    def cached_prefix(self, provider: str, chain: list, t: float) -> float:
        """Tokens at the start of a prompt that this donor's login sent recently, so the provider has them cached."""
        seen = self.warm.get(provider)
        if seen:
            for mark, tokens in reversed(chain):
                if t - seen.get(mark, -CACHE_TTL_SECONDS) < CACHE_TTL_SECONDS:
                    return tokens
        return 0.0

    def note_prefix(self, provider: str, chain: list, t: float):
        seen = self.warm.setdefault(provider, {})
        last = len(chain) - 1
        for i, (mark, _) in enumerate(chain):
            if i < 32 or i % 8 == 0 or i == last:  # enough marks to find a shared start, without one per message
                seen[mark] = t
        if len(seen) > 20000:
            self.warm[provider] = {m: at for m, at in seen.items() if t - at < CACHE_TTL_SECONDS}

    def share(self, provider: str, window: str) -> float:
        """The admin's share, or the owner's own limit when that is lower. The admin's is the hard cap."""
        admin = float(self.shares.get(provider, {}).get(window, 0))
        own = self.owner.get("shares", {}).get(provider, {}).get(window)
        return admin if own is None else min(admin, own)

    def owner_paused(self, provider: str) -> bool:
        return provider in self.owner.get("paused", ())

    def current(self, provider: str, window: str, t: float) -> Optional[dict]:
        w = self.windows.get(provider, {}).get(window)
        return None if not w or (w.get("reset_at") and t >= w["reset_at"]) else w

    def donated(self, provider: str, window: str, t: float) -> float:
        """Points of this window's limit used since the relay started using it, as last reported.

        The provider reports usage for the whole account, so the owner's own use
        in the same window counts too. The relay can take less than its share, never more.
        """
        w = self.current(provider, window, t)
        return max(0.0, w["pct"] - w["base"]) if w else 0.0

    def tokens_per_pct(self, provider: str, window: str, t: float) -> float:
        """A low estimate of how many weighted tokens move this window by one percent point.

        The provider reports whole percents for the whole account, some time after the relay
        sent the tokens, and the owner's own use moves the same number. So the estimate only
        counts tokens that are surely between two readings: requests the relay started after
        the earlier reading and that finished before the later one. Those tokens, over the
        points between the two readings plus one (readings are rounded down), are a lower
        bound: the owner's use and the rounding can only add points, which makes the estimate
        smaller, so the relay expects its tokens to cost more than they do. note_quota() takes
        the best (highest) such bound over recent pairs of readings ("floor"). A request that
        was running at the earlier reading is left out, as it may be in it already.

        A bound over a step or two can be far below the real rate (a few small requests over
        one rounding step), so until some bound spans STRONG_POINTS points the estimate is at
        least COLD_TOKENS_PER_PCT, an assumption rather than a bound. After that the learned
        bound is used as it is, so an account smaller than the assumption is still measured
        right. A window that resets starts again from nothing.
        """
        w = self.current(provider, window, t) or {}
        if w.get("strong"):
            return max(w.get("floor", 0.0), 1.0)
        return max(w.get("floor", 0.0), COLD_TOKENS_PER_PCT)

    def predicted(self, provider: str, window: str, t: float, settled: bool = False) -> tuple:
        """(points used since the relay started, account percent) this window will show once
        what the relay already sent is reported. The percent is None while nothing is reported.

        Reported points, plus, at tokens_per_pct():
          - requests that finished too recently to be surely in the latest reading (within
            METER_LAG_SECONDS of it, or after it); note_quota() drops older ones,
          - requests that were running when the window's first reading came ("pre"): they may
            be in that base reading, so the reported rise may never show them,
          - the expected tokens of the requests this donor holds now.
        Once a donor has held nothing and heard no reading for GUESS_SECONDS, it goes by its
        reported numbers alone, so a guess that is too high cannot shut it out for good; the
        next reading then drops that guess for good (note_quota). settled=True asks for the
        reported numbers alone.
        """
        w = self.current(provider, window, t)
        busy = self.inflight.get(provider, 0.0)
        unreported = (w.get("pre", 0.0) + sum(n for _, n in w.get("recent", []))) if w else 0.0
        if settled or (busy <= 0 and w and t - w.get("read_at", t) > GUESS_SECONDS):
            busy, unreported = 0.0, 0.0
        extra = 0.0
        if busy + unreported > 0:
            extra = (unreported + busy) / self.tokens_per_pct(provider, window, t)
        if not w:
            return extra, None
        return max(0.0, w["pct"] - w["base"]) + extra, w["pct"] + extra

    def headroom(self, provider: str, t: float, settled: bool = False) -> float:
        return min(self.share(provider, w) - self.predicted(provider, w, t, settled)[0] for w in WINDOWS)

    def fits(self, provider: str, cost: float, t: float) -> bool:
        """Whether a request of this expected cost still fits the share next to what the donor
        runs. A donor that runs nothing for the provider may always take one, or a request
        larger than any share left could never be served."""
        if self.inflight.get(provider, 0.0) <= 0:
            return True
        return all(self.share(provider, w) - self.predicted(provider, w, t)[0]
                   - cost / self.tokens_per_pct(provider, w, t) >= 0 for w in WINDOWS)

    def over_ceiling(self, provider: str, t: float, settled: bool = False) -> bool:
        for window in WINDOWS:
            pct = self.predicted(provider, window, t, settled)[1]
            if pct is not None and pct >= ACCOUNT_CEILING:
                return True
        return False

    def note_quota(self, provider: str, quota: dict, t: float):
        windows = self.windows.setdefault(provider, {})
        for window, key in WINDOWS.items():
            pct = quota.get(key + "_pct")
            if pct is None:
                continue
            reset = quota.get(key + "_reset_at")
            w = self.current(provider, window, t)
            if w is None or pct < w["pct"] - 1:
                # since: when this reading came; requests started later are measured against it.
                w = windows[window] = {"base": pct, "pct": pct, "reset_at": reset, "read_at": t,
                                       "since": t, "pre": 0.0, "recent": []}
                self._bound(provider, window, w, t)
                continue
            w.setdefault("since", t)
            if t - w.get("read_at", t) > GUESS_SECONDS:
                w["pre"] = 0.0  # the guess lapsed and the donor went by the reported numbers
            # Finished well before this reading: in it, or worth less than a point.
            w["recent"] = [[end, n] for end, n in w.get("recent", []) if end > t - METER_LAG_SECONDS]
            w["read_at"] = t
            w["pct"] = max(w["pct"], pct)
            w["reset_at"] = reset or w.get("reset_at")
            bound, strong = self._bound(provider, window, w, t)
            w["floor"] = max(w.get("floor", 0.0), bound)
            w["strong"] = w.get("strong", False) or strong

    def _bound(self, provider: str, window: str, w: dict, t: float) -> float:
        """The best rate bound this reading gives (see tokens_per_pct), whether some bound spans
        STRONG_POINTS points, and keep this reading as a base."""
        sample = self.samples.get((provider, window))
        if sample is None or sample["since"] != w["since"]:
            sample = self.samples[(provider, window)] = {"since": w["since"], "bases": [], "done": []}
        bases, done = sample["bases"], sample["done"]
        best, strong = 0.0, False
        for at, pct in bases:
            tokens = sum(n for start, end, n in done if start >= at and end <= t)
            best = max(best, tokens / (w["pct"] - pct + 1))
            strong = strong or (tokens > 0 and w["pct"] - pct >= STRONG_POINTS)
        if not bases or w["pct"] > bases[-1][1]:
            bases.append((t, w["pct"]))  # the first reading at each percent is the best base
            del bases[:-8]
        return best, strong

    def note_sent(self, provider: str, weighted: float, started_at: float, t: float):
        """A finished request's weighted tokens, for tokens_per_pct() and predicted()."""
        for window in WINDOWS:
            w = self.current(provider, window, t)
            if not w or "since" not in w:
                continue  # a window from an older state file: wait for its next reading
            if started_at < w["since"]:
                # Running when the window's first reading came: it may or may not be in the
                # base, so it counts on top of the reported points (conservative).
                w["pre"] = w.get("pre", 0.0) + weighted
            else:
                w.setdefault("recent", []).append([t, weighted])
                del w["recent"][:-256]
                sample = self.samples.get((provider, window))
                if sample is not None and sample["since"] == w["since"]:
                    sample["done"].append((started_at, t, weighted))
                    del sample["done"][:-64]

    def note_logins(self, found: list, t: float) -> bool:
        """The logins the donor device reports. True if anything changed.

        A rejected login is cleared when the donor lists it again after having left it out:
        a current donor leaves a login out once the provider rejects it, and lists it again
        when the login on the device changes.
        """
        changed = found != self.logins
        self.logins = found
        for provider, fault in list(self.faults.items()):
            if fault["state"] != "login_rejected":
                continue
            if provider not in found:
                fault["dropped"] = True
            elif fault.get("dropped"):
                del self.faults[provider]
                changed = True
        return changed

    def note_fault(self, provider: str, state: str, t: float):
        seconds = LOGIN_RETRY_SECONDS if state == "login_rejected" else UNREACHABLE_SECONDS
        self.faults[provider] = {"state": state, "until": t + seconds,
                                 "dropped": self.logins is not None and provider not in self.logins}

    def alive(self, t: float) -> bool:
        return t - self.last_seen <= (HEARTBEAT_STALE_SECONDS if self.beats else DONOR_STALE_SECONDS)

    def free_slots(self) -> int:
        return self.slots - self.active_jobs - len(self.jobs)

    def provider_state(self, provider: str, t: float, settled: bool = False) -> str:
        if provider not in self.shares:
            return "off"
        if self.owner_paused(provider):
            return "paused"
        fault = self.faults.get(provider)
        if fault and fault["until"] > t:
            return fault["state"]  # login_rejected or unreachable
        if self.logins is not None and provider not in self.logins:
            return "no_login"
        if self.limited_until.get(provider, 0) > t:
            return "exhausted"
        if self.over_ceiling(provider, t, settled):
            return "ceiling"
        if self.headroom(provider, t, settled) <= 0:
            return "exhausted"
        return "ok"

    def paused_by(self) -> Optional[str]:
        if self.paused:
            return "admin"
        if self.shares and all(self.owner_paused(p) for p in self.shares):
            return "owner"
        return None

    def state(self, t: float) -> str:
        if self.paused_by():
            return "paused"
        if not self.alive(t):
            return "offline"
        states = [self.provider_state(p, t) for p in self.shares]
        if "ok" not in states:
            faults = ("login_rejected", "unreachable", "no_login")
            if states and all(s in faults for s in states):
                return next(f for f in faults if f in states)  # the most telling of them
            if "ceiling" in states and "exhausted" not in states:
                return "ceiling"  # the owner's own use, not the relay's, keeps it out
            return "exhausted"
        return "busy" if self.active_jobs else "ready"

    def eligible(self, provider: str, t: float) -> bool:
        return self.state(t) in ("ready", "busy") and self.provider_state(provider, t) == "ok"

    def eligible_soon(self, provider: str, t: float) -> bool:
        """Kept out only by expected costs while it runs requests: their answers bring readings
        that may show the estimate was high, so a request may wait for it."""
        return (not self.paused_by() and self.alive(t) and self.inflight.get(provider, 0.0) > 0
                and self.provider_state(provider, t, settled=True) == "ok")

    def public(self, t: float) -> dict:
        providers = {}
        for p in self.shares:
            donation = {}
            for w in WINDOWS:
                expected, pct = self.predicted(p, w, t)
                donation[w] = {"share": self.share(p, w), "admin_share": float(self.shares[p].get(w, 0)),
                               "owner_share": self.owner.get("shares", {}).get(p, {}).get(w),
                               "donated": round(self.donated(p, w, t), 2),
                               "expected": round(expected, 2), "account_pct": None if pct is None else round(pct, 2),
                               "base": (self.current(p, w, t) or {}).get("base")}
            providers[p] = {"name": PROVIDERS[p]["name"], "state": self.provider_state(p, t),
                            "donation": donation, "quota": self.quota.get(p), "load": round(self.load(p, t)),
                            "inflight_tokens": round(self.inflight.get(p, 0.0)),
                            "used_tokens": self.tokens.get(p, 0)}
        return {"id": self.id, "name": self.name, "state": self.state(t), "paused_by": self.paused_by(),
                "providers": providers,
                "logins": self.logins, "used_tokens": self.used_tokens,
                "last_seen": self.last_seen or None, "active_jobs": self.active_jobs,
                "slots": self.slots, "queued": len(self.jobs), "heartbeat": self.beats,
                "requests": self.requests}

    def saved(self) -> dict:
        return {"id": self.id, "name": self.name, "token_sha": self.token_sha,
                "created_at": self.created_at, "shares": self.shares,
                "used_tokens": self.used_tokens, "requests": self.requests, "paused": self.paused,
                "limited_until": self.limited_until, "windows": self.windows, "tokens": self.tokens}


@dataclass
class Consumer:
    id: str
    name: str
    # Hash of the one-time setup key. It enrolls one device and authorizes nothing else.
    token_sha: str
    created_at: float
    last_seen: Optional[float] = None
    requests: int = 0
    # The one device allowed to use this consumer: {"id", "secret", "bound_at", "ip"}.
    device: Optional[dict] = None
    budget: dict = field(default_factory=lambda: dict(DEFAULT_BUDGET))
    usage: list = field(default_factory=list)  # [minute, weighted tokens], last 24 hours
    flags: list = field(default_factory=list)  # newest first: {"at", "kind", "detail"}
    flag_count: int = 0
    last_ip: Optional[str] = None
    active: int = 0
    key_expires: Optional[float] = None  # when an unused setup key stops working; None never
    # The donor on this person's own machine. Their requests never go there: when they switch to
    # the pool, it is usually because that account is out, and otherwise they can use it directly.
    donor_id: Optional[str] = None

    def used(self, window: str, t: float) -> int:
        since = t - BUDGET_WINDOWS[window]
        return round(sum(n for m, n in self.usage if m * 60 >= since))

    def note_usage(self, t: float, weighted: float):
        minute = int(t // 60)
        if self.usage and self.usage[-1][0] == minute:
            self.usage[-1][1] += weighted
        else:
            self.usage.append([minute, weighted])
        self.usage = [u for u in self.usage if u[0] * 60 >= t - BUDGET_WINDOWS["day"]]

    def over_budget(self, t: float) -> Optional[str]:
        """The window whose budget is used up, or None."""
        for window in BUDGET_WINDOWS:
            if self.used(window, t) >= self.budget[window]:
                return window
        return None

    def flag(self, t: float, kind: str, detail: str = ""):
        self.flag_count += 1
        latest = self.flags[0] if self.flags else None
        if latest and latest["kind"] == kind and t - latest["at"] < 300:
            latest.update(at=round(t, 3), n=latest.get("n", 1) + 1, detail=detail[:120])
            return
        self.flags.insert(0, {"at": round(t, 3), "kind": kind, "detail": detail[:120], "n": 1})
        del self.flags[MAX_FLAGS:]

    def public(self, t: Optional[float] = None) -> dict:
        t = now() if t is None else t
        device = {k: self.device[k] for k in ("id", "bound_at", "ip")} if self.device else None
        return {"id": self.id, "name": self.name, "created_at": self.created_at,
                "last_seen": self.last_seen, "requests": self.requests, "device": device,
                "budget": self.budget, "used": {w: self.used(w, t) for w in BUDGET_WINDOWS},
                "active": self.active, "flags": self.flags[:5], "flag_count": self.flag_count,
                "last_ip": self.last_ip, "donor_id": self.donor_id,
                "key_expires": None if self.device else self.key_expires}

    def saved(self) -> dict:
        return {"id": self.id, "name": self.name, "token_sha": self.token_sha,
                "created_at": self.created_at, "last_seen": self.last_seen, "requests": self.requests,
                "device": self.device, "budget": self.budget, "usage": self.usage,
                "flags": self.flags, "flag_count": self.flag_count, "last_ip": self.last_ip,
                "key_expires": self.key_expires, "donor_id": self.donor_id}


@dataclass
class Session:
    key: str
    consumer_id: str
    donor_id: str
    provider: str = "codex"
    turns: int = 0
    input_tokens: int = 0
    cached_tokens: int = 0
    output_tokens: int = 0
    last_at: float = 0.0
    sub: bool = False  # a sub-agent of another session, routed on its own

    def public(self) -> dict:
        return {"key": self.key[:8], "consumer_id": self.consumer_id, "donor_id": self.donor_id,
                "provider": self.provider, "sub": self.sub, "turns": self.turns, "input_tokens": self.input_tokens,
                "cached_tokens": self.cached_tokens, "output_tokens": self.output_tokens,
                "last_at": self.last_at}


class Job:
    """One consumer request, handed from the consumer thread to a donor thread."""

    def __init__(self, consumer: Consumer, provider: str, path: str, session: str,
                 headers: dict, body: bytes, sub: bool = False):
        self.id = new_id("req")
        self.consumer = consumer
        self.provider = provider
        self.path = path  # provider API path, for example /v1/messages?beta=true
        self.session = session
        self.sub = sub
        self.chain: list = []  # prompt prefix marks, from prefix_chain()
        self.size = len(body) / 4  # rough tokens in the prompt
        self.reserved: Optional[tuple] = None  # (donor, tokens) counted as that donor's pending load
        self.held = 0.0  # tokens counted in the claiming donor's inflight while it holds the job
        self.headers = headers
        self.body = body
        self.donor: Optional[Donor] = None
        self.route: Optional[str] = None
        self.claimed = False
        self.arrived = now()     # waiting requests are served oldest first
        self.placed_at = 0.0     # when it was queued on its current donor
        self.claimed_at = 0.0
        self.avoid: Optional[Donor] = None  # a donor this request must not go back to
        self.adjusted: list = []  # what the gateway's policy changed in the request
        self.cancelled = threading.Event()
        self.reset()

    def may_use(self, donor: Donor) -> bool:
        """False for the donor it must not go back to, and for the consumer's own donor."""
        return donor is not self.avoid and donor.id != self.consumer.donor_id

    def reset(self):
        """Clears what the last donor answered, so the request can go to another one."""
        self.started = threading.Event()
        self.status = 0
        self.meta: dict = {}
        self.chunks: queue.Queue = queue.Queue(maxsize=256)
        self.next_part = 0


def model_allowed(provider: str, model) -> bool:
    return isinstance(model, str) and PROVIDERS[provider]["models"].fullmatch(model) is not None


def client_allowed(provider: str, headers) -> bool:
    """Does the request look like it came from the agent this route serves?

    A key holder can copy these headers, so this keeps honest tools out rather than
    stopping a determined one. The model and endpoint checks are what bind a route.
    """
    agent = headers.get("user-agent", "")
    if provider == "codex":
        origin = headers.get("originator", "")
        # codex exec sends codex_exec; the interactive TUI sends codex-tui. Apps that run
        # `codex app-server` send their own name, so they are named in RELAY_CODEX_CLIENTS.
        known = re.fullmatch(r"codex[_-][a-z_-]+", origin) is not None or origin in CODEX_CLIENTS
        return known and agent.startswith(origin + "/")
    return agent.startswith("claude-cli/") and headers.get("x-app") == "cli"


def _unique_keys(pairs):
    keys = [k for k, _ in pairs]
    if len(keys) != len(set(keys)):
        # Parsers disagree on which duplicate wins, so one could show the gateway one
        # model and the provider another.
        raise ValueError("duplicate key")
    return dict(pairs)


def canonical_body(body: bytes):
    """Parse a request body strictly and re-encode it. The provider gets exactly what was checked.

    Returns (parsed object, bytes to forward), or raises ValueError.
    """
    parsed = json.loads(body, object_pairs_hook=_unique_keys)
    if not isinstance(parsed, dict):
        raise ValueError("not an object")
    return parsed, json.dumps(parsed, allow_nan=False, separators=(",", ":")).encode()


class Refused(Exception):
    """A request the gateway will not relay: (HTTP status, message for the client, reason to log)."""

    def __init__(self, code: int, message: str, why: str):
        super().__init__(message)
        self.code, self.message, self.why = code, message, why


def _cap_effort(value, adjusted: list, label: str):
    if value not in EFFORTS or MAX_EFFORT not in EFFORTS:
        return value
    if EFFORTS.index(value) > EFFORTS.index(MAX_EFFORT):
        adjusted.append(f"{label} {value}->{MAX_EFFORT}")
        return MAX_EFFORT
    return value


def _check_tools(provider: str, tools, where: str):
    if tools is None:
        return
    if not isinstance(tools, list):
        raise Refused(400, f"{where} must be a list", "tools")
    for tool in tools:
        if not isinstance(tool, dict):
            raise Refused(400, f"{where} entries must be objects", "tools")
        kind = tool.get("type")
        if provider == "claude" and kind is None:
            continue  # an ordinary tool Claude Code runs on the consumer's machine
        if isinstance(kind, str) and kind.startswith(LOCAL_TOOLS[provider] + HOSTED_TOOLS[provider]):
            continue
        raise Refused(400, f"Tool type {str(kind)[:40]!r} is not relayed", "tools")


def apply_policy(provider: str, path: str, body: dict) -> list:
    """Holds a parsed request to what the real agent sends and caps what costs the donor.

    Changes the body in place and returns what it adjusted. Raises Refused.
    """
    unknown = sorted(set(body) - PROVIDERS[provider]["fields"])
    if unknown:
        raise Refused(400, f"Field {unknown[0][:40]!r} is not relayed", "field")
    model = body.get("model")
    globs = MODEL_GLOBS[provider]
    if globs and not any(fnmatch.fnmatchcase(str(model), g) for g in globs):
        raise Refused(400, f"Model {str(model)[:60]!r} is not enabled on this relay", "model")
    adjusted: list = []
    if provider == "codex":
        if body.get("stream") is not True:
            raise Refused(400, "Codex requests must stream", "stream")
        if body.get("store"):
            adjusted.append("store off")
        body["store"] = False  # nothing is kept on the donor's account
        if body.pop("service_tier", None) not in (None, "auto", "default"):
            adjusted.append("service tier")
        reasoning = body.get("reasoning")
        if isinstance(reasoning, dict) and "effort" in reasoning:
            reasoning["effort"] = _cap_effort(reasoning["effort"], adjusted, "effort")
        _check_tools(provider, body.get("tools"), "tools")
        for item in body.get("input") or []:
            if isinstance(item, dict) and "tools" in item:
                _check_tools(provider, item["tools"], "input tools")
    else:
        metadata = body.get("metadata")
        if metadata is not None and (not isinstance(metadata, dict) or set(metadata) - {"user_id"}):
            raise Refused(400, "Only metadata.user_id is relayed", "field")
        if path.startswith("/v1/messages/count_tokens"):
            body.pop("max_tokens", None)
        elif not isinstance(body.get("max_tokens"), int) or body["max_tokens"] < 1:
            raise Refused(400, "max_tokens is required", "field")
        elif MAX_OUTPUT_TOKENS and body["max_tokens"] > MAX_OUTPUT_TOKENS:
            adjusted.append(f"max_tokens {body['max_tokens']}->{MAX_OUTPUT_TOKENS}")
            body["max_tokens"] = MAX_OUTPUT_TOKENS
        thinking = body.get("thinking")
        budget = thinking.get("budget_tokens") if isinstance(thinking, dict) else None
        if isinstance(budget, int) and "max_tokens" in body and budget >= body["max_tokens"]:
            thinking["budget_tokens"] = body["max_tokens"] - 1
        output = body.get("output_config")
        if isinstance(output, dict) and "effort" in output:
            output["effort"] = _cap_effort(output["effort"], adjusted, "effort")
        _check_tools(provider, body.get("tools"), "tools")
    return adjusted


def anomalies(provider: str, path: str, headers, body: dict) -> list:
    """Signs that a request did not come from an ordinary agent session. Reported, not refused."""
    found = []
    if provider == "codex":
        if not (headers.get("session_id") or headers.get("session-id")):
            found.append("no_session")
        roles = {i.get("role") for i in body.get("input") or [] if isinstance(i, dict)}
        if not body.get("instructions") and not roles & {"developer", "system"}:
            found.append("no_system")
    else:
        if not headers.get("x-claude-code-session-id"):
            found.append("no_session")
        if not body.get("system") and not path.startswith("/v1/messages/count_tokens"):
            found.append("no_system")
    return found


def signature_base(method: str, path: str, stamp: str, nonce: str, body: bytes) -> bytes:
    return "\n".join((method, path, stamp, nonce, hashlib.sha256(body).hexdigest())).encode()


def clean_headers(provider: str, headers) -> Optional[dict]:
    """The allowed consumer headers, or None if one is malformed."""
    out = {}
    for name in PROVIDERS[provider]["headers"]:
        value = headers.get(name)
        if not value:
            continue
        if len(value) > 2048 or not value.isprintable() or not value.isascii():
            return None
        out[name] = value
    return out


def _plain(node):
    """A prompt part without cache markers, which move between turns while the content stays."""
    if isinstance(node, dict):
        return {k: _plain(v) for k, v in node.items() if k != "cache_control"}
    if isinstance(node, list):
        return [_plain(v) for v in node]
    return node


def prefix_chain(provider: str, body: Optional[dict]) -> list:
    """Marks along a prompt, in the order the provider caches it: [(hash of everything so far, tokens so far)].

    Two prompts share a cached start exactly as far as their marks agree. That is how a turn
    finds its own session's cache, and a forked sub-agent the history it inherited. The model
    is part of every mark, because a cache never carries over to another model.
    """
    if not isinstance(body, dict):
        return []
    if provider == "codex":
        parts = [body.get("instructions"), body.get("tools")] + list(body.get("input") or [])
    else:
        parts = [body.get("tools"), body.get("system")] + list(body.get("messages") or [])
    chain, size = [], 0
    try:
        running = hashlib.blake2b(f"{provider}\n{body.get('model')}\n".encode(), digest_size=8)
        for part in parts:
            piece = json.dumps(_plain(part), separators=(",", ":")).encode()
            running.update(piece + b"\n")
            size += len(piece)
            chain.append((running.digest(), size / 4))
    except (TypeError, ValueError, RecursionError):
        return []
    return chain


def request_cost(size: float, cached: float) -> float:
    """What a prompt of this size costs a donor that already has `cached` tokens of it cached."""
    return max(MIN_REQUEST_TOKENS, size - CACHE_AFFINITY * (1 - CACHE_WEIGHT) * min(size, cached))


def route(donors: list, pinned: Optional[Donor], t: float, provider: str = "codex",
          size: float = 0.0, cached: Optional[dict] = None, idle: bool = False):
    """Choose the donor for a request: keep the cache where there is one, else share the load fairly.

    A session stays on its donor while that donor is eligible and the session is warm. Its
    prompt cache lives on that donor's account, so moving would pay for the whole prompt again.

    A session that needs a donor (new, or its donor ran out) goes where
    (load + cost of this request there) / remaining share is lowest:
      - load is what the donor served in the last minutes plus what its running requests will cost,
      - cost is the prompt size, with the part that donor already has cached (cached: donor id ->
        tokens) counted at the cache price, so a forked sub-agent leans toward its parent's donor,
      - remaining share is the percent points the donor still offers, so donors are used in
        proportion to what they have left and run out together, not one early.

    An idle session (idle=True: nothing cached anywhere any more) moves only if its donor's
    score is REBALANCE_MARGIN times the best one, so load evens out without paying for it.
    Only donors that share this agent are ever considered.

    Slots: a donor serves as many requests at once as it has slots. A warm session waits for
    a slot on its own donor even when that donor is full (Relay.tend() moves it after
    PIN_WAIT_SECONDS if another donor has a slot free). Any other request goes to a donor with
    a free slot. When every eligible donor is full it waits in the relay's shared queue.
    Returns (donor, how) where how is pinned, new, switched or rebalanced; (None, "queued")
    when every eligible donor is full, or when the only donors left are kept out by the expected
    cost of the requests they run (Donor.eligible_soon); or (None, None) when no donor can take it.
    """
    cached = cached or {}

    def score(d):
        return (d.load(provider, t) + request_cost(size, cached.get(d.id, 0.0))) / max(d.headroom(provider, t), 0.01)
    keep = pinned is not None and pinned.eligible(provider, t)
    if keep and not idle:
        return pinned, "pinned"
    candidates = [d for d in donors if d.eligible(provider, t)]
    if not candidates:
        # Donors that only the expected cost of their running requests keeps out are worth
        # waiting for: their next readings decide.
        return None, ("queued" if any(d.eligible_soon(provider, t) for d in donors) else None)
    free = [d for d in candidates if d.free_slots() > 0
            and d.fits(provider, request_cost(size, cached.get(d.id, 0.0)), t)]
    if not free:
        return (pinned, "pinned") if keep else (None, "queued")
    chosen = min(free, key=lambda d: (score(d), -d.headroom(provider, t), d.active_jobs))
    if keep and any(d is pinned for d in free) and score(pinned) <= score(chosen) * REBALANCE_MARGIN:
        return pinned, "pinned"
    if keep:
        return chosen, "rebalanced"
    return chosen, ("switched" if pinned is not None else "new")


def donor_fault(status: int, meta: dict) -> Optional[str]:
    """What a donor's first answer says about the donor rather than the request, or None.

    paused: the device owner paused this agent after the gateway sent the request.
    limit: the account reached its limit (a provider 429, or the donor's own --stop-at).
    login_rejected: the provider answered 401. Only the donor's login reaches the provider (the
      gateway forwards no consumer credential), so a 401 is always about that login.
    forbidden: the provider answered 403. That can be the login (account disabled, region) or
      the request itself, so the relay blames the donor only once another donor has served
      the same request (see Handler.relay_job).
    login_unavailable / unreachable: the donor could not read its login (503) or reach the
      provider (502). Current donors say so in relay-reason; older ones send these statuses
      with no provider headers at all, which a provider's own answer always has.
    """
    reason = meta.get("relay-reason")
    if status == 503 and reason == "donor_paused":
        return "paused"
    if status == 429 and reason in ("upstream_limit", "donor_limit"):
        return "limit"
    if status == 401:
        return "login_rejected"
    if status == 403:
        return "forbidden"
    own = "content-type" not in meta
    if status == 503 and (reason == "login_unavailable" or (own and not reason)):
        return "login_unavailable"
    if status == 502 and (reason == "unreachable" or (own and not reason)):
        return "unreachable"
    return None


def parse_owner(raw: str) -> Optional[dict]:
    """The owner's settings from X-Donor-Owner, or None if malformed. Unknown agents, windows
    and values outside 0..100 are dropped. Nothing here can raise what the admin set."""
    if len(raw) > 2048:
        return None
    try:
        data = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(data, dict) or not isinstance(data.get("paused", []), list) \
            or not isinstance(data.get("shares", {}), dict):
        return None
    shares = {}
    for provider, windows in data.get("shares", {}).items():
        if provider in PROVIDERS and isinstance(windows, dict):
            got = {w: float(v) for w, v in windows.items() if w in WINDOWS and isinstance(v, (int, float))
                   and not isinstance(v, bool) and 0 <= v <= 100}
            if got:
                shares[provider] = got
    return {"paused": sorted({p for p in data.get("paused", []) if p in PROVIDERS}), "shares": shares}


def quota_from_meta(provider: str, meta: dict) -> Optional[dict]:
    quota = {}
    for key, (header, scale) in PROVIDERS[provider]["quota"].items():
        try:
            quota[key] = round(float(meta[header]) * scale, 2)
        except (KeyError, TypeError, ValueError):
            quota[key] = None
    return quota if any(v is not None for v in quota.values()) else None


class UsageScanner:
    """Finds the usage blocks in a provider's SSE stream without keeping the stream."""

    LIMIT = 8 * 1024 * 1024
    MARKERS = {"codex": (b"response.completed", b"response.incomplete"),
               "claude": (b"message_start", b"message_delta")}

    def __init__(self, provider: str):
        self.provider = provider
        self.buffer = b""
        self.usage: dict = {}

    def feed(self, chunk: bytes):
        self.buffer = (self.buffer + chunk).replace(b"\r\n", b"\n")
        while b"\n\n" in self.buffer:
            block, self.buffer = self.buffer.split(b"\n\n", 1)
            if any(m in block for m in self.MARKERS[self.provider]):
                self._parse(block)
        if len(self.buffer) > self.LIMIT:
            self.buffer = b""

    def _parse(self, block: bytes):
        data = b"\n".join(line[5:].strip() for line in block.split(b"\n") if line.startswith(b"data:"))
        try:
            event = json.loads(data)
        except ValueError:
            return
        if not isinstance(event, dict):
            return
        if self.provider == "codex":
            usage = (event.get("response") or {}).get("usage")
        elif event.get("type") == "message_start":
            usage = (event.get("message") or {}).get("usage")
        else:
            usage = event.get("usage")
        if isinstance(usage, dict):
            # Claude sends input counts at the start and the final output count at the end.
            self.usage.update(usage)

    def tokens(self) -> tuple:
        """(input tokens including cached, cached input tokens, output tokens)"""
        u = self.usage

        def n(key):
            v = u.get(key)
            return v if isinstance(v, int) else 0
        if self.provider == "codex":
            cached = (u.get("input_tokens_details") or {}).get("cached_tokens") or 0
            return n("input_tokens"), int(cached), n("output_tokens")
        cached = n("cache_read_input_tokens")
        return n("input_tokens") + cached + n("cache_creation_input_tokens"), cached, n("output_tokens")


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
        self.waiting: deque = deque()  # requests no donor has a slot for yet, oldest first
        self.recent: deque = deque(maxlen=30)
        self.first_bytes: deque = deque(maxlen=200)
        self.totals = {"requests": 0, "failed": 0, "input_tokens": 0, "cached_tokens": 0,
                       "output_tokens": 0}
        self.bus = Bus()
        self.state_dirty = threading.Event()
        self.nonces: dict = {}  # signature nonce -> expiry, so a captured request cannot be replayed
        self._load()

    # Persistence keeps keys (hashed), caps and counters across restarts.
    def _load(self):
        if not self.path.exists():
            return
        data = json.loads(self.path.read_text())
        known = set(Donor.__dataclass_fields__)
        for d in data.get("donors", []):
            self.donors[d["id"]] = Donor(**{k: v for k, v in d.items() if k in known})
        known = set(Consumer.__dataclass_fields__)
        for c in data.get("consumers", []):
            self.consumers[c["id"]] = Consumer(**{k: v for k, v in c.items() if k in known})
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
            sessions = sorted(self.sessions.values(), key=lambda s: -s.last_at)[:200]
            return {
                "gateway": {"name": "Agent Relay", "started_at": self.started_at,
                            "max_donors": MAX_DONORS, "public_url": self.public_url,
                            "providers": {p: v["name"] for p, v in PROVIDERS.items()},
                            "policy": {"max_effort": MAX_EFFORT, "max_output_tokens": MAX_OUTPUT_TOKENS,
                                       "models": {p: g for p, g in MODEL_GLOBS.items() if g},
                                       "cache_weight": CACHE_WEIGHT, "cache_seconds": CACHE_TTL_SECONDS,
                                       "account_ceiling": ACCOUNT_CEILING,
                                       "queue_seconds": QUEUE_SECONDS, "pin_wait_seconds": PIN_WAIT_SECONDS},
                            "queued": len(self.waiting)},
                "donors": [d.public(t) for d in self.donors.values()],
                "consumers": [c.public(t) for c in self.consumers.values()],
                "sessions": [s.public() for s in sessions],
                "recent": list(self.recent),
                "totals": {**self.totals, "first_byte_ms_p50": fb[len(fb) // 2] if fb else None},
            }

    def emit(self, job: Job, phase: str, **extra):
        event = {"id": job.id, "phase": phase, "at": round(now(), 3),
                 "consumer_id": job.consumer.id, "provider": job.provider,
                 "donor_id": job.donor.id if job.donor else None,
                 "session": job.session[:8], "route": job.route, "model": None,
                 "input_tokens": None, "cached_tokens": None, "output_tokens": None,
                 "first_byte_ms": None, "ms": None, "status": None, "reason": None,
                 "adjusted": job.adjusted, **extra}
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

    def add_donor(self, name: str, shares: dict):
        token = "dnr_" + secrets.token_urlsafe(32)
        with self.lock:
            if MAX_DONORS and len(self.donors) >= MAX_DONORS:
                return None, None
            donor = Donor(new_id("dnr"), name, digest(token), now(), shares)
            self.donors[donor.id] = donor
            self.save()
        self.state_dirty.set()
        return donor, token

    def add_consumer(self, name: str, budget: dict, donor_id: Optional[str] = None):
        token = "csm_" + secrets.token_urlsafe(32)
        with self.lock:
            consumer = Consumer(new_id("csm"), name, digest(token), now(), budget=budget,
                                key_expires=round(now() + SETUP_KEY_SECONDS), donor_id=donor_id)
            self.consumers[consumer.id] = consumer
            self.save()
        self.state_dirty.set()
        return consumer, token

    def enroll(self, token: str, ip: str):
        """Binds a consumer to the device presenting its setup key. The key works once, and only
        until it expires.

        Returns (consumer, device secret), (consumer, "used") if already bound, (consumer,
        "expired"), or (None, None).
        """
        consumer = self.authenticate(self.consumers, "Bearer " + token, "csm_") if token else None
        if consumer is None:
            return None, None
        with self.lock:
            if consumer.device is not None:
                return consumer, "used"
            if consumer.key_expires and now() > consumer.key_expires:
                return consumer, "expired"
            secret = secrets.token_urlsafe(32)
            consumer.device = {"id": new_id("dev"), "secret": secret, "bound_at": round(now(), 3), "ip": ip}
            consumer.last_ip = ip
            self.save()
        self.state_dirty.set()
        return consumer, secret

    def reset_device(self, consumer_id: str):
        """Revokes the bound device and issues a new one-time setup key."""
        token = "csm_" + secrets.token_urlsafe(32)
        with self.lock:
            consumer = self.consumers.get(consumer_id)
            if consumer is None:
                return None, None
            consumer.device = None
            consumer.token_sha = digest(token)
            consumer.key_expires = round(now() + SETUP_KEY_SECONDS)
            self.save()
        self.state_dirty.set()
        return consumer, token

    def verify(self, method: str, path: str, headers, body: bytes):
        """The consumer whose device signed this request, or (None, why)."""
        device_id = headers.get("X-Relay-Device", "")
        stamp, nonce = headers.get("X-Relay-Time", ""), headers.get("X-Relay-Nonce", "")
        signature = headers.get("X-Relay-Signature", "")
        if not (device_id and stamp and nonce and signature):
            return None, "unsigned"
        with self.lock:
            consumer = next((c for c in self.consumers.values()
                             if c.device and hmac.compare_digest(c.device["id"], device_id)), None)
        if consumer is None:
            return None, "unknown_device"
        expected = hmac.new(consumer.device["secret"].encode(), signature_base(method, path, stamp, nonce, body),
                            hashlib.sha256).hexdigest()
        if not hmac.compare_digest(expected, signature):
            return consumer, "bad_signature"
        try:
            skew = abs(now() - int(stamp))
        except ValueError:
            return consumer, "bad_signature"
        if skew > SIGNATURE_SKEW:
            return consumer, "stale"
        t = now()
        with self.lock:
            if len(self.nonces) > 10000 or len(self.nonces) % 256 == 0:
                self.nonces = {n: e for n, e in self.nonces.items() if e > t}
            key = f"{device_id}:{nonce}"
            if self.nonces.get(key, 0) > t:
                return consumer, "replay"
            self.nonces[key] = t + 2 * SIGNATURE_SKEW
        return consumer, None

    def flag(self, consumer: Consumer, kind: str, detail: str = ""):
        with self.lock:
            consumer.flag(now(), kind, detail)
        log(event="consumer_flag", consumer=consumer.id, kind=kind)
        self.state_dirty.set()

    def take_slot(self, consumer: Consumer):
        """Reserves one of the consumer's parallel requests, or says which limit stops it."""
        with self.lock:
            window = consumer.over_budget(now())
            if window:
                return window
            if consumer.active >= consumer.budget["parallel"]:
                return "parallel"
            consumer.active += 1
            return None

    def free_slot(self, consumer: Consumer):
        with self.lock:
            consumer.active = max(0, consumer.active - 1)
        self.state_dirty.set()

    def assign(self, job: Job) -> Optional[str]:
        """Pick a donor for the job's session and queue it there, or in the shared queue if
        every eligible donor is full. Returns how it was routed, or None if no donor can take it."""
        t = now()
        with self.lock:
            self._unreserve(job)
            job.donor, job.claimed = None, False
            session = self.sessions.get(job.session)
            if session is not None and session.provider != job.provider:
                return None  # a session belongs to one agent; its key includes the agent, so this cannot match
            pinned = self.donors.get(session.donor_id) if session else None
            donors = [d for d in self.donors.values() if job.may_use(d)]
            cached = {d.id: d.cached_prefix(job.provider, job.chain, t) for d in donors}
            idle = session is not None and t - session.last_at > CACHE_TTL_SECONDS
            moved = pinned is not None and not job.may_use(pinned)
            donor, how = route(donors, None if moved else pinned, t, job.provider, job.size, cached, idle)
            if moved and how == "new":
                how = "switched"
            if donor is None:
                if how == "queued":
                    self.waiting.append(job)
                    self.lock.notify_all()
                return how
            if job.provider not in donor.shares:
                return None
            self._place(job, donor, cached.get(donor.id, 0.0), t)
            donor.jobs.append(job)
            self.lock.notify_all()
            return how

    def _place(self, job: Job, donor: Donor, cached: float, t: float):
        # Count the request against the donor now, so a burst of new sessions spreads out
        # before any of them has finished.
        cost = request_cost(job.size, cached)
        donor.pending[job.provider] = donor.pending.get(job.provider, 0.0) + cost
        job.reserved = (donor, cost)
        session = self.sessions.get(job.session)
        if session is None:
            session = Session(job.session, job.consumer.id, donor.id, job.provider, sub=job.sub)
            self.sessions[job.session] = session
        session.donor_id = donor.id
        session.last_at = t
        job.donor = donor
        job.placed_at = t

    def _unreserve(self, job: Job):
        if job.reserved:
            donor, cost = job.reserved
            donor.pending[job.provider] = max(0.0, donor.pending.get(job.provider, 0.0) - cost)
            job.reserved = None

    def withdraw(self, job: Job) -> bool:
        """Take an unclaimed job back. False if a donor already holds it."""
        with self.lock:
            if job.claimed:
                return False
            self._unreserve(job)
            if job.donor and job in job.donor.jobs:
                job.donor.jobs.remove(job)
            if job in self.waiting:
                self.waiting.remove(job)
            return True

    def tend(self, job: Job) -> bool:
        """Checks on a request still waiting for its first byte, about once a second.

        Takes it back (returns True, and the caller routes it again) when:
          - the donor holding it went silent (no heartbeat), or held it for CLAIM_SECONDS
            without answering,
          - it waits on a donor that can no longer take it (offline, paused, out of share),
          - it waited PIN_WAIT_SECONDS on its full donor while another donor has a slot free,
          - it waits in the shared queue and no donor can take it any more.
        """
        t = now()
        with self.lock:
            if job.started.is_set():
                return False
            donor = job.donor
            if job.claimed:
                if donor.alive(t) and t - job.claimed_at < CLAIM_SECONDS:
                    return False
                log(event="donor_lost", donor=donor.id, request=job.id, alive=donor.alive(t))
                self.release(job)
                job.avoid = donor
                self.state_dirty.set()
                return True
            if donor is None:
                if any(d.eligible(job.provider, t) or d.eligible_soon(job.provider, t)
                       for d in self.donors.values() if job.may_use(d)):
                    return False
                return self.withdraw(job)
            if not donor.eligible(job.provider, t):
                return self.withdraw(job)
            if t - job.placed_at > PIN_WAIT_SECONDS and any(
                    d is not donor and job.may_use(d) and d.free_slots() > 0 and d.eligible(job.provider, t)
                    for d in self.donors.values()):
                job.avoid = donor
                return self.withdraw(job)
            return False

    def _next_for(self, donor: Donor, t: float) -> Optional[Job]:
        """The oldest request this donor may take: from its own queue or the shared one."""
        if donor.paused_by() or not (donor.jobs or self.waiting):
            return None
        donor.jobs = deque(j for j in donor.jobs if not j.cancelled.is_set())
        ok = {p: donor.eligible(p, t) for p in donor.shares}
        own = next((j for j in donor.jobs if ok.get(j.provider)
                    and donor.fits(j.provider, j.reserved[1] if j.reserved else MIN_REQUEST_TOKENS, t)), None)
        shared = next((j for j in self.waiting if ok.get(j.provider) and not j.cancelled.is_set() and j.may_use(donor)
                       and donor.fits(j.provider, request_cost(
                           j.size, donor.cached_prefix(j.provider, j.chain, t)), t)), None)
        if shared is not None and (own is None or shared.arrived < own.arrived):
            self.waiting.remove(shared)
            self._place(shared, donor, donor.cached_prefix(shared.provider, shared.chain, t), t)
            return shared
        if own is not None:
            donor.jobs.remove(own)
        return own

    def poll(self, donor: Donor) -> Optional[Job]:
        deadline = now() + POLL_SECONDS
        with self.lock:
            was = donor.state(now())
            donor.last_seen = now()
            if donor.state(now()) != was:
                self.state_dirty.set()
            while True:
                t = now()
                job = self._next_for(donor, t)
                if job is not None:
                    job.claimed = True
                    job.claimed_at = t
                    job.held = job.reserved[1] if job.reserved else MIN_REQUEST_TOKENS
                    donor.inflight[job.provider] = donor.inflight.get(job.provider, 0.0) + job.held
                    donor.active_jobs += 1
                    self.claimed[job.id] = job
                    return job
                left = deadline - now()
                if left <= 0:
                    return None
                self.lock.wait(min(left, 5))
                if not donor.beats:
                    # An older donor shows it is alive only by polling. A current one sends
                    # heartbeats, so a poll left open by a donor that died does not count.
                    donor.last_seen = now()

    def others(self, job: Job) -> bool:
        """Could another donor than the job's take it?"""
        t = now()
        with self.lock:
            return any(d is not job.donor and job.may_use(d) and d.eligible(job.provider, t)
                       for d in self.donors.values())

    def start(self, donor: Donor, job: Job, status: int, meta: dict) -> bool:
        """The donor's first result part: the provider's status. False if the job was taken back."""
        with self.lock:
            if self.claimed.get(job.id) is not job or job.donor is not donor or job.started.is_set():
                return False
            job.status, job.meta = status, meta
            job.next_part = 1
            job.started.set()
            return True

    def mark_fault(self, donor: Donor, provider: str, state: str):
        with self.lock:
            donor.note_fault(provider, state, now())
            self.lock.notify_all()
        log(event="donor_fault", donor=donor.id, provider=provider, state=state)
        self.state_dirty.set()

    def mark_limited(self, donor: Donor, provider: str, meta: dict):
        self.bench(donor, provider, meta, now())
        self.state_dirty.set()

    def bench(self, donor: Donor, provider: str, meta: dict, t: float) -> float:
        """Benches a provider on a donor until the limit it hit lifts, and returns that time.

        The full window decides: a 5-hour limit lifts at the 5-hour reset, not the weekly one.
        The donor's own --stop-at counts as a full week. With no full window, the provider's
        retry-after decides, and without that a short wait that doubles with each limit in a row.
        """
        quota = quota_from_meta(provider, meta) or {}
        resets = [quota.get(key + "_reset_at") or 0 for key in WINDOWS.values()
                  if (quota.get(key + "_pct") or 0) >= FULL_PCT]
        with self.lock:
            if meta.get("relay-reason") == "donor_limit":
                resets.append((donor.current(provider, "week", t) or {}).get("reset_at") or 0)
            until = max([r for r in resets if r > t], default=0)
            if not until:
                try:
                    retry = float(meta.get("retry-after", ""))
                except ValueError:
                    retry = 0
                if 0 < retry <= 7 * 86400:
                    until = t + retry
            strikes = donor.limit_strikes.get(provider, 0)
            if not until:
                until = t + min(EXHAUSTED_FALLBACK_SECONDS, LIMIT_BACKOFF_SECONDS * 2 ** strikes)
            donor.limit_strikes[provider] = strikes + 1
            donor.limited_until[provider] = until
            self.save()
        return until

    def finish(self, job: Job, usage: tuple, first_byte_ms: Optional[int]):
        inp, cached, out = usage
        t = now()
        with self.lock:
            donor = job.donor
            donor.used_tokens += inp + out
            donor.tokens[job.provider] = donor.tokens.get(job.provider, 0) + inp + out
            donor.requests += 1
            donor.limit_strikes.pop(job.provider, None)
            job.consumer.requests += 1
            job.consumer.last_seen = t
            weighted = (inp - cached) + cached * CACHE_WEIGHT + out
            job.consumer.note_usage(t, weighted)
            donor.note_load(job.provider, weighted, t)
            donor.note_prefix(job.provider, job.chain, t)
            donor.note_sent(job.provider, weighted, job.claimed_at, t)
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
        """The request is over on its donor, or taken back from it: free what it held."""
        with self.lock:
            self._unreserve(job)
            if self.claimed.pop(job.id, None) is not None:
                donor = job.donor
                donor.active_jobs = max(0, donor.active_jobs - 1)
                left = donor.inflight.get(job.provider, 0.0) - job.held
                donor.inflight[job.provider] = left if left >= 1 else 0.0  # no float dust
            else:
                self.withdraw(job)
            job.held, job.claimed = 0.0, False
            if self.waiting or any(d.jobs for d in self.donors.values()):
                self.lock.notify_all()  # a slot or some share came free for a waiting request
        self.state_dirty.set()

    def claimed_by(self, donor: Donor, job_id: str) -> Optional[Job]:
        with self.lock:
            job = self.claimed.get(job_id)
        if job is None or job.donor is not donor:
            return None
        return job


def session_ids(provider: str, headers, body: Optional[dict]) -> tuple:
    """(session id, sub-agent id) as the agent sent them. Either can be None.

    Both agents send one session id per conversation, and sub-agents send their
    parent's. Codex adds a thread id of the sub-agent's own (the main thread's equals
    the session id). Claude Code adds an agent id that the main thread does not send.
    """
    if provider == "codex":
        raw = headers.get("session_id") or headers.get("session-id") or headers.get("conversation_id")
        if not raw and body:
            raw = body.get("prompt_cache_key")
    else:
        raw = headers.get("x-claude-code-session-id")
        if not raw and body and isinstance(body.get("metadata"), dict):
            raw = body["metadata"].get("user_id")
    sub = headers.get(PROVIDERS[provider]["subagent"])
    if not sub or sub == raw or len(sub) > 128 or not sub.isascii() or not sub.isprintable():
        sub = None
    return raw, sub


def session_key(consumer: Consumer, provider: str, headers, body: Optional[dict]) -> str:
    # Fall back to the consumer when the agent sent no id, so every request still has a
    # stable key. A sub-agent gets a key of its own, so it is pinned and spread like any
    # session. The agent is part of the key: a Codex and a Claude Code session never share one.
    raw, sub = session_ids(provider, headers, body)
    raw = raw or "default"
    return digest(f"{consumer.id}:{provider}:{raw}\n{sub}" if sub else f"{consumer.id}:{provider}:{raw}")


# --- HTTP -------------------------------------------------------------------

class AdminSessions:
    """Admin logins: a random id per login, kept hashed in memory. Logging out ends one; a
    restart ends all of them, and a changed admin token needs a restart."""

    def __init__(self):
        self.lock = threading.Lock()
        self.ends: dict = {}  # digest of the session id -> when it ends

    def start(self) -> str:
        sid = secrets.token_urlsafe(32)
        t = now()
        with self.lock:
            self.ends = {k: v for k, v in self.ends.items() if v > t}
            self.ends[digest(sid)] = t + ADMIN_SESSION_SECONDS
        return sid

    def valid(self, sid: str) -> bool:
        if not sid:
            return False
        with self.lock:
            return self.ends.get(digest(sid), 0) > now()

    def end(self, sid: str):
        with self.lock:
            self.ends.pop(digest(sid), None)


class Attempts:
    """Failed admin logins and setup keys per client address."""

    def __init__(self):
        self.lock = threading.Lock()
        self.failures: dict = {}  # address -> times of recent failures

    def blocked(self, ip: str) -> bool:
        t = now()
        with self.lock:
            recent = [x for x in self.failures.get(ip, []) if x > t - FAILED_WINDOW_SECONDS]
            if recent:
                self.failures[ip] = recent
            else:
                self.failures.pop(ip, None)
            return len(recent) >= MAX_FAILED_ATTEMPTS

    def fail(self, ip: str):
        with self.lock:
            if len(self.failures) > 10000:
                self.failures.clear()  # a flood from many addresses: start over rather than grow
            self.failures.setdefault(ip, []).append(now())


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "AgentRelay"
    relay: Relay
    admin_token: str
    sessions: "AdminSessions"
    attempts: "Attempts"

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
        # Codex reads error.message; Claude Code also expects the top-level type.
        self.send_json(code, {"type": "error", "error": {"message": message, "type": kind}},
                       {"Connection": "close"})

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
        return self.sessions.valid(self.admin_session())

    def admin_session(self) -> str:
        for part in self.headers.get("Cookie", "").split(";"):
            name, _, value = part.strip().partition("=")
            if name == "relay_admin":
                return value
        return ""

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
            consumer, why = self.relay.verify("GET", self.path, self.headers, b"")
            if why:
                self.api_error(401, "This device is not enrolled", "invalid_api_key")
            else:
                self.send_json(200, {"consumer": consumer.name, "id": consumer.id,
                                     "budget": consumer.budget, "used": consumer.public()["used"]})
        elif path == "/login":
            self.send_file(WEB / "login.html")
        elif path in CLIENTS:
            self.send_file(CLIENTS[path])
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
        if path == "/v1/enroll":
            self.enroll()
        elif path == "/v1/responses":
            self.consumer_request("codex", "/responses")
        elif path.startswith("/anthropic/"):  # consumer_request refuses paths outside the allowlist
            query = self.path.partition("?")[2]
            self.consumer_request("claude", path.removeprefix("/anthropic") + ("?" + query if query else ""))
        elif path == "/donor/heartbeat":
            self.donor_heartbeat()
        elif path.startswith("/donor/result/"):
            self.donor_result(path[len("/donor/result/"):])
        elif path == "/api/login":
            self.login()
        elif not self.is_admin():
            self.api_error(401, "Login required")
        elif path == "/api/logout":
            self.sessions.end(self.admin_session())
            self.send_json(204, headers={"Set-Cookie": "relay_admin=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict"})
        elif path == "/api/donors":
            self.create_donor()
        elif path == "/api/consumers":
            self.create_consumer()
        elif path.startswith("/api/donors/") and path.endswith(("/pause", "/resume")):
            self.toggle_donor(path)
        elif path.startswith("/api/consumers/") and path.endswith("/reset"):
            self.reset_consumer(path)
        elif path.startswith("/api/consumers/") and path.endswith("/limits"):
            self.consumer_limits(path)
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
                for c in relay.consumers.values():
                    if c.donor_id == item:
                        c.donor_id = None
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
        ip = self.client_ip()
        if self.attempts.blocked(ip):
            log(event="login_blocked", ip=ip)
            self.api_error(429, "Too many wrong tokens from this address. Try again later.")
            return
        if not hmac.compare_digest(str(data.get("token", "")), self.admin_token):
            self.attempts.fail(ip)
            log(event="login_failed", ip=ip)
            time.sleep(1)
            self.api_error(401, "Wrong admin token")
            return
        cookie = (f"relay_admin={self.sessions.start()}; Path=/; HttpOnly; SameSite=Strict;"
                  f" Max-Age={ADMIN_SESSION_SECONDS}")
        self.send_json(204, headers={"Set-Cookie": cookie + self.secure_cookie()})

    def commands(self, role: str, token: str) -> list:
        url = self.relay.public_url
        script = f"{role}.py"
        lines = ["mkdir -p ~/agent-relay && cd ~/agent-relay", f"curl -fsSLO {url}/get/{script}"]
        if role == "donor":
            return lines + [f"python3 donor.py enroll --gateway {url} --token {token}",
                            "python3 donor.py"]
        return lines + [f"python3 consumer.py setup --gateway {url} --token {token}",
                        "python3 consumer.py codex   # or: claude"]

    def create_donor(self):
        data = self.json_body()
        if data is None:
            return
        name = str(data.get("name", "")).strip()[:40]
        raw = data.get("shares")
        shares = {}
        if isinstance(raw, dict) and raw and set(raw) <= set(PROVIDERS):
            for provider, share in raw.items():
                try:
                    shares[provider] = {w: float(share[w]) for w in WINDOWS}
                except (KeyError, TypeError, ValueError):
                    shares = {}
                    break
        if not name or not shares or not all(0 < x <= 100 for s in shares.values() for x in s.values()):
            self.api_error(400, "A name, at least one provider, and shares between 1 and 100 percent are required")
            return
        donor, token = self.relay.add_donor(name, shares)
        if donor is None:
            self.send_json(409, {"error": "pool_limit", "message":
                                 f"The pool is limited to {MAX_DONORS} donor accounts (RELAY_MAX_DONORS)."})
            return
        log(event="donor_added", donor=donor.id)
        self.send_json(201, {"donor": donor.public(now()), "token": token,
                             "commands": self.commands("donor", token)})

    @staticmethod
    def parse_budget(raw, base: dict) -> Optional[dict]:
        """A budget from {"hour", "day", "parallel"}, falling back to base. None if invalid."""
        if raw is None:
            return dict(base)
        if not isinstance(raw, dict):
            return None
        budget = dict(base)
        for key in DEFAULT_BUDGET:
            if key in raw:
                value = raw[key]
                if isinstance(value, bool) or not isinstance(value, (int, float)) or not 1 <= value <= 10**12:
                    return None
                budget[key] = int(value)
        if budget["hour"] > budget["day"] or budget["parallel"] > 1000:
            return None
        return budget

    def create_consumer(self):
        data = self.json_body()
        if data is None:
            return
        name = str(data.get("name", "")).strip()[:40]
        budget = self.parse_budget(data.get("budget"), DEFAULT_BUDGET)
        if not name or budget is None:
            self.api_error(400, "A name is required, and limits must be positive, with the hourly limit no more than the daily one")
            return
        donor_id = data.get("donor_id")
        if donor_id is not None and donor_id not in self.relay.donors:
            self.api_error(400, "Unknown donor")
            return
        consumer, token = self.relay.add_consumer(name, budget, donor_id)
        log(event="consumer_added", consumer=consumer.id)
        self.send_json(201, {"consumer": consumer.public(), "token": token,
                             "commands": self.commands("consumer", token)})

    def reset_consumer(self, path: str):
        if self.json_body() is None:
            return
        consumer, token = self.relay.reset_device(path.removeprefix("/api/consumers/").removesuffix("/reset"))
        if consumer is None:
            self.api_error(404, "Not found")
            return
        log(event="consumer_reset", consumer=consumer.id)
        self.send_json(200, {"consumer": consumer.public(), "token": token,
                             "commands": self.commands("consumer", token)})

    def consumer_limits(self, path: str):
        data = self.json_body()
        if data is None:
            return
        relay = self.relay
        with relay.lock:
            consumer = relay.consumers.get(path.removeprefix("/api/consumers/").removesuffix("/limits"))
            budget = self.parse_budget(data.get("budget"), consumer.budget) if consumer else None
            donor_id = data.get("donor_id", consumer.donor_id if consumer else None)
            known = donor_id is None or donor_id in relay.donors
            if consumer is not None and budget is not None and known:
                consumer.budget = budget
                consumer.donor_id = donor_id
                relay.save()
        if consumer is None:
            self.api_error(404, "Not found")
        elif not known:
            self.api_error(400, "Unknown donor")
        elif budget is None:
            self.api_error(400, "Limits must be positive, with the hourly limit no more than the daily one")
        else:
            relay.state_dirty.set()
            self.send_json(200, {"consumer": consumer.public()})

    def client_ip(self) -> str:
        """The client's address. Behind a reverse proxy on this machine (Caddy, nginx, a tunnel),
        the proxy's header says it; a direct client's headers are not trusted."""
        peer = self.client_address[0]
        if peer not in ("127.0.0.1", "::1"):
            return peer
        forwarded = self.headers.get("X-Forwarded-For", "").split(",")[-1].strip()
        return forwarded or self.headers.get("CF-Connecting-IP") or peer

    def enroll(self):
        """A consumer device trades its one-time setup key for a device secret."""
        data = self.json_body()
        if data is None:
            return
        ip = self.client_ip()
        if self.attempts.blocked(ip):
            self.api_error(429, "Too many wrong setup keys from this address. Try again later.", "rate_limit_error")
            return
        consumer, secret = self.relay.enroll(str(data.get("token", "")), ip)
        if consumer is None:
            self.attempts.fail(ip)
            time.sleep(1)
            self.api_error(401, "Unknown setup key", "invalid_api_key")
            return
        if secret == "expired":
            self.api_error(401, "This setup key has expired. Ask the admin for a new one.", "invalid_api_key")
            return
        if secret == "used":
            self.relay.flag(consumer, "reused_key", ip)
            self.api_error(409, "This setup key was already used on another device. "
                                "Ask the admin for a new one.", "invalid_api_key")
            return
        log(event="consumer_enrolled", consumer=consumer.id, device=consumer.device["id"])
        self.send_json(200, {"consumer": consumer.name, "id": consumer.id,
                             "device_id": consumer.device["id"], "secret": secret})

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
                    donor.limited_until = {}
                    donor.limit_strikes = {}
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
        # Chunked, like the consumer streams: Cloudflare's tunnel holds back a body that just runs until close.
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        self.close_connection = True

        def write(text):
            data = text.encode()
            self.wfile.write(f"{len(data):x}\r\n".encode() + data + b"\r\n")
            self.wfile.flush()
        try:
            write(f"event: hello\ndata: {json.dumps(self.relay.snapshot())}\n\n")
            while True:
                if not self.is_admin():
                    break  # logged out or expired: the stream ends with the login
                try:
                    kind, data = q.get(timeout=15)
                except queue.Empty:
                    write(": ping\n\n")
                    continue
                write(f"event: {kind}\ndata: {json.dumps(data)}\n\n")
        except OSError:
            pass
        finally:
            self.relay.bus.unsubscribe(q)

    # Consumer relay

    def consumer_request(self, provider: str, upstream_path: str):
        relay = self.relay
        spec = PROVIDERS[provider]
        errors = spec["errors"]
        body = self.read_body()
        if body is None:
            self.api_error(413, "Request too large")
            return
        # Only the enrolled device can send: each request carries an HMAC of the method, path,
        # time, a one-use nonce and the body, made with the device secret. The secret never travels.
        consumer, why = relay.verify("POST", self.path, self.headers, body)
        if why:
            if consumer is not None:
                relay.flag(consumer, why, self.client_ip())
            log(event="request_refused", provider=provider, why=why)
            self.api_error(401, "Request is not signed by an enrolled device. "
                                "Start the agent with consumer/consumer.py.", errors["auth"])
            return
        ip = self.client_ip()
        if consumer.last_ip and ip != consumer.last_ip:
            relay.flag(consumer, "new_network", ip)
        consumer.last_ip = ip

        # The consumer controls its own machine, so nothing here trusts the client. The provider gets
        # the gateway's re-encoding of a checked body, a fixed path, allowlisted headers, and capped values.
        def refuse(code, message, why, kind="invalid_request_error"):
            log(event="request_refused", consumer=consumer.id, provider=provider, why=why)
            relay.flag(consumer, "refused_" + why, message)
            self.api_error(code, message, kind)
        path, _, query = upstream_path.partition("?")
        if query not in spec["paths"].get(path, ()):
            refuse(404, "Endpoint not relayed", "path")
            return
        if not client_allowed(provider, self.headers):
            # Name the client (not secret) so a new CLI release that changes it is easy to spot.
            log(event="client_unknown", provider=provider, originator=self.headers.get("originator", "")[:40],
                agent=self.headers.get("user-agent", "").split(" ")[0][:60])
            refuse(403, f"This route only serves the {spec['name']} client.", "client")
            return
        if self.headers.get("Content-Encoding"):
            refuse(415, "Compressed request bodies are not accepted", "encoding")
            return
        try:
            parsed, _ = canonical_body(body)
        except (ValueError, RecursionError):
            refuse(400, "Body must be one JSON object without duplicate keys", "body")
            return
        model = parsed.get("model")
        if not model_allowed(provider, model):
            refuse(400, f"{spec['name']} through Agent Relay can only use {spec['family']} models, "
                        f"not {str(model)[:60]!r}.", "model")
            return
        try:
            adjusted = apply_policy(provider, path, parsed)
        except Refused as r:
            refuse(r.code, r.message, r.why)
            return
        body = json.dumps(parsed, allow_nan=False, separators=(",", ":")).encode()
        forward = clean_headers(provider, self.headers)
        if forward is None:
            refuse(400, "Malformed header", "header")
            return
        for kind in anomalies(provider, path, self.headers, parsed):
            relay.flag(consumer, kind, model)
        limit = relay.take_slot(consumer)
        if limit:
            message = (f"This consumer has {consumer.budget['parallel']} requests running; that is its limit."
                       if limit == "parallel" else
                       f"This consumer has used its {'hourly' if limit == 'hour' else 'daily'} budget. "
                       "It frees up as older usage ages out.")
            log(event="request_refused", consumer=consumer.id, provider=provider, why="budget_" + limit)
            relay.flag(consumer, "budget_" + limit)
            self.api_error(429, message, errors["limit"])
            return
        self.slot_held = True
        try:
            self.relay_job(consumer, provider, upstream_path, parsed, body, forward, adjusted, model)
        finally:
            self.free_slot(consumer)

    def free_slot(self, consumer):
        """Gives the consumer's parallel slot back, once."""
        if getattr(self, "slot_held", False):
            self.slot_held = False
            self.relay.free_slot(consumer)

    def relay_job(self, consumer, provider, upstream_path, parsed, body, forward, adjusted, model):
        relay = self.relay
        errors = PROVIDERS[provider]["errors"]
        if provider == "codex":
            forward.setdefault("accept", "text/event-stream")
        job = Job(consumer, provider, upstream_path, session_key(consumer, provider, self.headers, parsed),
                  forward, body, sub=session_ids(provider, self.headers, parsed)[1] is not None)
        job.chain = prefix_chain(provider, parsed)
        started = time.monotonic()
        job.adjusted = adjusted
        relay.emit(job, "received", model=model)

        def fail(code, message, reason, kind):
            relay.release(job)
            relay.failed(job)
            relay.emit(job, "failed", model=model, status=code, reason=reason)
            try:
                self.api_error(code, message, kind)
            except OSError:
                pass  # the consumer is gone

        busy = (f"Agent Relay has no {PROVIDERS[provider]['name']} capacity right now. Try again later.",
                errors["limit"])
        # A request waits for a free slot up to QUEUE_SECONDS. It moves to another donor when
        # its donor goes silent, or when the donor fails before the first byte (limit, login,
        # network), at most MAX_FAILOVERS times. Nothing has reached the consumer until then.
        deadline = time.monotonic() + QUEUE_SECONDS
        failovers, suspect = 0, None
        how = relay.assign(job)
        while True:
            if how is None:
                fail(429, busy[0], "No donor capacity", busy[1])
                return
            job.route = how
            relay.emit(job, "routed", model=model)
            while not job.started.wait(1.0):
                if self.client_gone():
                    job.cancelled.set()
                    fail(499, "Client went away", "Client went away", errors["server"])
                    return
                if relay.tend(job):
                    break
                if not job.claimed and time.monotonic() > deadline and relay.withdraw(job):
                    fail(429, busy[0], "Queue timeout", busy[1])
                    return
            if not job.started.is_set():
                how = relay.assign(job)  # taken back from a lost or unsuitable donor
                continue
            fault = donor_fault(job.status, job.meta)
            if fault == "forbidden" and (suspect is not None or not relay.others(job)):
                # A second donor refused it too, or there is no other to ask: pass the answer on.
                fault = None
            if fault is None or failovers >= MAX_FAILOVERS:
                break
            # The donor failed before streaming anything: take the request to another donor.
            failovers += 1
            log(event="failover", request=job.id, donor=job.donor.id, provider=provider, fault=fault)
            if fault == "paused":
                pass  # the donor's next poll carries the pause; nothing about the login to remember
            elif fault == "limit":
                relay.mark_limited(job.donor, provider, job.meta)
            elif fault == "forbidden":
                suspect = job.donor  # blamed only if another donor then serves the request
            else:
                relay.mark_fault(job.donor, provider, "unreachable" if fault == "unreachable" else "login_rejected")
            job.avoid = job.donor
            relay.release(job)
            job.reset()
            how = relay.assign(job)
        if job.status == 200 and suspect is not None:
            relay.mark_fault(suspect, provider, "login_rejected")
        if donor_fault(job.status, job.meta) in ("login_rejected", "login_unavailable", "unreachable"):
            # Never pass on an error about a donor's login or network: it is not the consumer's.
            fail(503, "No donor could serve the request right now. Try again.", "Donor failed", errors["server"])
            return

        try:
            self.stream_back(job, model, started)
        finally:
            job.cancelled.set()
            relay.release(job)

    def client_gone(self) -> bool:
        """True once the consumer closed its connection while its request waits."""
        try:
            readable, _, _ = select.select([self.connection], [], [], 0)
            return bool(readable) and self.connection.recv(1, socket.MSG_PEEK) == b""
        except (OSError, ValueError):
            return True

    def stream_back(self, job: Job, model, started: float):
        relay = self.relay
        relay.emit(job, "dispatched", model=model)
        quota = quota_from_meta(job.provider, job.meta)
        if quota:
            with relay.lock:
                job.donor.quota[job.provider] = quota
                job.donor.note_quota(job.provider, quota, now())
        ok = job.status == 200
        self.send_response(job.status)
        self.send_header("Content-Type", job.meta.get("content-type", "text/event-stream" if ok else "application/json"))
        self.send_header("Cache-Control", "no-cache")
        if job.adjusted:
            self.send_header("X-Relay-Adjusted", ", ".join(job.adjusted))
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        scanner = UsageScanner(job.provider)
        first_byte_ms = None
        complete = False
        deadline = time.monotonic() + STREAM_LIMIT_SECONDS
        try:
            while True:
                chunk = self.next_chunk(job, deadline)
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
            # The consumer may send its next request as soon as this one ends: free its slot first.
            self.free_slot(job.consumer)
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

    def next_chunk(self, job: Job, deadline: float):
        """The next piece of the donor's answer. Raises queue.Empty when the donor went silent
        (no heartbeat), sent nothing for STREAM_IDLE_SECONDS, or the stream ran too long."""
        idle_until = time.monotonic() + STREAM_IDLE_SECONDS
        while True:
            left = min(idle_until, deadline) - time.monotonic()
            if left <= 0:
                raise queue.Empty
            try:
                return job.chunks.get(timeout=min(left, 5))
            except queue.Empty:
                with self.relay.lock:
                    if not job.donor.alive(now()):
                        raise

    # Donor side

    def donor_report(self, donor: Donor):
        """What every donor request says about the donor: its logins, its slots, its owner's
        settings, that it is alive."""
        relay = self.relay
        logins = self.headers.get("X-Donor-Logins")
        slots = self.headers.get("X-Donor-Slots", "")
        raw_owner = self.headers.get("X-Donor-Owner")
        owner = {} if raw_owner is None else parse_owner(raw_owner)
        t = now()
        with relay.lock:
            was = donor.state(t)
            donor.last_seen = t
            if logins is not None and donor.note_logins(sorted(p for p in logins.split(",") if p in PROVIDERS), t):
                relay.lock.notify_all()
            if slots.isdigit():
                donor.slots = min(64, max(1, int(slots)))
            if owner is not None and owner != donor.owner:
                donor.owner = owner
                log(event="donor_owner", donor=donor.id, paused=owner.get("paused", []),
                    limited=sorted(owner.get("shares", {})))
                relay.lock.notify_all()  # a resume or a higher limit can take waiting requests
                relay.state_dirty.set()
            if donor.state(t) != was:
                relay.state_dirty.set()

    def donor_heartbeat(self):
        """A donor says it is alive, every few seconds, even while all its slots are busy."""
        relay = self.relay
        donor = relay.authenticate(relay.donors, self.headers.get("Authorization", ""), "dnr_")
        if donor is None:
            self.api_error(401, "Unknown donor key")
            return
        donor.beats = True
        self.donor_report(donor)
        # The donor's own view of itself, for the owner's page on the device.
        with relay.lock:
            view = donor.public(now())
        self.send_json(200, {"donor": view})

    def donor_poll(self):
        relay = self.relay
        donor = relay.authenticate(relay.donors, self.headers.get("Authorization", ""), "dnr_")
        if donor is None:
            self.api_error(401, "Unknown donor key")
            return
        # The donor reports which logins it can use, so routing skips the others.
        self.donor_report(donor)
        job = relay.poll(donor)
        if job is None:
            try:
                self.send_json(204)
            except OSError:
                pass  # The donor stopped waiting.
            return
        self.send_json(200, {"id": job.id, "provider": job.provider, "path": job.path,
                             "headers": job.headers,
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
        donor.last_seen = now()  # a donor sending its answer is alive, heartbeat or not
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
        # Once part 0 is in, the request may move to another donor (failover) and get a fresh
        # queue, so this part writes only to the queue of the attempt it belongs to.
        chunks = job.chunks
        if part == 0:
            try:
                status = int(self.headers.get("X-Upstream-Status", "502"))
                meta = {k.lower(): v for k, v in json.loads(self.headers.get("X-Upstream-Meta", "{}")).items()}
            except (ValueError, AttributeError):
                status, meta = 502, {}
            if not relay.start(donor, job, status, meta):
                self.api_error(404, "Unknown request")
                return
        else:
            job.next_part += 1
        more = self.headers.get("X-Result-More") == "1"
        intact = self.headers.get("X-Result-Abort") != "1"
        try:
            for chunk in self.iter_body():
                if not job.cancelled.is_set():
                    chunks.put(chunk, timeout=60)
        except (OSError, ValueError, queue.Full):
            intact, more = False, False
        if not intact:
            chunks.put(False)
        elif not more:
            chunks.put(None)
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
    Handler.sessions = AdminSessions()
    Handler.attempts = Attempts()
    threading.Thread(target=state_pusher, args=(relay,), daemon=True).start()
    # Donors poll and send heartbeats and a swarm of agents can connect at once: a deeper
    # listen backlog than the default 5 keeps the kernel from dropping connects (a dropped
    # connect costs the client a 1, 3, 7 or 15 second retry).
    server = type("Server", (ThreadingHTTPServer,), {"request_queue_size": 128})((bind, port), Handler)
    server.daemon_threads = True
    log(event="ready", bind=bind, port=port, public_url=public_url)
    server.serve_forever()


if __name__ == "__main__":
    main()
