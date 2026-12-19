/* Agent Relay invite page (GET /join#inv_..., GET /get/app). Public: no admin cookie.
   The invite token stays in the address's fragment, which browsers never send; the page
   reads it and asks POST /v2/invite who the invite is for. Without a token it is the
   download page. */
(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  let token = '';
  try { token = decodeURIComponent(location.hash.slice(1)).trim(); } catch (_) { token = ''; }
  // The gateway's address as the app must reach it: this page lives at <gateway>/join.
  const gateway = location.origin + location.pathname.replace(/\/(join|get\/app)(\/.*)?$/, '');
  const AGENTS = { codex: 'Codex', claude: 'Claude Code', antigravity: 'Antigravity' };
  const WINDOWS = { '5h': '5-hour', week: 'weekly' };

  const days = (t) => {
    const d = Math.max(0, t - Date.now() / 1000) / 86400;
    if (d >= 1.5) return `expires in ${Math.round(d)} days`;
    const h = Math.max(1, Math.round(d * 24));
    return `expires in ${h} hour${h === 1 ? '' : 's'}`;
  };
  const tokens = (n) => (n >= 1e6 ? `${+(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : String(n));
  const li = (text) => { const el = document.createElement('li'); el.textContent = text; return el; };

  function showInvite(v) {
    $('invite').hidden = false;
    const who = v.person ? `Invite for ${v.person}` : 'Invite';
    $('for').textContent = [who, v.name, 'works once', days(v.expires_at)].filter(Boolean).join(' · ');
    const roles = $('roles');
    if (v.shares) {
      const parts = Object.entries(v.shares).map(([agent, w]) => {
        const marks = Object.entries(w).map(([k, x]) => `up to ${x}% of each ${WINDOWS[k] || k} limit`);
        return `${AGENTS[agent] || agent} (${marks.join(', ')})`;
      });
      roles.append(li(`This computer can share ${parts.join(' and ')} with the group.`));
    }
    if (v.uses) {
      const b = v.budget || {};
      const caps = [b.hour && `${tokens(b.hour)} tokens an hour`, b.day && `${tokens(b.day)} a day`].filter(Boolean);
      roles.append(li(`It gets a relay account for Codex, Claude Code and Antigravity${caps.length ? `, up to ${caps.join(' and ')}` : ''}. Its requests never go to your own computers.`));
    }
    const link = `relay://join/${encodeURIComponent(token)}?gateway=${encodeURIComponent(gateway)}`;
    $('openlink').href = link;
    $('paste').textContent = `${gateway}/join#${token}`;
    $('open').hidden = false;
    if (v.uses) $('apps').hidden = false;
  }

  function showGone(text) {
    $('title').textContent = 'This invite can’t be used';
    $('gone').textContent = text;
    $('gone').hidden = false;
  }

  async function lookUp() {
    if (!token) { $('title').textContent = 'Get Agent Relay'; return; }
    if (!token.startsWith('inv_')) return showGone('That address is not an invite. Ask the admin for a new link.');
    try {
      const res = await fetch(`${gateway}/v2/invite`, {
        method: 'POST', credentials: 'omit', cache: 'no-store',
        headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ invite: token }),
      });
      const v = await res.json().catch(() => ({}));
      if (res.ok && v.state === 'ok') return showInvite(v);
      if (res.status === 429) return showGone('Too many wrong invites from this network. Try again later.');
      showGone('This invite can’t be used any more. Ask the admin for a new link.');
    } catch {
      showGone('Can’t reach the gateway. Check your connection and reload.');
    }
  }

  const KINDS = { deb: 'Debian, Ubuntu (.deb)', appimage: 'Any Linux (.AppImage)', dmg: 'macOS (.dmg)', msi: 'Windows (.msi)', exe: 'Windows (.exe)', nsis: 'Windows (.exe installer)' };
  const ARCH = { x86_64: 'Intel/AMD 64-bit', aarch64: 'ARM 64-bit', universal: 'Apple Silicon and Intel' };
  // This computer's system. Chrome's user agent says x86_64 on every Linux, so ask its
  // client hints first; other browsers name the architecture in the user agent. Every Mac
  // browser says "Intel Mac OS X", so the macOS build is one universal app.
  async function mine() {
    const ua = navigator.userAgent;
    const os = /Windows/.test(ua) ? 'windows' : /Mac OS X|Macintosh/.test(ua) ? 'macos' : /Linux|X11/.test(ua) ? 'linux' : '';
    let arch = /aarch64|arm64|armv8/i.test(ua) ? 'aarch64' : /x86_64|x64|amd64|Win64|WOW64/i.test(ua) ? 'x86_64' : '';
    try {
      const h = navigator.userAgentData && await navigator.userAgentData.getHighEntropyValues(['architecture', 'bitness']);
      if (h && h.architecture) arch = h.architecture === 'arm' ? 'aarch64' : h.architecture === 'x86' && h.bitness === '64' ? 'x86_64' : '';
    } catch { /* the user agent's guess stays */ }
    return { os, arch };
  }
  const size = (n) => (n > 1e6 ? `${(n / 1e6).toFixed(0)} MB` : `${Math.max(1, Math.round(n / 1e3))} kB`);

  async function downloads() {
    const box = $('downloads');
    let rel = null;
    try {
      const res = await fetch(`${gateway}/get/app/latest.json`, { credentials: 'omit', cache: 'no-store' });
      if (res.ok) rel = await res.json();
    } catch { /* shown below */ }
    box.textContent = '';
    const list = (rel && rel.downloads) || [];
    if (!list.length) {
      const p = document.createElement('p');
      p.className = 'hint';
      p.textContent = 'No downloads on this gateway yet. Ask the admin for the app.';
      box.append(p);
      return;
    }
    const me = await mine();
    const button = (d, primary) => {
      const a = document.createElement('a');
      a.className = `btn j-dl${primary ? ' btn-primary' : ''}`;
      a.href = `${gateway}/get/app/${encodeURIComponent(d.file)}`;
      a.setAttribute('download', d.file);
      const b = document.createElement('b');
      b.textContent = `Download for ${KINDS[d.kind] || d.kind}`;
      const em = document.createElement('em');
      em.textContent = `${ARCH[d.arch] || d.arch} · ${size(d.size || 0)} · version ${rel.version}`;
      if (d.sha256) a.title = `sha256 ${d.sha256}`;
      a.append(b, em);
      return a;
    };
    const gui = list.filter((d) => d.kind !== 'cli');
    const cli = list.filter((d) => d.kind === 'cli' && d.os === 'linux');
    // The builds for this computer first; the rest folded away, unless none fits.
    const fits = gui.filter((d) => d.os === me.os && (d.arch === me.arch || d.arch === 'universal'));
    const rest = gui.filter((d) => !fits.includes(d));
    fits.forEach((d, i) => box.append(button(d, i === 0)));
    if (!fits.length) rest.forEach((d) => box.append(button(d, false)));
    else if (rest.length) {
      const more = document.createElement('details');
      more.className = 'j-more';
      const sum = document.createElement('summary');
      sum.textContent = 'Other downloads';
      const inner = document.createElement('div');
      inner.className = 'j-downloads';
      rest.forEach((d) => inner.append(button(d, false)));
      more.append(sum, inner);
      box.append(more);
    }
    const mac = gui.some((d) => d.os === 'macos');
    const win = gui.some((d) => d.os === 'windows');
    const missing = [!mac && 'macOS', !win && 'Windows'].filter(Boolean);
    $('others').textContent = missing.length ? `Not uploaded to this gateway yet: ${missing.join(' and ')}.` : '';
    $('others').hidden = !missing.length;
    // The macOS app is not notarized by Apple and the Windows installer is not signed: the
    // first launch needs a step (see below).
    $('macfirst').hidden = !(mac && (me.os === 'macos' || !fits.length));
    $('winfirst').hidden = !(win && (me.os === 'windows' || !fits.length));
    if (cli.length) {
      const hasBoth = cli.some((d) => d.arch === 'x86_64') && cli.some((d) => d.arch === 'aarch64');
      const url = hasBoth
        ? `${gateway}/get/app/relay_${rel.version}_linux_$(uname -m | sed 's/arm64/aarch64/;s/amd64/x86_64/').tar.gz`
        : `${gateway}/get/app/${encodeURIComponent(cli[0].file)}`;
      const joinStep = token && token.startsWith('inv_')
        ? ` && ~/.local/bin/relay join '${gateway}/join#${token}'`
        : '';
      $('ssh-install').textContent = `mkdir -p ~/.local/bin && curl -fsSL "${url}" | tar -xz -C ~/.local/bin && chmod +x ~/.local/bin/relay${joinStep} && ~/.local/bin/relay web install`;
      $('linuxssh').hidden = false;
    }
  }

  const copyButton = (button, field) => $(button).addEventListener('click', async () => {
    try {
      await navigator.clipboard.writeText($(field).textContent);
      $(button).textContent = 'Copied';
      $(button).classList.add('done');
    } catch {
      getSelection().selectAllChildren($(field));
    }
  });
  copyButton('copy', 'paste');
  copyButton('copy-ssh-install', 'ssh-install');
  copyButton('copy-ssh-fwd', 'ssh-fwd');
  lookUp();
  downloads();
})();
