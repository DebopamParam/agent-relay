"""Smoke run of the Agent Relay app on Windows (the Linux one is app/smoke.py, macOS's
app/smoke-mac.py).

    cargo build -p relay-gateway -p relay-tests
    cd app; npx tauri build --debug --bundles nsis      # a debug installer: its app has the test hook
    python app\\smoke-windows.py

Run it in the person's desktop session (a terminal there, or over ssh through a scheduled
task with /IT), so the app's window, tray and `relay://` links are the desktop's.

Like smoke-mac.py it drives the window through the debug build's test hook
(app/src-tauri/src/testhook.rs). It starts the Rust gateway and a stand-in provider, makes
real invites through the admin API, and checks: the per-user install (no administrator) with
its `relay://` link, Start menu entry and bin\\relay.exe; the join screen; a warm `relay://`
link joining the running app; the app's home under %APPDATA% and its device key's access
list; first run with a lowered share and a Claude Code login read from a TEST folder (never
the real %USERPROFILE%\\.claude); Start; sharing and the tray; a request through the local
proxy served by another person's computer; Install the relay command (the user PATH);
`relay claude` running an npm-style claude.cmd with the relay's settings and passing its exit
code back; the Other apps tab; pause and resume; start at login (HKCU Run); the window closing
to the tray; a second launch handing over to the first; quitting; a cold `relay://` link
starting the app; and the uninstaller removing the app, its link, its PATH entry and its
start at login.

It installs into the account's real %LOCALAPPDATA% and uses its real %APPDATA% (that is what
it checks), so it refuses to run when Agent Relay is installed, has a home, a `relay://`
handler or a running copy here, and removes what it made at the end. The PATH entry it adds
is taken off again; no other part of the account's PATH is changed.
"""
from __future__ import annotations

import csv
import http.client
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
import winreg
from pathlib import Path

import smoke  # app/smoke.py: the Other apps checks

ROOT = Path(__file__).resolve().parent.parent
VERSION = re.search(r'\[workspace\.package\][^\[]*?\nversion = "([^"]+)"', (ROOT / "Cargo.toml").read_text()).group(1)
GATEWAY = os.environ.get("RELAY_GATEWAY_BIN") or str(ROOT / "target/debug/relay-gateway.exe")
STAND_IN = os.environ.get("RELAY_STAND_IN_BIN") or str(ROOT / "target/debug/stand-in.exe")
RELAY = os.environ.get("RELAY_BIN") or str(ROOT / "target/release/relay.exe")  # another person's computer
SETUP = Path(os.environ.get("RELAY_SETUP") or ROOT / f"target/debug/bundle/nsis/Agent Relay_{VERSION}_x64-setup.exe")
GW, UP, HOOK = 15787, 15900, 15466
ADMIN = "smoke-admin-token-0123456789"
INSTALL = Path(os.environ["LOCALAPPDATA"]) / "Agent Relay"
EXE = INSTALL / "agent-relay.exe"
BIN = INSTALL / "bin"
APP_HOME = Path(os.environ["APPDATA"]) / "Agent Relay"
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
UNINSTALL_KEY = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Agent Relay"
LINK_KEY = r"Software\Classes\relay"
results = []
wait_for = smoke.wait_for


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


def no_shot(_name):
    pass


def reg(key, name="", root=winreg.HKEY_CURRENT_USER):
    """A registry value, None when it is not there."""
    try:
        with winreg.OpenKey(root, key) as k:
            return winreg.QueryValueEx(k, name)[0]
    except OSError:
        return None


def user_path():
    return reg("Environment", "Path") or ""


def entries(path):
    return [p.strip().rstrip("\\").lower() for p in path.split(";") if p.strip()]


def on_path(folder):
    return str(folder).rstrip("\\").lower() in entries(user_path())


def app_pids():
    out = subprocess.run(["tasklist", "/FI", "IMAGENAME eq agent-relay.exe", "/FO", "CSV", "/NH"],
                         capture_output=True, text=True).stdout
    return [int(row[1]) for row in csv.reader(io.StringIO(out)) if len(row) > 1 and row[0].lower() == "agent-relay.exe"]


def link_command(url):
    """What Windows runs for a `relay://` link, from the handler the installer registered."""
    command = reg(LINK_KEY + r"\shell\open\command") or ""
    exe = re.match(r'"([^"]+)"', command)
    return [exe.group(1), url] if exe and '"%1"' in command else None


def quit_app():
    try:
        hook("/menu/quit", "POST")
    except Exception:  # noqa: BLE001 - already gone
        pass
    if not wait_for(lambda: not app_pids(), 15):
        subprocess.run(["taskkill", "/F", "/IM", "agent-relay.exe"], capture_output=True)
        wait_for(lambda: not app_pids(), 10)


def icacls(path):
    return subprocess.run(["icacls", str(path)], capture_output=True, text=True).stdout


def main():
    for p in (GATEWAY, STAND_IN, RELAY, SETUP):
        if not Path(p).exists():
            print(f"build first: {p}")
            return 2
    if INSTALL.exists() or APP_HOME.exists() or reg(LINK_KEY + r"\shell\open\command") or reg(RUN_KEY, "Agent Relay") \
            or app_pids():
        print(f"Agent Relay is installed ({INSTALL}), has a home ({APP_HOME}), a relay:// handler, start at login "
              "or a running copy here: not touching it.")
        return 2
    path_before = user_path()
    tmp = Path(tempfile.mkdtemp(prefix="relay-win-smoke-"))
    logins = tmp / "logins"
    for d in (".codex", ".claude", "shim"):
        (logins / d).mkdir(parents=True)
    # Claude Code's login as it keeps it on Windows: a file in its folder (here a TEST folder).
    (logins / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
        "accessToken": "sk-ant-oat-smoke-login-0123456789", "expiresAt": int((time.time() + 7200) * 1000),
        "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x"}}))
    (logins / ".claude" / ".claude.json").write_text(json.dumps({"oauthAccount": {
        "accountUuid": "00000000-0000-4000-8000-000000000001", "emailAddress": smoke.EMAIL}}))
    # The login renewal runs these instead of the real CLIs: they fail at once.
    fail = logins / "shim" / "fail.cmd"
    fail.write_text("@exit /b 1\r\n")
    # An npm-style claude.cmd for `relay claude`: shows what it was given, exits with 7.
    (logins / "shim" / "claude.cmd").write_text(
        "@echo off\r\necho base=%ANTHROPIC_BASE_URL%\r\necho token=%ANTHROPIC_AUTH_TOKEN%\r\n"
        "echo oauth=%CLAUDE_CODE_OAUTH_TOKEN%\r\necho args=%*\r\nexit /b 7\r\n")
    env = {k: v for k, v in os.environ.items()
           if not k.upper().startswith(("CODEX", "CLAUDE", "ANTHROPIC", "RELAY_", "AGENT_RELAY"))}
    app_env = {
        **env,
        "CODEX_HOME": str(logins / ".codex"), "CLAUDE_CONFIG_DIR": str(logins / ".claude"),
        "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}",
        "RELAY_CODEX_BIN": str(fail), "RELAY_CLAUDE_BIN": str(fail), "RELAY_TEST_HOOK": str(HOOK),
    }
    procs = []
    try:
        # 0. The per-user install, silent, as a person's double click would do it without the pages.
        out = subprocess.run([str(SETUP), "/S"], capture_output=True, text=True, timeout=300)
        check("the installer runs for this user without an administrator", out.returncode == 0
              and wait_for(lambda: EXE.is_file(), 30), (out.returncode, out.stderr))
        check("the relay command is inside, in a folder of its own", (BIN / "relay.exe").is_file()
              and sorted(p.name for p in BIN.iterdir()) == ["relay.exe"], list(BIN.iterdir()) if BIN.exists() else None)
        check("relay:// links open the app (HKCU)", link_command("relay://x") == [str(EXE), "relay://x"],
              reg(LINK_KEY + r"\shell\open\command"))
        check("it is listed under Apps for this user", reg(UNINSTALL_KEY, "DisplayVersion") == VERSION,
              reg(UNINSTALL_KEY, "DisplayVersion"))
        check("and not for the whole computer", reg(UNINSTALL_KEY, "DisplayVersion", winreg.HKEY_LOCAL_MACHINE) is None)
        out = subprocess.run([str(BIN / "relay.exe"), "--version"], capture_output=True, text=True, timeout=20)
        check("the bundled relay command runs", out.returncode == 0 and VERSION in out.stdout, out.stdout + out.stderr)

        procs.append(subprocess.Popen([STAND_IN, str(UP)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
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

        status, inv, deep = invite("Windows PC", "Riya")
        check("invite made through the admin API", status == 201, inv)

        # Another person, Sam, shares Claude Code from their own computer (the relay CLI).
        sam = tmp / "sam"
        (sam / ".claude").mkdir(parents=True)
        (sam / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
            "accessToken": "sk-ant-oat-sam-login-0123456789", "expiresAt": int((time.time() + 7200) * 1000)}}))
        senv = {**env, "CLAUDE_CONFIG_DIR": str(sam / ".claude"), "CODEX_HOME": str(sam / ".codex"),
                "RELAY_APP_HOME": str(sam / "relay"), "RELAY_CODEX_BIN": str(fail), "RELAY_CLAUDE_BIN": str(fail),
                "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}"}
        sam_link = json.loads(call("POST", "/api/invites", {"name": "Sam laptop", "person": "Sam",
                                                            "shares": {"claude": {"5h": 50, "week": 50}}}, admin)[1])["link"]
        joined = subprocess.run([RELAY, "join", sam_link], env=senv, capture_output=True, text=True, timeout=30)
        check("another person's computer joins with the relay CLI", joined.returncode == 0, joined.stderr)
        procs.append(subprocess.Popen([RELAY, "share", "--no-panel"], env=senv, stdout=open(tmp / "sam.log", "w"),
                                      stderr=subprocess.STDOUT))

        # 1. The app, opened from the Start menu (here started directly): the join screen.
        subprocess.Popen([str(EXE)], env=app_env)
        check("the app opens on the join screen", wait_for(lambda: phase() == "join", 60), "no hook" if not app_pids() else "")
        check("its home is under %APPDATA%", wait_for(lambda: (APP_HOME / "logs" / "app.log").exists(), 10)
              and not (Path.home() / ".config" / "agent-relay").exists(), APP_HOME)
        acl = icacls(APP_HOME)
        check("only this account, SYSTEM and Administrators can open the home",
              "NT AUTHORITY\\SYSTEM" in acl and "BUILTIN\\Users" not in acl and "Everyone" not in acl
              and "Authenticated Users" not in acl and "(I)" not in acl, acl)

        # 2. The invite link clicked in a browser while the app runs: a warm deep link.
        os.startfile(deep)
        check("the deep link joins and shows first run", wait_for(lambda: phase() == "welcome", 40), phase())
        check("first run greets the person from the invite", wait_for(lambda: "Riya" in (text("#welcome") or "")),
              text("#welcome"))
        key = APP_HOME / "device.key"
        acl = icacls(key)
        check("the device key is a file only this account can read", key.is_file() and "BUILTIN\\Users" not in acl
              and "Everyone" not in acl and "Authenticated Users" not in acl, acl)
        check("the admin's shares arrive for first run", wait_for(lambda: js(
            "return document.querySelectorAll('input[type=range]').length") == 4, 15))

        def lower():
            js("""for (const [p, w, v] of [['claude', '5h', 15], ['codex', 'week', 60]]) {
                    const r = document.querySelector(`input[data-p="${p}"][data-w="${w}"]`);
                    r.value = v; r.dispatchEvent(new Event('input', {bubbles: true})); r.dispatchEvent(new Event('change', {bubbles: true}));
                  } return true;""")
            return text("#share-claude-5h") == "15%"
        check("the slider shows the lowered share", wait_for(lower, 15, 1), text("#share-claude-5h"))
        check("a slider cannot go past the admin's share", text("#share-codex-week") == "20%", text("#share-codex-week"))
        page = text("main") or ""
        check("the Claude Code login is read from its folder", "Codex · not signed in" in page
              and "Claude Code · not signed in" not in page, page[:400])
        check("first run shows whose Claude login it is", text("#account-claude") == f"{smoke.EMAIL} · Claude Max 5x",
              text("#account-claude"))
        js("const a = document.querySelector('#autostart'); if (a && !a.checked) a.click(); return true;")
        click("#start")
        check("Start opens the tabs", wait_for(lambda: phase() == "main", 20), phase())
        check("the app shows sharing", wait_for(lambda: tray_state() == "sharing", 30), text("#headline"))
        check("the tray shows sharing", wait_for(lambda: hook("/tray")["state"] == "Sharing", 10), hook("/tray"))
        run = reg(RUN_KEY, "Agent Relay") or ""
        check("start at login is in HKCU Run, hidden", wait_for(lambda: reg(RUN_KEY, "Agent Relay"), 5)
              and str(EXE).lower() in run.lower() and "--hidden" in run, run)

        def donor():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return next(d for d in state["donors"] if d["name"] == "Windows PC")
        check("the gateway sees the donor ready", wait_for(lambda: donor()["state"] == "ready", 20), donor().get("state"))
        check("the gateway sees the Claude Code login", wait_for(lambda: "claude" in (donor().get("providers") or {}), 10))
        check("the lowered share reaches the gateway", wait_for(
            lambda: donor()["providers"]["claude"]["donation"]["5h"]["share"] == 15), donor()["providers"]["claude"]["donation"])

        click("#tab-account")
        check("the relay account is ready", wait_for(lambda: (text("#account-state") or "").startswith("Connected")), text("#account-state"))
        local_key = json.loads((APP_HOME / "local.json").read_text())["local_key"]
        check("the local proxy answers whoami", wait_for(lambda: call(
            "GET", "/v1/whoami", headers={"Authorization": "Bearer " + local_key}, port=47800)[0] == 200))
        installed = js("""const b = [...document.querySelectorAll('button')].find(b => /Install the relay command/.test(b.textContent));
                          if (!b) return 'no button'; b.click(); return 'clicked';""")
        check("Install the relay command puts its folder on the user PATH", installed == "clicked"
              and wait_for(lambda: on_path(BIN), 15), (installed, user_path()))
        check("and only adds that folder", entries(user_path()) == entries(path_before) + entries(str(BIN)), user_path())
        check("the window then shows where it is", wait_for(lambda: str(BIN / "relay.exe") in (text("main") or ""), 15),
              (text("main") or "")[:300])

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

        # `relay claude` in a terminal: npm's claude.cmd, with the relay's settings, its exit code back.
        term = {**env, "PATH": f"{logins / 'shim'};{env.get('PATH', '')}", "CLAUDE_CODE_OAUTH_TOKEN": "own-token"}
        out = subprocess.run([str(BIN / "relay.exe"), "claude", "say hi", "--print"], env=term,
                             capture_output=True, text=True, timeout=60)
        check("relay claude runs claude.cmd and passes its exit code back", out.returncode == 7, (out.returncode, out.stderr))
        # Its own proxy on a free port with a new key (docs/API.md), not the app's on 47800.
        check("with its own local proxy and key, and without the person's own token",
              re.search(r"base=http://127\.0\.0\.1:\d+/anthropic\b", out.stdout) is not None
              and re.search(r"token=relay-local-\S+", out.stdout) is not None
              and "oauth=" in out.stdout and "own-token" not in out.stdout, out.stdout)
        check("and its arguments as given", 'args="say hi" --print' in out.stdout, out.stdout)

        smoke.other_apps(js, click, text, no_shot, local_key, APP_HOME, check=check)

        click("#tab-computer")
        click("#pause")
        check("pause shows in the app", wait_for(lambda: tray_state() == "paused"))
        check("pause shows in the tray", wait_for(lambda: hook("/tray")["state"] == "Paused", 10), hook("/tray"))
        hook("/menu/pause", "POST")  # Resume sharing, from the tray's menu
        check("resume from the tray menu shows sharing again", wait_for(lambda: tray_state() == "sharing"))
        check("resume reaches the gateway", wait_for(lambda: donor()["state"] == "ready", 15), donor().get("state"))

        # Closing the window keeps the app in the tray.
        hook("/close", "POST")
        check("closing the window keeps the app running", wait_for(lambda: hook("/window")["visible"] is False, 10)
              and app_pids(), hook("/window"))
        # A second launch (the Start menu again) hands over to the first and shows its window.
        second = subprocess.Popen([str(EXE)], env=app_env)
        check("a second launch exits", wait_for(lambda: second.poll() is not None, 20))
        check("and leaves one app running", len(app_pids()) == 1, app_pids())
        check("which shows its window", wait_for(lambda: hook("/window")["visible"] is True, 10), hook("/window"))
        _, _, deep2 = invite("Other", "Other")
        os.startfile(deep2)

        def notice():
            return js("return (await window.__TAURI__.core.invoke('view', {midnight: 0})).notice;") or ""
        check("a later relay:// link reaches the running app, which keeps its relay",
              wait_for(lambda: "already joined" in notice(), 15), notice())

        # Quit from the tray menu, then a cold start from a relay:// link.
        quit_app()
        check("Quit ends the app", not app_pids(), app_pids())
        check("start at login stays for the next sign-in", reg(RUN_KEY, "Agent Relay"))
        shutil.rmtree(APP_HOME, ignore_errors=True)  # a fresh device for this home
        _, _, deep3 = invite("Windows PC 2", "Riya")
        # What Windows runs for the link, with this run's test settings (a click would give it
        # the desktop's own environment).
        subprocess.Popen(link_command(deep3), env=app_env)
        check("a relay:// link starts the app and joins (cold)", wait_for(lambda: phase() == "welcome", 60),
              phase() if app_pids() else "not running")
        check("needs attention until Start, in the tray", wait_for(lambda: hook("/tray")["state"] == "Attention", 10),
              hook("/tray"))
        click("#start")
        wait_for(lambda: phase() == "main", 20)
        quit_app()

        # The uninstaller, silent: the app, its link, its PATH entry and start at login go.
        out = subprocess.run([str(INSTALL / "uninstall.exe"), "/S"], capture_output=True, text=True, timeout=120)
        check("the uninstaller runs", out.returncode == 0, out.stderr)
        check("the app is gone", wait_for(lambda: not EXE.exists() and not (BIN / "relay.exe").exists(), 60),
              list(INSTALL.rglob("*")) if INSTALL.exists() else None)
        check("and its folder", wait_for(lambda: not INSTALL.exists(), 10))
        check("relay:// is no longer handled", reg(LINK_KEY + r"\shell\open\command") is None)
        check("the relay command is off the PATH", not on_path(BIN), user_path())
        check("start at login is gone", reg(RUN_KEY, "Agent Relay") is None)
        check("it is no longer listed under Apps", reg(UNINSTALL_KEY, "DisplayVersion") is None)
        check("the app's own data stays unless asked (the uninstaller's box)", APP_HOME.exists())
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
        # What the run made, if the uninstaller did not take it.
        if (INSTALL / "uninstall.exe").exists():
            subprocess.run([str(INSTALL / "uninstall.exe"), "/S"], capture_output=True, timeout=120)
            wait_for(lambda: not EXE.exists(), 60)
        if on_path(BIN):  # the uninstaller did not run: take the entry off, nothing else
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment", 0,
                                winreg.KEY_QUERY_VALUE | winreg.KEY_SET_VALUE) as k:
                value, kind = winreg.QueryValueEx(k, "Path")
                kept = ";".join(p for p in value.split(";") if p.strip().rstrip("\\").lower() != str(BIN).lower())
                winreg.SetValueEx(k, "Path", 0, kind, kept)
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as k:
                winreg.DeleteValue(k, "Agent Relay")
        except OSError:
            pass
        shutil.rmtree(APP_HOME, ignore_errors=True)
        shutil.rmtree(Path(os.environ["LOCALAPPDATA"]) / "dev.agentrelay.app", ignore_errors=True)  # WebView2's data
        now = user_path()
        print("cleaned up" + ("" if now == path_before else f" (the user PATH differs from before!\n  before: {path_before!r}\n  now:    {now!r})"))
        if all(results):
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept {tmp} for a look")
    print(f"{sum(results)}/{len(results)} passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
