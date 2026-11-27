// Agent Relay app window. No build step: an ES module on the vendored preact.js, the same
// file the dashboard uses. Everything comes from the app's `view` command, polled each
// second; every change goes through one command and the next poll shows it.
import { html, render, useState, useEffect, useRef, useMemo } from './preact.js';
// The dashboard's main view (gateway/web/board.js, copied byte for byte): the Pool tab draws it.
import * as Board from './board.js';

const NAMES = { claude: 'Claude Code', codex: 'Codex' };
const WINDOWS = [['5h', '5-hour'], ['week', 'Weekly']];

const tauri = window.__TAURI__;
const call = (cmd, args = {}) => tauri.core.invoke(cmd, args);
const midnight = () => { const d = new Date(); d.setHours(0, 0, 0, 0); return d.getTime() / 1000; };

const pct = (v) => (v == null ? '-' : `${Math.round(v * 10) / 10}%`);
const tokens = (n) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : `${n || 0}`);
const ago = (t) => {
  const s = Math.max(0, Date.now() / 1000 - t);
  return s < 90 ? 'just now' : s < 5400 ? `${Math.round(s / 60)} min ago` : `${Math.round(s / 3600)} h ago`;
};
const clock = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
// A time up to a week ahead, in local time: "Tue 09:30".
const when = (t) => new Date(t * 1000).toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit' });

async function copy(text) {
  try { await navigator.clipboard.writeText(text); return true; } catch (_) { /* fall back */ }
  const t = document.createElement('textarea');
  t.value = text; document.body.append(t); t.select();
  const ok = document.execCommand('copy'); t.remove();
  return ok;
}

function Copy({ text, label = 'Copy' }) {
  const [done, setDone] = useState(false);
  return html`<button class=${`small copy${done ? ' done' : ''}`} onClick=${async () => { setDone(await copy(text)); setTimeout(() => setDone(false), 1500); }}>${done ? 'Copied' : label}</button>`;
}

// One choice of a few, as small toggles.
function Chips({ id, items, value, set }) {
  return html`<div class="chips" role="radiogroup" id=${id}>${items.map(([k, label]) => html`<button class=${`chip${value === k ? ' on' : ''}`}
    role="radio" aria-checked=${value === k} data-k=${k} onClick=${() => set(k)}>${label}</button>`)}</div>`;
}

// A copy field. `shown` is what the field displays when it differs from what Copy copies
// (a masked key).
function Cmd({ text, shown, id, block }) {
  return html`<div class=${`cmd${block ? ' block' : ''}`} id=${id}><code>${shown ?? text}</code><${Copy} text=${text} /></div>`;
}

// The ring mark of the dashboard and the invite page (gateway/web).
function Mark() {
  return html`<svg class="mark" viewBox="0 0 24 24" fill="none" aria-hidden="true">
    <path class="out" d="M3.6 12.2A8.5 8.5 0 0 1 17.8 5.6" /><path class="back" d="M20.4 11.8A8.5 8.5 0 0 1 6.2 18.4" /></svg>`;
}

function Brand() {
  return html`<div class="brand"><${Mark} /><span class="name">Agent Relay</span></div>`;
}

// A first-run or Update required head, laid out like the invite page.
function Intro({ id, title, children }) {
  return html`<header class="intro"><${Brand} /><h1 id=${id}>${title}</h1>${children && html`<p class="lede">${children}</p>`}</header>`;
}

// An agent's name with its colour: Claude Code orange, Codex grey, as on the dashboard.
function Agent({ p, name }) {
  return html`<span class=${`agent ${p}`}><i></i>${name ?? NAMES[p]}</span>`;
}

function Pill({ tone, id, state, children }) {
  return html`<span class=${`pill ${tone}`} id=${id} data-state=${state}><span class="dot"></span>${children}</span>`;
}

// A slider's fill up to its value, as a share of the slider's own range.
const fill = (val, cap) => `--v:${cap ? Math.max(0, Math.min(100, (val / cap) * 100)) : 0}%`;

const TRAY = {
  sharing: ['ok', 'Sharing'], paused: ['warn', 'Paused'], attention: ['bad', 'Needs you'], offline: ['mute', 'Offline'],
};

// --- First run: join ------------------------------------------------------------------

function Join({ v }) {
  const [link, setLink] = useState('');
  const [name, setName] = useState(v.host_name || '');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');
  const joining = v.joining || busy;
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setErr('');
    try { await call('join', { link: link.trim(), name }); } catch (x) { setErr(String(x)); }
    setBusy(false);
  };
  return html`<main>
    <${Intro} title="Join Agent Relay">Open the invite link your admin sent, or paste it here.<//>
    ${joining ? html`<section class="card"><header class="card-head"><span class="dot live"></span><h2>Joining${v.hint_gateway ? ` ${v.hint_gateway}` : ''}…</h2></header>
      <p class="note">Making this computer's key. It never leaves this computer.</p></section>`
    : html`<form class="card" onSubmit=${go}>
      <label class="field">Invite link<input type="text" id="invite" value=${link} onInput=${(e) => setLink(e.target.value)} placeholder="https://relay.example.com/join#inv_…" autocomplete="off" spellcheck="false" /></label>
      <label class="field">This computer's name<input type="text" id="name" value=${name} onInput=${(e) => setName(e.target.value)} maxlength="40" /></label>
      <button class="main big" id="join" disabled=${!link.trim()}>Join</button>
      <p class="note">Nothing is shared until you press Start on the next screen.</p>
    </form>`}
    ${(err || v.join_error) && html`<p class="err" id="join-error">${err || v.join_error}</p>`}
    ${v.notice && html`<p class="note">${v.notice}</p>`}
    <div class="foot">Agent Relay ${v.version}</div>
  </main>`;
}

// --- First run: welcome, set the share, Start ----------------------------------------

function Logins({ v, compact }) {
  return html`<ul class="list">${v.logins.map((l) => {
    const tone = l.renew_failed ? 'bad' : l.found ? 'ok' : 'warn';
    const text = l.renew_failed ? 'could not be renewed. Open it on this computer once to sign in again.'
      : l.found ? (l.expires ? `signed in · fresh until ${clock(l.expires)}` : 'signed in')
      : 'not signed in';
    // Whose login it is, from the agent's own files; it stays on this computer.
    const account = l.found && [l.email, l.plan].filter(Boolean).join(' · ');
    return html`<li><${Agent} p=${l.provider} name="" /><span class="what"><span><b>${l.name}</b> · <span class=${`t-${tone}`}>${text}</span></span>
      ${account && html`<span class="acct" id=${`account-${l.provider}`} title=${account}>${account}</span>`}
      ${!l.found && l.shared && !compact && html`<span class="note">Sharing starts by itself once you sign in to ${l.name} here.</span>`}</span></li>`;
  })}</ul>`;
}

function ShareSliders({ provider, admin, values, onChange, disabled }) {
  return WINDOWS.filter(([w]) => admin[w] != null).map(([w, label]) => {
    const cap = admin[w], val = Math.min(values[w], cap);
    return html`<div class="win"><div class="win-top"><b>${label} share</b><span class="val num" id=${`share-${provider}-${w}`}>${pct(val)}</span></div>
      <input type="range" min="0" max=${cap} step=${Number.isInteger(cap) && Number.isInteger(val) ? 1 : 'any'} value=${val} disabled=${disabled || !cap} style=${fill(val, cap)}
        aria-label=${`${label} share for ${NAMES[provider]}`} data-p=${provider} data-w=${w}
        onInput=${(e) => onChange(w, Math.min(+e.target.value, cap), false)}
        onChange=${(e) => onChange(w, Math.min(+e.target.value, cap), true)} /></div>`;
  });
}

function Welcome({ v }) {
  const d = v.device;
  const [shares, setShares] = useState(null);
  const [fresh, setFresh] = useState(v.settings.keep_fresh);
  const [auto, setAuto] = useState(true);
  const [err, setErr] = useState('');
  const [busy, setBusy] = useState(false);
  const own = shares ?? (v.owner.shares || {});
  const providers = Object.keys(v.admin);
  const start = async () => {
    setBusy(true); setErr('');
    try { await call('start', { shares: own, keepFresh: fresh, autostart: auto }); } catch (x) { setErr(String(x)); }
    setBusy(false);
  };
  return html`<main>
    <${Intro} id="welcome" title=${`Welcome, ${d.person}`}>Joining <b>${d.gateway_host}</b> as <b>${d.name}</b><//>
    ${v.fatal && html`<p class="err">${v.fatal}</p>`}
    ${d.shares && html`<section class="card"><header><h2>Logins on this computer</h2></header><${Logins} v=${v} /></section>
      ${!v.welcomed && html`<section class="card"><header class="card-head"><span class="dot live"></span><p class="note">Connecting to ${d.gateway_host} for your share…</p></header></section>`}
      ${providers.map((p) => html`<section class="card"><header class="card-head"><h2><${Agent} p=${p} /></h2>
        <span class="sub">the admin allows up to ${WINDOWS.filter(([w]) => v.admin[p][w] != null).map(([w]) => pct(v.admin[p][w])).join(' · ')}</span></header>
        <${ShareSliders} provider=${p} admin=${v.admin[p]} values=${{ ...v.effective[p], ...own[p] }}
          onChange=${(w, x) => setShares((cur) => {
            // From the latest state: two changes before a redraw must not undo each other.
            const o = cur ?? (v.owner.shares || {});
            return { ...o, [p]: { ...(o[p] || {}), [w]: x } };
          })} />
        <p class="note">You can adjust your share up to the admin's limit or pause any time.</p></section>`)}`}
    ${d.uses && html`<section class="card"><header><h2>Relay account</h2></header>
      <p class="note">A second account from the pool for when your own limit runs out. Start it in a terminal with:</p>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /></div>
      <p class="note">Your own claude and codex keep using your own account.</p></section>`}
    <section class="card checks">
      ${d.shares && html`<label class="check"><span><b>Keep logins fresh</b><span class="sub">so sharing keeps working when nobody opens Claude Code or Codex</span></span>
        <input type="checkbox" id="keep-fresh" checked=${fresh} onChange=${(e) => setFresh(e.target.checked)} /></label>`}
      <label class="check"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
        <input type="checkbox" id="autostart" checked=${auto} onChange=${(e) => setAuto(e.target.checked)} /></label></section>
    <button class="main big" id="start" disabled=${busy || v.starting || (d.shares && !v.welcomed && !v.fatal)} onClick=${start}>Start</button>
    ${(err || v.start_error) && html`<p class="err">${err || v.start_error}</p>`}
  </main>`;
}

// --- Tabs ---------------------------------------------------------------------------------

function Bar({ d, cap }) {
  // Grey: the account's own use; accent: what the pool used; the mark: the share limit.
  const own = Math.min(100, d?.account_pct ?? 0), pool = Math.min(100, d?.donated ?? 0), mark = Math.min(100, cap ?? 0);
  return html`<div class="bar"><i class="own" style=${`width:${own}%`}></i><i class="pool" style=${`width:${Math.min(pool, own || pool)}%`}></i>
    ${cap != null && html`<b style=${`left:${mark}%`}></b>`}</div>`;
}

const DONOR_STATES = {
  ok: ['ok', 'ready'], paused: ['warn', 'paused'], exhausted: ['warn', 'limit used'], ceiling: ['warn', 'your own use is high'],
  login_rejected: ['bad', 'login rejected'], unreachable: ['bad', 'provider unreachable'], no_login: ['mute', 'not signed in'], off: ['mute', 'not shared'],
};

function ThisComputer({ v, act }) {
  const d = v.device;
  if (!d.shares) {
    return html`<section class="card"><header><h2>This computer only uses the pool</h2></header>
      <p class="note">Its logins are not shared. Ask the admin for an invite that shares if you want to give some back.</p></section>`;
  }
  const view = v.donor_view?.providers || {};
  const served = v.served_today;
  const paused = v.paused || v.paused_by_admin;
  return html`
    <section class="card"><header class="card-head"><h2>Sharing</h2>
      <${Pill} tone=${paused ? 'warn' : v.connected ? 'ok' : 'live'} id="sharing-state">${v.paused_by_admin ? 'Paused by the admin' : v.paused ? 'Paused by you' : v.connected ? 'On' : 'Connecting'}<//>
      <span class="grow"></span>
      <button id="pause" class=${v.paused ? 'main' : ''} onClick=${() => act('set_paused', { paused: !v.paused })}>${v.paused ? 'Resume sharing' : 'Pause sharing'}</button></header>
      <p class="note">${v.paused ? 'Nothing new is sent to this computer. Running answers finish.' : 'Others use this computer\'s logins up to your share.'}</p>
    </section>
    ${Object.keys(v.admin).map((p) => {
      const a = view[p];
      const [tone, said] = (a && v.connected && (DONOR_STATES[a.state] || ['mute', a.state])) || [];
      return html`<section class="card"><header class="card-head"><h2><${Agent} p=${p} /></h2><span class="grow"></span>
        ${said && html`<${Pill} tone=${tone}>${said}<//>`}</header>
        ${WINDOWS.filter(([w]) => v.admin[p][w] != null).map(([w, label]) => {
          const dn = a?.donation?.[w], eff = v.effective[p]?.[w];
          return html`<div class="win"><div class="win-top"><b>${label}</b><span class="val num">${pct(dn?.donated ?? 0)} used of ${pct(eff)}</span></div>
            <${Bar} d=${dn} cap=${eff} />
            <${ShareSetting} p=${p} w=${w} cap=${v.admin[p][w]} value=${eff} act=${act} label=${label} /></div>`;
        })}</section>`;
    })}
    <section class="card"><header><h2>Logins</h2></header><${Logins} v=${v} compact=${true} />
      <label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">renews a login shortly before it runs out, with the agent's own CLI</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label></section>
    <section class="card"><header class="card-head"><h2>Served for the pool today</h2>
      ${v.last_served && html`<span class="sub">last ${ago(v.last_served)}</span>`}</header>
      <div class="figures" id="served"><div><span>Requests</span><b class="num">${served.requests}</b></div>
        <div><span>Tokens</span><b class="num">${tokens(served.input + served.output)}</b></div></div></section>`;
}

function ShareSetting({ p, w, cap, value, act, label }) {
  const [draft, setDraft] = useState(null);
  const shown = draft ?? value;
  return html`<details><summary>Your ${label.toLowerCase()} share: ${pct(shown)} (admin allows ${pct(cap)})</summary>
    <input type="range" min="0" max=${cap} step=${Number.isInteger(cap) && Number.isInteger(value) ? 1 : 'any'} value=${shown} style=${fill(shown ?? 0, cap)} aria-label=${`${label} share for ${NAMES[p]}`}
      onInput=${(e) => setDraft(Math.min(+e.target.value, cap))}
      onChange=${async (e) => { await act('set_share', { provider: p, window: w, value: Math.min(+e.target.value, cap) }); setDraft(null); }} /></details>`;
}

function RelayAccount({ v, act, setTab }) {
  const d = v.device;
  if (!d.uses) {
    return html`<section class="card"><header><h2>No relay account on this computer</h2></header>
      <p class="note">This computer only shares. Ask the admin for an invite that uses the pool.</p></section>`;
  }
  const u = v.used_today, cli = v.cli;
  const total = Object.values(v.used_total || {}).reduce((a, t) => a + t.input + t.output, 0);
  return html`
    <section class="card"><header class="card-head"><h2>Relay account</h2><span class="grow"></span>
      <${Pill} tone=${v.fatal ? 'bad' : v.connected ? 'ok' : 'live'} id="account-state">${v.fatal ? 'Stopped' : v.connected ? 'Ready' : 'Connecting'}<//></header>
      <p class="note">A second account from the pool, for when your own limit runs out.</p></section>
    <${AskDonors} v=${v} />
    <section class="card"><header><h2>Use it in a terminal</h2></header>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /></div>
      ${cli.installed ? html`<p class="note">The relay command is at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note">The relay command is not installed yet.</p>
          <button onClick=${() => act('install_cli')}>Install the relay command</button>`
        : html`<p class="note">The relay command is not on this computer's PATH.</p>`}
      <p class="note">Your own claude and codex keep using your own account.</p></section>
    <section class="card"><header class="card-head"><h2>In other apps</h2><span class="grow"></span>
      <${Pill} tone=${v.proxy.running ? 'ok' : 'warn'} id="proxy-state">${v.proxy.running ? 'Running' : 'Off'}<//></header>
      <p class="note">T3 Code, herdr, Zed and other apps can use the relay as a separate account, next to your own.</p>
      <button id="go-apps" onClick=${() => setTab('apps')}>Set up another app</button></section>
    <section class="card"><header class="card-head"><h2>Your use</h2><span class="sub">today</span></header>
      <div class="figures" id="used"><div><span>Requests</span><b class="num">${u.requests}</b></div>
        <div><span>Tokens</span><b class="num">${tokens(u.input + u.output)}</b></div></div>
      <p class="note">All time: ${tokens(total)} tokens. Counts only; prompts are never kept.</p></section>`;
}

// Slack alerts: why the button is off, and the gateway's answer, in local time.
const paused = (until) => (until ? `Your admin has paused your Slack alerts until ${when(until)}.` : 'Your admin has paused your Slack alerts for now.');
const ASKED = {
  sent: () => 'Asked on Slack. Donors who are not sharing were told too.',
  cooldown: (r) => (r.retry_at ? `You asked recently. Next possible at ${when(r.retry_at)}.` : 'You asked recently. Try again later.'),
  muted: (r) => paused(r.muted_until),
  not_set_up: () => 'Slack is not set up on this relay.',
  not_allowed: () => 'Only a computer that uses the pool can ask donors to come online.',
  failed: () => 'Slack did not take the message. Nothing was counted; try again later.',
};

// "Ask donors to come online": posts to the relay's Slack channel, at most once per 12 hours.
// Hidden with a gateway that has no Slack alerts.
function AskDonors({ v }) {
  const [said, setSaid] = useState('');
  const [busy, setBusy] = useState(false);
  const a = v.alerts;
  if (!a) return null;
  const why = !a.slack ? ASKED.not_set_up()
    : !a.allowed ? ASKED.not_allowed()
    : a.muted ? paused(a.muted_until)
    : a.next_at && a.next_at > Date.now() / 1000 ? ASKED.cooldown({ retry_at: a.next_at }) : '';
  const ask = async () => {
    setBusy(true);
    setSaid('');
    try { const r = await call('ask_donors'); setSaid((ASKED[r.outcome] || ASKED.failed)(r)); } catch (x) { setSaid(String(x)); }
    setBusy(false);
    window.dispatchEvent(new Event('relay-refresh'));
  };
  return html`<section class="card"><header><h2>No donor free?</h2></header>
    <p class="note" id="ask-why">${why || 'Posts to the relay\'s Slack channel and tells donors who are not sharing. Once every 12 hours.'}</p>
    <button id="ask-donors" disabled=${busy || !!why || !v.connected} onClick=${ask}>${busy ? 'Asking…' : 'Ask donors to come online'}</button>
    ${said && html`<p class="note" id="ask-result">${said}</p>`}</section>`;
}

// Notices that ask the person to do something (come online, sign in again), until dismissed.
function Notices({ v }) {
  const [gone, setGone] = useState([]);
  const key = (n) => `${n.kind}:${n.at}`;
  return (v.notices || []).filter((n) => !gone.includes(key(n))).map((n) => html`<p class="notice" id=${`notice-${n.kind}`}>
    <span class="grow">${n.text} <span class="sub">${clock(n.at)}</span></span>
    <button class="small" onClick=${() => setGone([...gone, key(n)])}>Dismiss</button></p>`);
}

// --- Other apps: the relay as a separate account -------------------------------------------

// The apps the prompt names, and the Codex client name each sends when it runs
// `codex app-server` (null: the Codex CLI's own, or not known).
const APPS = [['T3 Code', 'T3 Code'], ['herdr', null], ['Conductor', null], ['Zed', null], ['VS Code / Cursor', null], ['Other', null]];
const MASK = 'relay-local-••••••••';

// The status of the local proxy and `relay account check`, with what to do about a failure.
function AccountCheck({ v, act, client }) {
  const [r, setR] = useState(null);
  const [busy, setBusy] = useState(false);
  const run = async () => { setBusy(true); setR(await act('account_check', { clientName: client })); setBusy(false); };
  useEffect(() => { run(); }, [client, v.proxy.running]);
  const bad = (r?.checks || []).filter((c) => c.status !== 'ok');
  return html`<section class="card"><header class="card-head"><h2>Local address</h2><span class="grow"></span>
      <${Pill} tone=${v.proxy.running ? 'ok' : 'warn'} id="apps-proxy-state">${v.proxy.running ? 'Running' : 'Off'}<//></header>
    <p class="note">Apps reach the relay at <code>${v.proxy.url}</code> while this app runs.</p>
    ${v.proxy_error && html`<p class="err">${v.proxy_error}</p>`}
    ${!v.proxy.running && html`<button id="retry-proxy" onClick=${() => act('retry_proxy')}>Turn on the local address</button>`}
    <div class="row check-row"><span class="grow note" id="check-result" data-ok=${r ? String(r.ok) : ''}>${busy && !r ? 'Checking…'
      : !r ? '' : r.ok ? `Everything works for Claude Code and Codex${client ? ` (as "${client}")` : ''}. No tokens used.` : `${bad.length} thing${bad.length > 1 ? 's' : ''} to fix`}</span>
      <button class="small" id="run-check" disabled=${busy} onClick=${run}>${busy ? 'Checking…' : 'Check again'}</button></div>
    ${bad.length > 0 && html`<ul class="list" id="check-list">${bad.map((c) => html`<li><span class=${`dot ${c.status === 'fail' ? 'bad' : 'warn'}`}></span>
      <div class="what"><b>${c.detail.charAt(0).toUpperCase() + c.detail.slice(1)}</b><span>${c.hint}</span></div></li>`)}</ul>`}
    ${r?.admin_line && html`<p class="note">Send this line to your relay admin:</p><${Cmd} id="admin-line" text=${r.admin_line} />`}</section>`;
}

function OtherApps({ v, act }) {
  const [app, setApp] = useState('T3 Code');
  const [agent, setAgent] = useState('claude');
  const [reveal, setReveal] = useState(false);
  // The whole skill, for agents that cannot read files on this computer.
  const [skillText, setSkillText] = useState('');
  useEffect(() => { call('skill_text').then(setSkillText, () => {}); }, []);
  const gw = v.device.gateway.replace(/\/$/, '');
  const target = app === 'Other' ? 'the app I run coding agents in (ask me which)' : app;
  // The skill lives in this app's folder; the prompt names it (quoted when it has spaces).
  const path = / /.test(v.skill) ? `"${v.skill}"` : v.skill;
  const prompt = `Read the skill at ${path} and follow it to set up Agent Relay as a separate account in ${target}.`;
  const client = APPS.find(([k]) => k === app)[1];
  const cli = v.cli;
  const a = v.accounts?.[agent];
  const hide = (t) => (reveal || !v.local_key ? t : t.split(v.local_key).join(MASK));
  const block = a ? [`home ${a.home}`, ...a.env.map(([k, x]) => `${k}=${x}`)].join('\n') : '';
  return html`
    <section class="card"><header><h2>Ask your coding agent</h2></header>
      <p class="note">Give this to Claude Code, Codex or another agent on this computer. It adds the relay as a separate account in your app; your own accounts stay as they are.</p>
      <${Chips} id="app-chips" items=${APPS.map(([k]) => [k, k])} value=${app} set=${setApp} />
      <${Cmd} id="agent-prompt" block text=${prompt} />
      <div class="row"><span class="grow note">The skill is kept in this app's folder and stays current with it. For an agent that cannot read files here, copy it instead.</span>
        <span id="copy-skill">${skillText && html`<${Copy} text=${skillText} label="Copy skill" />`}</span></div>
      ${cli.installed ? html`<p class="note">Both use the relay command at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not installed yet.</p>
          <button class="main" id="install-cli" onClick=${() => act('install_cli')}>Install the relay command</button>`
        : html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not on this computer's PATH. Install the Agent Relay package from ${gw}/get/app.</p>`}</section>
    <${AccountCheck} v=${v} act=${act} client=${client} />
    <section class="card"><header class="card-head"><h2>Set it up by hand</h2><span class="grow"></span>
      ${a && html`<button class="small" id="reveal" onClick=${() => setReveal(!reveal)}>${reveal ? 'Hide key' : 'Show key'}</button>`}</header>
      <${Chips} id="agent-chips" items=${[['claude', NAMES.claude], ['codex', NAMES.codex]]} value=${agent} set=${setAgent} />
      ${a ? html`<p class="note">Add an account named <b>${a.name}</b> with this home folder and environment.</p>
        <${Cmd} id="account-block" block text=${block} shown=${hide(block)} />
        <p class="lab">Or start it in a terminal</p>
        <${Cmd} id="account-command" text=${a.command} shown=${hide(a.command)} />
        ${agent === 'codex' && html`<p class="note">Apps that run Codex themselves send their own name. Your relay admin allows it; the check above shows whether it is.</p>`}
        <p class="note">The key only opens the relay on this computer. Keep it out of chats and shared files.</p>`
        : html`<p class="note">The account appears once the local address is on.</p>`}</section>`;
}

// --- Updates ------------------------------------------------------------------------------

function UpdateButton({ v, act, big }) {
  const u = v.update || {};
  if (!u.enabled) return null;
  if (u.installing) return html`<button class=${`main${big ? ' big' : ''}`} id="update" disabled>Updating…</button>`;
  if (u.available) return html`<button class=${`main${big ? ' big' : ''}`} id="update" onClick=${() => act('install_update')}>Update to ${u.available}</button>`;
  return html`<button class=${big ? 'big' : ''} id="check-update" disabled=${u.checking} onClick=${() => act('check_update')}>${u.checking ? 'Checking…' : 'Check for updates'}</button>`;
}

// The gateway closed the link: this version is older than the admin's minimum.
function UpdateRequired({ v }) {
  const [err, setErr] = useState('');
  const act = async (cmd, args) => {
    setErr('');
    try { await call(cmd, args); window.dispatchEvent(new Event('relay-refresh')); } catch (x) { setErr(String(x)); }
  };
  const u = v.update || {};
  const page = `${v.device.gateway.replace(/\/$/, '')}/get/app`;
  return html`<main>
    <${Intro} id="update-required" title="Update required">${v.device.gateway_host} needs Agent Relay ${v.upgrade === 'a newer version' ? 'to be updated' : html`<b>${v.upgrade}</b> or later`}.<//>
    <section class="card"><p class="note">This computer is on version ${v.version}. Sharing and the relay account stop until it is updated; your settings stay as they are.</p>
      <${UpdateButton} v=${v} act=${act} big=${true} />
      ${u.enabled && !u.available && u.checked_at && !u.checking && !u.error && html`<p class="note">The gateway has no newer version yet. Ask the admin to upload it.</p>`}
      ${u.error && html`<p class="err" id="update-error">${u.error}</p>`}
      ${!u.enabled && html`<p class="note">Download the new version from the gateway's page and install it over this one:</p><${Cmd} text=${page} />`}
    </section>
    ${err && err !== u.error && html`<p class="err">${err}</p>`}
    <div class="foot">Agent Relay ${v.version}</div>
  </main>`;
}

function Settings({ v, act }) {
  const [logs, setLogs] = useState('');
  const d = v.device;
  return html`
    <section class="card"><header><h2>This app</h2></header>
      <label class="check ruled"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
        <input type="checkbox" id="set-autostart" checked=${v.settings.autostart} onChange=${(e) => act('set_autostart', { on: e.target.checked })} /></label>
      ${d.shares && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">on by default</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label>`}</section>
    <section class="card"><header><h2>Relay</h2></header>
      <dl class="kv"><div><dt>Gateway</dt><dd id="gateway" class="code">${d.gateway}</dd></div><div><dt>Person</dt><dd>${d.person}</dd></div>
        <div><dt>Computer</dt><dd>${d.name}</dd></div><div><dt>Device</dt><dd class="code">${d.device_id}</dd></div>
        <div><dt>Version</dt><dd>Agent Relay ${v.version}</dd></div></dl></section>
    <section class="card"><header class="card-head"><h2>Updates</h2>
      <span class="sub" id="update-state">${!v.update?.enabled ? 'from the gateway\'s page' : v.update.available ? `${v.update.available} available` : v.update.checked_at ? 'up to date' : ''}</span></header>
      ${v.update?.enabled ? html`<p class="note">Updates come from ${d.gateway_host}. The app checks each one is signed with the Agent Relay key before installing it.</p>
        <${UpdateButton} v=${v} act=${act} />`
        : html`<p class="note">This build updates by hand: download the new version from the gateway's page.</p><${Cmd} text=${`${d.gateway.replace(/\/$/, '')}/get/app`} />`}
      ${v.update?.error && html`<p class="err">${v.update.error}</p>`}</section>
    <section class="card"><header><h2>Problems?</h2></header>
      <p class="note">Send logs sends this app's log to your relay admin. It holds ids and timings, never prompts or logins.</p>
      <button id="send-logs" onClick=${async () => { setLogs('Sending…'); try { setLogs(await call('send_logs')); } catch (x) { setLogs(String(x)); } }}>Send logs</button>
      ${logs && html`<p class="note" id="logs-result">${logs}</p>`}</section>`;
}

// --- Pool: what the gateway shows every app while the admin turns it on. Read-only -------

const POOL_STATES = {
  ready: ['ok', 'available'], busy: ['live', 'busy'], exhausted: ['warn', 'at its share'], ceiling: ['warn', 'its account is nearly used up'],
  limited: ['warn', 'limited'], paused: ['mute', 'paused'], owner_off: ['mute', 'not shared by owner'], unavailable: ['bad', 'unavailable'],
};
const left = (w) => (w ? `${pct(w.left)} of ${pct(w.share)} left${w.resets_at ? `, resets ${when(w.resets_at)}` : ''}` : '-');

function PoolAgent({ a }) {
  const name = NAMES[a.agent] || a.agent;
  const online = a.donors.filter((d) => !d.mine).length;
  return html`<section class="card" id=${`pool-${a.agent}`}><header class="card-head"><h2><${Agent} p=${a.agent} /></h2>
    <span class="sub">${online ? `${online} donor${online === 1 ? '' : 's'} online` : ''}</span></header>
    ${!a.donors.length ? html`<p class="note">Nobody is sharing ${name} right now.</p>` : html`
      ${WINDOWS.map(([w, label]) => html`<div class="win-top"><b>${label} left for you</b><span class="val num">${pct(a.pool[w].left)} <em>of ${pct(a.pool[w].share)}</em></span></div>`)}
      <ul class="list">${a.donors.map((d) => {
        const [tone, said] = POOL_STATES[d.state] || ['mute', d.state];
        return html`<li><span class=${`dot ${tone}`}></span><span class="what"><span><b>${d.name}</b>${`${d.device ? ` · ${d.device}` : ''}${d.mine ? ' (this computer)' : ''} · `}<span class=${`t-${tone}`}>${said}${d.state === 'limited' && d.until ? ` until ${when(d.until)}` : ''}</span></span>
          ${WINDOWS.map(([w, label]) => html`<span class="acct">${label}: ${left(d.windows[w])}</span>`)}</span></li>`;
      })}</ul>`}
  </section>`;
}

function PoolBudget({ b }) {
  const row = (label, x, fmt) => html`<div><span>${label}</span><b class="num">${fmt(x.used)}</b><em class="sub">of ${fmt(x.limit)}</em></div>`;
  return html`<section class="card" id="pool-budget"><header><h2>Your budget</h2></header>
    <div class="figures three">${row('This hour', b.hour, tokens)}${row('Today', b.day, tokens)}${row('At once', b.parallel, String)}</div></section>`;
}

// The dashboard's map, overview and activity on the gateway's read-only board. A click only
// highlights; nothing here opens an editor or changes anything.
function PoolBoard({ board, gateway }) {
  const [pf, setPf] = useState('');
  const [sel, setSel] = useState(null);
  // A pulse per device when one of its requests finishes, as on the dashboard.
  const seen = useRef(null), pulses = useRef(new Map());
  const recent = useMemo(() => [...board.recent].sort((a, b) => b.at - a.at), [board]);
  useMemo(() => {
    const fresh = seen.current;
    seen.current = new Set(recent.map((e) => e.id));
    if (!fresh) return;
    const bump = new Set();
    for (const e of recent) if (e.phase === 'done' && !fresh.has(e.id)) { bump.add('c:' + e.consumer_id); if (e.donor_id) bump.add('d:' + e.donor_id); }
    for (const k of bump) pulses.current.set(k, (pulses.current.get(k) || 0) + 1);
  }, [recent]);
  const snap = useMemo(() => ({ ...board, gateway: { ...board.gateway, public_url: gateway } }), [board, gateway]);
  const inflight = useMemo(() => new Map(board.inflight.map((e) => [e.id, e])), [board]);
  const view = useMemo(() => Board.derive(snap, inflight, recent, pf), [snap, inflight, recent, pf]);
  const picked = sel && (sel.kind === 'donor' ? view.donors.has(sel.id) : view.consumers.has(sel.id)) ? sel : null;
  const related = new Map();
  if (picked) for (const p of view.pairs.values()) {
    if (picked.kind === 'donor' && p.donor_id === picked.id) related.set(p.consumer_id, p);
    if (picked.kind === 'consumer' && p.consumer_id === picked.id) related.set(p.donor_id, p);
  }
  const select = (kind, id) => setSel(kind === 'donor' || kind === 'consumer' ? { kind, id } : null);
  const events = recent.filter((e) => (!pf || e.provider === pf) && (!picked || (picked.kind === 'donor' ? e.donor_id === picked.id : e.consumer_id === picked.id)));
  const offered = [...new Set(board.donors.flatMap((d) => Object.keys(d.providers || {})))];
  const warmFor = board.gateway.policy?.cache_seconds || 300;
  return html`<div class="board" id="pool-board">
    <div class="board-top"><h3>The whole pool</h3><span class="grow"></span>
      ${offered.length > 1 ? html`<${Board.Seg} label="Agent" value=${pf} onChange=${setPf} options=${[['', 'All'], ...offered.map((p) => [p, Board.SHORT[p] || p])]} />` : null}</div>
    <${Board.MapView} snap=${snap} view=${view} sel=${picked} related=${related} relFilter="all" pf=${pf} warmFor=${warmFor}
      onSelect=${select} pulses=${pulses.current} />
    <div class="side"><${Board.Overview} snap=${snap} view=${view} events=${events} onSelect=${select} /></div>
  </div>
  <${PoolPeople} board=${board} />
  <${PoolModels} models=${board.models} />`;
}

function PoolPeople({ board }) {
  const people = new Map();
  for (const d of board.people) {
    const p = people.get(d.person) || { name: d.person, online: false, last: 0, used: 0, gave: 0, requests: 0 };
    p.online ||= d.online; p.last = Math.max(p.last, d.last_seen || 0);
    p.used += d.used?.day.tokens || 0; p.gave += d.gave?.day.tokens || 0; p.requests += d.used?.day.requests || 0;
    people.set(d.person, p);
  }
  const list = [...people.values()].sort((a, b) => b.online - a.online || b.used + b.gave - a.used - a.gave);
  return html`<section class="card" id="pool-people"><header class="card-head"><h2>People</h2><span class="sub">last 24 hours</span></header>
    <ul class="list">${list.map((p) => html`<li><span class=${`dot ${p.online ? 'live' : ''}`}></span><span class="what"><span><b>${p.name}</b>${` · ${p.online ? 'online' : p.last ? `seen ${ago(p.last)}` : 'not seen yet'}`}</span>
      <span class="acct">used ${tokens(p.used)} tokens in ${p.requests} requests · gave ${tokens(p.gave)}</span></span></li>`)}</ul></section>`;
}

function PoolModels({ models }) {
  const rows = Object.entries(models || {}).flatMap(([p, l]) => l.map((m) => ({ p, ...m })));
  if (!rows.length) return null;
  return html`<section class="card" id="pool-models"><header class="card-head"><h2>Models in use</h2><span class="sub">last 7 days</span></header>
    <ul class="list">${rows.map((m) => html`<li><${Agent} p=${m.p} name="" /><span class="what"><span><code>${m.model}</code> · ${m.requests} requests</span></span></li>`)}</ul></section>`;
}

function Pool({ v }) {
  const pool = v.pool;
  return html`
    ${pool.agents.map((a) => html`<${PoolAgent} a=${a} />`)}
    ${pool.budget && html`<${PoolBudget} b=${pool.budget} />`}
    ${pool.board && html`<${PoolBoard} board=${pool.board} gateway=${v.device.gateway} />`}`;
}

function Main({ v }) {
  const [tab, setTab] = useState(v.device.shares ? 'computer' : 'account');
  const [err, setErr] = useState('');
  const act = async (cmd, args) => {
    setErr('');
    try { const r = await call(cmd, args); window.dispatchEvent(new Event('relay-refresh')); return r; } catch (x) { setErr(String(x)); }
    return null;
  };
  useEffect(() => window.scrollTo(0, 0), [tab]);
  const [tone, label] = TRAY[v.tray] || TRAY.offline;
  const tabs = [['computer', 'This computer'], ['account', 'Relay account'], ...(v.pool ? [['pool', 'Pool']] : []), ...(v.device.uses ? [['apps', 'Other apps']] : []), ['settings', 'Settings']];
  // The admin can turn the Pool tab off while it is open.
  useEffect(() => { if (tab === 'pool' && !v.pool) setTab(v.device.shares ? 'computer' : 'account'); }, [tab, !v.pool]);
  return html`<main>
    <header class="head"><div class="row"><div class="brand grow"><${Mark} /><h1 class="name">Agent Relay</h1></div>
      <${Pill} tone=${tone} id="tray-state" state=${v.tray}>${label}<//></div>
      <div class="headline" id="headline">${v.headline}</div></header>
    ${v.fatal && html`<p class="err">${v.fatal}</p>`}
    ${v.warning && html`<p class="err">${v.warning}</p>`}
    ${v.start_error && html`<p class="err">${v.start_error}</p>`}
    <${Notices} v=${v} />
    <nav class="tabs" role="tablist">${tabs.map(([k, t]) => html`<button class=${tab === k ? 'on' : ''} id=${`tab-${k}`} role="tab" aria-selected=${tab === k} onClick=${() => setTab(k)}>${t}</button>`)}</nav>
    ${tab === 'computer' && html`<${ThisComputer} v=${v} act=${act} />`}
    ${tab === 'account' && html`<${RelayAccount} v=${v} act=${act} setTab=${setTab} />`}
    ${tab === 'pool' && v.pool && html`<${Pool} v=${v} />`}
    ${tab === 'apps' && v.device.uses && html`<${OtherApps} v=${v} act=${act} />`}
    ${tab === 'settings' && html`<${Settings} v=${v} act=${act} />`}
    ${err && err !== v.update?.error && html`<p class="err">${err}</p>`}
    <div class="foot">Agent Relay ${v.version}${v.settings.autostart ? ' · starts with this computer' : ''}</div>
  </main>`;
}

function App() {
  const [v, setV] = useState(null);
  const [err, setErr] = useState('');
  const timer = useRef(0);
  useEffect(() => {
    let live = true;
    const tick = async () => {
      clearTimeout(timer.current);
      try { const next = await call('view', { midnight: midnight() }); if (live) { setV(next); setErr(''); } } catch (x) { if (live) setErr(String(x)); }
      if (live) timer.current = setTimeout(tick, 1000);
    };
    tick();
    window.addEventListener('relay-refresh', tick);
    return () => { live = false; clearTimeout(timer.current); window.removeEventListener('relay-refresh', tick); };
  }, []);
  // A new screen (join, first run, the tabs) starts at its top.
  const phase = v && (v.upgrade ? 'upgrade' : v.phase);
  useEffect(() => window.scrollTo(0, 0), [phase]);
  if (!v) return html`<p class="loading">${err || 'Starting…'}</p>`;
  document.body.dataset.phase = v.phase;
  return html`${v.misplaced && html`<p class="err misplaced" id="misplaced">Agent Relay is running from its disk image or a temporary copy. Quit it, drag Agent Relay onto Applications in Finder, and open it from there.</p>`}${phaseView(v)}`;
}

function phaseView(v) {
  if (v.phase === 'join') return html`<${Join} v=${v} />`;
  if (v.upgrade && v.device) return html`<${UpdateRequired} v=${v} />`;
  if (v.phase === 'welcome') return html`<${Welcome} v=${v} />`;
  return html`<${Main} v=${v} />`;
}

render(html`<${App} />`, document.getElementById('root'));
