"""Records golden cases from the frozen Python gateway for the Rust port (crates/policy).

    python3 tests/golden/record.py

Imports gateway/server.py and calls its functions directly on hand-written and seeded random
inputs, then writes one JSON file per function under tests/golden/. crates/policy/tests/golden.rs
replays every case and expects the same answer, except the cases PORTING.md lists as
intentional differences (named in golden.rs). The output is deterministic: run it again and
git diff shows nothing unless server.py changed.

Nothing here touches a login, the network or the state of a running relay.
"""
import base64
import json
import math
import random
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "gateway"))
import server  # noqa: E402

T = 1_800_000_000.0
PROVIDERS = ("codex", "claude")
WINDOWS = ("5h", "week")


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode()


def num(x):
    """A float JSON can carry: non-finite values become {"nonfinite": "nan" | "inf" | "-inf"}."""
    if isinstance(x, float) and not math.isfinite(x):
        return {"nonfinite": "nan" if x != x else ("inf" if x > 0 else "-inf")}
    return x


def write(name: str, cases: list):
    path = HERE / f"{name}.json"
    lines = ",\n".join(json.dumps(c, ensure_ascii=True, allow_nan=False, separators=(",", ":")) for c in cases)
    path.write_text("[\n" + lines + "\n]\n")
    print(f"{path.relative_to(HERE.parent.parent)}: {len(cases)} cases")


# --- canonical_body -------------------------------------------------------------------

def random_json(rng: random.Random, depth: int = 0):
    kinds = ["int", "float", "str", "bool", "null"] + (["list", "dict"] * 2 if depth < 4 else [])
    kind = rng.choice(kinds)
    if kind == "int":
        return rng.choice([0, -1, 1, rng.randint(-10**6, 10**6), rng.randint(-10**30, 10**30), 2**63, -(2**63) - 1])
    if kind == "float":
        return rng.choice([0.0, -0.0, 0.1, 1e-5, 1e-4, 1e16, 1e15, 123456789.125, 2.5e-300, 1.7976931348623157e308,
                           rng.uniform(-1e6, 1e6), rng.uniform(-1, 1) * 10 ** rng.randint(-20, 20)])
    if kind == "str":
        alphabet = "ab \"\\/\n\t\x00\x1f\x7fé 中\U0001f600"
        return "".join(rng.choice(alphabet) for _ in range(rng.randint(0, 8)))
    if kind == "bool":
        return rng.random() < 0.5
    if kind == "null":
        return None
    if kind == "list":
        return [random_json(rng, depth + 1) for _ in range(rng.randint(0, 4))]
    return {f"k{i}{rng.choice(['', 'é', '_x'])}": random_json(rng, depth + 1) for i in range(rng.randint(0, 4))}


def canonical_cases():
    raw = [
        ("reshaped", b'{ "model" : "gpt-6.1-sol",\n "input": ["\\u00e9"] }'),
        ("duplicate_top", b'{"model":"gpt-6","model":"claude-opus-5-5"}'),
        ("duplicate_nested", b'{"a":{"x":1,"x":2}}'),
        ("duplicate_after_unescape", b'{"a":1,"\\u0061":2}'),
        ("duplicate_in_list", b'{"a":[{"x":1},{"x":1,"x":1}]}'),
        ("same_key_different_objects", b'{"a":{"x":1},"b":{"x":2}}'),
        ("infinity", b'{"model":"gpt-6","t":Infinity}'),
        ("minus_infinity", b'{"t":-Infinity}'),
        ("nan", b'{"t":NaN}'),
        ("overflow_to_inf", b'{"t":1e400}'),
        ("negative_overflow", b'{"t":-1e400}'),
        ("underflow_to_zero", b'{"t":1e-400}'),
        ("list_top", b'["gpt-6"]'),
        ("string_top", b'"x"'),
        ("number_top", b'1'),
        ("trailing", b'{"model":"gpt-6"} trailing'),
        ("trailing_space", b'{"a":1} \n\t '),
        ("leading_space", b' \n{"a":1}'),
        ("empty", b''),
        ("empty_object", b'{}'),
        ("bom", b'\xef\xbb\xbf{"a":1}'),
        ("utf16", '{"a":1}'.encode("utf-16")),
        ("utf16le_no_bom", '{"a":1}'.encode("utf-16-le")),
        ("invalid_utf8", b'{"a":"\xff"}'),
        ("raw_utf8", '{"a":"é中😀"}'.encode()),
        ("surrogate_pair", b'{"a":"\\ud83d\\ude00"}'),
        ("lone_high_surrogate", b'{"a":"\\ud83d"}'),
        ("lone_low_surrogate", b'{"a":"\\ude00x"}'),
        ("control_char_raw", b'{"a":"\x01"}'),
        ("escapes", b'{"a":"\\"\\\\\\/\\b\\f\\n\\r\\t\\u0000\\u001f\\u007f"}'),
        ("bad_escape", b'{"a":"\\x"}'),
        ("floats", b'{"a":[1.0,1e5,1E5,1e-5,0.0001,1e16,1e15,123.456e2,-0.0,0e0,5e-324,1.5e300]}'),
        ("ints", b'{"a":[0,-0,12345678901234567890123,-1]}'),
        ("leading_zero", b'{"a":01}'),
        ("plus_sign", b'{"a":+1}'),
        ("dot_first", b'{"a":.5}'),
        ("dot_last", b'{"a":5.}'),
        ("int_4300_digits", b'{"a":' + b"9" * 4300 + b'}'),
        ("int_4301_digits", b'{"a":' + b"9" * 4301 + b'}'),
        ("deep_200", b'{"a":' + b"[" * 199 + b"]" * 199 + b'}'),
        ("deep_255", b'{"a":' + b"[" * 254 + b"]" * 254 + b'}'),
        ("deep_300", b'{"a":' + b"[" * 299 + b"]" * 299 + b'}'),
        ("single_quotes", b"{'a':1}"),
        ("trailing_comma", b'{"a":1,}'),
        ("comment", b'{"a":1 /* x */}'),
        ("true_false_null", b'{"t":true,"f":false,"n":null}'),
        ("capital_true", b'{"t":True}'),
        ("unicode_key", '{"é":1,"\\u00e9x":2}'.encode()),
        ("key_order_kept", b'{"z":1,"a":2,"m":3}'),
    ]
    rng = random.Random(1)
    for i in range(150):
        value = {f"f{j}": random_json(rng) for j in range(rng.randint(0, 5))}
        text = json.dumps(value, ensure_ascii=rng.random() < 0.5, indent=rng.choice([None, 1]))
        raw.append((f"random_{i}", text.encode("utf-8", "surrogatepass")))
    cases = []
    for name, body in raw:
        try:
            _, out = server.canonical_body(body)
            result = {"out": out.decode()}
        except (ValueError, RecursionError) as error:
            result = {"error": type(error).__name__}
        cases.append({"name": name, "body_b64": b64(body), **result})
    return cases


# --- apply_policy ---------------------------------------------------------------------

def claude_body(rng):
    body = {"model": "claude-opus-5-5", "max_tokens": 1000, "messages": [{"role": "user", "content": "hi"}]}
    roll = rng.random
    if roll() < 0.3:
        body["max_tokens"] = rng.choice([0, -1, 1, 64000, 64001, 500000, 10**20, 1.5, 1000.0, True, False, "1000", None])
    if roll() < 0.15:
        del body["max_tokens"]
    if roll() < 0.3:
        body["thinking"] = rng.choice([{"type": "enabled", "budget_tokens": rng.choice([10, 999, 1000, 400000, True, 1.0, "x"])},
                                       {"type": "disabled"}, "x", None])
    if roll() < 0.3:
        body["output_config"] = rng.choice([{"effort": e} for e in ("minimal", "low", "medium", "high", "xhigh", "max", "huge", 3, None)]
                                           + [{}, "x", None])
    if roll() < 0.25:
        body["metadata"] = rng.choice([{"user_id": "u1"}, {"user_id": 5}, {}, {"user_id": "u", "x": 1}, "x", None, []])
    if roll() < 0.3:
        tools = [{"name": "Bash", "input_schema": {}}, {"type": "web_search_20250305", "name": "web_search"},
                 {"type": "web_fetch_20250910"}, {"type": "bash_20250124"}, {"type": "text_editor_x"}, {"type": "custom"},
                 {"type": "code_execution_20250825", "name": "x"}, {"type": "mcp_toolset"}, {"type": 5},
                 {"type": None}, {"type": "computer_20250124"}, "x", 5, {"type": "é" * 50}]
        body["tools"] = rng.choice([[rng.choice(tools) for _ in range(rng.randint(0, 3))], {}, "x", None])
    if roll() < 0.15:
        body[rng.choice(["mcp_servers", "container", "service_tier", "zzz", "é", "a" * 60, " ", "x\x7f"])] = 1
    if roll() < 0.2:
        for field in ("system", "stream", "temperature", "top_p", "top_k", "stop_sequences", "context_management"):
            if roll() < 0.3:
                body[field] = rng.choice([True, 1, "x", [], None])
    return body


def codex_body(rng):
    body = {"model": "gpt-6.1-sol", "instructions": "be brief", "input": [{"role": "user", "content": "hi"}],
            "stream": True}
    roll = rng.random
    if roll() < 0.2:
        body["stream"] = rng.choice([False, 1, "true", None])
    if roll() < 0.1:
        del body["stream"]
    if roll() < 0.3:
        body["store"] = rng.choice([True, False, 1, 0, "x", None, []])
    if roll() < 0.3:
        body["service_tier"] = rng.choice(["priority", "auto", "default", "flex", None, 1])
    if roll() < 0.3:
        body["reasoning"] = rng.choice([{"effort": e} for e in ("minimal", "low", "high", "xhigh", "max", "x", 2, None)]
                                       + [{"summary": "auto"}, "x", None])
    if roll() < 0.3:
        tools = [{"type": "function", "name": "f"}, {"type": "custom"}, {"type": "namespace"}, {"type": "local_shell"},
                 {"type": "web_search"}, {"type": "web_search_preview"}, {"type": "file_search"},
                 {"type": "image_generation"}, {"type": "code_interpreter"}, {}, {"type": 3}, "x"]
        body["tools"] = rng.choice([[rng.choice(tools) for _ in range(rng.randint(0, 3))], {}, "x", None])
    if roll() < 0.2:
        body["input"] = rng.choice([[{"role": "user", "content": "x", "tools": rng.choice([[{"type": "function"}], [{"type": "mcp"}], "x"])}],
                                    [], None, "x", [1, "a"], {}])
    if roll() < 0.15:
        body[rng.choice(["background", "previous_response_id", "truncation", "é", "user"])] = 1
    return body


def policy_cases():
    rng = random.Random(2)
    configs = [("", 0), ("high", 64000), ("low", 1000), ("max", 0), ("bogus", 5)]
    cases = []
    for i in range(400):
        provider = "claude" if i % 2 else "codex"
        body = claude_body(rng) if provider == "claude" else codex_body(rng)
        path = rng.choice(["/v1/messages", "/v1/messages?beta=true", "/v1/messages/count_tokens"]) if provider == "claude" \
            else "/responses"
        effort, max_out = rng.choice(configs)
        text = json.dumps(body)
        parsed, _ = server.canonical_body(text.encode())
        server.MAX_EFFORT, server.MAX_OUTPUT_TOKENS = effort, max_out
        try:
            adjusted = server.apply_policy(provider, path, parsed)
            result = {"adjusted": adjusted, "out": json.dumps(parsed, allow_nan=False, separators=(",", ":"))}
        except server.Refused as error:
            result = {"refused": {"code": error.code, "message": error.message, "why": error.why}}
        except Exception as error:  # noqa: BLE001 - the handler would crash: recorded, Rust refuses
            result = {"crash": type(error).__name__}
        cases.append({"name": f"policy_{i}", "provider": provider, "path": path, "max_effort": effort,
                      "max_output_tokens": max_out, "body": text, **result})
    server.MAX_EFFORT, server.MAX_OUTPUT_TOKENS = "", 0
    return cases


# --- donors, route --------------------------------------------------------------------

def random_window(rng, share, t):
    base = rng.choice([0.0, 10.0, rng.uniform(0, 80)])
    w = {"base": base, "pct": base + rng.choice([0.0, 0.0, rng.uniform(0, share * 0.5), rng.uniform(0, share * 1.3 + 1)]),
         "reset_at": rng.choice([t + 3600, t + 100000, t - 10, None, 0])}
    if rng.random() < 0.5:
        w["read_at"] = t - rng.choice([0, 3, 100, 400])
        w["since"] = w["read_at"] - rng.choice([0, 50])
        w["pre"] = rng.choice([0.0, 20000.0])
        w["recent"] = [[t - rng.choice([1, 10]), rng.choice([5000.0, 30000.0])] for _ in range(rng.randint(0, 2))]
        w["floor"] = rng.choice([0.0, 2000.0, 10000.0])
        w["strong"] = rng.random() < 0.3
    return w


def random_donor(rng, i, t):
    providers = rng.choice([("codex",), ("claude",), ("codex", "claude"), ("codex", "claude")])
    spec = {"id": f"d{i}", "shares": {}, "windows": {}, "last_seen": t - rng.choice([0, 0, 0, 0, 5, 5, 20, 40, 50]),
            "beats": rng.random() < 0.7, "slots": rng.randint(1, 4), "paused": rng.random() < 0.04,
            "limited_until": {}, "logins": None, "owner": {}, "recent": {}, "pending": {}, "inflight": {}, "faults": {}}
    spec["active_jobs"] = rng.choice([0, 0, rng.randint(0, spec["slots"])])
    spec["queued"] = rng.choice([0, 0, 0, 1, 2])
    for p in providers:
        share5 = rng.choice([0.0, 5.0, 20.0, 20.0, rng.uniform(1, 40)])
        spec["shares"][p] = {"5h": share5, "week": rng.choice([10.0, 50.0, 100.0])}
        spec["windows"][p] = {w: random_window(rng, share5, t) for w in WINDOWS if rng.random() < 0.7}
        if rng.random() < 0.1:
            spec["limited_until"][p] = t + rng.choice([-5, 60])
        if rng.random() < 0.6:
            spec["recent"][p] = [rng.uniform(0, 200000), t - rng.choice([0, 300, 1200])]
        if rng.random() < 0.4:
            spec["pending"][p] = rng.choice([0.0, 1000.0, rng.uniform(0, 50000)])
        if rng.random() < 0.4:
            spec["inflight"][p] = rng.choice([0.0, 1000.0, rng.uniform(0, 90000)])
        if rng.random() < 0.1:
            spec["faults"][p] = {"state": rng.choice(["login_rejected", "unreachable"]),
                                 "until": t + rng.choice([-1, 30]), "dropped": rng.random() < 0.5}
    if rng.random() < 0.2:
        spec["logins"] = sorted(rng.sample(PROVIDERS, rng.randint(0, 2)))
    if rng.random() < 0.15:
        owner = {"paused": sorted(set(rng.sample(providers, rng.randint(0, len(providers))))), "shares": {}}
        for p in providers:
            if rng.random() < 0.5:
                owner["shares"][p] = {w: rng.choice([0.0, 3.0, 15.0, 90.0]) for w in WINDOWS if rng.random() < 0.7}
        spec["owner"] = server.parse_owner(json.dumps(owner))
    return spec


def build_donor(spec):
    d = server.Donor(spec["id"], spec["id"], "sha", 0.0, json.loads(json.dumps(spec["shares"])))
    d.windows = json.loads(json.dumps(spec["windows"]))
    for p in d.windows.values():
        for w in p.values():
            if "recent" in w:
                w["recent"] = [list(x) for x in w["recent"]]
    for key in ("last_seen", "beats", "slots", "paused", "active_jobs", "logins", "owner"):
        setattr(d, key, json.loads(json.dumps(spec[key])))
    d.limited_until = dict(spec["limited_until"])
    d.recent = {p: list(v) for p, v in spec["recent"].items()}
    d.pending = dict(spec["pending"])
    d.inflight = dict(spec["inflight"])
    d.faults = {p: dict(f) for p, f in spec["faults"].items()}
    d.jobs.extend(["queued"] * spec["queued"])
    return d


def donor_view(d, t, cost):
    view = {"state": d.state(t), "paused_by": d.paused_by(), "alive": d.alive(t), "free_slots": d.free_slots(),
            "providers": {}}
    for p in d.shares:
        view["providers"][p] = {
            "state": d.provider_state(p, t), "settled_state": d.provider_state(p, t, settled=True),
            "eligible": d.eligible(p, t), "eligible_soon": d.eligible_soon(p, t),
            "headroom": num(d.headroom(p, t)), "fits": d.fits(p, cost, t), "over_ceiling": d.over_ceiling(p, t),
            "load": d.load(p, t),
            "windows": {w: {"donated": d.donated(p, w, t), "tokens_per_pct": d.tokens_per_pct(p, w, t),
                            "predicted": list(d.predicted(p, w, t)), "settled": list(d.predicted(p, w, t, True)),
                            "share": d.share(p, w)} for w in WINDOWS},
        }
    return view


def route_cases():
    rng = random.Random(3)
    cases = []
    for i in range(480):
        t = T
        specs = [random_donor(rng, n, t) for n in range(rng.randint(1, 4))]
        provider = rng.choice(PROVIDERS)
        pinned = rng.choice([None] + list(range(len(specs))))
        idle = rng.random() < 0.15
        if i >= 400:  # an idle session on a healthy pool: pinned, kept or rebalanced
            specs = [random_donor(rng, n, t) for n in range(rng.randint(2, 4))]
            for spec in specs:
                spec.update(last_seen=t, paused=False, logins=None, owner={}, faults={}, limited_until={})
                spec["shares"].setdefault(provider, {"5h": 20.0, "week": 50.0})
                spec["windows"].setdefault(provider, {})
            pinned, idle = 0, True
        donors = [build_donor(s) for s in specs]
        size = rng.choice([0.0, 2000.0, 40000.0, rng.uniform(0, 100000)])
        cached = {d.id: rng.choice([0.0, size / 2, size]) for d in donors if rng.random() < 0.3}
        donor, how = server.route(donors, None if pinned is None else donors[pinned], t, provider, size, cached, idle)
        cost = server.request_cost(size, 0.0)
        cases.append({"name": f"route_{i}", "t": t, "donors": specs, "provider": provider, "pinned": pinned,
                      "size": size, "cached": cached, "idle": idle,
                      "donor": donor.id if donor else None, "how": how, "cost": cost,
                      "views": [donor_view(d, t, cost) for d in donors]})
    return cases


def timeline_cases():
    """Readings, finished requests and running tokens on one donor, with the estimate after each."""
    rng = random.Random(4)
    cases = []
    for i in range(120):
        share = rng.choice([5.0, 20.0, 40.0])
        spec = {"id": "a", "shares": {"codex": {"5h": share, "week": rng.choice([30.0, 100.0])}}, "windows": {},
                "last_seen": T, "beats": True, "slots": 4, "paused": False, "limited_until": {}, "logins": None,
                "owner": {}, "recent": {}, "pending": {}, "inflight": {}, "faults": {}, "active_jobs": 0, "queued": 0}
        d = build_donor(spec)
        t = T
        pct = {"5h": rng.uniform(0, 30), "week": rng.uniform(0, 50)}
        ops, views = [], []
        for _ in range(rng.randint(3, 14)):
            t += rng.choice([0.5, 1, 3, 6, 30, 200, 400])
            kind = rng.choice(["quota", "quota", "sent", "sent", "inflight"])
            if kind == "quota":
                for w in WINDOWS:
                    if rng.random() < 0.1:
                        pct[w] = rng.uniform(0, 5)  # a reset
                    else:
                        pct[w] += rng.choice([0, 0, 0.4, 1, 2, 5])
                quota = {"primary_pct": round(pct["5h"], 2) if rng.random() < 0.9 else None,
                         "secondary_pct": round(pct["week"], 2) if rng.random() < 0.7 else None,
                         "primary_reset_at": rng.choice([None, T + 18000]),
                         "secondary_reset_at": rng.choice([None, T + 600000])}
                d.note_quota("codex", quota, t)
                ops.append({"op": "quota", "t": t, "quota": quota})
            elif kind == "sent":
                weighted, started = rng.choice([2000.0, 20000.0, 150000.0]), t - rng.choice([0.5, 2, 10, 60])
                d.note_sent("codex", weighted, started, t)
                ops.append({"op": "sent", "t": t, "weighted": weighted, "started": started})
            else:
                value = rng.choice([0.0, 100.0, 20000.0, 90000.0])
                d.inflight["codex"] = value
                ops.append({"op": "inflight", "t": t, "value": value})
            views.append(donor_view(d, t, 20000.0))
        cases.append({"name": f"timeline_{i}", "donor": spec, "ops": ops, "views": views})
    return cases


# --- bench, donor_fault, quota, owner -------------------------------------------------

def claude_meta(five, week, t):
    return {"anthropic-ratelimit-unified-5h-utilization": str(five),
            "anthropic-ratelimit-unified-7d-utilization": str(week),
            "anthropic-ratelimit-unified-5h-reset": str(int(t + 3600)),
            "anthropic-ratelimit-unified-7d-reset": str(int(t + 5 * 86400))}


def codex_meta(primary, secondary, t):
    return {"x-codex-primary-used-percent": str(primary), "x-codex-secondary-used-percent": str(secondary),
            "x-codex-primary-reset-at": str(int(t + 1800)), "x-codex-secondary-reset-at": str(int(t + 3 * 86400))}


RETRY_AFTERS = ["120", " 60 ", "0", "-5", "604800", "604801", "1.5", "abc", "", "nan", "inf", "1_0", "1e2"]


def bench_cases():
    rng = random.Random(5)
    relay = server.Relay(Path(tempfile.mkdtemp()) / "state.json", "http://relay.test")
    cases = []
    for i in range(150):
        provider = rng.choice(PROVIDERS)
        d = server.Donor("a", "a", "sha", 0.0, {provider: {"5h": 20.0, "week": 50.0}})
        week = rng.choice([None, {"base": 10.0, "pct": 80.0, "reset_at": T + 2 * 86400},
                           {"base": 10.0, "pct": 80.0, "reset_at": T - 1}, {"base": 10.0, "pct": 80.0, "reset_at": None}])
        if week:
            d.windows[provider] = {"week": week}
        strikes = rng.choice([0, 0, 1, 3, 10, 70])
        if strikes:
            d.limit_strikes[provider] = strikes
        relay.donors = {"a": d}
        calls = []
        for _ in range(rng.randint(1, 3)):
            meta = {}
            if rng.random() < 0.6:
                five, wk = rng.choice([0.5, 0.99, 1.0, 1.2]), rng.choice([0.4, 0.99, 1.0])
                if provider == "codex":
                    five, wk = five * 100, wk * 100
                meta.update(claude_meta(five, wk, T) if provider == "claude" else codex_meta(five, wk, T))
                if rng.random() < 0.2:
                    meta.pop(rng.choice(sorted(meta)))
            if rng.random() < 0.4:
                meta["retry-after"] = rng.choice(RETRY_AFTERS)
            if rng.random() < 0.3:
                meta["relay-reason"] = rng.choice(["donor_limit", "upstream_limit"])
            until = relay.bench(d, provider, meta, T)
            calls.append({"meta": meta, "until": until, "strikes": d.limit_strikes[provider]})
        cases.append({"name": f"bench_{i}", "provider": provider, "week": week, "strikes": strikes, "calls": calls})
    return cases


def fault_cases():
    metas = [{}, {"content-type": "application/json"}, {"content-type": ""}]
    reasons = [None, "", "donor_paused", "upstream_limit", "donor_limit", "login_unavailable", "unreachable",
               "login_rejected", "other"]
    cases = []
    for status in (200, 400, 401, 403, 404, 429, 500, 502, 503, 504):
        for base in metas:
            for reason in reasons:
                meta = dict(base)
                if reason is not None:
                    meta["relay-reason"] = reason
                cases.append({"status": status, "meta": meta, "fault": server.donor_fault(status, meta)})
    return cases


QUOTA_VALUES = ["0", "12.5", " 0.5 ", "100", "1e2", "-5", "abc", "", "nan", "inf", "-inf", "1_0", "0x10", "1.005",
                "2.675", "0.125", "99.999", "1700000000", "+3", ".5", "5."]


def finite_plain(text: str) -> bool:
    try:
        return "_" not in text and math.isfinite(float(text))
    except ValueError:
        return True  # junk either way


def quota_cases():
    rng = random.Random(6)
    cases = []
    for i in range(200):
        provider = rng.choice(PROVIDERS)
        headers = [h for h, _ in server.PROVIDERS[provider]["quota"].values()]
        meta = {h: rng.choice(QUOTA_VALUES) for h in headers if rng.random() < 0.6}
        if rng.random() < 0.2:
            meta["unrelated"] = "1"
        quota = server.quota_from_meta(provider, meta)
        case = {"name": f"quota_{i}", "provider": provider, "meta": meta,
                "quota": None if quota is None else {k: num(v) for k, v in quota.items()}}
        # The port refuses underscores and non-finite numbers, which Python's float() takes.
        # "strict" is server.py's answer with such values replaced by junk: what Rust must give.
        strict = server.quota_from_meta(provider, {k: ("junk" if not finite_plain(v) else v) for k, v in meta.items()})
        if strict != quota:
            case["strict"] = strict
        cases.append(case)
    return cases


def owner_cases():
    raws = ['{"shares": {"codex": {"5h": 5}}}', '{"paused": ["codex", "claude", "codex"]}',
            json.dumps({"paused": ["codex", "gemini", 3], "shares": {
                "codex": {"5h": 10, "week": 101, "day": 5}, "claude": {"5h": True}, "x": {"5h": 1}}}),
            "[]", "nope", '{"paused": "codex"}', '{"shares": []}', "{" + " " * 3000 + "}", "{}", "null",
            '{"shares": {"claude": {"5h": 0, "week": 100}}}', '{"shares": {"claude": {"5h": -0.1}}}',
            '{"shares": {"codex": {"5h": 50.5}}, "paused": []}', '{"shares": {"codex": []}}',
            '{"shares": {"codex": {"5h": "5"}}}', '{"extra": 1}', '{"paused": null}', '{"shares": null}',
            '{"shares": {"codex": {"5h": 1e400}}}', '{"shares": {"codex": {"5h": NaN}}}']
    cases = []
    for raw in raws:
        got = server.parse_owner(raw)
        cases.append({"raw": raw, "owner": got})
    return cases


# --- sessions, prefixes, budgets, scanner ---------------------------------------------

def session_cases():
    rng = random.Random(7)
    names = ["session_id", "session-id", "conversation_id", "thread-id", "x-claude-code-session-id",
             "x-claude-code-agent-id"]
    values = ["s1", "s2", "t1", "", "x" * 129, "café", "a\nb", "s1 "]
    bodies = [None, {}, {"prompt_cache_key": "pk"}, {"prompt_cache_key": 5}, {"prompt_cache_key": ""},
              {"metadata": {"user_id": "u1"}}, {"metadata": {"user_id": 0}}, {"metadata": "x"},
              {"prompt_cache_key": True}, {"metadata": {"user_id": 1.5}}]
    cases = []
    for i in range(200):
        provider = rng.choice(PROVIDERS)
        headers = {n: rng.choice(values) for n in names if rng.random() < 0.35}
        body = rng.choice(bodies)
        raw, sub = server.session_ids(provider, headers, body)
        consumer = server.Consumer("csm_a", "a", "", 0.0)
        cases.append({"name": f"session_{i}", "provider": provider, "headers": headers, "body": body,
                      # Its only callers read a falsy id ("" or 0) as no id at all; so does the port.
                      "raw": str(raw) if raw else None, "sub": sub,
                      "key": server.session_key(consumer, provider, headers, body)})
    return cases


def prefix_cases():
    rng = random.Random(8)
    cases = []
    for i in range(60):
        provider = rng.choice(PROVIDERS)
        messages = [{"role": rng.choice(["user", "assistant"]),
                     "content": rng.choice(["x" * rng.randint(0, 50), [{"type": "text", "text": "é" * 5,
                                                                        "cache_control": {"type": "ephemeral"}}]])}
                    for _ in range(rng.randint(0, 6))]
        if provider == "codex":
            body = {"model": rng.choice(["gpt-6.1-sol", 5, None]), "instructions": rng.choice(["be brief", None]),
                    "input": rng.choice([messages, "abc", {"a": 1, "b": 2}, None, 7])}
        else:
            body = {"model": "claude-opus-5-5", "system": rng.choice(["s", [{"type": "text", "text": "s"}], None]),
                    "messages": rng.choice([messages, "ab", None])}
        if rng.random() < 0.3:
            body["tools"] = [{"name": "t", "cache_control": {"type": "ephemeral"}}]
        if rng.random() < 0.1:
            body = None
        try:
            result = {"sizes": [size for _, size in server.prefix_chain(provider, body)]}
        except Exception as error:  # noqa: BLE001 - the handler would crash: recorded
            result = {"crash": type(error).__name__}
        cases.append({"name": f"prefix_{i}", "provider": provider, "body": body, **result})
    return cases


def budget_cases():
    raws = [None, {}, {"hour": 100}, {"hour": 100, "day": 50}, {"parallel": 1001}, {"parallel": 1000},
            {"hour": 0}, {"hour": True}, {"hour": "5"}, {"hour": 1.9, "day": 2.5}, {"day": 10**12},
            {"day": 10**12 + 1}, {"hour": None}, [], "x", {"extra": 1}, {"hour": -1}, {"hour": 1e12}]
    base = dict(server.DEFAULT_BUDGET)
    return [{"raw": raw, "budget": server.Handler.parse_budget(raw, base)} for raw in raws]


def sse(event: dict, crlf: bool = False) -> bytes:
    text = f"event: {event.get('type', 'x')}\ndata: {json.dumps(event)}\n\n"
    return (text.replace("\n", "\r\n") if crlf else text).encode()


def scanner_cases():
    rng = random.Random(9)
    cases = []
    for i in range(120):
        provider = rng.choice(PROVIDERS)
        crlf = rng.random() < 0.3
        parts = [sse({"type": "ping"}, crlf)]
        if provider == "codex":
            usage = {"input_tokens": rng.choice([100, 0, True, 1.5, "7"]),
                     "output_tokens": rng.choice([20, 0, None]),
                     "input_tokens_details": rng.choice([{"cached_tokens": rng.choice([50, 0, None, True, 2.9])}, None, {}])}
            kind = rng.choice(["response.completed", "response.incomplete", "response.created"])
            event = {"type": kind, "response": rng.choice([{"usage": usage}, {"usage": "x"}, None, {}])}
            parts.append(sse({"type": "response.output_text.delta", "delta": "hi"}, crlf))
            parts.append(sse(event, crlf))
        else:
            start = {"type": "message_start", "message": {"usage": {
                "input_tokens": rng.choice([10, 0, True]), "cache_read_input_tokens": rng.choice([500, 0, None]),
                "cache_creation_input_tokens": rng.choice([30, 0]), "output_tokens": 1}}}
            delta = {"type": "message_delta", "usage": rng.choice([{"output_tokens": 42}, {"output_tokens": 7.5}, "x"])}
            parts += [sse(start, crlf), sse({"type": "content_block_delta", "delta": {"text": "hi"}}, crlf), sse(delta, crlf)]
        if rng.random() < 0.2:
            parts.append(b"data: {not json\n\n")
        if rng.random() < 0.2:
            parts.append(b"data: [1,2]\n\nevent: message_delta\ndata: 5\n\n")
        stream = b"".join(parts)
        if rng.random() < 0.15:
            stream = stream[:-1]  # cut before the final blank line: the last block never completes
        cuts = sorted(rng.sample(range(1, len(stream)), min(len(stream) - 1, rng.randint(0, 8))))
        chunks = [stream[a:b] for a, b in zip([0] + cuts, cuts + [len(stream)])]
        scanner = server.UsageScanner(provider)
        try:
            for chunk in chunks:
                scanner.feed(chunk)
            result = {"tokens": list(scanner.tokens())}
        except Exception as error:  # noqa: BLE001
            result = {"crash": type(error).__name__}
        cases.append({"name": f"scanner_{i}", "provider": provider, "chunks_b64": [b64(c) for c in chunks], **result})
    return cases


def main():
    write("canonical_body", canonical_cases())
    write("apply_policy", policy_cases())
    write("route", route_cases())
    write("estimate", timeline_cases())
    write("bench", bench_cases())
    write("donor_fault", fault_cases())
    write("quota", quota_cases())
    write("parse_owner", owner_cases())
    write("session", session_cases())
    write("prefix", prefix_cases())
    write("parse_budget", budget_cases())
    write("scanner", scanner_cases())


if __name__ == "__main__":
    main()
