"""End-to-end check: real Codex CLI -> gateway -> donor -> fake provider.

Runs every role as a separate process on loopback with throwaway homes, then
asserts the behaviour the demo depends on. Exit code 0 means every check passed.

    python3 tests/e2e.py
"""
from __future__ import annotations

import hashlib
import http.client
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GW, UP = 18787, 18900
ADMIN = "test-admin-token-0123456789"
DONOR_ACCESS = "donor-access-token-abcdefghijklmnop"
results = []


def check(name, ok, detail=""):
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


def responses(key, session, test=None):
    body = {"model": "gpt-6.1-sol", "stream": True, "input": [], "metadata": {"relay_test": test} if test else {}}
    return call("POST", "/v1/responses", body, {"Authorization": "Bearer " + key, "session_id": session})


def main():
    tmp = Path(tempfile.mkdtemp(prefix="relay-e2e-"))
    procs = []
    env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1"}
    try:
        donor_home = tmp / "donor"
        (donor_home / ".codex").mkdir(parents=True)
        (donor_home / ".codex" / "auth.json").write_text(json.dumps(
            {"tokens": {"access_token": DONOR_ACCESS, "account_id": "acct-donor", "refresh_token": "refresh-secret-xyz"}}))
        consumer_home = tmp / "consumer"
        (consumer_home / ".codex").mkdir(parents=True)
        own = consumer_home / ".codex" / "auth.json"
        own.write_text(json.dumps({"tokens": {"access_token": "consumer-own-personal-login"}}))
        own_before = hashlib.sha256(own.read_bytes()).hexdigest()

        procs.append(subprocess.Popen([sys.executable, str(ROOT / "tests/fake_upstream.py"), str(UP)], env=env))
        procs.append(subprocess.Popen([sys.executable, str(ROOT / "gateway/server.py")], env={
            **env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW), "RELAY_DATA": str(tmp / "data"),
            "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}"}, stdout=open(tmp / "gateway.log", "w")))
        check("gateway starts", wait_for(lambda: call("GET", "/health")[0] == 200))

        status, _, resp = call("POST", "/api/login", {"token": ADMIN})
        cookie = resp.getheader("Set-Cookie").split(";")[0]
        admin = {"Cookie": cookie}
        check("admin login", status == 204)
        check("api refuses without cookie", call("GET", "/api/state")[0] == 401)
        check("dashboard redirects to login", call("GET", "/")[0] == 302)
        check("forms without JSON are refused",
              call("POST", "/api/consumers", b"name=x", {**admin, "Content-Type": "application/x-www-form-urlencoded"})[0] == 415)

        check("share outside 1-100% refused",
              call("POST", "/api/donors", {"name": "X", "share_5h": 0, "share_week": 10}, admin)[0] == 400
              and call("POST", "/api/donors", {"name": "X", "share_5h": 20, "share_week": 150}, admin)[0] == 400)
        status, body, _ = call("POST", "/api/donors", {"name": "Studio MacBook", "share_5h": 10, "share_week": 50}, admin)
        donor = json.loads(body)
        check("donor created", status == 201 and donor["token"].startswith("dnr_"))
        status, body, _ = call("POST", "/api/donors", {"name": "Second", "share_5h": 10, "share_week": 10}, admin)
        check("second donor blocked by pool limit", status == 409 and json.loads(body)["error"] == "pool_limit")
        status, body, _ = call("POST", "/api/consumers", {"name": "Desk PC"}, admin)
        consumer = json.loads(body)
        check("consumer created", status == 201)

        denv = {**env, "HOME": str(donor_home), "CODEX_HOME": str(donor_home / ".codex"),
                "CODEX_RELAY_DONOR_HOME": str(donor_home / ".relay"),
                "CODEX_RELAY_UPSTREAM": f"http://127.0.0.1:{UP}"}
        subprocess.run([sys.executable, str(ROOT / "donor/donor.py"), "enroll", "--gateway",
                        f"http://127.0.0.1:{GW}", "--token", donor["token"]], env=denv, check=True,
                       stdout=subprocess.DEVNULL)
        procs.append(subprocess.Popen([sys.executable, str(ROOT / "donor/donor.py")], env=denv,
                                      stdout=open(tmp / "donor.log", "w")))

        def donor_state():
            return json.loads(call("GET", "/api/state", headers=admin)[1])["donors"][0]["state"]
        check("donor comes online", wait_for(lambda: donor_state() == "ready"))

        cenv = {**env, "HOME": str(consumer_home), "OPENAI_API_KEY": "sk-personal-should-not-leak"}
        out = subprocess.run([sys.executable, str(ROOT / "consumer/consumer.py"), "setup", "--gateway",
                              f"http://127.0.0.1:{GW}", "--token", consumer["token"]], env=cenv,
                             capture_output=True, text=True)
        check("consumer profile created", out.returncode == 0, out.stderr)
        check("bad consumer key refused", responses("csm_wrong", "s")[0] == 401)

        if shutil.which("codex"):
            out = subprocess.run([sys.executable, str(ROOT / "consumer/consumer.py"), "run", "exec",
                                  "--skip-git-repo-check", "--ephemeral", "Say hello"],
                                 env=cenv, capture_output=True, text=True, timeout=120, cwd=tmp,
                                 stdin=subprocess.DEVNULL)
            check("real Codex CLI answers through the relay", "RELAY_OK" in out.stdout, out.stdout[-600:] + out.stderr[-1500:])
        else:
            check("real Codex CLI answers through the relay", False, "codex not installed")

        seen = json.loads(call("GET", "/", port=UP)[1])
        check("provider saw the donor login", bool(seen) and all(s["authorization"] == "Bearer " + DONOR_ACCESS for s in seen))
        check("provider saw the donor account id", bool(seen) and all(s["account"] == "acct-donor" for s in seen))
        leaked = [s for s in seen if "csm_" in s["all_headers"] or "sk-personal" in s["all_headers"]]
        check("relay key and personal keys never reach the provider", not leaked)
        check("consumer's own ~/.codex untouched", hashlib.sha256(own.read_bytes()).hexdigest() == own_before)
        check("relay profile is separate", (consumer_home / ".codex-relay" / "config.toml").exists()
              and not (consumer_home / ".codex" / "config.toml").exists())

        key = consumer["token"]
        first = responses(key, "session-A")
        second = responses(key, "session-A")
        check("streamed answer reaches consumer", first[0] == 200 and b"RELAY_OK" in first[1])
        state = json.loads(call("GET", "/api/state", headers=admin)[1])
        routes = [e for e in state["recent"] if e["phase"] == "done"]
        sess = [s for s in state["sessions"] if s["turns"] >= 2]
        a_routes = [e["route"] for e in reversed(state["recent"]) if e["session"] == sess[0]["key"]] if sess else []
        check("session is pinned across turns", second[0] == 200 and a_routes[:2] == ["new", "pinned"], a_routes)
        check("cached tokens are counted", state["totals"]["cached_tokens"] >= 2048)
        check("donor quota comes from provider headers", state["donors"][0]["quota"]["secondary_pct"] == 37.0)
        check("recent activity recorded", len(routes) >= 2)

        status, body, _ = responses(key, "session-B", test="limit")
        check("provider limit returns 429 to consumer", status == 429, body[:200])
        check("donor marked exhausted after provider limit", donor_state() == "exhausted")
        check("exhausted pool refuses new work", responses(key, "session-C")[0] == 429)
        check("resume clears the limit", call("POST", f"/api/donors/{donor['donor']['id']}/resume", {}, admin)[0] == 200
              and donor_state() == "ready")

        while responses(key, "session-D")[0] == 200:
            pass
        d = json.loads(call("GET", "/api/state", headers=admin)[1])["donors"][0]
        check("5-hour share stops routing", d["state"] == "exhausted" and d["donation"]["5h"]["donated"] >= 10, d)

        status, body, _ = call("GET", "/api/state", headers=admin)
        check("no secrets in the snapshot", DONOR_ACCESS not in body.decode() and donor["token"] not in body.decode())
        saved = (tmp / "data" / "state.json").read_text()
        check("gateway stores only key hashes", donor["token"] not in saved and key not in saved)
        status = call("DELETE", f"/api/donors/{donor['donor']['id']}", {}, admin)[0]
        check("removing a donor revokes its key", status == 204
              and call("GET", "/donor/poll", headers={"Authorization": "Bearer " + donor["token"]})[0] == 401
              and json.loads(call("GET", "/api/state", headers=admin)[1])["donors"] == [])
        log = (tmp / "gateway.log").read_text()
        check("gateway log has no keys", key not in log and donor["token"] not in log)
    finally:
        for p in procs:
            p.terminate()
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\n{sum(results)}/{len(results)} checks passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
