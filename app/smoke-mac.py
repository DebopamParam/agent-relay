"""Smoke run of the Agent Relay app on macOS (the Linux one is tests/app_smoke.py).

    cargo build -p relay-gateway -p relay-core
    mkdir -p target/relay-cli && cp target/debug/relay target/relay-cli/relay-aarch64-apple-darwin
    (cd app && CI=true npx tauri build --debug --bundles app --config \
      "{\"build\":{\"beforeBuildCommand\":\"\"},\"bundle\":{\"externalBin\":[\"$PWD/../target/relay-cli/relay\"]}}")
                                                          # a debug app with relay inside: it has the test hook
    python3 app/smoke-mac.py [--shots docs/design/app-shots]

Run it in the Mac's desktop session (Terminal), or over ssh as
`sudo launchctl asuser $(id -u) sudo -u $USER python3 app/smoke-mac.py`, so the app, `open`,
`screencapture` and the login keychain are the desktop's.

macOS has no WebDriver for the app's web view, so the run drives the window through the
debug build's test hook (app/src-tauri/src/testhook.rs). It starts the Rust gateway and a
stand-in provider, makes real invites through the admin API, and checks: the join screen; a
warm `relay://` link (`open 'relay://join/…'`) joining the running app; the device key in the
login keychain and no key file; the app's folders under ~/Library; first run with a lowered
share and a Claude Code login read from a TEST keychain item shaped like Claude Code's
(never the real one); Start; sharing, the tray in the menu bar; a request through the local
proxy served by another person's computer; pause and resume; start at login (a LaunchAgent);
the relay command link; the window closing to the menu bar; a second launch handing over to
the first (single instance); quitting; and a cold `relay://` link starting the app.

This uses the account's real ~/Library folders for the app (that is what it checks), so it
refuses to run when Agent Relay already has a home, a LaunchAgent or a running copy here,
and removes what it made at the end: the app's folders, its keychain items, the LaunchAgent.
Logins: CLAUDE_CONFIG_DIR and CODEX_HOME point into a temporary folder, and the keychain
items have test names (RELAY_CLAUDE_KEYCHAIN_SERVICE, RELAY_CODEX_KEYCHAIN_SERVICE).
"""
from __future__ import annotations

import getpass
import http.client
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GATEWAY = os.environ.get("RELAY_GATEWAY_BIN") or str(ROOT / "target/debug/relay-gateway")
RELAY = os.environ.get("RELAY_BIN") or str(ROOT / "target/debug/relay")
APP = Path(os.environ.get("RELAY_APP") or ROOT / "target/debug/bundle/macos/Agent Relay.app")
SHOTS = Path(sys.argv[sys.argv.index("--shots") + 1]) if "--shots" in sys.argv else None
GW, UP, HOOK = 15787, 15900, 15466
ADMIN = "smoke-admin-token-0123456789"
HOME = Path.home()
APP_HOME = HOME / "Library/Application Support/Agent Relay"
APP_LOGS = HOME / "Library/Logs/Agent Relay"
STAMP = str(os.getpid())
CLAUDE_ITEM = f"Agent Relay smoke {STAMP} Claude Code-credentials"
CODEX_ITEM = f"Agent Relay smoke {STAMP} Codex Auth"
KEY_ITEM = "Agent Relay device key"
results = []


def check(name, ok, detail=""):
    ok = bool(ok)
    results.append(ok)
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail and not ok else ""), flush=True)
    return ok


def call(method, path, body=None, headers=None, port=GW, timeout=30, raw_body=None):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    raw = raw_body if raw_body is not None else (json.dumps(body).encode() if body is not None else None)
    conn.request(method, path, body=raw, headers={"Content-Type": "application/json", **(headers or {})})
    resp = conn.getresponse()
    data = resp.read()
    conn.close()
    return resp.status, data, resp


def wait_for(fn, seconds=20, step=0.25):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if fn():
                return True
        except Exception:  # noqa: BLE001 - a poll that fails is a poll that is not ready yet
            pass
        time.sleep(step)
    return False


def js(script):
    """Runs the body of an async function in the app's window; its return value."""
    return json.loads(call("POST", "/eval", port=HOOK, raw_body=script.encode(), timeout=20)[1])


def hook(path, method="GET"):
    return json.loads(call(method, path, port=HOOK, timeout=10)[1])


def text(css):
    return js(f"const e = document.querySelector({json.dumps(css)}); return e ? e.textContent : null;")


def click(css):
    return js(f"const e = document.querySelector({json.dumps(css)}); if (!e) return false; e.click(); return true;")


def phase():
    return js("return document.body.dataset.phase || null;")


def tray_state():
    return js("const e = document.querySelector('#tray-state'); return e ? e.dataset.state : null;")


def small(path, height):
    subprocess.run(["sips", "-Z", str(height), str(path)], capture_output=True)


def shot(name):
    """The window, as on screen."""
    if SHOTS is None:
        return
    SHOTS.mkdir(parents=True, exist_ok=True)
    hook("/menu/open", "POST")
    hook("/place", "POST")
    time.sleep(0.8)
    w = hook("/window")
    path = SHOTS / f"mac-{name}.png"
    # Down to the Dock's top at most (a 768-point-high screen with the Dock at the bottom).
    h = min(int(w["h"]), 690 - int(w["y"]))
    subprocess.run(["screencapture", "-x", "-o", "-R", f"{int(w['x'])},{int(w['y'])},{int(w['w'])},{h}",
                    str(path)], check=False)
    small(path, 760)
    print(f"     screenshot {path}", flush=True)


def menu_bar_shot(name):
    """The menu bar around the tray icon."""
    if SHOTS is None:
        return
    r = hook("/tray").get("rect")
    if not r:
        print("     no tray rect for a screenshot", flush=True)
        return
    path = SHOTS / f"mac-{name}.png"
    x = max(0, int(r["x"] - 60))
    subprocess.run(["screencapture", "-x", "-R", f"{x},0,{int(r['w']) + 120},{int(r['h']) + 2}", str(path)], check=False)
    print(f"     screenshot {path}", flush=True)


def dark_mode(on=None):
    """The system appearance: sets it when `on` is given; returns what it was."""
    get = 'tell application "System Events" to tell appearance preferences to get dark mode'
    was = subprocess.run(["osascript", "-e", get], capture_output=True, text=True).stdout.strip() == "true"
    if on is not None:
        subprocess.run(["osascript", "-e", 'tell application "System Events" to tell appearance preferences to '
                        f'set dark mode to {"true" if on else "false"}'], capture_output=True)
    return was


def security(*args, stdin=None):
    return subprocess.run(["/usr/bin/security", *args], capture_output=True, text=True, input=stdin)


def app_pids():
    out = subprocess.run(["pgrep", "-f", str(APP / "Contents/MacOS/agent-relay")], capture_output=True, text=True).stdout
    return [int(p) for p in out.split()]


def launch(env, *extra, new=False):
    """`open -a` the app with this environment; `new`: a second copy, as a double click would
    start when LaunchServices does not notice the first."""
    args = ["open"] + (["-n"] if new else []) + ["-a", str(APP)]
    for k, v in env.items():
        args += ["--env", f"{k}={v}"]
    return subprocess.run(args + list(extra), capture_output=True, text=True, timeout=30)


def launch_agents():
    """LaunchAgents that start this app."""
    folder = HOME / "Library/LaunchAgents"
    return [p for p in folder.glob("*.plist") if "agent-relay" in p.read_text(errors="replace")] if folder.is_dir() else []


LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def other_copies():
    """Other copies of the app that macOS knows (an installed one, a mounted .dmg, a release
    build): `open relay://…` could go to one of them instead of the app under test."""
    out = subprocess.run([LSREGISTER, "-dump"], capture_output=True, text=True, timeout=60).stdout
    paths = {line.split(":", 1)[1].strip().rsplit(" (0x", 1)[0] for line in out.splitlines()
             if line.startswith("path:") and line.rstrip().split(" (0x")[0].endswith("Agent Relay.app")}
    return sorted(p for p in paths if Path(p) != APP)


def quit_app():
    try:
        hook("/menu/quit", "POST")
    except Exception:  # noqa: BLE001 - already gone
        pass
    if not wait_for(lambda: not app_pids(), 15):
        for p in app_pids():
            os.kill(p, 15)
        wait_for(lambda: not app_pids(), 10)


def main():
    for p in (GATEWAY, RELAY, APP):
        if not Path(p).exists():
            print(f"build first: {p}")
            return 2
    if APP_HOME.exists() or launch_agents() or app_pids():
        print(f"Agent Relay already has a home ({APP_HOME}), a LaunchAgent or a running copy here: not touching it.")
        return 2
    others = other_copies()
    if others:
        print("Other copies of Agent Relay are registered for relay:// links; unregister them first:")
        for p in others:
            print(f"  {LSREGISTER} -u {shlex.quote(p)}")
        return 2
    user = getpass.getuser()
    tmp = Path(tempfile.mkdtemp(prefix="relay-mac-smoke-"))
    logins = tmp / "logins"
    for d in (".codex", ".claude", "bin"):
        (logins / d).mkdir(parents=True)
    # Claude Code's login in a TEST keychain item shaped as Claude Code writes its own:
    # service, account = the user, the JSON as hex through `security -i`. No file.
    claude_login = json.dumps({"claudeAiOauth": {"accessToken": "sk-ant-oat-smoke-login-0123456789",
                                                 "expiresAt": int((time.time() + 7200) * 1000)}})
    made = security("-i", stdin=f'add-generic-password -U -a "{user}" -s "{CLAUDE_ITEM}" -X {claude_login.encode().hex()}\n')
    check("a test Claude Code login goes into the login keychain", made.returncode == 0 and not made.stderr, made.stderr)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CODEX", "CLAUDE", "ANTHROPIC", "RELAY_"))}
    app_env = {
        "CODEX_HOME": str(logins / ".codex"), "CLAUDE_CONFIG_DIR": str(logins / ".claude"),
        "RELAY_CLAUDE_KEYCHAIN_SERVICE": CLAUDE_ITEM, "RELAY_CODEX_KEYCHAIN_SERVICE": CODEX_ITEM,
        "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}",
        "RELAY_CODEX_BIN": "/usr/bin/false", "RELAY_CLAUDE_BIN": "/usr/bin/false",
        "RELAY_TEST_HOOK": str(HOOK), "RELAY_CLI_DIR": str(logins / "bin"),
    }
    procs = []
    try:
        procs.append(subprocess.Popen([sys.executable, str(ROOT / "tests/fake_upstream.py"), str(UP)], env=env,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        gw_env = {**env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW), "RELAY_DATA": str(tmp / "data"),
                  "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}"}
        gw = subprocess.Popen([GATEWAY], env=gw_env, stdout=open(tmp / "gateway.log", "w"), stderr=subprocess.STDOUT)
        procs.append(gw)
        check("gateway starts", wait_for(lambda: call("GET", "/health")[0] == 200))
        admin = {"Cookie": call("POST", "/api/login", {"token": ADMIN})[2].getheader("Set-Cookie").split(";")[0]}

        def invite(name, person):
            status, raw, _ = call("POST", "/api/invites", {
                "name": name, "person": person, "uses": True,
                "shares": {"claude": {"5h": 20, "week": 10}, "codex": {"5h": 30, "week": 20}}}, admin)
            inv = json.loads(raw)
            gw_q = urllib.parse.quote(f"http://127.0.0.1:{GW}", safe="")
            return status, inv, f"relay://join/{inv['token']}?gateway={gw_q}"

        status, inv, deep = invite("Mac mini", "Riya")
        check("invite made through the admin API", status == 201, inv)

        # Another person, Sam, shares Claude Code from their own computer (the relay CLI).
        sam = tmp / "sam"
        (sam / ".claude").mkdir(parents=True)
        (sam / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
            "accessToken": "sk-ant-oat-sam-login-0123456789", "expiresAt": int((time.time() + 7200) * 1000)}}))
        senv = {**env, "CLAUDE_CONFIG_DIR": str(sam / ".claude"), "CODEX_HOME": str(sam / ".codex"),
                "RELAY_APP_HOME": str(sam / "relay"), "RELAY_KEY_STORE": "file",
                "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}",
                "RELAY_CLAUDE_KEYCHAIN_SERVICE": CLAUDE_ITEM + " sam", "RELAY_CODEX_KEYCHAIN_SERVICE": CODEX_ITEM}
        sam_link = json.loads(call("POST", "/api/invites", {"name": "Sam laptop", "person": "Sam",
                                                            "shares": {"claude": {"5h": 50, "week": 50}}}, admin)[1])["link"]
        joined = subprocess.run([RELAY, "join", sam_link], env=senv, capture_output=True, text=True, timeout=30)
        check("another person's computer joins with the relay CLI", joined.returncode == 0, joined.stderr)
        procs.append(subprocess.Popen([RELAY, "share", "--no-panel"], env=senv, stdout=open(tmp / "sam.log", "w"),
                                      stderr=subprocess.STDOUT))

        # 1. The app, opened from Finder (here `open -a`): the join screen.
        launch(app_env)
        check("the app opens on the join screen", wait_for(lambda: phase() == "join", 40), "no hook" if not app_pids() else "")
        check("its home is under ~/Library/Application Support", wait_for(lambda: (APP_LOGS / "app.log").exists(), 10)
              and not (HOME / ".config/agent-relay").exists(), APP_LOGS)
        shot("1-join")

        # 2. The invite link clicked in a browser while the app runs: a warm deep link.
        out = subprocess.run(["open", deep], capture_output=True, text=True, timeout=30)
        check("open relay://join/… is handed to the running app", out.returncode == 0, out.stderr)
        check("the deep link joins and shows first run", wait_for(lambda: phase() == "welcome", 40), phase())
        check("first run greets the person from the invite", wait_for(lambda: "Riya" in (text("#welcome") or "")),
              text("#welcome"))
        key = security("find-generic-password", "-s", KEY_ITEM, "-a", str(APP_HOME))
        check("the device key is in the login keychain", key.returncode == 0, key.stderr.strip())
        check("and not in a file", not (APP_HOME / "device.key").exists())
        check("the admin's shares arrive for first run", wait_for(lambda: js(
            "return document.querySelectorAll('input[type=range]').length") == 4, 15))
        def lower():
            js("""for (const [p, w, v] of [['claude', '5h', 15], ['codex', 'week', 60]]) {
                    const r = document.querySelector(`input[data-p="${p}"][data-w="${w}"]`);
                    r.value = v; r.dispatchEvent(new Event('input', {bubbles: true})); r.dispatchEvent(new Event('change', {bubbles: true}));
                  } return true;""")
            return text("#share-claude-5h") == "15%"
        check("the slider shows the lowered share", wait_for(lower, 15, 1), (text("#share-claude-5h"), js(
            """const r = document.querySelector('input[data-p="claude"][data-w="5h"]');
               return [r.value, r.max, r.disabled, r.outerHTML.slice(0, 300)];""")))
        check("a slider cannot go past the admin's share", text("#share-codex-week") == "20%", text("#share-codex-week"))
        page = text("main") or ""
        check("the Claude Code login is read from its keychain item", "Codex · not signed in" in page
              and "Claude Code · not signed in" not in page, page[:400])
        js("const a = document.querySelector('#autostart'); if (a && !a.checked) a.click(); return true;")
        shot("2-first-run")
        click("#start")
        check("Start opens the tabs", wait_for(lambda: phase() == "main", 20), phase())
        check("the app shows sharing", wait_for(lambda: tray_state() == "sharing", 30), text("#headline"))
        check("the menu-bar tray shows sharing", wait_for(lambda: hook("/tray")["state"] == "Sharing", 10), hook("/tray"))
        check("start at login is a LaunchAgent", wait_for(lambda: launch_agents(), 5)
              and "--hidden" in launch_agents()[0].read_text(), launch_agents())

        def donor():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return next(d for d in state["donors"] if d["name"] == "Mac mini")
        check("the gateway sees the donor ready", wait_for(lambda: donor()["state"] == "ready", 20), donor().get("state"))
        check("the gateway sees the keychain's Claude Code login", wait_for(
            lambda: "claude" in (donor().get("providers") or {}), 10), list((donor().get("providers") or {})))
        check("the lowered share reaches the gateway", wait_for(
            lambda: donor()["providers"]["claude"]["donation"]["5h"]["share"] == 15), donor()["providers"]["claude"]["donation"])
        wait_for(lambda: "used of" in (text("main") or ""), 5)
        shot("3-this-computer")
        menu_bar_shot("tray-sharing")
        if SHOTS is not None:  # the template icon in a light and a dark menu bar
            was = dark_mode(False)
            time.sleep(2)
            menu_bar_shot("tray-sharing-light")
            dark_mode(True)
            time.sleep(2)
            menu_bar_shot("tray-sharing-dark")
            dark_mode(was)

        click("#tab-account")
        check("the relay account is ready", wait_for(lambda: text("#account-state") == "Ready"), text("#account-state"))
        local_key = json.loads((APP_HOME / "local.json").read_text())["local_key"]
        check("the local proxy answers whoami", wait_for(lambda: call(
            "GET", "/v1/whoami", headers={"Authorization": "Bearer " + local_key}, port=47800)[0] == 200))
        installed = js("""const b = [...document.querySelectorAll('button')].find(b => /Install the relay command/.test(b.textContent));
                          if (!b) return 'no button'; b.click(); return 'clicked';""")
        link = logins / "bin" / "relay"
        check("Install the relay command links it into the app", installed == "clicked" and wait_for(
            lambda: os.readlink(link) == str(APP / "Contents/MacOS/relay"), 10), (installed, link))
        out = subprocess.run([str(link), "--version"], capture_output=True, text=True, timeout=10)
        check("the linked relay command runs", out.returncode == 0 and "relay" in out.stdout, out.stdout + out.stderr)
        shot("4-relay-account")

        def sam_ready():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return any(d["name"] == "Sam laptop" and d["state"] == "ready" for d in state["donors"])
        check("the other person's computer is ready", wait_for(sam_ready, 20))
        before = len(json.loads(call("GET", "/", port=UP)[1]))
        body = {"model": "claude-opus-5-5", "stream": True, "max_tokens": 64, "system": "be brief",
                "messages": [{"role": "user", "content": "hi"}]}
        status, raw, _ = call("POST", "/anthropic/v1/messages?beta=true", body, {
            "Authorization": "Bearer " + local_key, "X-Claude-Code-Session-Id": "smoke-1", "anthropic-version": "2023-06-01",
            "anthropic-beta": "claude-code-20250219", "User-Agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli"},
            port=47800, timeout=60)
        seen = json.loads(call("GET", "/", port=UP)[1])[before:]
        check("a request through the local proxy is served by another person's computer", status == 200 and seen
              and all("sam-login" in (h.get("authorization") or "") for h in seen),
              (status, raw[:200], [h.get("authorization") for h in seen]))

        click("#tab-computer")
        click("#pause")
        check("pause shows in the app", wait_for(lambda: tray_state() == "paused"))
        check("pause shows in the menu bar", wait_for(lambda: hook("/tray")["state"] == "Paused", 10), hook("/tray"))
        check("pause reaches the gateway", wait_for(lambda: donor()["state"] == "paused" or donor()["paused_by"] == "owner", 15),
              donor().get("state"))
        shot("5-paused")
        menu_bar_shot("tray-paused")
        hook("/menu/pause", "POST")  # Resume sharing, from the tray's menu
        check("resume from the tray menu shows sharing again", wait_for(lambda: tray_state() == "sharing"))
        check("resume reaches the gateway", wait_for(lambda: donor()["state"] == "ready", 15), donor().get("state"))

        click("#tab-settings")
        check("settings show the gateway", wait_for(lambda: text("#gateway") == f"http://127.0.0.1:{GW}"))
        shot("6-settings")

        # Closing the window keeps the app in the menu bar, out of the Dock.
        hook("/close", "POST")
        check("closing the window keeps the app running", wait_for(lambda: hook("/window")["visible"] is False, 10)
              and app_pids(), hook("/window"))
        # A second launch (as from Finder) hands over to the first and shows its window.
        launch(app_env, new=True)
        time.sleep(4)
        check("a second launch leaves one app running", len(app_pids()) == 1, app_pids())
        check("and shows the first one's window", wait_for(lambda: hook("/window")["visible"] is True, 10), hook("/window"))
        # A second invite while joined: the running app gets it and keeps its relay.
        _, _, deep2 = invite("Other", "Other")
        subprocess.run(["open", deep2], capture_output=True, timeout=30)
        def notice():
            return js("return (await window.__TAURI__.core.invoke('view', {midnight: 0})).notice;") or ""
        check("a later relay:// link reaches the running app, which keeps its relay",
              wait_for(lambda: "already joined" in notice(), 15), notice())

        # The gateway goes away: after a minute the menu bar says offline.
        gw.terminate()
        gw.wait(10)
        click("#tab-computer")
        check("a lost gateway shows as offline after a minute", wait_for(lambda: tray_state() == "offline", 90, 1))
        menu_bar_shot("tray-offline")
        shot("7-offline")
        gw = subprocess.Popen([GATEWAY], env=gw_env, stdout=open(tmp / "gateway-2.log", "w"), stderr=subprocess.STDOUT)
        procs.append(gw)
        check("the gateway comes back", wait_for(lambda: call("GET", "/health")[0] == 200))
        admin["Cookie"] = call("POST", "/api/login", {"token": ADMIN})[2].getheader("Set-Cookie").split(";")[0]
        check("the app reconnects", wait_for(lambda: tray_state() == "sharing", 60, 1), tray_state())

        # Quit from the tray menu, then a cold start from a relay:// link.
        quit_app()
        check("Quit ends the app", not app_pids(), app_pids())
        check("the LaunchAgent stays for the next login", launch_agents())
        # The device of this home is replaced by a fresh one: forget it first.
        security("delete-generic-password", "-s", KEY_ITEM, "-a", str(APP_HOME))
        shutil.rmtree(APP_HOME, ignore_errors=True)
        _, _, deep3 = invite("Mac mini 2", "Riya")
        launch(app_env, deep3)
        check("a relay:// link starts the app and joins (cold)", wait_for(lambda: phase() == "welcome", 40),
              phase() if app_pids() else "not running")
        check("needs attention until Start, in the menu bar", wait_for(lambda: hook("/tray")["state"] == "Attention", 10),
              hook("/tray"))
        menu_bar_shot("tray-attention")
        quit_app()
    except Exception as e:  # noqa: BLE001
        check("smoke run finished", False, repr(e))
    finally:
        quit_app()
        for p in reversed(procs):
            p.terminate()
        for p in procs:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
        # What the run made: the app's folders and keychain items, the LaunchAgent.
        security("delete-generic-password", "-s", KEY_ITEM, "-a", str(APP_HOME))
        security("delete-generic-password", "-s", CLAUDE_ITEM)
        for agent in launch_agents():
            subprocess.run(["launchctl", "bootout", f"gui/{os.getuid()}", str(agent)], capture_output=True)
            agent.unlink()
        shutil.rmtree(APP_HOME, ignore_errors=True)
        shutil.rmtree(APP_LOGS, ignore_errors=True)
        left = security("find-generic-password", "-s", CLAUDE_ITEM).returncode == 0
        print("cleaned up" + (" (the test login item is still in the keychain!)" if left else ""))
        if all(results):
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept {tmp} for a look")
    print(f"{sum(results)}/{len(results)} passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
