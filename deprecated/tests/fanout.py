"""Sub-agent fan-out check: real Codex and Claude Code CLIs spawn sub-agents through
a pool of several donors.

Two consumers each run one Codex and one Claude Code thread at the same time. A
scripted stand-in provider makes every thread spawn sub-agents, some on another
model of the same provider. The checks: sub-agents spread over the donors
that share their agent, each stays on one donor, and no request ever reaches the
other provider or a donor that does not share its agent.

    python3 tests/fanout.py              # exit code 0 means every check passed
    python3 tests/fanout.py --client rust  # or RELAY_CLIENT=rust: the `relay` app for every device
    python3 tests/fanout.py provider N   # only the stand-in provider, on port N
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
import uuid
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# RELAY_GATEWAY_BIN=<path to relay-gateway> runs the Rust gateway in place of server.py.
GATEWAY = ([os.environ["RELAY_GATEWAY_BIN"]] if os.environ.get("RELAY_GATEWAY_BIN")
           else [sys.executable, str(ROOT / "gateway/server.py")])
# --client rust (or RELAY_CLIENT=rust): donors and consumers are `relay` (RELAY_BIN, default
# target/release/relay), joined with invites, on the v2 socket.
CLIENT = sys.argv[sys.argv.index("--client") + 1] if "--client" in sys.argv else os.environ.get("RELAY_CLIENT", "python")
RUST = CLIENT == "rust"
RELAY = os.environ.get("RELAY_BIN") or str(ROOT / "target/release/relay")
CONSUMER_CMD = [RELAY] if RUST else [sys.executable, str(ROOT / "consumer/consumer.py")]
GW, UP = 18797, 18910
ADMIN = "test-admin-token-0123456789"
FANOUT = 6
# name -> the agents it shares. Every donor device is signed in to both agents,
# so only the share decides what a donor serves.
DONORS = {"codex-only": ("codex",), "claude-only": ("claude",), "both-1": ("codex", "claude"), "both-2": ("codex", "claude")}
LOGIN = {"codex": "codex-login-of-{}", "claude": "sk-ant-oat-claude-login-of-{}"}
SUB_MODEL = {"codex": "gpt-6-astra", "claude": "haiku"}  # what odd-numbered sub-agents are asked to run on
results = []


# --- Stand-in provider ------------------------------------------------------

SEEN, COUNT, DONE, LOCK = [], {}, defaultdict(set), threading.Condition()


def strings(node, out):
    if isinstance(node, str):
        out.append(node)
    elif isinstance(node, (list, dict)):
        for item in (node.values() if isinstance(node, dict) else node):
            strings(item, out)
    return out


class Provider(BaseHTTPRequestHandler):
    """Codex Responses at /responses and Claude Messages at /v1/messages.

    A main thread whose prompt holds FANOUT=<n> is told to spawn n sub-agents. A
    sub-agent (prompt SUBTASK <k>) is told to run one tool, then answers.
    """
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.reply(200, SEEN, {})

    def reply(self, status, body, headers):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        claude = self.path.startswith("/v1/messages")
        convo = (data.get("messages") if claude else data.get("input")) or []
        said = " ".join(strings(convo, []))
        fan, sub = re.search(r"FANOUT=(\d+)", said), re.search(r"SUBTASK (\d+)", said)
        sub = None if fan else sub  # the main thread quotes the prompts it wrote
        if claude:
            session = self.headers.get("X-Claude-Code-Session-Id")
            answered = any(isinstance(b, dict) and b.get("type") == "tool_result" for m in convo
                           for b in (m.get("content") if isinstance(m.get("content"), list) else []))
        else:
            session = self.headers.get("session-id") or self.headers.get("session_id")
            answered = any(isinstance(i, dict) and str(i.get("type")).endswith("_call_output") for i in convo)
            agent = re.search(r"agent_name\W+([\w/]+)", json.dumps(data.get("client_metadata") or {}))
            if agent and agent.group(1).strip("/") != "root":  # a sub-agent, whatever history it inherited
                sub, fan = re.search(r"sub_(\d+)", agent.group(1)) or sub, None
        cred = (self.headers.get("Authorization") or "").removeprefix("Bearer ")
        task = int(sub.group(1)) if sub else None
        with LOCK:
            COUNT[cred] = n = COUNT.get(cred, 0) + 1
            SEEN.append({"provider": "claude" if claude else "codex", "path": self.path, "cred": cred,
                         "account": self.headers.get("ChatGPT-Account-ID"), "session": session,
                         "role": "sub" if sub else "main" if fan else "side", "task": task, "model": data.get("model")})
        time.sleep(0.3)  # long enough for sub-agents to overlap
        if claude:
            self.messages(data, n, fan, sub, answered)
        else:
            self.codex(data, n, fan, sub, answered, convo, session)
        if sub and answered:
            with LOCK:
                DONE[session].add(task)
                LOCK.notify_all()

    def messages(self, data, n, fan, sub, answered):
        limits = {"anthropic-ratelimit-unified-status": "allowed",
                  "anthropic-ratelimit-unified-5h-utilization": f"{(8 + n * 0.05) / 100:.4f}",
                  "anthropic-ratelimit-unified-5h-reset": str(int(time.time()) + 3600),
                  "anthropic-ratelimit-unified-7d-utilization": "0.21",
                  "anthropic-ratelimit-unified-7d-reset": str(int(time.time()) + 86400)}
        if "count_tokens" in self.path:
            self.reply(200, {"input_tokens": 100}, limits)
            return
        tools = [t.get("name") for t in data.get("tools") or [] if isinstance(t, dict)]
        spawn = next((t for t in ("Agent", "Task") if t in tools), None)

        def use(name, args):
            return {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex[:20], "name": name, "input": args}
        if sub and not answered and "Bash" in tools:
            blocks = [use("Bash", {"command": f"echo sub {sub.group(1)}", "description": "Echo the task number"})]
        elif sub:
            blocks = [{"type": "text", "text": f"SUB_DONE {sub.group(1)}"}]
        elif fan and not answered and spawn:
            blocks = [use(spawn, {"description": f"Sub task {k}", "prompt": f"SUBTASK {k}: run the echo and report.",
                                  "subagent_type": "general-purpose", **({"model": SUB_MODEL["claude"]} if k % 2 else {})})
                      for k in range(1, int(fan.group(1)) + 1)]
        else:
            blocks = [{"type": "text", "text": "ALL_DONE" if fan else "RELAY_OK"}]
        stop = "tool_use" if blocks[0]["type"] == "tool_use" else "end_turn"
        usage = {"input_tokens": 12, "cache_creation_input_tokens": 200, "cache_read_input_tokens": 1800, "output_tokens": 25}
        if not data.get("stream"):
            self.reply(200, {"id": "msg_" + uuid.uuid4().hex, "type": "message", "role": "assistant",
                             "model": data.get("model"), "content": blocks, "stop_reason": stop,
                             "stop_sequence": None, "usage": usage}, limits)
            return
        event = self.stream(limits)
        event("message_start", message={"id": "msg_" + uuid.uuid4().hex, "type": "message", "role": "assistant",
                                        "model": data.get("model"), "content": [], "stop_reason": None,
                                        "stop_sequence": None, "usage": {**usage, "output_tokens": 1}})
        for i, block in enumerate(blocks):
            if block["type"] == "text":
                event("content_block_start", index=i, content_block={"type": "text", "text": ""})
                event("content_block_delta", index=i, delta={"type": "text_delta", "text": block["text"]})
            else:
                event("content_block_start", index=i, content_block={**block, "input": {}})
                event("content_block_delta", index=i,
                      delta={"type": "input_json_delta", "partial_json": json.dumps(block["input"])})
            event("content_block_stop", index=i)
        event("message_delta", delta={"stop_reason": stop, "stop_sequence": None}, usage={"output_tokens": 25})
        event("message_stop")

    def codex(self, data, n, fan, sub, answered, convo, session):
        limits = {"x-codex-primary-used-percent": f"{14 + n * 0.05:.2f}", "x-codex-secondary-used-percent": "37.0",
                  "x-codex-primary-reset-at": str(int(time.time()) + 3600),
                  "x-codex-secondary-reset-at": str(int(time.time()) + 86400)}
        # Codex lists its tools in namespaces, inside the input.
        spaces = {t.get("name"): ns.get("name") for i in convo if isinstance(i, dict)
                  for ns in i.get("tools") or [] for t in ns.get("tools") or []}
        items = []

        def say(text):
            items.append({"id": "msg_" + uuid.uuid4().hex[:24], "type": "message", "role": "assistant", "status": "completed",
                          "content": [{"type": "output_text", "text": text, "annotations": []}]})
        if sub and not answered and "exec" in spaces:
            items.append({"type": "custom_tool_call", "id": "ctc_" + uuid.uuid4().hex[:24], "status": "completed",
                          "call_id": "call_" + uuid.uuid4().hex[:24], "name": "exec", "input": f'text("sub {sub.group(1)}");'})
        elif sub:
            say(f"SUB_DONE {sub.group(1)}")
        elif fan and not answered and "spawn_agent" in spaces:
            for k in range(1, int(fan.group(1)) + 1):
                args = {"task_name": f"sub_{k}", "fork_turns": "none", "message": f"SUBTASK {k}: run the echo and report.",
                        **({"model": SUB_MODEL["codex"]} if k % 2 else {})}
                items.append({"type": "function_call", "id": "fc_" + uuid.uuid4().hex[:24], "status": "completed",
                              "call_id": "call_" + uuid.uuid4().hex[:24], "name": "spawn_agent",
                              "namespace": spaces["spawn_agent"], "arguments": json.dumps(args)})
        elif fan:
            with LOCK:  # the main thread ends the run, so hold its answer until its sub-agents are done
                LOCK.wait_for(lambda: len(DONE[session]) >= int(fan.group(1)), timeout=60)
            say("ALL_DONE")
        else:
            say("RELAY_OK")
        event = self.stream(limits, numbered=True)
        response = {"id": "resp_" + uuid.uuid4().hex, "object": "response", "created_at": int(time.time()),
                    "status": "in_progress", "model": data.get("model"), "output": []}
        event("response.created", response=response)
        for i, item in enumerate(items):
            event("response.output_item.added", output_index=i, item={**item, "status": "in_progress"})
            event("response.output_item.done", output_index=i, item=item)
        response.update(status="completed", output=items, usage={
            "input_tokens": 1200, "input_tokens_details": {"cached_tokens": 1024},
            "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 1230})
        event("response.completed", response=response)

    def stream(self, limits, numbered=False):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        for k, v in limits.items():
            self.send_header(k, v)
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        seq = iter(range(10**6))

        def event(kind, **values):
            extra = {"sequence_number": next(seq)} if numbered else {}
            self.wfile.write(f"event: {kind}\ndata: {json.dumps({'type': kind, **extra, **values})}\n\n".encode())
            self.wfile.flush()
        return event


# --- The check ----------------------------------------------------------------

def check(name, ok, detail=""):
    ok = bool(ok)
    results.append(ok)
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail and not ok else ""), flush=True)


def call(method, path, body=None, headers=None, port=GW):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    raw = json.dumps(body).encode() if isinstance(body, dict) else body
    conn.request(method, path, body=raw, headers={"Content-Type": "application/json", **(headers or {})})
    resp = conn.getresponse()
    data = resp.read()
    conn.close()
    return resp.status, data, resp


def wait_for(fn, seconds=20):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if fn():
                return True
        except OSError:
            pass
        time.sleep(0.2)
    return False


def signed(device, path, body, headers):
    """A request signed the way consumer/consumer.py's proxy signs it, or for a v2 device
    sent through its `relay serve`."""
    raw = json.dumps(body).encode()
    if "local_key" in device:
        return call("POST", path, raw, {**headers, "Authorization": "Bearer " + device["local_key"]},
                    port=device["port"])[0]
    stamp, nonce = str(int(time.time())), secrets.token_hex(16)
    base = "\n".join(("POST", path, stamp, nonce, hashlib.sha256(raw).hexdigest())).encode()
    sig = {"X-Relay-Device": device["device_id"], "X-Relay-Time": stamp, "X-Relay-Nonce": nonce,
           "X-Relay-Signature": hmac.new(device["secret"].encode(), base, hashlib.sha256).hexdigest()}
    return call("POST", path, raw, {**headers, **sig})[0]


def main():
    tmp = Path(tempfile.mkdtemp(prefix="relay-fanout-"))
    procs = []
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    for k in [k for k in env if k.startswith(("CLAUDE", "ANTHROPIC_", "CODEX_", "OPENAI_"))]:
        env.pop(k)
    try:
        procs.append(subprocess.Popen([sys.executable, __file__, "provider", str(UP)], env=env,
                                      stderr=open(tmp / "provider.log", "w")))
        procs.append(subprocess.Popen(GATEWAY, env={
            **env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW), "RELAY_DATA": str(tmp / "data"),
            "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}", "RELAY_MAX_DONORS": str(len(DONORS))},
            stdout=open(tmp / "gateway.log", "w"), stderr=open(tmp / "gateway.err", "w")))
        check("gateway starts", wait_for(lambda: call("GET", "/health")[0] == 200))
        admin = {"Cookie": call("POST", "/api/login", {"token": ADMIN})[2].getheader("Set-Cookie").split(";")[0]}

        owner = {}  # login -> (donor name, agent)
        for name, agents in DONORS.items():
            shares = {a: {"5h": 50, "week": 50} for a in agents}
            home = tmp / name
            (home / ".codex").mkdir(parents=True)
            (home / ".claude").mkdir()
            for agent in LOGIN:
                owner[LOGIN[agent].format(name)] = (name, agent)
            (home / ".codex" / "auth.json").write_text(json.dumps({"tokens": {
                "access_token": LOGIN["codex"].format(name), "account_id": "acct-" + name, "refresh_token": "r"}}))
            (home / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
                "accessToken": LOGIN["claude"].format(name), "refreshToken": "r", "expiresAt": int(time.time() + 3600) * 1000}}))
            denv = {**env, "HOME": str(home), "CODEX_HOME": str(home / ".codex"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
                    "AGENT_RELAY_DONOR_HOME": str(home / ".relay"), "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}",
                    "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}", "RELAY_APP_HOME": str(home / ".relay")}
            if RUST:
                link = json.loads(call("POST", "/api/invites", {"name": name, "shares": shares}, admin)[1])["link"]
                out = subprocess.run([RELAY, "join", link], env=denv, capture_output=True, text=True, timeout=30)
                check(f"donor {name} joins with an invite", out.returncode == 0, out.stderr)
                procs.append(subprocess.Popen([RELAY, "share", "--slots", "8", "--no-panel"], env=denv,
                                              stdout=open(tmp / f"{name}.log", "w"), stderr=subprocess.STDOUT))
                continue
            status, body, _ = call("POST", "/api/donors", {"name": name, "shares": shares}, admin)
            subprocess.run([sys.executable, str(ROOT / "donor/donor.py"), "enroll", "--gateway", f"http://127.0.0.1:{GW}",
                            "--token", json.loads(body)["token"]], env=denv, check=True, stdout=subprocess.DEVNULL)
            procs.append(subprocess.Popen([sys.executable, str(ROOT / "donor/donor.py"), "--concurrency", "8"], env=denv,
                                          stdout=open(tmp / f"{name}.log", "w")))
        status, body, _ = call("POST", "/api/donors", {"name": "one-more", "shares": {"codex": {"5h": 5, "week": 5}}}, admin)
        check("the pool takes RELAY_MAX_DONORS donors and no more", status == 409 and str(len(DONORS)) in json.loads(body)["message"])

        def state():
            return json.loads(call("GET", "/api/state", headers=admin)[1])
        check("every donor comes online", wait_for(lambda: all(d["state"] == "ready" for d in state()["donors"])))

        consumers = {}
        for name in ("desk", "laptop"):
            budget = {"hour": 2_000_000, "day": 10_000_000, "parallel": 20}
            home = tmp / name
            (home / "work").mkdir(parents=True)
            cenv = {**env, "HOME": str(home), "RELAY_APP_HOME": str(home / ".agent-relay")}
            if RUST:
                link = json.loads(call("POST", "/api/invites", {"name": name, "uses": True, "budget": budget}, admin)[1])["link"]
                out = subprocess.run([RELAY, "join", link], env=cenv, capture_output=True, text=True, timeout=30)
            else:
                token = json.loads(call("POST", "/api/consumers", {"name": name, "budget": budget}, admin)[1])["token"]
                out = subprocess.run([sys.executable, str(ROOT / "consumer/consumer.py"), "setup", "--gateway",
                                      f"http://127.0.0.1:{GW}", "--token", token], env=cenv, capture_output=True, text=True)
            consumers[name] = (home, cenv)
            check(f"consumer {name} set up", out.returncode == 0, out.stderr)

        prompt = f"FANOUT={FANOUT} spawn the sub-agents and wait for them."
        cli = {"codex": ["run", "exec", "--skip-git-repo-check", "--sandbox", "danger-full-access",
                         "-c", "agents.max_threads=16", prompt],
               "claude": ["claude", "-p", prompt, "--dangerously-skip-permissions"]}

        def thread(name, agent):
            home, cenv = consumers[name]
            if not shutil.which(agent):
                return name, agent, None
            return name, agent, subprocess.run(
                [*CONSUMER_CMD, *cli[agent]], env=cenv, capture_output=True,
                text=True, timeout=300, cwd=home / "work", stdin=subprocess.DEVNULL)
        with ThreadPoolExecutor(4) as pool:
            runs = list(pool.map(lambda a: thread(*a), [(n, a) for n in consumers for a in cli]))
        for name, agent, out in runs:
            check(f"{name}: real {agent} CLI finishes a thread with {FANOUT} sub-agents",
                  out is not None and out.returncode == 0 and "ALL_DONE" in out.stdout,
                  "not installed" if out is None else out.stdout[-400:] + out.stderr[-1200:])

        seen = json.loads(call("GET", "/", port=UP)[1])
        for agent, path, model in (("codex", "/responses", r"(gpt-|o\d|codex-)"), ("claude", "/v1/messages", r"claude-")):
            mine = [r for r in seen if r["provider"] == agent]
            eligible = {n for n, agents in DONORS.items() if agent in agents}
            used = {owner.get(r["cred"], ("?", "?")) for r in mine}
            check(f"{agent}: requests carry only {agent} logins", bool(mine) and all(a == agent for _, a in used), used)
            check(f"{agent}: requests reach only donors that share {agent}", {n for n, _ in used} <= eligible, used)
            check(f"{agent}: requests go only to its own provider path and models",
                  all(r["path"].startswith(path) and re.match(model, r["model"] or "") for r in mine),
                  {(r["path"], r["model"]) for r in mine})
            # One session per main thread and per sub-agent: where did each land?
            homes = defaultdict(set)
            for r in mine:
                homes[(r["session"], r["task"] if r["role"] == "sub" else None)].add(owner.get(r["cred"], ("?",))[0])
            subs = {k: v for k, v in homes.items() if k[1] is not None}
            check(f"{agent}: all {2 * FANOUT} sub-agents ran, each with two turns or more", len(subs) == 2 * FANOUT
                  and all(sum(1 for r in mine if (r["session"], r["task"]) == k and r["role"] == "sub") >= 2 for k in subs), len(subs))
            check(f"{agent}: every sub-agent and main thread stays on one donor", all(len(v) == 1 for v in homes.values()),
                  {k: v for k, v in homes.items() if len(v) > 1})
            per = Counter(next(iter(v)) for v in homes.values())
            # Placement is fair by load, not by head count: sub-agents with the same prompt start lean
            # toward a donor that has it cached. Every donor is used and none takes over.
            check(f"{agent}: sessions spread over every donor sharing {agent}, none with more than half",
                  set(per) == eligible and max(per.values()) <= sum(per.values()) / 2, dict(per))
            for session in {k[0] for k in subs}:
                spread = {next(iter(v)) for k, v in subs.items() if k[0] == session}
                check(f"{agent}: the sub-agents of thread {str(session)[:8]} use more than one donor", len(spread) > 1, spread)
            models = {r["model"] for r in mine if r["role"] == "sub"} - {r["model"] for r in mine if r["role"] == "main"}
            check(f"{agent}: sub-agents can run on another {agent} model", bool(models), models)
            print(f"     {agent}: sessions per donor {dict(sorted(per.items()))}, "
                  f"requests per donor {dict(sorted(Counter(owner[r['cred']][0] for r in mine).items()))}", flush=True)

        # A sub-agent asking for the other provider's model is refused before any donor sees it.
        if RUST:
            app = consumers["desk"][0] / ".agent-relay"
            port = GW + 41
            procs.append(subprocess.Popen([RELAY, "serve", "--port", str(port)], env=consumers["desk"][1],
                                          stdout=open(tmp / "serve.log", "w"), stderr=subprocess.STDOUT))
            wait_for(lambda: (app / "local.json").exists())
            device = {"local_key": json.loads((app / "local.json").read_text())["local_key"], "port": port}
            wait_for(lambda: call("GET", "/v1/whoami", headers={"Authorization": "Bearer " + device["local_key"]},
                                  port=port)[0] == 200)
        else:
            device = json.loads((consumers["desk"][0] / ".agent-relay" / "relay.json").read_text())
        before = len(seen)
        codex_sub = {"session-id": "x", "thread-id": "x-sub", "originator": "codex_exec", "User-Agent": "codex_exec/0.164.0 (test)"}
        claude_sub = {"X-Claude-Code-Session-Id": "x", "X-Claude-Code-Agent-Id": "x-sub", "anthropic-version": "2023-06-01",
                      "User-Agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli"}
        codex_body = {"model": "claude-haiku-5-5", "stream": True, "input": [{"role": "developer", "content": "x"}]}
        claude_body = {"model": "gpt-6.1-sol", "stream": True, "max_tokens": 64, "system": "x",
                       "messages": [{"role": "user", "content": "hi"}]}
        check("a Codex sub-agent cannot ask for a Claude model", signed(device, "/v1/responses", codex_body, codex_sub) == 400)
        check("a Claude Code sub-agent cannot ask for an OpenAI model",
              signed(device, "/anthropic/v1/messages?beta=true", claude_body, claude_sub) == 400)
        check("a Codex client cannot use the Claude route, nor the other way round",
              signed(device, "/anthropic/v1/messages?beta=true", {**claude_body, "model": "claude-haiku-5-5"}, codex_sub) == 403
              and signed(device, "/v1/responses", {**codex_body, "model": "gpt-6.1-sol"}, claude_sub) == 403)
        check("none of those reached a provider", len(json.loads(call("GET", "/", port=UP)[1])) == before)
        log = (tmp / "gateway.log").read_text()
        check("no login in the gateway log", not any(login in log for login in owner))
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{sum(results)}/{len(results)} checks passed")
    sys.exit(0 if all(results) else 1)


if __name__ == "__main__":
    if sys.argv[1:2] == ["provider"]:
        ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), Provider).serve_forever()
    main()
