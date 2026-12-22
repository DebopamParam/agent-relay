"""UI smoke run of the Agent Relay desktop app (build plan M4, M5), on Linux under Xvfb.

    cargo build --release -p relay-gateway -p relay-tests
    (cd app && ./build-linux.sh --no-bundle)
    python3 app/smoke.py [--shots docs/design/app-shots]

A dev script, kept in Python because it drives a browser and the app over WebDriver; the
product's tests are Rust (`cargo test`). The stand-in provider is the Rust `stand-in` binary
of the test harness (tests/src/bin/stand-in.rs).

It starts the Rust gateway and a stand-in provider, makes a real invite through the admin
API, opens the invite page in a headless browser for the Open in Agent Relay link, and drives
the built app (target/release/agent-relay) over WebDriver (tauri-driver and WebKitWebDriver):
the join screen, then a launch with the page's relay:// deep link, first run with a lowered
share, Start, the three tabs, a request through the local proxy that another person's
computer serves, pause and resume, Send logs, the offline state once the gateway stops, and,
with the gateway back, the Update required screen once the admin requires a newer version.
Throwaway homes only: HOME, XDG_*, CODEX_HOME and CLAUDE_CONFIG_DIR point into a temporary
folder holding stand-in logins.

Needs: Xvfb, dbus-run-session, WebKitWebDriver (apt: webkitgtk-webdriver), tauri-driver
(cargo install tauri-driver), target/release/relay (built with the app), and a headless
Chrome or Chromium for the invite page (RELAY_CHROME, else chrome-headless-shell, chromium or
google-chrome on PATH). Exit code 0 means every check passed.
"""
from __future__ import annotations

import base64
import http.client
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GATEWAY = os.environ.get("RELAY_GATEWAY_BIN") or str(ROOT / "target/release/relay-gateway")
APP = os.environ.get("RELAY_APP_BIN") or str(ROOT / "target/release/agent-relay")
RELAY = os.environ.get("RELAY_BIN") or str(ROOT / "target/release/relay")
STAND_IN = os.environ.get("RELAY_STAND_IN_BIN") or str(ROOT / "target/release/stand-in")
CHROME = os.environ.get("RELAY_CHROME") or next(
    (p for p in map(shutil.which, ("chrome-headless-shell", "chromium", "chromium-browser", "google-chrome")) if p), None)
DRIVER = shutil.which("tauri-driver") or str(Path.home() / ".cargo/bin/tauri-driver")
SHOTS = Path(sys.argv[sys.argv.index("--shots") + 1]) if "--shots" in sys.argv else None
GW, UP, WD = 15787, 15900, 15444
CODEX_USAGE = {"user-a": (0, 28), "user-b": (100, 16)}
ADMIN = "smoke-admin-token-0123456789"
EMAIL = "riya.smoke@example.com"  # the stand-in Claude login's display email
results = []


class CodexUsageHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        user = self.headers.get("Authorization", "").removeprefix("Bearer smoke-codex-")
        if (self.path != "/wham/usage" or user not in CODEX_USAGE
                or self.headers.get("ChatGPT-Account-Id") != "ws-smoke"
                or self.headers.get("User-Agent") != "codex_cli_rs"):
            return self.send_error(401)
        short, week = CODEX_USAGE[user]
        now = int(time.time())
        body = json.dumps({"rate_limit": {
            "limit_reached": short == 100,
            "primary_window": {"used_percent": short, "limit_window_seconds": 18000, "reset_at": now + 3600},
            "secondary_window": {"used_percent": week, "limit_window_seconds": 604800, "reset_at": now + 432000},
        }}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


def check(name, ok, detail=""):
    ok = bool(ok)
    results.append(ok)
    print(("PASS " if ok else "FAIL ") + name + (f"  ({detail})" if detail and not ok else ""), flush=True)
    return ok


def call(method, path, body=None, headers=None, port=GW, timeout=30):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    raw = json.dumps(body).encode() if body is not None else None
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


class WebDriver:
    """The few W3C WebDriver calls the run needs, over plain HTTP."""

    def __init__(self, port):
        self.port, self.sid = port, None

    def req(self, method, path, body=None):
        status, raw, _ = call(method, path, body, port=self.port, timeout=120)
        data = json.loads(raw or b"{}")
        if status >= 400:
            raise RuntimeError(f"webdriver {method} {path}: {status} {data.get('value')}")
        return data.get("value")

    def start(self, args):
        caps = {"capabilities": {"alwaysMatch": {"tauri:options": {"application": APP, "args": args}}}}
        self.sid = self.req("POST", "/session", caps)["sessionId"]

    def quit(self):
        if self.sid:
            try:
                self.req("DELETE", f"/session/{self.sid}")
            except Exception:  # noqa: BLE001
                pass
            self.sid = None

    def js(self, script, *args):
        return self.req("POST", f"/session/{self.sid}/execute/sync", {"script": script, "args": list(args)})

    def click(self, css):
        return self.js("const e = document.querySelector(arguments[0]); if (!e) return false; e.click(); return true;", css)

    def text(self, css):
        return self.js("const e = document.querySelector(arguments[0]); return e ? e.textContent : null;", css)

    def shot(self, name):
        if SHOTS is None:
            return
        SHOTS.mkdir(parents=True, exist_ok=True)
        png = base64.b64decode(self.req("GET", f"/session/{self.sid}/screenshot"))
        path = SHOTS / f"{name}.png"
        path.write_bytes(png)
        # Small files: 8-bit palette when ImageMagick is there, without dithering (it speckles
        # the dark theme's subtle tones).
        if shutil.which("convert"):
            subprocess.run(["convert", str(path), "-strip", "-dither", "None", "-colors", "128", f"PNG8:{path}"], check=False)
        print(f"     screenshot {path.relative_to(ROOT) if path.is_relative_to(ROOT) else path}", flush=True)


def phase(wd):
    return wd.js("return document.body.dataset.phase || null;")


def invite_page(url, tmp):
    """The invite page as a browser shows it: (the Open in Agent Relay link, the page text)."""
    import re
    out = subprocess.run([CHROME, "--headless", "--no-sandbox", "--disable-gpu", f"--user-data-dir={tmp / 'chrome'}",
                          "--virtual-time-budget=5000", "--dump-dom", url], capture_output=True, text=True, timeout=60)
    dom = out.stdout
    m = re.search(r'id="openlink"[^>]*href="([^"]+)"|href="([^"]+)"[^>]*id="openlink"', dom)
    href = (m.group(1) or m.group(2)).replace("&amp;", "&") if m else None
    text = re.sub(r"<[^>]+>", " ", dom)
    return href, " ".join(text.split())


def tray(wd):
    return wd.js("const e = document.querySelector('#tray-state'); return e ? e.dataset.state : null;")


# Copies go to a list instead of the clipboard, so the run can read what a Copy button gave.
SPY = """window.__copied = [];
  const w = async (t) => { window.__copied.push(t); };
  try { navigator.clipboard.writeText = w; } catch (_) { }
  if (!navigator.clipboard || navigator.clipboard.writeText !== w) Object.defineProperty(navigator, 'clipboard', { value: { writeText: w }, configurable: true });
  return true;"""


def copied(js, field):
    """Clicks the Copy button of the field `field` (a CSS selector); what it copied."""
    js(f"window.__copied = []; document.querySelector({json.dumps(field + ' .copy')}).click(); return true;")
    wait_for(lambda: js("return window.__copied.length") > 0, 5)
    return js("return window.__copied[0] || null;")


def other_apps(js, click, text, shot, key, app_home, check=check):
    """The Other apps tab: the prompt for the person's agent naming the skill the app keeps in
    its folder (written there for this version), Copy skill, the account to set up by hand with its key masked until shown (Copy
    always gives the real key), and the check, which names the line for the admin when the
    gateway does not know the app's Codex client name. smoke-mac.py runs it too, with its own
    `check`."""
    click("#tab-apps")
    check("the Other apps tab opens", wait_for(lambda: text("#agent-prompt") is not None), text("main")[:200] if text("main") else None)
    js(SPY)
    skill = Path(app_home) / "skills" / "agent-relay-account" / "SKILL.md"
    named = f'"{skill}"' if " " in str(skill) else str(skill)
    prompt = f"Read the skill at {named} and follow it to set up Agent Relay as a separate account in T3 Code."
    check("the prompt names the skill in the app's folder and the app", text("#agent-prompt code") == prompt, text("#agent-prompt code"))
    check("Copy gives the prompt", copied(js, "#agent-prompt") == prompt)
    check("the app wrote the skill there, as this version has it",
          skill.is_file() and skill.read_text() == (ROOT / "skills/agent-relay-account/SKILL.md").read_text()
          and (skill.parent / "references" / "t3code.md").is_file())
    whole = copied(js, "#copy-skill") or ""
    check("Copy skill gives the skill with its references", whole.startswith("---\nname: agent-relay-account\n")
          and "===== references/t3code.md =====" in whole, whole[:200])
    # T3 Code runs codex app-server as "T3 Code", which this gateway does not list.
    check("the check names the line for the admin", wait_for(lambda: text("#admin-line code") == "RELAY_CODEX_CLIENTS=T3 Code", 30),
          text("#check-result"))
    check("Copy gives the admin line", copied(js, "#admin-line") == "RELAY_CODEX_CLIENTS=T3 Code")
    js("document.querySelector('#admin-line').scrollIntoView({block: 'center'}); return true;")
    time.sleep(1.6)  # the Copy buttons say Copy again
    shot("10a-other-apps-check")
    js("window.scrollTo(0, 0); return true;")
    check("the local address shows running", text("#apps-proxy-state") == "Running", text("#apps-proxy-state"))
    time.sleep(1.6)  # the Copy buttons say Copy again
    shot("10-other-apps")
    click('#app-chips [data-k="Zed"]')
    check("picking an app changes the prompt", wait_for(lambda: (text("#agent-prompt code") or "").endswith("account in Zed.")),
          text("#agent-prompt code"))
    click('#app-chips [data-k="Other"]')
    check("with the Codex CLI's own name every check passes",
          wait_for(lambda: js("return document.querySelector('#check-result').dataset.ok") == "true", 30), text("#check-result"))
    block = text("#account-block code") or ""
    check("the account's key is masked", "ANTHROPIC_AUTH_TOKEN=relay-local-••••" in block and key not in block, block)
    real = copied(js, "#account-block") or ""
    check("Copy gives the account with the real key", f"ANTHROPIC_AUTH_TOKEN={key}" in real and real.startswith("home ")
          and "ANTHROPIC_API_KEY=" in real and "CLAUDE_CONFIG_DIR=" in real, real)
    command = copied(js, "#account-command") or ""
    if os.name == "nt":  # a PowerShell line that puts the variables back afterwards
        shell = (command.startswith("& { $keep = @{}") and f"$env:ANTHROPIC_AUTH_TOKEN = '{key}'" in command
                 and "; claude } finally {" in command)
    else:
        shell = command.startswith("env -u") and f"ANTHROPIC_AUTH_TOKEN={key}" in command and command.endswith(" claude")
    check("Copy gives the shell command with the real key", shell, command)
    click("#reveal")
    check("Show key shows it", wait_for(lambda: key in (text("#account-block code") or "")))
    click('#agent-chips [data-k="codex"]')
    check("the Codex account has its home and key", wait_for(lambda: f"AGENT_RELAY_KEY={key}" in (text("#account-block code") or "")
                                                             and "CODEX_HOME=" in (text("#account-block code") or "")))
    click("#reveal")
    check("Hide key masks it again", wait_for(lambda: key not in (text("#account-block code") or "")))
    js("window.scrollTo(0, document.body.scrollHeight); return true;")
    time.sleep(0.3)
    shot("10b-other-apps-setup")
    js("window.scrollTo(0, 0); return true;")


def main():
    if not all(Path(p).exists() for p in (GATEWAY, APP, STAND_IN)) or not Path(DRIVER).exists():
        print(f"build first: {GATEWAY}, {APP}, {STAND_IN}, and tauri-driver ({DRIVER})")
        return 2
    tmp = Path(tempfile.mkdtemp(prefix="relay-app-smoke-"))
    home = tmp / "home"
    for d in (".config", ".local/share", ".cache", "Downloads", ".codex", ".claude", ".claude-work"):
        (home / d).mkdir(parents=True)
    # Stand-in logins (never real ones): Claude valid for two hours, Codex absent.
    (home / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
        "accessToken": "sk-ant-oat-smoke-login-0123456789", "expiresAt": int((time.time() + 7200) * 1000),
        "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x"}}))
    (home / ".claude-work" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
        "accessToken": "sk-ant-oat-smoke-extra-0123456789", "expiresAt": int((time.time() + 7200) * 1000)}}))
    # Claude Code names the login's account in its settings file ($CLAUDE_CONFIG_DIR/.claude.json).
    (home / ".claude" / ".claude.json").write_text(json.dumps({"numStartups": 3, "oauthAccount": {
        "accountUuid": "00000000-0000-4000-8000-000000000001", "emailAddress": EMAIL,
        "organizationUuid": "00000000-0000-4000-8000-000000000002", "displayName": "Riya"}}))
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CODEX", "CLAUDE", "ANTHROPIC", "RELAY_", "XDG_"))}
    env.update({
        "HOME": str(home), "XDG_CONFIG_HOME": str(home / ".config"), "XDG_DATA_HOME": str(home / ".local/share"),
        "XDG_CACHE_HOME": str(home / ".cache"), "XDG_DOWNLOAD_DIR": str(home / "Downloads"),
        "CODEX_HOME": str(home / ".codex"), "CLAUDE_CONFIG_DIR": str(home / ".claude"),
        "AGENT_RELAY_CODEX_UPSTREAM": f"http://127.0.0.1:{UP}", "AGENT_RELAY_CLAUDE_UPSTREAM": f"http://127.0.0.1:{UP}",
        "RELAY_CODEX_BIN": "/bin/false", "RELAY_CLAUDE_BIN": "/bin/false",
        "NO_AT_BRIDGE": "1", "LIBGL_ALWAYS_SOFTWARE": "1", "WEBKIT_DISABLE_COMPOSITING_MODE": "1",
    })
    app_home = home / ".config" / "agent-relay"
    usage_server = ThreadingHTTPServer(("127.0.0.1", 0), CodexUsageHandler)
    threading.Thread(target=usage_server.serve_forever, daemon=True).start()
    env["AGENT_RELAY_CODEX_USAGE_UPSTREAM"] = f"http://127.0.0.1:{usage_server.server_port}/wham/usage"
    procs = []
    wd = WebDriver(WD)
    try:
        procs.append(subprocess.Popen([STAND_IN, str(UP)], env=env,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        gw = subprocess.Popen([GATEWAY], env={**env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW),
                                               "RELAY_DATA": str(tmp / "data"), "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}"},
                              stdout=open(tmp / "gateway.log", "w"), stderr=subprocess.STDOUT)
        procs.append(gw)
        check("gateway starts", wait_for(lambda: call("GET", "/health")[0] == 200))
        cookie = call("POST", "/api/login", {"token": ADMIN})[2].getheader("Set-Cookie").split(";")[0]
        admin = {"Cookie": cookie}
        status, raw, _ = call("POST", "/api/invites", {
            "name": "Desk PC", "person": "Riya", "uses": True,
            "shares": {"claude": {"5h": 90, "week": 10}, "codex": {"5h": 30, "week": 20}}}, admin)
        invite = json.loads(raw)
        check("invite made through the admin API", status == 201, raw[:200])
        deep = "relay://join/{}?gateway={}".format(invite["token"], urllib.parse.quote(f"http://127.0.0.1:{GW}", safe=""))
        if CHROME:
            href, text = invite_page(invite["link"], tmp)
            check("the invite page shows who it is for", "Invite for Riya" in text and "Desk PC" in text, text[:300])
            check("the invite page links to the app with the invite", href == deep, href)
            check("the invite page offers the Linux download", "Download for" in text or "No downloads" in text, text[:300])
        else:
            print("SKIP invite page: no headless Chrome (set RELAY_CHROME)")
        status, raw, _ = call("POST", "/v2/invite", {"invite": "inv_" + "x" * 43})
        check("a wrong invite is unknown to the page", status == 404, status)

        # Another person, Sam, shares Claude Code from their own computer (the relay CLI).
        sam = tmp / "sam"
        (sam / ".claude").mkdir(parents=True)
        (sam / ".claude" / ".credentials.json").write_text(json.dumps({"claudeAiOauth": {
            "accessToken": "sk-ant-oat-sam-login-0123456789", "expiresAt": int((time.time() + 7200) * 1000)}}))
        senv = {**env, "HOME": str(sam), "CLAUDE_CONFIG_DIR": str(sam / ".claude"), "CODEX_HOME": str(sam / ".codex"),
                "RELAY_APP_HOME": str(sam / "relay")}
        sam_link = json.loads(call("POST", "/api/invites", {"name": "Sam laptop", "person": "Sam",
                                                            "shares": {"claude": {"5h": 50, "week": 50}}}, admin)[1])["link"]
        joined = subprocess.run([RELAY, "join", sam_link], env=senv, capture_output=True, text=True, timeout=30)
        check("another person's computer joins with the relay CLI", joined.returncode == 0, joined.stderr)
        procs.append(subprocess.Popen([RELAY, "share", "--no-panel"], env=senv, stdout=open(tmp / "sam.log", "w"),
                                      stderr=subprocess.STDOUT))

        # Private Circle CLI display-name smoke in a throwaway home (unnamed -> set -> rename -> multibyte -> 41-char reject).
        cenv = {**env, "RELAY_APP_HOME": str(tmp / "circle-cli")}
        c_create = subprocess.run([RELAY, "circle", "create", "Smoke Club", "--json"], env=cenv, capture_output=True, text=True, timeout=30)
        c_created = json.loads(c_create.stdout) if c_create.returncode == 0 else {}
        check("circle CLI creates an unnamed circle", c_create.returncode == 0 and c_created.get("my_name") == "" and c_created.get("joined_name") == "", c_create.stderr or c_create.stdout)
        c_set = subprocess.run([RELAY, "circle", "name", "Sam", "--json"], env=cenv, capture_output=True, text=True, timeout=30)
        c_named = json.loads(c_set.stdout) if c_set.returncode == 0 else {}
        check("circle CLI sets display name and latches joined_name", c_set.returncode == 0 and c_named.get("my_name") == "Sam" and c_named.get("joined_name") == "Sam", c_set.stderr or c_set.stdout)
        c_ren = subprocess.run([RELAY, "circle", "my_name", "Samuel", "--json"], env=cenv, capture_output=True, text=True, timeout=30)
        c_renamed = json.loads(c_ren.stdout) if c_ren.returncode == 0 else {}
        check("circle CLI alias renames while keeping joined_name", c_ren.returncode == 0 and c_renamed.get("my_name") == "Samuel" and c_renamed.get("joined_name") == "Sam", c_ren.stderr or c_ren.stdout)
        c_mb = subprocess.run([RELAY, "circle", "name", "王" * 22, "--json"], env=cenv, capture_output=True, text=True, timeout=30)
        check("circle CLI accepts 22 multibyte characters (66 UTF-8 bytes)", c_mb.returncode == 0 and json.loads(c_mb.stdout).get("my_name") == "王" * 22, c_mb.stderr or c_mb.stdout)
        c_long = subprocess.run([RELAY, "circle", "name", "x" * 41, "--json"], env=cenv, capture_output=True, text=True, timeout=30)
        check("circle CLI rejects 41-character display names", c_long.returncode != 0, c_long.stdout)
        subprocess.run([RELAY, "circle", "leave", "--json"], env=cenv, capture_output=True, text=True, timeout=30)

        display = ":%d" % (90 + os.getpid() % 9)
        procs.append(subprocess.Popen(["Xvfb", display, "-screen", "0", "1600x1000x24", "-nolisten", "tcp"],
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        env["DISPLAY"] = display
        time.sleep(1)
        # Its own process group: stopping dbus-run-session alone leaves the driver running.
        procs.append(subprocess.Popen(["dbus-run-session", "--", DRIVER, "--port", str(WD), "--native-port", str(WD + 1)],
                                      env=env, stdout=open(tmp / "driver.log", "w"), stderr=subprocess.STDOUT,
                                      start_new_session=True))
        check("tauri-driver starts", wait_for(lambda: call("GET", "/status", port=WD)[0] == 200))

        # 1. Without a link: the join screen.
        wd.start([])
        check("the app opens on the join screen", wait_for(lambda: phase(wd) == "join"), phase(wd))
        check("the join screen asks for the invite link", wait_for(lambda: wd.text("#invite") is not None
                                                                     or wd.js("return !!document.querySelector('#invite')")))
        check("Circles is available without a gateway", wd.js("return !!document.querySelector('#tab-circles')"))
        wd.js("document.querySelector('#tab-circles').click()")
        check("Circles offers local creation", wait_for(lambda: wd.js("return !!document.querySelector('#circle-create')")))
        wd.shot("1-join")
        wd.quit()
        wait_for(lambda: False, 1)

        # 2. Launched with the invite as a deep link, as the browser would: joins by itself.
        wd.start([deep])
        check("the deep link joins and shows first run", wait_for(lambda: phase(wd) == "welcome", 30), phase(wd))
        check("first run greets the person from the invite", wait_for(lambda: "Riya" in (wd.text("#welcome") or "")),
              wd.text("#welcome"))
        check("the device key is mode 600", (app_home / "device.key").stat().st_mode & 0o777 == 0o600)
        check("the admin's shares arrive for first run", wait_for(lambda: wd.js(
            "return document.querySelectorAll('input[type=range]').length") == 6, 15))
        shares = wd.js("return [...document.querySelectorAll('input[type=range]')].map(r => [r.dataset.p, r.dataset.w, r.max, r.value])")
        check("each login starts at 70% or its cap", sorted(shares) == sorted([
            ["claude", "5h", "90", "70"], ["claude", "week", "10", "10"],
            ["claude", "5h", "90", "70"], ["claude", "week", "10", "10"],
            ["codex", "5h", "30", "30"], ["codex", "week", "20", "20"]]), shares)
        extra = wd.js("""const row = [...document.querySelectorAll('.login-list li')].find(r => r.textContent.includes('.claude-work'));
                          return row ? '#' + row.querySelector('.val').id : null;""")
        check("the extra account has its own share controls", bool(extra))
        extra_row = "document.querySelector(arguments[0]).closest('li')"
        switch = f"{extra_row}.querySelector('[role=switch]')"
        check("an unshared login shows Share Off", wd.js(
            f"return {switch}.getAttribute('aria-checked') === 'false' && {switch}.textContent.includes('Off');", extra))
        wd.js(f"{switch}.click(); return true;", extra)
        check("the extra account can be switched On", wait_for(lambda: wd.js(
            f"return {switch}.getAttribute('aria-checked') === 'true' && {switch}.textContent.includes('On') && !{extra_row}.querySelector('input[type=range]').disabled;", extra)))
        wd.js(f"{switch}.click(); return true;", extra)
        check("switching the login Off disables its controls", wait_for(lambda: wd.js(
            f"return {switch}.getAttribute('aria-checked') === 'false' && {extra_row}.querySelector('input[type=range]').disabled;", extra)))
        wd.js(f"{switch}.click(); return true;", extra)
        check("the extra login can be switched back On", wait_for(lambda: wd.js(
            f"return !{extra_row}.querySelector('input[type=range]').disabled;", extra)))
        wd.js(f"""const r = {extra_row}.querySelector('input[data-w="5h"]');
                   r.value = 85; r.dispatchEvent(new Event('input', {{bubbles: true}}));
                   r.dispatchEvent(new Event('change', {{bubbles: true}})); return true;""", extra)
        check("the extra account can raise its share above 70%", wait_for(lambda: wd.text(extra) == "85%"))
        # Lower Claude's 5-hour share to 15; try to raise Codex's weekly past the admin's 20.
        wd.js("""for (const [p, w, v] of [['claude', '5h', 15], ['codex', 'week', 60]]) {
                   const r = document.querySelector(`input[data-p="${p}"][data-w="${w}"]`);
                   r.value = v; r.dispatchEvent(new Event('input', {bubbles: true})); r.dispatchEvent(new Event('change', {bubbles: true}));
                 } return true;""")
        check("the slider shows the lowered share", wait_for(lambda: wd.text("#share-claude-5h") == "15%"), wd.text("#share-claude-5h"))
        check("a slider cannot go past the admin's share", wd.text("#share-codex-week") == "20%", wd.text("#share-codex-week"))
        check("logins not in use fold away", wd.js(
            "const d = document.querySelector('details.idle-logins'); return !!d && !d.open && d.textContent.includes('Codex')"))
        wd.click("details.idle-logins summary")
        check("the fold opens on a click", wait_for(lambda: wd.js("return document.querySelector('details.idle-logins').open")))
        check("Codex shows as not signed in", wd.js("""
            return [...document.querySelectorAll('.login-list li')].some(row =>
                row.querySelector('.agent.codex') && row.textContent.includes('not signed in'));
        """))
        check("first run shows whose Claude login it is", wd.text("#account-claude") == f"{EMAIL} · Claude Max 5x",
              wd.text("#account-claude"))
        check("no account line for a login that is not there", wd.text("#account-codex") is None)
        check("account email is blurred by default", wd.js(
            "return getComputedStyle(document.querySelector('#account-claude .email span')).filter.startsWith('blur(')"))
        wd.click('#account-claude button[aria-label="Show email"]')
        check("account email can be revealed", wd.js(
            "return getComputedStyle(document.querySelector('#account-claude .email span')).filter === 'none'"))
        wd.click('#account-claude button[aria-label="Hide email"]')
        wd.shot("2-first-run")
        wd.js("window.scrollTo(0, document.body.scrollHeight); return true;")
        time.sleep(0.3)
        wd.shot("2b-first-run-start")
        wd.click("#start")
        check("Start opens the tabs", wait_for(lambda: phase(wd) == "main", 20), phase(wd))
        check("the app shows sharing", wait_for(lambda: wd.js("return document.querySelector('#tray-state').dataset.state") == "sharing", 30),
              wd.text("#headline"))

        def donor():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return next(d for d in state["donors"] if d["name"] == "Desk PC")
        check("the gateway sees the donor ready", wait_for(lambda: donor()["state"] == "ready", 20), donor().get("state"))
        check("the lowered share reaches the gateway", wait_for(
            lambda: donor()["providers"]["claude"]["donation"]["5h"]["share"] == 15), donor()["providers"]["claude"]["donation"])
        check("the owner can set a share at the cap", donor()["providers"]["codex"]["donation"]["week"]["share"] == 20)
        owner = json.loads((app_home / "owner.json").read_text())
        check("the owner's shares are saved within their caps",
              owner["shares"] == {"claude": {"5h": 15.0}, "codex": {"week": 20.0}}, owner["shares"])
        check("This computer shows whose Claude login it is", wd.text("#account-claude") == f"{EMAIL} · Claude Max 5x",
              wd.text("#account-claude"))
        wd.shot("3-this-computer")
        wd.js("document.querySelector('#account-claude').scrollIntoView({block: 'center'}); return true;")
        time.sleep(0.3)
        wd.shot("3b-this-computer-logins")
        wd.js("window.scrollTo(0, 0); return true;")
        options = ".accounts .login-options"
        check("share sliders are tucked away on the main screen", wd.js(
            "return !document.querySelector('.accounts details[open] input[type=range]')"))
        wd.click(options + " summary")
        check("Adjust shares opens the selected account's controls", wd.js(
            "return document.querySelector('.accounts details[open] input[type=range]').getBoundingClientRect().width > 0"))
        wd.click(options + " summary")
        # WebKitGTK exposes the standard W3C window rect commands through tauri-driver.
        rect_path = f"/session/{wd.sid}/window/rect"
        compact = wd.req("GET", rect_path)
        wd.req("POST", rect_path, {"width": 1540, "height": 940})
        check("wide navigation sits beside the login cards", wait_for(lambda: wd.js("""
            const nav = document.querySelector('.navigation').getBoundingClientRect();
            const cards = [...document.querySelectorAll('.accounts > .login-list > li')];
            return nav.right <= cards[0].getBoundingClientRect().left && cards.length >= 2
              && cards[0].offsetTop === cards[1].offsetTop
              && document.documentElement.scrollWidth <= window.innerWidth;
        """)))
        wd.shot("desktop-sharing")
        wd.req("POST", rect_path, {"width": compact["width"], "height": compact["height"]})
        check("compact navigation returns above the accounts", wait_for(lambda: wd.js("""
            return document.querySelector('.tabs').getBoundingClientRect().bottom <=
              document.querySelector('.accounts').getBoundingClientRect().top &&
              document.documentElement.scrollWidth <= window.innerWidth;
        """)))

        check("the admin can show the Pool tab", call("POST", "/api/pool-view", {"on": True}, admin)[0] == 200)
        check("the Pool tab opens and shows the board", wait_for(lambda: wd.click("#tab-pool"))
              and wait_for(lambda: wd.text("#pool-board") is not None))
        check("the Pool tab leaves out this person's own logins", wait_for(lambda: wd.js("""
            const card = document.querySelector('#pool-claude');
            const rows = card ? [...card.querySelectorAll('li b')].map(b => b.textContent) : [];
            return !!card && !rows.includes('Riya') && !card.textContent.includes('(yours)')
              && (rows.length > 0 || card.textContent.includes('Nobody else is sharing'));
        """)), wd.text("#pool-claude"))
        check("the Pool tab leads with the person's own tokens left", wd.js("""
            const first = document.querySelector('#pool-budget');
            return !!first && first === document.querySelector('main .card') && /left of 20\\.0M/.test(first.textContent)
              && /left of 100\\.0M/.test(first.textContent) && !document.body.textContent.includes('left for you');
        """), wd.text("#pool-budget"))

        def map_layout():
            return wd.js("""
                const map = document.querySelector('#pool-board .map');
                const consumer = map.querySelector('.col-c .node');
                const donor = map.querySelector('.col-d .node');
                const hub = map.querySelector('.hub');
                const visible = (el) => el && el.getBoundingClientRect().width > 0;
                if (![consumer, donor, hub, hub.querySelector('em'), consumer.querySelector('.ring'),
                      donor.querySelector('.ring'), donor.querySelector('.agents')].every(visible)) return null;
                const c = consumer.getBoundingClientRect(), d = donor.getBoundingClientRect();
                const h = hub.getBoundingClientRect(), bounds = map.getBoundingClientRect();
                if (!(bounds.left < c.left && c.right < h.left && h.right < d.left && d.right < bounds.right
                      && document.documentElement.scrollWidth <= window.innerWidth)) return null;
                const ends = [...map.querySelectorAll('.wire .base')].map(path => {
                    const first = path.getPointAtLength(0), last = path.getPointAtLength(path.getTotalLength());
                    return last.x - first.x;
                });
                return ends.length >= 2 && ends.every(width => width > 2)
                    ? [c.height, h.width] : null;
            """)

        check("the Pool map keeps its gateway, wires and meters in a window",
              wait_for(map_layout, 4))
        windowed_map = map_layout()
        wd.js("document.querySelector('#pool-board').scrollIntoView({block: 'start'});")
        wd.shot("pool-map-windowed")
        wd.req("POST", rect_path, {"width": 1540, "height": 940})
        check("the Pool map scales up its cards and gateway in a wide window",
              wait_for(lambda: windowed_map and (wide := map_layout())
                       and all(w > n for w, n in zip(wide, windowed_map)), 4))
        wd.js("document.querySelector('#pool-board').scrollIntoView({block: 'start'});")
        wd.shot("pool-map-wide")
        wd.req("POST", rect_path, {"width": 380, "height": compact["height"]})
        check("all five tabs fit the minimum documented width", wait_for(lambda: wd.js("""
            const tabs = document.querySelector('.tabs');
            return window.innerWidth === 380 && tabs.children.length === 5 &&
                tabs.scrollWidth <= tabs.clientWidth &&
                document.documentElement.scrollWidth <= window.innerWidth;
        """)))
        check("the Pool map keeps all three connected columns at the minimum width", wait_for(map_layout, 4))
        wd.js("document.querySelector('#pool-board').scrollIntoView({block: 'start'});")
        wd.shot("pool-map-compact")
        wd.req("POST", rect_path, {"width": compact["width"], "height": compact["height"]})
        check("the Pool tab omits the login email", wd.js("return !document.body.textContent.includes(arguments[0]);", EMAIL))
        wd.click("#tab-computer")
        check("the Logins list still blurs the email", wd.js(
            "return getComputedStyle(document.querySelector('#account-claude .email span')).filter.startsWith('blur(')"))

        wd.click("#tab-account")
        check("the relay account is ready", wait_for(lambda: (wd.text("#account-state") or "").startswith("Connected")), wd.text("#account-state"))
        check("the local proxy runs", wd.text("#proxy-state") == "Running")
        key = json.loads((app_home / "local.json").read_text())["local_key"]
        check("the local proxy answers whoami", wait_for(lambda: call(
            "GET", "/v1/whoami", headers={"Authorization": "Bearer " + key}, port=47800)[0] == 200))
        wd.shot("4-relay-account")
        # A request from this computer: served by Sam's computer, never by Riya's own.
        def sam_ready():
            state = json.loads(call("GET", "/api/state", headers=admin)[1])
            return any(d["name"] == "Sam laptop" and d["state"] == "ready" for d in state["donors"])
        check("the other person's computer is ready", wait_for(sam_ready, 20))
        before = len(json.loads(call("GET", "/", port=UP)[1]))
        body = {"model": "claude-opus-5-5", "stream": True, "max_tokens": 64, "system": "be brief",
                "messages": [{"role": "user", "content": "hi"}]}
        status, raw, _ = call("POST", "/anthropic/v1/messages?beta=true", body, {
            "Authorization": "Bearer " + key, "X-Claude-Code-Session-Id": "smoke-1", "anthropic-version": "2023-06-01",
            "anthropic-beta": "claude-code-20250219", "User-Agent": "claude-cli/2.1.310 (external, cli)", "x-app": "cli"},
            port=47800, timeout=60)
        seen = json.loads(call("GET", "/", port=UP)[1])[before:]
        check("a request through the app is served by another person's computer", status == 200 and seen
              and all("sam-login" in (h.get("authorization") or "") for h in seen),
              (status, raw[:200], [h.get("authorization") for h in seen]))

        other_apps(wd.js, wd.click, wd.text, wd.shot, key, app_home)

        wd.click("#tab-computer")
        wd.click("#pause")
        check("pause shows in the app", wait_for(lambda: wd.js("return document.querySelector('#tray-state').dataset.state") == "paused"))
        check("pause reaches the gateway", wait_for(lambda: donor()["state"] == "paused" or donor()["paused_by"] == "owner", 15),
              donor().get("state"))
        wd.shot("5-paused")
        wd.click("#pause")
        check("resume shows sharing again", wait_for(lambda: wd.js("return document.querySelector('#tray-state').dataset.state") == "sharing"))
        check("resume reaches the gateway", wait_for(lambda: donor()["state"] == "ready", 15), donor().get("state"))

        wd.click("#tab-settings")
        check("settings show the gateway", wait_for(lambda: wd.text("#gateway") == f"http://127.0.0.1:{GW}"))
        wd.click("#send-logs")
        check("Send logs uploads to the gateway",
              wait_for(lambda: "Sent to your relay admin" in (wd.text("#logs-result") or ""), 30), wd.text("#logs-result"))
        state = json.loads(call("GET", "/api/state", headers=admin)[1])
        uploads = state["v2"].get("logs") or []
        if check("the upload is listed for the admin", len(uploads) == 1, uploads):
            status, raw, _ = call("GET", uploads[0]["url"], headers=admin)
            z = zipfile.ZipFile(io.BytesIO(raw))
            log = z.read("app.log").decode()
            check("the zip holds the app log and no login", status == 200 and "app session started" in log
                  and "sk-ant-oat" not in log and invite["token"] not in log, log[-300:])
            check("the login's email is not in the uploaded log", EMAIL not in log)
        check("the admin snapshot labels the shared login", EMAIL in json.dumps(state))
        check("the login's email stays out of gateway logs and disk",
              EMAIL not in (tmp / "gateway.log").read_text(errors="replace")
              and all(EMAIL not in f.read_text(errors="replace") for f in (tmp / "data").rglob("*.json")))
        wd.shot("6-settings")

        # Two colleagues' Codex seats in one ChatGPT workspace share its account_id but are two
        # logins; a copy of one seat is still one. (Stand-in tokens, never real ones.)
        def seat(name, user, email):
            b64 = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
            claims = {"email": email, "https://api.openai.com/auth": {
                "chatgpt_plan_type": "team", "chatgpt_account_id": "ws-smoke", "chatgpt_user_id": user}}
            (home / name).mkdir()
            (home / name / "auth.json").write_text(json.dumps({"tokens": {
                "id_token": f"{b64({})}.{b64(claims)}.smoke", "access_token": f"smoke-codex-{user}", "account_id": "ws-smoke"}}))
        seat(".codex-seat-a", "user-a", "seat.a@example.com")
        seat(".codex-seat-b", "user-b", "seat.b@example.com")
        seat(".codex-seat-copy", "user-a", "seat.a@example.com")
        wd.click("#tab-computer")
        seats = lambda: [n for n in (".codex-seat-a", ".codex-seat-b", ".codex-seat-copy")
                         if wd.js("return [...document.querySelectorAll('.login-list li .sub')].some(e => e.textContent.split(' · ')[0].trim().endsWith(arguments[0]))", n)]
        check("two seats of one ChatGPT workspace show as two logins", wait_for(
            lambda: seats() == [".codex-seat-a", ".codex-seat-b"], 40, 2), seats())
        for email, (short, week) in zip(("seat.a@example.com", "seat.b@example.com"), CODEX_USAGE.values()):
            row = """
                const row = [...document.querySelectorAll('.login-list li')].find(r =>
                    r.querySelector('.acct')?.textContent.includes(arguments[0]));
            """
            wd.js(row + "const toggle = row.querySelector('[role=switch]');"
                  "if (toggle.getAttribute('aria-checked') !== 'true') toggle.click();", email)
            readings = lambda: wd.js(row + "return [...row.querySelectorAll('.usage-window .val')]"
                                     ".map(e => e.textContent.split(' · ')[0]);", email)
            check(f"{email} receives both usage windows without a model request",
                  wait_for(lambda: readings() == [f"{short}% used", f"{week}% used"], 30), readings())

        def stored():
            data = json.loads((tmp / "data/state.json").read_text())
            return [
                {name: {k: w[k] for k in ("pct", "reset_at", "read_at", "source")}
                 for name, w in d["windows"]["codex"].items()}
                for d in data["donors"] if d.get("account_of")
                and d.get("codex_usage")
            ]

        check("the gateway saves the two endpoint readings",
              wait_for(lambda: sorted((s["5h"]["pct"], s["week"]["pct"]) for s in stored())
                       == sorted(CODEX_USAGE.values()), 20))
        if SHOTS is not None:
            (SHOTS / "codex-usage-after.json").write_text(json.dumps(stored(), indent=2) + "\n")
        messages = wd.req("POST", f"/session/{wd.sid}/execute/async", {"script": """
            const done = arguments[arguments.length - 1];
            import('./app.js').then(({usedText}) => done([
                usedText({blocked_by: 'week'}, null, 90),
                usedText({reset_at: 1795992857}, null, 90),
                usedText({}, null, 90),
                usedText({not_reported: true}, null, 90),
                usedText({reported_pct: 0}, 90, 90),
                usedText({has_reading: true}, null, 90)
            ])).catch(e => done(String(e)));
        """, "args": []})
        check("the Logins card explains missing readings and shows a reported zero",
              isinstance(messages, list) and messages[0].startswith("not used while the weekly sharing limit")
              and messages[1].startswith("reset at ") and "not read since" in messages[1]
              and messages[2].startswith("no reading yet")
              and messages[3].startswith("provider did not report this window")
              and messages[4].startswith("0% used")
              and messages[5].startswith("no current reading"), messages)
        wd.req("POST", f"/session/{wd.sid}/window/rect", {"width": 1540, "height": 940})
        wd.js("""window.scrollTo(0, 0);
            for (const button of document.querySelectorAll('.accounts .acct .email')) {
              if (button.textContent.includes('seat.')) button.click();
            }""")
        wd.shot("codex-usage-logins")

        # The gateway goes away: after a minute the app says offline.
        gw.terminate()
        gw.wait(10)
        wd.click("#tab-computer")
        check("a lost gateway shows as offline after a minute", wait_for(
            lambda: wd.js("return document.querySelector('#tray-state').dataset.state") == "offline", 90, 1))
        check("the shares stay on screen while offline", wd.js(
            "return document.querySelector('input[data-p=claude][data-w=\"5h\"]')?.value") == "15")
        wd.shot("7-offline")

        # The gateway is back, and the admin requires a version newer than this app.
        gw = subprocess.Popen([GATEWAY], env={**env, "RELAY_ADMIN_TOKEN": ADMIN, "RELAY_PORT": str(GW),
                                               "RELAY_DATA": str(tmp / "data"), "RELAY_PUBLIC_URL": f"http://127.0.0.1:{GW}"},
                              stdout=open(tmp / "gateway-2.log", "w"), stderr=subprocess.STDOUT)
        procs.append(gw)
        check("the gateway comes back", wait_for(lambda: call("GET", "/health")[0] == 200))
        admin = {"Cookie": call("POST", "/api/login", {"token": ADMIN})[2].getheader("Set-Cookie").split(";")[0]}
        check("the app reconnects", wait_for(lambda: tray(wd) == "sharing", 60, 1), tray(wd))
        status, raw, _ = call("POST", "/api/min-version", {"version": "99.0.0", "enforce": "now"}, admin)
        check("the admin requires a newer version", status == 200, raw[:200])
        # The gateway closes old links on its next sweep. A short-lived reconnect
        # can still have up to 30 seconds of backoff before it gets the refusal.
        check("the app shows Update required", wait_for(lambda: wd.text("#update-required") == "Update required", 55),
              wd.text("main"))
        page = wd.text("main") or ""
        check("the screen names the version and how to update", "99.0.0" in page and (
            "Update to" in page or "Check for updates" in page
            or f"127.0.0.1:{GW}/get/app" in page
            or "agent-relay.debopamchowdhury.com" in page), page[:300])
        wd.shot("9-update-required")
    except Exception as e:  # noqa: BLE001
        check("smoke run finished", False, repr(e))
    finally:
        wd.quit()
        usage_server.shutdown()
        usage_server.server_close()
        for p in reversed(procs):
            try:
                os.killpg(p.pid, 15) if os.getpgid(p.pid) == p.pid else p.terminate()
            except OSError:
                pass
        for p in procs:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
        if all(results):
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept {tmp} for a look")
    print(f"{sum(results)}/{len(results)} passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
