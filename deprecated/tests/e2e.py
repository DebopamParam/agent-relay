"""End-to-end check: real Codex and Claude Code CLIs -> gateway -> donor -> fake providers.

Runs every role as a separate process on loopback with throwaway homes, then
asserts the behaviour the demo depends on. Exit code 0 means every check passed.

    python3 tests/e2e.py
    python3 tests/e2e.py --client rust     # or RELAY_CLIENT=rust: the `relay` app in place of
                                           # donor.py and consumer.py, over the v2 socket
"""
from __future__ import annotations

import hashlib
import hmac
import http.client
import base64
import json
import os
import shutil
import subprocess
import sys
import secrets
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# RELAY_GATEWAY_BIN=<path to relay-gateway> runs the Rust gateway in place of server.py.
GATEWAY = ([os.environ["RELAY_GATEWAY_BIN"]] if os.environ.get("RELAY_GATEWAY_BIN")
           else [sys.executable, str(ROOT / "gateway/server.py")])
# --client rust (or RELAY_CLIENT=rust) runs the `relay` binary (RELAY_BIN, default
# target/release/relay) for the donors and consumers: devices join with invites and talk to
# the gateway over the v2 WebSocket. The pool checks then mix v1 and v2 donors.
CLIENT = sys.argv[sys.argv.index("--client") + 1] if "--client" in sys.argv else os.environ.get("RELAY_CLIENT", "python")
RUST = CLIENT == "rust"
RELAY = os.environ.get("RELAY_BIN") or str(ROOT / "target/release/relay")
DONOR_CMD = [RELAY, "share"] if RUST else [sys.executable, str(ROOT / "donor/donor.py")]
CONSUMER_CMD = [RELAY] if RUST else [sys.executable, str(ROOT / "consumer/consumer.py")]
SETTINGS = "local.json" if RUST else "relay.json"  # where the local proxy key is kept
# Below the ports the system hands out by itself (32768 and up on Linux, 16000 and up in gVisor),
# so a client connection made during the test cannot take one first.
GW, UP = 14787, 14900
PANEL = GW + 50  # the owner page of the pool's Good donor
DIRECT = GW + 41  # rust mode: the `relay serve` the direct checks go through
ADMIN = "test-admin-token-0123456789"
DONOR_ACCESS = "donor-access-token-abcdefghijklmnop"
DONOR_CLAUDE = "sk-ant-oat-donor-claude-login-0123456789"
CODEX_CLIENT = {"originator": "codex_exec", "User-Agent": "codex_exec/0.164.0 (test)"}
CLAUDE_CLIENT = {"User-Agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli"}
# Room for every real-CLI turn the test sends (each one costs the stand-in login a point) before the share checks.
SHARES = {"codex": {"5h": 20, "week": 50}, "claude": {"5h": 20, "week": 50}}
results = []


def check(name, ok, detail=""):
    ok = bool(ok)
    results.append(ok)
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail and not ok else ""), flush=True)


def call(method, path, body=None, headers=None, port=GW):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    raw = json.dumps(body).encode() if isinstance(body, dict) else body
    h = {"Content-Type": "application/json", **(headers or {})}
    conn.request(method, path, body=raw, headers=h)
    resp = conn.getresponse()
    data = resp.read()
    conn.close()
    return resp.status, data, resp


def wait_for(fn, seconds=15):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if fn():
                return True
        except OSError:
            pass
        time.sleep(0.2)
    return False


def signature(device, method, path, body, stamp=None, nonce=None):
    """The headers consumer/consumer.py's proxy adds, made the same way."""
    stamp, nonce = str(stamp or int(time.time())), nonce or secrets.token_hex(16)
    base = "\n".join((method, path, stamp, nonce, hashlib.sha256(body).hexdigest())).encode()
    return {"X-Relay-Device": device["device_id"], "X-Relay-Time": stamp, "X-Relay-Nonce": nonce,
            "X-Relay-Signature": hmac.new(device["secret"].encode(), base, hashlib.sha256).hexdigest()}


def signed(device, path, body, headers=None, **sig):
    raw = json.dumps(body).encode() if isinstance(body, dict) else body
    if "local_key" in device:  # a v2 device: through its local proxy, which holds the device key
        return call("POST", path, raw, {**(headers or {}), "Authorization": "Bearer " + device["local_key"]},
                    port=device["port"])
    return call("POST", path, raw, {**(headers or {}), **signature(device, "POST", path, raw, **sig)})


def invite(body, admin, port=GW):
    """An invite for one v2 device: (status, the invite with its link)."""
    status, raw, _ = call("POST", "/api/invites", body, admin, port=port)
    return status, json.loads(raw) if raw else {}


def relay_join(link, env, home):
    """`relay join` into the app home `home`."""
    return subprocess.run([RELAY, "join", link], env={**env, "RELAY_APP_HOME": str(home)},
                          capture_output=True, text=True, timeout=30)


def relay_device(home, port, env, procs, log):
    """A long-running `relay serve` for a joined v2 device; returns the device as the direct
    checks use it (its id, local key and proxy port)."""
    procs.append(subprocess.Popen([RELAY, "serve", "--port", str(port)], env={**env, "RELAY_APP_HOME": str(home)},
                                  stdout=open(log, "w"), stderr=subprocess.STDOUT))
    wait_for(lambda: (Path(home) / "local.json").exists())
    key = json.loads((Path(home) / "local.json").read_text())["local_key"]
    wait_for(lambda: call("GET", "/v1/whoami", headers={"Authorization": "Bearer " + key}, port=port)[0] == 200)
    device = json.loads((Path(home) / "device.json").read_text())
    return {"device_id": device["device_id"], "local_key": key, "port": port}


def responses(device, session, test=None, model="gpt-6.1-sol", **extra):
    body = {"model": model, "stream": True, "input": [{"role": "developer", "content": "be brief"}],
            "client_metadata": {"relay_test": test} if test else {}, **extra}
    return signed(device, "/v1/responses", body, {"session_id": session, **CODEX_CLIENT})


def messages(device, session, test=None, model="claude-opus-5-5", **extra):
    body = {"model": model, "stream": True, "max_tokens": 64, "system": "be brief",
            "messages": [{"role": "user", "content": "hi"}],
            "metadata": {"user_id": "relay_test:" + test} if test else {}, **extra}
    return signed(device, "/anthropic/v1/messages?beta=true", body,
                  {"X-Claude-Code-Session-Id": session, "anthropic-version": "2023-06-01",
                   "anthropic-beta": "claude-code-20250219", **CLAUDE_CLIENT})


def pool_checks(tmp, env, procs):
    """A second gateway with two donors: one whose login the provider rejects, and one with a
    single slot. The consumer must get its answer from the good donor, and a donor whose only
    slot is busy must stay online."""
    port = GW + 1
    procs.append(subprocess.Popen(GATEWAY, env={
        **env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(port), "RELAY_DATA": str(tmp / "data2"),
        # rust: Good, Bad, the v1 donor Old, and a person's sharing computer
        "RELAY_MAX_DONORS": "4" if RUST else "2"}, stdout=open(tmp / "gateway2.log", "w")))
    if not wait_for(lambda: call("GET", "/health", port=port)[0] == 200):
        check("second gateway starts", False)
        return
    admin = {"Cookie": call("POST", "/api/login", {"token": ADMIN}, port=port)[2].getheader("Set-Cookie").split(";")[0]}
    homes = {}
    for name, login, slots in (("Good", "good-donor-login-0123456789", "1"), ("Stale", "expired-donor-login-0123456789", "2")):
        home = homes[name] = tmp / f"pool-{name}"
        (home / ".codex").mkdir(parents=True)
        (home / ".codex" / "auth.json").write_text(json.dumps({"tokens": {"access_token": login}}))
        denv = {**env, "HOME": str(home), "CODEX_HOME": str(home / ".codex"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
                "AGENT_RELAY_DONOR_HOME": str(home / ".relay"), "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}",
                "RELAY_APP_HOME": str(home / ".relay")}
        panel = ["--panel-port", str(PANEL)] if name == "Good" else ["--no-panel"]
        shares = {"codex": {"5h": 50, "week": 50}}
        if RUST:
            out = relay_join(invite({"name": name, "shares": shares}, admin, port)[1]["link"], denv, home / ".relay")
            check(f"pool donor {name} joins with an invite", out.returncode == 0, out.stderr)
            procs.append(subprocess.Popen([RELAY, "share", "--slots", slots, *panel], env=denv,
                                          stdout=open(home / "donor.log", "w"), stderr=subprocess.STDOUT))
            continue
        body = json.loads(call("POST", "/api/donors", {"name": name, "shares": shares}, admin, port=port)[1])
        subprocess.run([sys.executable, str(ROOT / "donor/donor.py"), "enroll", "--gateway", f"http://127.0.0.1:{port}",
                        "--token", body["token"]], env=denv, check=True, stdout=subprocess.DEVNULL)
        procs.append(subprocess.Popen([sys.executable, str(ROOT / "donor/donor.py"), "--concurrency", slots, *panel],
                                      env=denv, stdout=open(home / "donor.log", "w")))

    def donors():
        return {d["name"]: d for d in json.loads(call("GET", "/api/state", headers=admin, port=port)[1])["donors"]}
    check("both pool donors come online", wait_for(lambda: all(d["state"] == "ready" for d in donors().values())
                                                   and len(donors()) == 2))
    check("donors report their slots", donors()["Good"]["slots"] == 1 and donors()["Stale"]["slots"] == 2, donors())

    status, body, _ = call("POST", "/api/consumers", {"name": "Pool"}, admin, port=port)
    status, body, _ = call("POST", "/v1/enroll", {"token": json.loads(body)["token"]}, port=port)
    device = json.loads(body)

    def ask(session, test=None):
        raw = json.dumps({"model": "gpt-6.1-sol", "stream": True, "input": [{"role": "developer", "content": "be brief"}],
                          "client_metadata": {"relay_test": test} if test else {}}).encode()
        return call("POST", "/v1/responses", raw, {"session_id": session, **CODEX_CLIENT,
                                                    **signature(device, "POST", "/v1/responses", raw)}, port=port)
    tried = len(json.loads(call("GET", "/", port=UP)[1]))
    answers = [ask(f"pool-{n}") for n in range(4)]
    stale_hits = [s for s in json.loads(call("GET", "/", port=UP)[1])[tried:] if "expired" in (s["authorization"] or "")]
    check("a rejected donor login fails over and the consumer gets a 200",
          stale_hits and all(a[0] == 200 and b"RELAY_OK" in a[1] for a in answers), [a[0] for a in answers])
    check("the rejected login shows as login_rejected", wait_for(
        lambda: donors()["Stale"]["providers"]["codex"]["state"] == "login_rejected"), donors()["Stale"])
    tried = len(json.loads(call("GET", "/", port=UP)[1]))
    more = [ask(f"pool-more-{n}")[0] for n in range(3)]
    check("a rejected login gets no more requests", more == [200] * 3 and not any(
        "expired" in (s["authorization"] or "") for s in json.loads(call("GET", "/", port=UP)[1])[tried:]))

    # The good donor has one slot. A second request of the same session waits for it, longer than
    # the gateway once waited before calling a donor that does not poll offline.
    out = {}
    first = threading.Thread(target=lambda: out.setdefault("slow", ask("pool-busy", "slow")))
    first.start()
    wait_for(lambda: donors()["Good"]["active_jobs"] == 1)
    second = threading.Thread(target=lambda: out.setdefault("next", ask("pool-busy")))
    second.start()
    states = set()
    while first.is_alive() or second.is_alive():
        states.add(donors()["Good"]["state"])
        time.sleep(1)
    first.join()
    second.join()
    events = json.loads(call("GET", "/api/state", headers=admin, port=port)[1])["recent"]
    check("a full donor is not marked offline and the waiting request is served",
          "offline" not in states and out["slow"][0] == 200 and out["next"][0] == 200
          and not any(e.get("reason") == "No donor capacity" for e in events), (states, out.get("next", [0])[0]))

    (homes["Stale"] / ".codex" / "auth.json").write_text(json.dumps({"tokens": {"access_token": "renewed-donor-login-0123"}}))
    check("a rejected donor comes back once its login changes",
          wait_for(lambda: donors()["Stale"]["providers"]["codex"]["state"] == "ok", 30), donors()["Stale"])
    log = (tmp / "gateway2.log").read_text()
    check("the pool gateway log has no logins", "donor-login" not in log and '"failover"' in log)
    owner_checks(homes["Good"], donors, ask)
    if RUST:
        mixed_checks(tmp, env, procs, port, admin, ask, donors)


def mixed_checks(tmp, env, procs, port, admin, ask, donors):
    """A v1 donor (donor.py) joins the pool of v2 donors. With the v2 donors paused, a v1
    consumer and a v2 consumer both get their answers from it: one pool, both protocols."""
    for d in donors().values():
        call("POST", f"/api/donors/{d['id']}/pause", {}, admin, port=port)
    body = json.loads(call("POST", "/api/donors", {"name": "Old", "shares": {"codex": {"5h": 50, "week": 50}}},
                           admin, port=port)[1])
    home = tmp / "pool-Old"
    (home / ".codex").mkdir(parents=True)
    (home / ".codex" / "auth.json").write_text(json.dumps({"tokens": {"access_token": "old-v1-donor-login-0123456789"}}))
    denv = {**env, "HOME": str(home), "CODEX_HOME": str(home / ".codex"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
            "AGENT_RELAY_DONOR_HOME": str(home / ".relay"), "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}"}
    subprocess.run([sys.executable, str(ROOT / "donor/donor.py"), "enroll", "--gateway", f"http://127.0.0.1:{port}",
                    "--token", body["token"]], env=denv, check=True, stdout=subprocess.DEVNULL)
    procs.append(subprocess.Popen([sys.executable, str(ROOT / "donor/donor.py"), "--no-panel"], env=denv,
                                  stdout=open(home / "donor.log", "w")))
    check("a v1 donor joins the pool of v2 donors", wait_for(lambda: donors().get("Old", {}).get("state") == "ready"),
          donors().get("Old"))
    app = tmp / "mixed-app"
    out = relay_join(invite({"name": "Mixed", "uses": True}, admin, port)[1]["link"], {**env, "HOME": str(tmp)}, app)
    device = relay_device(app, GW + 42, {**env, "HOME": str(tmp)}, procs, tmp / "mixed.log") if out.returncode == 0 else None
    tried = len(json.loads(call("GET", "/", port=UP)[1]))
    v1 = ask("mixed-v1")
    v2 = responses(device, "mixed-v2") if device else (0, b"", None)
    hits = json.loads(call("GET", "/", port=UP)[1])[tried:]
    check("a v1 and a v2 consumer are both served by the v1 donor", v1[0] == 200 and v2[0] == 200
          and len(hits) >= 2 and all("old-v1-donor" in (h["authorization"] or "") for h in hits),
          (v1[0], v2[0], [h["authorization"] for h in hits]))
    person_checks(tmp, env, procs, port, admin, donors)


def person_checks(tmp, env, procs, port, admin, donors):
    """The admin adds a person with two computers, one that shares and one that uses, each
    with its own invite. The invite page shows the invite until it is used. The person's
    requests are served by someone else's donor, never by their own computer."""
    homes = {}
    links = {}
    for name, body in (("Riya desk", {"shares": {"codex": {"5h": 50, "week": 50}}}),
                       ("Riya laptop", {"uses": True})):
        status, made = invite({"person": "Riya", "name": name, **body}, admin, port)
        links[name] = made.get("link", "")
        homes[name] = tmp / ("person-" + name.split()[1])
    token = links["Riya laptop"].split("#", 1)[-1]
    status, page, _ = call("GET", "/join", port=port)
    check("the invite page is served without a login", status == 200 and b"Open in Agent Relay" in page, status)
    status, raw, _ = call("POST", "/v2/invite", {"invite": token}, port=port)
    info = json.loads(raw or b"{}")
    check("the invite page learns who the invite is for", status == 200 and info.get("state") == "ok"
          and info.get("person") == "Riya" and info.get("uses") is True and "token" not in info, info)
    home = homes["Riya desk"]
    (home / ".codex").mkdir(parents=True)
    (home / ".codex" / "auth.json").write_text(json.dumps({"tokens": {"access_token": "riya-own-login-0123456789"}}))
    denv = {**env, "HOME": str(home), "CODEX_HOME": str(home / ".codex"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
            "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "RELAY_APP_HOME": str(home / ".relay")}
    out = relay_join(links["Riya desk"], denv, home / ".relay")
    check("the person's sharing computer joins", out.returncode == 0, out.stderr)
    procs.append(subprocess.Popen([RELAY, "share", "--no-panel"], env=denv,
                                  stdout=open(home / "donor.log", "w"), stderr=subprocess.STDOUT))
    check("it comes online as a donor", wait_for(lambda: donors().get("Riya desk", {}).get("state") == "ready"),
          donors().get("Riya desk"))
    lenv = {**env, "HOME": str(tmp)}
    out = relay_join(links["Riya laptop"], lenv, homes["Riya laptop"])
    check("the person's other computer joins", out.returncode == 0, out.stderr)
    status, raw, _ = call("POST", "/v2/invite", {"invite": token}, port=port)
    check("a used invite shows as used on the invite page", json.loads(raw or b"{}").get("state") == "used", raw)
    device = relay_device(homes["Riya laptop"], GW + 43, lenv, procs, tmp / "riya.log") if out.returncode == 0 else None
    tried = len(json.loads(call("GET", "/", port=UP)[1]))
    answers = [responses(device, f"riya-{n}")[0] if device else 0 for n in range(4)]
    hits = json.loads(call("GET", "/", port=UP)[1])[tried:]
    # The person's own donor is online and shares Codex, so only the routing rule keeps it out.
    check("the person's requests are served by another donor, never their own",
          donors().get("Riya desk", {}).get("state") == "ready"
          and answers == [200] * 4 and hits and not any("riya-own" in (h["authorization"] or "") for h in hits),
          (answers, [h["authorization"] for h in hits]))
    laptop_id = json.loads((homes["Riya laptop"] / "device.json").read_text())["device_id"] if device else ""

    def usage():
        state = json.loads(call("GET", "/api/state", headers=admin, port=port)[1])
        riya = [d for d in state["v2"]["devices"] if d["person"] == "Riya"]
        laptop = next((d for d in riya if d["id"] == laptop_id), {})
        return state, riya, state["v2"]["usage"].get(laptop.get("consumer_id") or "", {}).get("hour", {})
    # Counted when each request ends, just after its last byte reached the consumer.
    wait_for(lambda: usage()[2].get("requests", 0) >= 4, 5)
    state, riya, used = usage()
    check("the People view has both computers and the person's usage", len(riya) == 2
          and used.get("requests", 0) >= 4 and used.get("output_tokens", 0) > 0, (riya, used))
    seen = [m["model"] for m in state["v2"]["models"].get("codex", [])]
    check("the models seen are listed per agent", "gpt-6.1-sol" in seen, seen)


def owner_checks(home, donors, ask):
    """The owner of the "Good" donor uses the page on the device: pause, lower a limit, try to
    raise it past the admin's share, resume."""
    owner_file = home / ".relay" / "owner.json"
    key = {"X-Owner-Key": json.loads(owner_file.read_text())["key"]}

    def page(method, path, body=None, headers=None):
        return call(method, path, body, {**key, **(headers or {})}, port=PANEL)
    check("the owner page is served on the device", call("GET", "/", port=PANEL)[0] == 200
          and owner_file.stat().st_mode & 0o777 == 0o600)
    check("the owner page API needs the key from the page's link", call("GET", "/api/state", port=PANEL)[0] == 401
          and call("POST", "/api/owner", {"paused": ["codex"]}, port=PANEL)[0] == 401)
    check("the owner page refuses other host names", page("GET", "/api/state", headers={"Host": f"evil.test:{PANEL}"})[0] == 403)

    def codex():
        return donors()["Good"]["providers"]["codex"]
    status, body, _ = page("POST", "/api/owner", {"paused": ["codex"]})
    check("pausing on the device reaches the gateway at once", status == 200 and wait_for(
        lambda: donors()["Good"]["state"] == "paused" and donors()["Good"]["paused_by"] == "owner", 3), donors()["Good"])
    tried = len(json.loads(call("GET", "/", port=UP)[1]))
    answer = ask("owner-paused")
    hits = json.loads(call("GET", "/", port=UP)[1])[tried:]
    check("a paused donor gets no requests and another serves them", answer[0] == 200
          and hits and not any("good-donor" in (s["authorization"] or "") for s in hits), answer[0])

    page("POST", "/api/owner", {"paused": [], "shares": {"codex": {"5h": 5}}})
    # The pool has used more than 5% of this window already, so the lower limit takes the donor out.
    check("the owner's lower limit becomes the donor's share", wait_for(
        lambda: codex()["donation"]["5h"]["share"] == 5 and codex()["donation"]["5h"]["admin_share"] == 50
        and codex()["state"] == "exhausted", 3), codex())
    page("POST", "/api/owner", {"paused": [], "shares": {"codex": {"5h": 90, "week": 100}}})
    check("the owner cannot raise a share past the admin's", wait_for(
        lambda: codex()["donation"]["5h"]["owner_share"] == 90 and codex()["donation"]["5h"]["share"] == 50
        and codex()["donation"]["week"]["share"] == 50 and codex()["state"] == "ok", 3), codex())
    state = json.loads(page("GET", "/api/state")[1])
    check("the owner page shows the gateway's view and recent requests", state["view"] is not None
          and state["view"]["providers"]["codex"]["donation"]["5h"]["admin_share"] == 50
          and any(h["provider"] == "codex" and h["status"] == 200 for h in state["history"]), state.get("history"))


def app_server_turn(env, client_name, cwd):
    """One turn of `codex app-server`, driven the way apps such as T3 Code drive it. Returns the agent's text."""
    proc = subprocess.Popen(["codex", "app-server", "-c", 'sandbox_mode="danger-full-access"'], env=env, cwd=cwd,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    timer = threading.Timer(90, proc.kill)
    timer.start()
    try:
        def send(message):
            proc.stdin.write(json.dumps(message) + "\n")
            proc.stdin.flush()

        def until(test):
            for line in proc.stdout:
                message = json.loads(line)
                if test(message):
                    return message
            return {}
        send({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": client_name, "version": "1"}}})
        until(lambda m: m.get("id") == 1)
        send({"method": "initialized"})
        send({"id": 2, "method": "thread/start", "params": {"cwd": str(cwd)}})
        thread = until(lambda m: m.get("id") == 2).get("result", {}).get("thread", {}).get("id")
        send({"id": 3, "method": "turn/start", "params": {"threadId": thread, "input": [{"type": "text", "text": "Say hello"}]}})
        done = until(lambda m: m.get("method") in ("turn/completed", "error"))
        return json.dumps(done)
    finally:
        timer.cancel()
        proc.kill()


def serve_checks(tmp, cenv, consumer_home, device, procs):
    """consumer.py serve: a fixed proxy that apps which start the CLI themselves point at."""
    port = GW + 40
    serve = subprocess.Popen(CONSUMER_CMD + ["serve", "--port", str(port)],
                             env=cenv, stdout=open(tmp / "serve.log", "w"), stderr=subprocess.STDOUT)
    procs.append(serve)
    settings = consumer_home / ".agent-relay" / SETTINGS
    up = wait_for(lambda: call("GET", "/v1/whoami", port=port)[0] in (401, 200))
    key = json.loads(settings.read_text()).get("local_key", "")
    check("serve keeps its local key in the private settings file", up and key.startswith("relay-local-")
          and settings.stat().st_mode & 0o077 == 0)
    check("serve refuses a wrong local key", call("POST", "/anthropic/v1/messages", {}, {"x-api-key": "wrong"}, port=port)[0] == 401)
    profile = (consumer_home / ".agent-relay" / "codex-serve" / "config.toml").read_text()
    check("serve points a Codex home at its port", f'base_url = "http://127.0.0.1:{port}/v1"' in profile)
    app_env = {k: v for k, v in cenv.items() if k not in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY")}
    if shutil.which("claude"):
        out = subprocess.run(["claude", "-p", "Say hello"], env={
            **app_env, "CLAUDE_CONFIG_DIR": str(consumer_home / ".agent-relay" / "claude"),
            "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}/anthropic", "ANTHROPIC_AUTH_TOKEN": key,
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "CLAUDE_CODE_ENTRYPOINT": "sdk-ts"},
            capture_output=True, text=True, timeout=120, cwd=tmp, stdin=subprocess.DEVNULL)
        check("Claude Code started by an app answers through serve", "RELAY_OK" in out.stdout, out.stdout[-600:] + out.stderr[-600:])
    else:
        check("Claude Code started by an app answers through serve", False, "claude not installed")
    if shutil.which("codex"):
        codex_env = {**app_env, "CODEX_HOME": str(consumer_home / ".agent-relay" / "codex-serve"), "AGENT_RELAY_KEY": key}
        answer = app_server_turn(codex_env, "T3 Code", tmp)
        check("Codex app-server named in RELAY_CODEX_CLIENTS answers through serve",
              "turn/completed" in answer and "RELAY_OK" in answer, answer[-600:])
    else:
        check("Codex app-server named in RELAY_CODEX_CLIENTS answers through serve", False, "codex not installed")
    other = {"originator": "Other App", "User-Agent": "Other App/0.170.0"}
    check("a Codex app not named in RELAY_CODEX_CLIENTS is refused",
          signed(device, "/v1/responses", {"model": "gpt-6.1-sol", "stream": True, "input": []}, other)[0] == 403)
    serve.terminate()
    serve.wait(10)
    serve = subprocess.Popen(CONSUMER_CMD + ["serve", "--port", str(port)],
                             env=cenv, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    procs.append(serve)
    wait_for(lambda: call("GET", "/v1/whoami", port=port)[0] in (401, 200))
    check("serve keeps the same key after a restart", json.loads(settings.read_text())["local_key"] == key)
    serve.terminate()


def main():
    tmp = Path(tempfile.mkdtemp(prefix="relay-e2e-"))
    procs = []
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    try:
        donor_home = tmp / "donor"
        (donor_home / ".codex").mkdir(parents=True)
        (donor_home / ".codex" / "auth.json").write_text(json.dumps(
            {"tokens": {"access_token": DONOR_ACCESS, "account_id": "acct-donor", "refresh_token": "refresh-secret-xyz"}}))
        (donor_home / ".claude").mkdir()
        (donor_home / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
            "accessToken": DONOR_CLAUDE, "refreshToken": "sk-ant-ort-refresh-secret",
            "expiresAt": int(time.time() + 3600) * 1000}}))
        consumer_home = tmp / "consumer"
        (consumer_home / ".codex").mkdir(parents=True)
        (consumer_home / ".claude").mkdir()
        own = [consumer_home / ".codex" / "auth.json", consumer_home / ".claude" / ".credentials.json"]
        own[0].write_text(json.dumps({"tokens": {"access_token": "consumer-own-personal-login"}}))
        own[1].write_text(json.dumps({"claudeAiOauth": {"accessToken": "consumer-own-claude-login"}}))

        def own_digest():
            return [hashlib.sha256(f.read_bytes()).hexdigest() for f in own]
        own_before = own_digest()

        procs.append(subprocess.Popen([sys.executable, str(ROOT / "tests/fake_upstream.py"), str(UP)], env=env))
        procs.append(subprocess.Popen(GATEWAY, env={
            **env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW), "RELAY_DATA": str(tmp / "data"),
            # Caps are off by default; set here so the checks below see them work.
            "RELAY_MAX_EFFORT": "high", "RELAY_MAX_OUTPUT_TOKENS": "64000",
            "RELAY_MAX_DONORS": "1",
            "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}", "RELAY_CODEX_CLIENTS": "T3 Code"},
            stdout=open(tmp / "gateway.log", "w")))
        check("gateway starts", wait_for(lambda: call("GET", "/health")[0] == 200))

        status, _, resp = call("POST", "/api/login", {"token": ADMIN})
        cookie = resp.getheader("Set-Cookie").split(";")[0]
        admin = {"Cookie": cookie}
        check("admin login", status == 204)
        conn = http.client.HTTPConnection("127.0.0.1", GW, timeout=10)
        conn.request("GET", "/api/events", headers=admin)
        resp = conn.getresponse()
        check("dashboard events stream chunked", resp.getheader("Transfer-Encoding") == "chunked"
              and resp.readline().startswith(b"event: hello"))
        conn.close()
        check("api refuses without cookie", call("GET", "/api/state")[0] == 401)
        _, _, resp = call("POST", "/api/login", {"token": ADMIN})
        other = {"Cookie": resp.getheader("Set-Cookie").split(";")[0]}
        ok_before = call("GET", "/api/state", headers=other)[0] == 200
        call("POST", "/api/logout", {}, other)
        check("logging out ends that session, not others", ok_before
              and call("GET", "/api/state", headers=other)[0] == 401
              and call("GET", "/api/state", headers=admin)[0] == 200)
        away = {"X-Forwarded-For": "198.51.100.7"}  # as Caddy would send it for a remote client
        codes = [call("POST", "/api/login", {"token": "wrong-token-0123456789"}, away)[0] for _ in range(11)]
        check("ten wrong admin tokens block that address, and only that one",
              codes[:10] == [401] * 10 and codes[10] == 429
              and call("POST", "/api/login", {"token": ADMIN}, away)[0] == 429
              and call("POST", "/api/login", {"token": ADMIN})[0] == 204)
        check("dashboard redirects to login", call("GET", "/")[0] == 302)
        check("scripts download without login",
              all(call("GET", f"/get/{n}.py")[1] == (ROOT / n / f"{n}.py").read_bytes() for n in ("donor", "consumer")))
        check("only the two scripts download", call("GET", "/get/server.py")[0] in (302, 404))
        check("forms without JSON are refused",
              call("POST", "/api/consumers", b"name=x", {**admin, "Content-Type": "application/x-www-form-urlencoded"})[0] == 415)

        def bad(shares):
            return call("POST", "/api/donors", {"name": "X", "shares": shares}, admin)[0] == 400
        check("share outside 1-100% refused", bad({"codex": {"5h": 0, "week": 10}})
              and bad({"claude": {"5h": 20, "week": 150}}))
        check("donor needs a known provider", bad({}) and bad({"gemini": {"5h": 10, "week": 10}}))
        denv = {**env, "HOME": str(donor_home), "CODEX_HOME": str(donor_home / ".codex"),
                "CLAUDE_CONFIG_DIR": str(donor_home / ".claude"),
                "AGENT_RELAY_DONOR_HOME": str(donor_home / ".relay"),
                "RELAY_APP_HOME": str(donor_home / ".relay"),
                "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}",
                "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}"}
        if RUST:
            # A v2 device joins with a one-time invite; its donor exists once it has joined.
            status, donor = invite({"name": "Studio MacBook", "shares": SHARES}, admin)
            check("donor invite created", status == 201 and donor["token"].startswith("inv_")
                  and donor["link"].endswith("/join#" + donor["token"]))
            out = relay_join(donor["link"], denv, donor_home / ".relay")
            check("donor device joins with the invite", out.returncode == 0, out.stderr)
            key_file = donor_home / ".relay" / "device.key"
            check("the device key is private", key_file.stat().st_mode & 0o777 == 0o600)
            donor["donor"] = {"id": json.loads(call("GET", "/api/state", headers=admin)[1])["donors"][0]["id"]}
            secrets_out = [key_file.read_text().strip()]
        else:
            status, body, _ = call("POST", "/api/donors", {"name": "Studio MacBook", "shares": SHARES}, admin)
            donor = json.loads(body)
            check("donor created", status == 201 and donor["token"].startswith("dnr_"))
            secrets_out = []
        status, body, _ = call("POST", "/api/donors", {"name": "Second", "shares": SHARES}, admin)
        check("second donor blocked by pool limit", status == 409 and json.loads(body)["error"] == "pool_limit")
        if RUST:
            status, extra = invite({"name": "Second", "shares": SHARES}, admin)
            out = relay_join(extra["link"], denv, tmp / "second-donor")
            check("a sharing invite cannot join a full pool", out.returncode != 0 and "as many sharing devices" in out.stderr,
                  out.stderr)
            status, consumer = invite({"name": "Desk PC", "uses": True}, admin)
        else:
            status, body, _ = call("POST", "/api/consumers", {"name": "Desk PC"}, admin)
            consumer = json.loads(body)
        check("consumer created", status == 201)

        if not RUST:
            subprocess.run([sys.executable, str(ROOT / "donor/donor.py"), "enroll", "--gateway",
                            f"http://127.0.0.1:{GW}", "--token", donor["token"]], env=denv, check=True,
                           stdout=subprocess.DEVNULL)
        donor_proc = subprocess.Popen(DONOR_CMD + (["--no-panel"] if RUST else []), env=denv,
                                      stdout=open(tmp / "donor.log", "w"), stderr=subprocess.STDOUT)
        procs.append(donor_proc)

        def donor_now():
            return json.loads(call("GET", "/api/state", headers=admin)[1])["donors"][0]

        def donor_state(provider=None):
            d = donor_now()
            return d["providers"][provider]["state"] if provider else d["state"]
        check("donor comes online", wait_for(lambda: donor_state() == "ready"))
        check("donor reports both logins", donor_now()["logins"] == ["claude", "codex"], donor_now()["logins"])

        cenv = {**env, "HOME": str(consumer_home), "OPENAI_API_KEY": "sk-personal-should-not-leak",
                "ANTHROPIC_API_KEY": "sk-ant-personal-should-not-leak",
                "RELAY_APP_HOME": str(consumer_home / ".agent-relay")}
        for k in ("CLAUDE_CONFIG_DIR", "CODEX_HOME", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_OAUTH_TOKEN"):
            cenv.pop(k, None)
        plain = {"model": "gpt-6.1-sol", "stream": True, "input": []}
        if RUST:
            out = relay_join(consumer["link"], cenv, consumer_home / ".agent-relay")
            check("consumer profile created", out.returncode == 0, out.stderr)
            saved = json.loads((consumer_home / ".agent-relay" / "device.json").read_text())
            check("joining trades the invite for a device key", "token" not in saved and "inv_" not in json.dumps(saved)
                  and saved["device_id"].startswith("app_"))
            out = relay_join(consumer["link"], cenv, tmp / "second-device")
            check("an invite works on one device only", out.returncode != 0 and "already used" in out.stderr, out.stderr)
            check("the invite cannot send requests", call("POST", "/v1/responses", plain,
                  {"Authorization": "Bearer " + consumer["token"], **CODEX_CLIENT})[0] == 401)
            device = relay_device(consumer_home / ".agent-relay", DIRECT, cenv, procs, tmp / "direct.log")
            secrets_out.append((consumer_home / ".agent-relay" / "device.key").read_text().strip())
            device["secret"] = secrets_out[-1]
            check("the local proxy refuses a wrong local key",
                  call("POST", "/v1/responses", plain, {"Authorization": "Bearer relay-local-wrong", **CODEX_CLIENT},
                       port=DIRECT)[0] == 401)
            # A device the gateway does not know, and one whose key is not the enrolled one.
            for label, change in (("an unknown device is refused", {"device_id": "app_000000"}),
                                  ("a wrong device key is refused", {})):
                forged = tmp / ("forged-" + str(len(change)))
                shutil.copytree(consumer_home / ".agent-relay", forged)
                (forged / "device.json").write_text(json.dumps({**saved, **change}))
                if not change:
                    (forged / "device.key").write_text(base64.b64encode(os.urandom(32)).decode() + "\n")
                out = subprocess.run([RELAY, "status", "--json"], env={**cenv, "RELAY_APP_HOME": str(forged)},
                                     capture_output=True, text=True, timeout=30)
                check(label, out.returncode == 2 and json.loads(out.stdout)["refused"], out.stdout[-300:])
        else:
            out = subprocess.run([sys.executable, str(ROOT / "consumer/consumer.py"), "setup", "--gateway",
                                  f"http://127.0.0.1:{GW}", "--token", consumer["token"]], env=cenv,
                                 capture_output=True, text=True)
            check("consumer profile created", out.returncode == 0, out.stderr)
            device = json.loads((consumer_home / ".agent-relay" / "relay.json").read_text())
            check("setup trades the key for a device secret", "token" not in device and device["device_id"].startswith("dev_"))
            out = subprocess.run([sys.executable, str(ROOT / "consumer/consumer.py"), "setup", "--gateway",
                                  f"http://127.0.0.1:{GW}", "--token", consumer["token"]],
                                 env={**cenv, "AGENT_RELAY_HOME": str(tmp / "second-device")}, capture_output=True, text=True)
            check("setup key works on one device only", out.returncode != 0 and "already used" in out.stderr, out.stderr)
            check("the setup key cannot send requests", call("POST", "/v1/responses", plain,
                  {"Authorization": "Bearer " + consumer["token"], **CODEX_CLIENT})[0] == 401)
            wrong = {**device, "secret": "not-the-device-secret"}
            check("a wrong device secret is refused", responses(wrong, "s")[0] == 401)
            check("an unknown device is refused", responses({**device, "device_id": "dev_000000"}, "s")[0] == 401)
            check("an old signature is refused",
                  signed(device, "/v1/responses", plain, CODEX_CLIENT, stamp=int(time.time()) - 900)[0] == 401)
            raw = json.dumps({**plain, "input": [{"role": "developer", "content": "x"}]}).encode()
            sig = signature(device, "POST", "/v1/responses", raw)
            first_try = call("POST", "/v1/responses", raw, {**sig, "session_id": "replay", **CODEX_CLIENT})[0]
            check("a replayed request is refused", first_try == 200
                  and call("POST", "/v1/responses", raw, {**sig, "session_id": "replay", **CODEX_CLIENT})[0] == 401)
            swapped = json.dumps({**plain, "model": "gpt-6.1-other"}).encode()
            check("a changed body breaks the signature",
                  call("POST", "/v1/responses", swapped, {**signature(device, "POST", "/v1/responses", raw), **CODEX_CLIENT})[0] == 401)

        if shutil.which("codex"):
            out = subprocess.run(CONSUMER_CMD + ["run", "exec", "--skip-git-repo-check", "--ephemeral", "Say hello"],
                                 env=cenv, capture_output=True, text=True, timeout=120, cwd=tmp,
                                 stdin=subprocess.DEVNULL)
            check("real Codex CLI answers through the relay", "RELAY_OK" in out.stdout, out.stdout[-600:] + out.stderr[-1500:])
        else:
            check("real Codex CLI answers through the relay", False, "codex not installed")
        if shutil.which("claude"):
            out = subprocess.run(CONSUMER_CMD + ["claude", "-p", "Say hello"],
                                 env=cenv, capture_output=True, text=True, timeout=120, cwd=tmp,
                                 stdin=subprocess.DEVNULL)
            check("real Claude Code CLI answers through the relay", "RELAY_OK" in out.stdout,
                  out.stdout[-600:] + out.stderr[-1500:])
        else:
            check("real Claude Code CLI answers through the relay", False, "claude not installed")

        serve_checks(tmp, cenv, consumer_home, device, procs)

        seen = json.loads(call("GET", "/", port=UP)[1])
        codex_seen = [s for s in seen if s["path"] == "/responses"]
        claude_seen = [s for s in seen if s["path"].startswith("/v1/messages")]
        check("Codex provider saw the donor login", bool(codex_seen)
              and all(s["authorization"] == "Bearer " + DONOR_ACCESS and s["account"] == "acct-donor" for s in codex_seen))
        check("Claude provider saw the donor login", bool(claude_seen)
              and all(s["authorization"] == "Bearer " + DONOR_CLAUDE for s in claude_seen))
        check("Claude requests carry the OAuth beta", bool(claude_seen)
              and all("oauth-2025-04-20" in (s["beta"] or "") for s in claude_seen))
        check("Claude path and query preserved", bool(claude_seen) and all(s["path"] == "/v1/messages?beta=true" for s in claude_seen),
              [s["path"] for s in claude_seen])
        leaked = [s for s in seen if "csm_" in s["all_headers"] or "personal" in s["all_headers"]
                  or "relay-local-" in s["all_headers"] or device["secret"] in s["all_headers"]]
        check("relay keys, device secret and personal keys never reach the provider", not leaked)
        check("relay signatures stay at the gateway", not any("x-relay-" in s["all_headers"].lower() for s in seen))
        check("consumer's own ~/.codex and ~/.claude untouched", own_digest() == own_before)
        check("relay profiles are separate", (consumer_home / ".agent-relay" / "codex" / "config.toml").exists()
              and (consumer_home / ".agent-relay" / "claude" / ".claude.json").exists()
              and not (consumer_home / ".codex" / "config.toml").exists())

        key = device
        first = responses(key, "session-A")
        second = responses(key, "session-A")
        check("streamed answer reaches consumer", first[0] == 200 and b"RELAY_OK" in first[1])
        def a_routes():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            sess = [s for s in state["sessions"] if s["turns"] >= 2]
            return [e["route"] for e in reversed(state["recent"])
                    if sess and e["session"] == sess[0]["key"] and e["phase"] == "done"]
        # The gateway logs a turn as done just after its stream ends, so wait for it.
        wait_for(lambda: len(a_routes()) >= 2, 5)
        a_routes = a_routes()
        state = json.loads(call("GET", "/api/state", headers=admin)[1])
        routes = [e for e in state["recent"] if e["phase"] == "done"]
        check("session is pinned across turns", second[0] == 200 and a_routes[:2] == ["new", "pinned"], (second[0], a_routes))
        check("cached tokens are counted", state["totals"]["cached_tokens"] >= 2048)
        check("Codex quota comes from provider headers",
              state["donors"][0]["providers"]["codex"]["quota"]["secondary_pct"] == 37.0)
        check("recent activity recorded", len(routes) >= 2)

        before = len(json.loads(call("GET", "/", port=UP)[1]))
        status, body, _ = responses(key, "cross-1", model="claude-opus-5-5")
        check("Codex route refuses Claude models", status == 400 and b"OpenAI models" in body, body[:200])
        status, body, _ = messages(key, "cross-2", model="gpt-6.1-sol")
        check("Claude Code route refuses OpenAI models", status == 400 and b"Claude models" in body, body[:200])
        check("Codex route refuses a request with no model", responses(key, "cross-3", model=None)[0] == 400)
        two_models = b'{"model":"gpt-6.1-sol","stream":true,"input":[],"model":"claude-opus-5-5"}'
        check("duplicate model keys are refused", signed(key, "/v1/responses", two_models, CODEX_CLIENT)[0] == 400)
        check("non-finite numbers are refused",
              signed(key, "/v1/responses", b'{"model":"gpt-6.1-sol","temperature":NaN}', CODEX_CLIENT)[0] == 400)
        check("compressed bodies are refused",
              signed(key, "/v1/responses", b"\x1f\x8b", {**CODEX_CLIENT, "Content-Encoding": "gzip"})[0] == 415)
        claude_body = {"model": "claude-opus-5-5", "max_tokens": 8, "messages": []}
        check("other Anthropic endpoints and query strings are refused",
              signed(key, "/anthropic/v1/messages?beta=true&x=1", claude_body, CLAUDE_CLIENT)[0] == 404
              and signed(key, "/anthropic/v1/complete", claude_body, CLAUDE_CLIENT)[0] == 404)
        check("Codex route refuses a client that is not Codex",
              signed(key, "/v1/responses", {"model": "gpt-6.1-sol", "input": []}, {"User-Agent": "curl/8"})[0] == 403)
        check("Claude route refuses a client that is not Claude Code",
              signed(key, "/anthropic/v1/messages", claude_body, {"User-Agent": "python-requests"})[0] == 403
              and signed(key, "/anthropic/v1/messages", claude_body, CODEX_CLIENT)[0] == 403)
        status, body, _ = messages(key, "f-1", mcp_servers=[{"type": "url", "url": "https://x"}])
        check("fields the agent never sends are refused", status == 400 and b"mcp_servers" in body, body[:200])
        check("Codex must stream", responses(key, "f-2", stream=False)[0] == 400)
        status, body, _ = messages(key, "f-3", tools=[{"type": "code_execution_20250825", "name": "code_execution"}])
        check("provider-hosted code execution is refused", status == 400 and b"not relayed" in body, body[:200])
        check("Codex hosted tools outside search are refused",
              responses(key, "f-4", tools=[{"type": "code_interpreter", "container": {"type": "auto"}}])[0] == 400)
        check("extra metadata is refused", messages(key, "f-5", metadata={"user_id": "u", "x": 1})[0] == 400)
        check("refused requests never reach a provider", len(json.loads(call("GET", "/", port=UP)[1])) == before)

        status, _, resp = messages(key, "cap-1", max_tokens=128000, output_config={"effort": "max"})
        got = json.loads(call("GET", "/", port=UP)[1])[-1]["body"]
        check("the gateway caps output tokens and effort", status == 200 and got["max_tokens"] == 64000
              and got["output_config"]["effort"] == "high"
              and "effort max->high" in (resp.getheader("X-Relay-Adjusted") or ""), (got.get("max_tokens"), resp.getheader("X-Relay-Adjusted")))
        status, _, _ = responses(key, "cap-2", reasoning={"effort": "xhigh"}, service_tier="priority", store=True)
        got = json.loads(call("GET", "/", port=UP)[1])[-1]["body"]
        check("the gateway caps Codex effort, drops priority tier, turns storage off", status == 200
              and got["reasoning"]["effort"] == "high" and "service_tier" not in got and got["store"] is False, got)
        # Images are content inside messages and input: they pass through untouched, both ways.
        image = base64.b64encode(os.urandom(600_000)).decode()
        status, _, _ = messages(key, "img-1", messages=[{"role": "user", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": image}},
            {"type": "text", "text": "what is this"}]}])
        got = json.loads(call("GET", "/", port=UP)[1])[-1]["body"]
        check("a Claude image reaches the provider unchanged", status == 200
              and got["messages"][0]["content"][0]["source"]["data"] == image, status)
        status, _, _ = responses(key, "img-2", input=[{"role": "user", "content": [
            {"type": "input_image", "image_url": "data:image/png;base64," + image}]}])
        got = json.loads(call("GET", "/", port=UP)[1])[-1]["body"]
        check("a Codex image reaches the provider unchanged", status == 200
              and got["input"][0]["content"][0]["image_url"].endswith(image), status)
        first = messages(key, "claude-A")
        second = messages(key, "claude-A")
        check("Claude stream reaches consumer", first[0] == 200 and b'"_OK"' in first[1] and b"message_stop" in first[1])
        def claude_done():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return [e for e in reversed(state["recent"]) if e["provider"] == "claude" and e["phase"] == "done"]
        wait_for(lambda: [e["route"] for e in claude_done()][-1:] == ["pinned"], 5)
        claude_events = claude_done()
        state = json.loads(call("GET", "/api/state", headers=admin)[1])
        check("Claude session is pinned across turns", second[0] == 200
              and [e["route"] for e in claude_events][-2:] == ["new", "pinned"], [e["route"] for e in claude_events])
        check("Claude usage counts cache reads", claude_events and claude_events[-1]["cached_tokens"] == 1800
              and claude_events[-1]["input_tokens"] == 2012 and claude_events[-1]["output_tokens"] == 25)
        check("Claude quota comes from unified rate-limit headers",
              state["donors"][0]["providers"]["claude"]["quota"]["secondary_pct"] == 21.0)

        status, body, _ = responses(key, "session-B", test="limit")
        check("provider limit returns 429 to consumer", status == 429, body[:200])
        check("only the limited agent is marked exhausted", donor_state("codex") == "exhausted"
              and donor_state("claude") == "ok" and donor_state() == "ready")
        check("exhausted agent refuses new work", responses(key, "session-C")[0] == 429)
        check("other agent keeps serving", messages(key, "claude-B")[0] == 200)
        status, body, _ = messages(key, "claude-C", test="limit")
        check("Claude limit returns an Anthropic-style 429", status == 429 and json.loads(body)["type"] == "error")
        check("donor exhausted when every agent is limited", donor_state() == "exhausted")
        check("resume clears the limit", call("POST", f"/api/donors/{donor['donor']['id']}/resume", {}, admin)[0] == 200
              and donor_state() == "ready")

        while responses(key, "session-D")[0] == 200:
            pass
        d = donor_now()
        # It stops once the use it expects (reported, plus what is not reported yet) reaches the
        # share, so the reported use may stay a little below it, never above.
        five = d["providers"]["codex"]["donation"]["5h"]
        check("5-hour share stops routing", d["providers"]["codex"]["state"] == "exhausted"
              and five["expected"] >= SHARES["codex"]["5h"] and five["donated"] <= SHARES["codex"]["5h"], d)

        status, body, _ = call("GET", "/api/state", headers=admin)
        check("no secrets in the snapshot", DONOR_ACCESS not in body.decode() and DONOR_CLAUDE not in body.decode()
              and donor["token"] not in body.decode())
        saved = (tmp / "data" / "state.json").read_text()
        check("gateway stores only key hashes", donor["token"] not in saved and consumer["token"] not in saved)

        state = json.loads(call("GET", "/api/state", headers=admin)[1])
        cid = (next(d["consumer_id"] for d in state["v2"]["devices"] if d["id"] == device["device_id"]) if RUST
               else consumer["consumer"]["id"])
        me = next(c for c in state["consumers"] if c["id"] == cid)
        check("dashboard shows the bound device, usage and flags", me["device"]["id"] == device["device_id"]
              and me["used"]["hour"] > 0 and me["flag_count"] > 0 and "secret" not in json.dumps(me))
        status = call("POST", f"/api/consumers/{cid}/limits", {"budget": {"hour": 1, "day": 2}}, admin)[0]
        status2, body, _ = messages(key, "budget-1")
        check("an hourly budget stops the consumer", status == 200 and status2 == 429 and b"hourly budget" in body, body[:200])
        check("limits are validated", call("POST", f"/api/consumers/{cid}/limits",
              {"budget": {"hour": 10, "day": 5}}, admin)[0] == 400)
        call("POST", f"/api/consumers/{cid}/limits", {"budget": {"hour": 10**9, "day": 10**10}}, admin)
        check("raised budget lets it through", messages(key, "budget-2")[0] == 200)
        status, body, _ = call("POST", f"/api/consumers/{cid}/reset", {}, admin)
        # A v2 device loses its socket at once; its proxy answers 401 from then on.
        check("resetting the device revokes its secret", status == 200
              and wait_for(lambda: messages(key, "reset-1")[0] == 401, 5)
              and json.loads(body)["token"].startswith("csm_"))
        if RUST:
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            check("a reset v2 device is removed", all(d["id"] != device["device_id"] for d in state["v2"]["devices"]))
        kinds = {json.loads(line).get("kind") for line in (tmp / "gateway.log").read_text().splitlines()
                 if '"consumer_flag"' in line}
        # Signatures, replays and reused setup keys are v1 only: a v2 device proves its key once per socket.
        wanted = {"refused_model", "refused_field", "refused_tools", "budget_hour"}
        if not RUST:
            wanted |= {"reused_key", "bad_signature", "stale", "replay"}
        check("bypass attempts are flagged", wanted <= kinds, kinds)
        status = call("DELETE", f"/api/donors/{donor['donor']['id']}", {}, admin)[0]
        if RUST:
            # The device had only the donor role: it is removed and its socket closed (4401).
            gone = wait_for(lambda: donor_proc.poll() is not None, 5)
            check("removing a donor removes its device and closes its socket", status == 204 and gone
                  and donor_proc.returncode == 2
                  and json.loads(call("GET", "/api/state", headers=admin)[1])["donors"] == []
                  and json.loads(call("GET", "/api/state", headers=admin)[1])["v2"]["devices"] == [])
        else:
            check("removing a donor revokes its key", status == 204
                  and call("GET", "/donor/poll", headers={"Authorization": "Bearer " + donor["token"]})[0] == 401
                  and json.loads(call("GET", "/api/state", headers=admin)[1])["donors"] == [])
        log = (tmp / "gateway.log").read_text()
        check("gateway log has no keys", consumer["token"] not in log and device["secret"] not in log
              and donor["token"] not in log and not any(k in log for k in secrets_out)
              and device.get("local_key", "relay-local-") not in log)
        pool_checks(tmp, env, procs)
    finally:
        for p in procs:
            p.terminate()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{sum(results)}/{len(results)} checks passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
