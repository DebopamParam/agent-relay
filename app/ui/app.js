// Agent Relay app window. No build step: an ES module on the vendored preact.js, the same
// file the dashboard uses. Everything comes from the app's `view` command, polled each
// second; every change goes through one command and the next poll shows it.
import { html, render, useState, useEffect, useRef, useMemo } from './preact.js';
// The dashboard's main view (gateway/web/board.js, copied byte for byte): the Pool tab draws it.
import * as Board from './board.js';

const NAMES = { claude: 'Claude Code', codex: 'Codex', antigravity: 'Antigravity' };
const WINDOWS = [['5h', '5-hour'], ['week', 'Weekly']];

const tauri = typeof window !== 'undefined' ? window.__TAURI__ : null;
const webKey = () => (typeof location !== 'undefined' ? decodeURIComponent(location.hash.slice(1)).trim() : '');
const call = async (cmd, args = {}) => {
  if (tauri) return tauri.core.invoke(cmd, args);
  const res = await fetch('/api/call', {
    method: 'POST',
    credentials: 'omit',
    headers: { 'Content-Type': 'application/json', 'X-Relay-Key': webKey() },
    body: JSON.stringify({ cmd, args }),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw data.error || `Relay answered ${res.status}`;
  return data.result;
};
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
const dateWhen = (t) => new Date(t * 1000).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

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

// An agent's name with its colour: Claude Code orange, Codex grey, Antigravity blue.
function Agent({ p, name }) {
  return html`<span class=${`agent ${p}`}><i></i>${name ?? NAMES[p] ?? p}</span>`;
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

// Circles are independent of gateway membership. Draft edits stay local while
// status refreshes, and each friend gets their own explicit approval.
function CircleLimits({ value, set }) {
  return html`<div class="circle-limits">${[['five_hours', '5-hour tokens'], ['week', 'Weekly tokens'], ['slots', 'Slots']].map(([key, title]) =>
    html`<label class="field">${title}<input type="number" min="0" max=${key === 'slots' ? 10 : 1000000000}
      value=${value[key]} onInput=${e => set({ ...value, [key]: e.target.valueAsNumber })} /></label>`)}</div>`;
}

export function CircleFriend({ peer, run, busy }) {
  const [share, setShare] = useState(peer.may_consume);
  const [receive, setReceive] = useState(peer.may_receive_prompts);
  const [limits, setLimits] = useState(peer.limits);
  const [verified, setVerified] = useState(false);
  const [label, setLabel] = useState(peer.label || '');
  const id = peer.id;
  return html`<section class="card">
    <header><h2 class="grow">${peer.label || id.slice(0, 12)}</h2>
      <span class=${'pill ' + (peer.status.startsWith('Ready') ? 'ok' : '')}>${peer.status}</span>
      <button class="small revoke" disabled=${busy} onClick=${() => run({ op: 'revoke', id })}>Revoke</button></header>
    <p class="note">${peer.offers?.map(p => NAMES[p]).join(' · ') || 'No offers'} · ${tokens(peer.served)} tokens charged this week</p>
    ${!peer.approved && html`<div class="circle-verify">
      <p>Compare these words on a call or in person. If they differ, revoke this friend.</p>
      <strong>${peer.phrase}</strong>
      <label><input type="checkbox" checked=${verified} onChange=${e => setVerified(e.target.checked)} /> All four words match</label>
    </div>`}
    <label class="field">Friend’s name on this computer<input type="text" maxlength="40" value=${label} placeholder=${id.slice(0, 12)} onInput=${e => setLabel(e.target.value)} /></label>
    <div class="row">
      <label><input type="checkbox" checked=${share} onChange=${e => setShare(e.target.checked)} /> Can use my quota</label>
      <label><input type="checkbox" checked=${receive} onChange=${e => setReceive(e.target.checked)} /> Can receive my prompts</label>
    </div>
    ${share && html`<${CircleLimits} value=${limits} set=${setLimits} />`}
    ${receive && html`<p class="note">This friend can see code and prompts and return tool calls. Failover may send a request to any friend you enable here.</p>`}
    <button class="main" disabled=${busy || (!peer.approved && !verified)}
      onClick=${() => run({ op: 'approve', id, label, phrase: peer.phrase, may_consume: share, may_receive_prompts: receive, limits })}>
      ${peer.approved ? 'Save permissions' : 'Approve friend'}</button>
  </section>`;
}

function CircleSharing({ view, run, busy }) {
  const [providers, setProviders] = useState(view.providers);
  const [limits, setLimits] = useState(view.limits);
  return html`<section class="card">
    <header><h2 class="grow">Sharing across all friends</h2><span class="pill">${view.providers.length ? view.providers.map(p => NAMES[p]).join(' · ') : 'Off'}</span></header>
    <p class="note">Select only default logins you’re allowed to share. Use one sharing device per account. Limits include active reservations.</p>
    <div class="row">${Object.entries(NAMES).map(([p, name]) => html`<label><input type="checkbox" checked=${providers.includes(p)}
       onChange=${e => setProviders(e.target.checked ? [...providers, p] : providers.filter(x => x !== p))} /> ${name}</label>`)}</div>
    <${CircleLimits} value=${limits} set=${setLimits} />
    <button disabled=${busy} onClick=${() => run({ op: 'limits', providers, limits })}>Save sharing limits</button>
  </section>`;
}

function Circles({ configured }) {
  const [view, setView] = useState(null);
  const [err, setErr] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [code, setCode] = useState('');
  const [invite, setInvite] = useState('');
  const generation = useRef(0);
  const run = async action => {
    const current = ++generation.current;
    setBusy(true); setErr('');
    try {
      const result = await call('circle', { action });
      if (current !== generation.current) return;
      if (result.code) { setInvite(result.code); await copy(result.code); }
      else { setView(result); setCode(''); if (['revoke', 'stop'].includes(action.op)) setInvite(''); }
    } catch (e) { setErr(String(e)); }
    finally { setBusy(false); }
  };
  useEffect(() => {
    let live = true;
    const refresh = async () => {
      const stamp = generation.current;
      try {
        const next = await call('circle', { action: { op: 'peers' } });
        if (live && stamp === generation.current) setView(next);
      } catch (e) { if (live) setErr(String(e)); }
    };
    if (busy) return;
    refresh();
    const timer = setInterval(refresh, 2000);
    return () => { live = false; clearInterval(timer); };
  }, [busy]);
  const running = !!view?.peers;
  return html`<main class="circles">
    <${Intro} title=${view?.name || 'Private circle'}>Connect directly with up to ten friends. No VPN or gateway setup. An encrypted relay helps when direct connections fail.<//>
    ${err && html`<p class="err" role="alert">${err}</p>`}
    ${!running && (configured || view?.configured || view?.stopped) ? html`<button class="main big" disabled=${busy} onClick=${() => run({ op: 'start' })}>Start circle</button>`
    : html`${running ? html`<section class="card">
      <header><h2 class="grow">${view.peers.length} of 10 friends</h2><button class="small" disabled=${busy} onClick=${() => run({ op: 'stop' })}>Stop circle</button></header>
      <p class="note">Pair separately with each friend. Keep this app running while they join.</p>
      <button class="main" disabled=${busy || view.peers.length >= 10} onClick=${() => run({ op: 'invite' })}>Copy a new invite</button>
      ${invite && html`<${Cmd} text=${invite} shown="Single use · expires in 10 minutes" />`}
    </section>` : html`<form class="card" onSubmit=${e => { e.preventDefault(); if (!busy && name.trim()) run({ op: 'create', name: name.trim() }); }}>
      <label class="field">Circle name<input type="text" maxlength="64" placeholder="Friday Club" value=${name} onInput=${e => setName(e.target.value)} /></label>
      <button id="circle-create" type="submit" class="main" disabled=${busy || !name.trim()}>Create circle</button>
    </form>`}
    <form class="card" onSubmit=${e => { e.preventDefault(); if (!busy && code.trim()) run({ op: 'join', code: code.trim() }); }}>
      <label class="field">Have an invite?<input type="text" autocomplete="off" spellcheck="false" placeholder="Paste a circle code" value=${code} onInput=${e => setCode(e.target.value)} /></label>
      <button type="submit" disabled=${busy || !code.trim()}>Pair with a friend</button>
    </form>
    ${running && html`${view.peers.map(peer => html`<${CircleFriend} key=${peer.id + peer.phrase} peer=${peer} run=${run} busy=${busy} />`)}
      <${CircleSharing} view=${view} run=${run} busy=${busy} />
      <p class="note">Use <code>relay codex</code>, <code>relay claude</code> or <code>relay agy</code> from a terminal on this computer.</p>`}`}
  </main>`;
}

function Join({ v }) {
  const [tab, setTab] = useState(v.circle_configured ? 'circle' : 'gateway');
  const act = async (cmd, args) => {
    try { await call(cmd, args); window.dispatchEvent(new Event('relay-refresh')); } catch {}
  };
  return html`<nav class="tabs join-tabs" aria-label="Connection">
    <button class=${tab === 'gateway' ? 'on' : ''} disabled=${v.circle_configured} onClick=${() => setTab('gateway')}>Gateway</button>
    <button id="tab-circles" class=${tab === 'circle' ? 'on' : ''} onClick=${() => setTab('circle')}>Circles</button>
  </nav>${v.update?.available && html`<div class="join-update"><${UpdateNotice} v=${v} act=${act} /></div>`}
  ${tab === 'circle' ? html`<${Circles} configured=${v.circle_configured} />` : html`<${GatewayJoin} v=${v} />`}`;
}

function GatewayJoin({ v }) {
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

function Email({ text }) {
  const [shown, setShown] = useState(false);
  return html`<button type="button" class="email" aria-label=${shown ? 'Hide email' : 'Show email'}
    aria-pressed=${shown} onClick=${() => setShown(!shown)}>
    <span class=${shown ? '' : 'blurred'} aria-hidden=${!shown}>${text}</span>
  </button>`;
}

function LoginShares({ login: l, admin, act, preview, hideWindows = false }) {
  const [draft, setDraft] = useState({});
  const p = l.provider;
  const windows = WINDOWS.filter(([w]) => admin?.[w] != null);
  const slider = ([w, label]) => {
    const cap = admin[w], val = Math.min(draft[w] ?? l.shares[w], cap);
    return html`<div class="win" key=${w}><div class="win-top"><b>${label} share</b>
      <span class="val num" id=${`share-${l.id}-${w}`}>${pct(val)}</span></div>
      <input type="range" min="0" max=${cap} step=${Number.isInteger(cap) && Number.isInteger(val) ? 1 : 'any'} value=${val} disabled=${!l.enabled || !cap} style=${fill(val, cap)}
        aria-label=${`${label} share for ${l.name}`} data-p=${p} data-w=${w}
        onInput=${(e) => setDraft((prev) => ({ ...prev, [w]: +e.target.value }))}
        onChange=${async (e) => {
          await act('set_login_share', { id: l.id, window: w, value: Math.min(+e.target.value, cap) });
          setDraft((prev) => ({ ...prev, [w]: null }));
        }} /></div>`;
  };
  if (preview) return windows.map(slider);
  return html`${!hideWindows && l.enabled && windows.map(([w, label]) => {
    const d = l.view?.donation?.[w];
    const stop = d?.stale ? null : stopsAt(d, l.shares[w]);
    return html`<div class="usage-window" key=${w}><div class="win-top"><b>${label}</b>
      <span class="val num">${usedText(d, stop, l.shares[w])}</span></div>
      ${reportedPct(d) != null && html`<${Bar} d=${d} stop=${stop} />`}</div>`;
  })}
  ${l.enabled && windows.length > 0 && html`<details class="login-options"><summary>Adjust shares</summary>${windows.map(slider)}</details>`}`;

}

function parseTimestamp(v) {
  if (typeof v === 'number' && Number.isFinite(v)) return v > 1e12 ? v / 1000 : v;
  if (typeof v === 'string' && v.trim()) {
    const ms = Date.parse(v);
    if (Number.isFinite(ms)) return ms / 1000;
  }
  return null;
}

export function formatResetTime(resetAt, nowSec = Date.now() / 1000) {
  const ts = parseTimestamp(resetAt);
  if (ts == null) return null;
  const delta = ts - nowSec;
  if (delta >= 0 && delta < 20 * 3600) return clock(ts);
  if (delta >= 0 && delta < 6 * 86400) return when(ts);
  return dateWhen(ts);
}

function normalizeQuotaBucket(b, parentStale) {
  if (!b || typeof b !== 'object') return null;
  const rawFrac = b.remainingFraction ?? b.remaining_fraction;
  const rawAmt = b.remainingAmount ?? b.remaining_amount;
  const remainingFraction = typeof rawFrac === 'number' && Number.isFinite(rawFrac) ? rawFrac : null;
  const amount = (typeof rawAmt === 'number' && Number.isSafeInteger(rawAmt)) ||
    (typeof rawAmt === 'string' && /^\d{1,19}$/.test(rawAmt));
  const remainingAmount = remainingFraction == null && amount ? rawAmt : null;
  const windowLabel = (b.window || '').trim();
  const displayName = (b.displayName ?? b.display_name ?? '').trim();
  const bucketId = (b.bucketId ?? b.bucket_id ?? '').trim();
  return {
    id: bucketId || windowLabel || displayName || 'bucket',
    label: displayName || windowLabel || bucketId || 'Quota',
    window: windowLabel,
    description: (b.description || '').trim(),
    remainingFraction,
    remainingAmount,
    tokenType: (b.tokenType ?? b.token_type ?? '').trim(),
    resetAt: parseTimestamp(b.resetTime ?? b.reset_time ?? b.reset_at),
    disabled: Boolean(b.disabled),
    stale: Boolean(b.stale ?? parentStale),
  };
}

export function normalizeQuotaSummary(quota) {
  if (!quota || typeof quota !== 'object') return null;
  const stale = Boolean(quota.stale);
  const groups = [];
  if (Array.isArray(quota.groups)) {
    for (const g of quota.groups) {
      if (!g || typeof g !== 'object') continue;
      const buckets = Array.isArray(g.buckets) ? g.buckets.map((b) => normalizeQuotaBucket(b, stale)).filter(Boolean) : [];
      if (!buckets.length) continue;
      groups.push({
        displayName: (g.displayName ?? g.display_name ?? '').trim(),
        description: (g.description || '').trim(),
        buckets,
      });
    }
  }
  const topBuckets = Array.isArray(quota.buckets) ? quota.buckets.map((b) => normalizeQuotaBucket(b, stale)).filter(Boolean) : [];
  if (topBuckets.length) {
    groups.push({ displayName: '', description: '', buckets: topBuckets });
  }
  return {
    groups,
    stale,
    unavailable: typeof quota.unavailable === 'string' ? quota.unavailable : null,
  };
}

export function quotaBucketText(b, nowSec = Date.now() / 1000) {
  const reset = formatResetTime(b.resetAt, nowSec);
  if (b.disabled) return reset ? `disabled · resets ${reset}` : 'disabled';
  if (b.remainingFraction != null) {
    const remPct = Math.max(0, Math.min(1, b.remainingFraction)) * 100;
    const base = `${pct(remPct)} left`;
    if (b.stale) return `${base} · reading is out of date`;
    return reset ? `${base} · resets ${reset}` : base;
  }
  if (b.remainingAmount != null) {
    const unit = b.tokenType === 'REQUESTS' ? ' requests left' : ' left';
    const base = `${BigInt(b.remainingAmount).toLocaleString('en-US')}${unit}`;
    if (b.stale) return `${base} · reading is out of date`;
    return reset ? `${base} · resets ${reset}` : base;
  }
  return reset ? `no reading yet · resets ${reset}` : 'no reading yet';
}

function QuotaBar({ b }) {
  if (b.disabled || b.remainingFraction == null) return null;
  const rem = Math.max(0, Math.min(100, b.remainingFraction * 100));
  const tone = rem <= 0 ? ' bad' : rem <= 20 ? ' warn' : '';
  return html`<div class="bar"><i class=${`rem${tone}`} style=${`width:${rem}%`}></i></div>`;
}

export function QuotaSummary({ quota, nowSec }) {
  const summary = normalizeQuotaSummary(quota);
  if (!summary) return null;
  if (!summary.groups.length) {
    return html`<p class="note quota-empty">${summary.unavailable || 'no quota reading yet'}</p>`;
  }
  return html`<div class="quota-groups">${summary.groups.map((g, gi) => html`
    <div class="quota-group" key=${g.displayName || `g-${gi}`}>
      ${g.displayName && html`<div class="quota-group-head"><b>${g.displayName}</b>
        ${g.description && html`<span class="sub quota-group-desc">${g.description}</span>`}</div>`}
      ${g.buckets.map((b) => html`<div class="usage-window quota-bucket" key=${b.id} data-bucket=${b.id} data-window=${b.window}>
        <div class="win-top"><b>${b.label}</b><span class="val num">${quotaBucketText(b, nowSec)}</span></div>
        <${QuotaBar} b=${b} /></div>`)}
    </div>`)}</div>`;
}

// The two ways a shared login can serve the pool, with what each trusts and gives up. Shown
// to the donor before choosing, and to people using the pool, in the same words.
export const MODES = [
  { name: 'Local machine', tag: 'Default',
    pros: ['The login, its access token and its refresh token never leave the donor’s computer.',
      'The provider sees the donor’s own network address, as in normal use.'],
    cons: ['Sharing stops when that computer sleeps, quits or goes offline.',
      'The donor’s computer receives the prompts it serves and could change the answers. People using the pool trust the donor’s app.'] },
  { name: 'Gateway-direct (verified upstream)', tag: 'Opt-in per login',
    pros: ['Keeps serving while the donor’s computer sleeps, until the access token or the offline window ends.',
      'The gateway calls the provider itself over verified HTTPS, so a donor cannot fake answers, and prompts never reach the donor’s computer.',
      'Only the short-lived access token is shared. The refresh token stays on the donor’s computer, which renews the token while online.'],
    cons: ['The gateway holds the access token in memory. A compromised gateway or operator could use it outside the owner’s limits until it expires.',
      'Requests come from the gateway’s shared address. Providers may notice many accounts from one server.',
      'If the computer stays offline past the token’s expiry, sharing stops until it reconnects and renews.'] },
];

export function ModeNote() {
  return html`<div class="modes">${MODES.map((m) => html`<div class="mode" key=${m.name}>
      <p><b>${m.name}</b> <span class="sub">${m.tag}</span></p>
      <ul class="pros">${m.pros.map((t) => html`<li key=${t}>${t}</li>`)}</ul>
      <ul class="cons">${m.cons.map((t) => html`<li key=${t}>${t}</li>`)}</ul></div>`)}
    <p class="note">In both modes the gateway sees prompts and answers and could change them. Keep your agent’s sandbox and approvals on.</p></div>`;
}

function LoginMode({ v, l, act }) {
  const [choosing, choose] = useState(false);
  const [consent, agree] = useState(false);
  const [copied, setCopied] = useState(false);
  const enabled = v.hosted_access?.version === 1 && v.hosted_access.providers.includes(l.provider) && v.device?.gateway.startsWith('https://');
  const h = l.hosted;
  const minutes = Math.max(0, Math.floor(((h?.until || l.expires - 60) - Date.now() / 1000) / 60));
  const duration = (m) => m < 1 ? 'less than a minute' : (m >= 60 ? Math.floor(m / 60) + ' h ' : '') + m % 60 + ' min';
  if (l.direct) {
    const labels = { active: 'Verified upstream', active_offline: 'Gateway still sharing', paused: 'Paused by owner',
      token_expired: 'Waiting for renewal', login_rejected: 'Sign in again', quota_unavailable: 'Waiting for current usage',
      revoked: 'Gateway confirmed removal', awaiting_upload: 'Waiting for the access token' };
    const state = h?.state === 'revoked' ? labels.revoked : l.wipe_pending ? 'Removal pending · use remote controls if offline'
      : !v.connected ? 'Gateway unreachable · last known status' : labels[h?.state] || 'Waiting for confirmation';
    return html`<div class="login-options"><b>Gateway-direct</b> · ${state}
      ${h?.until && html`<p class="note">Offline window left · ${duration(minutes)}. Keep this computer online for renewal. Sleep and Quit leave hosting active until the window ends.</p>`}
      <div class="row"><button type="button" onClick=${() => act('set_hosted', {id:l.id,enabled:false})}>${h?.state === 'revoked' ? 'Finish turning sharing off' : 'Stop & wipe token'}</button>
      ${h?.state !== 'revoked' && html`<button type="button" class="small" onClick=${async () => {
        const url = await act('owner_link', {id:l.id});
        if (url) setCopied(await copy(url));
      }}>${copied ? 'Copied · keep this link private' : 'Copy remote owner link'}</button>`}</div>
      <p class="note">Anyone with this private link can change limits, pause or wipe this login. Save it on a trusted device. To switch back to local, stop and wipe first, then turn Share on again.</p>
      <details><summary>Compare the two modes</summary><${ModeNote} /></details></div>`;
  }
  if (!enabled || !l.enabled) return html`<span class="sub">Local machine</span>`;
  return html`<div class="login-options">
    <label>Serve requests from <select aria-label=${'Sharing mode for ' + l.name} value=${choosing ? 'hosted' : 'local'}
      onChange=${e => {choose(e.target.value === 'hosted'); agree(false);}}>
      <option value="local">Local machine</option><option value="hosted">Gateway-direct (access token only)</option>
    </select></label>
    ${!choosing && html`<details><summary>Compare Local machine and Gateway-direct</summary><${ModeNote} /></details>`}
    ${choosing && html`<div><${ModeNote} />
      <p class="note">Share this login through <b>${v.device.gateway_host}</b> for up to ${duration(Math.min(minutes, Math.floor(v.hosted_access.max_offline_seconds / 60)))} offline? Your refresh token stays here. A compromised gateway could copy your access token and use it outside your limits until the provider invalidates it.</p>
      <label class="check"><span>I trust this gateway with this login’s short-lived access token.</span>
        <input type="checkbox" checked=${consent} onChange=${e => agree(e.target.checked)} /></label>
      <button type="button" disabled=${!consent || !(l.expires > Date.now()/1000+60)} onClick=${() => act('set_hosted',{id:l.id,enabled:true})}>Enable Gateway-direct</button>
    </div>`}
  </div>`;
}

export function Logins({ v, act, preview }) {
  const [adding, setAdding] = useState(false);
  const addable = Object.keys(v.admin || {}).length ? Object.keys(v.admin) : ['claude', 'codex'];
  const [provider, setProvider] = useState(() => addable[0] || 'codex');
  const selected = addable.includes(provider) ? provider : addable[0];
  const [path, setPath] = useState('');
  const [message, setMessage] = useState('');
  const [pending, setPending] = useState(null);
  const [idleOpen, setIdleOpen] = useState(false);
  const add = async (e) => {
    e.preventDefault();
    const answer = await act('add_login', { provider: selected, path });
    if (answer) { setMessage(answer); setPath(''); setAdding(false); }
  };
  const row = (l) => {
    const expired = l.expires != null && l.expires <= Date.now() / 1000;
    const tone = l.renew_failed ? 'bad' : l.found && !expired ? 'ok' : 'warn';
    const text = l.renew_failed ? 'could not be renewed. Sign in again in this folder.'
      : l.found ? (l.expires ? (expired ? `expired at ${clock(l.expires)}` : `signed in · fresh until ${clock(l.expires)}`) : 'login found')
      : 'not signed in';
    const state = l.view && DONOR_STATES[l.view.state];
    const quota = l.quota ?? l.view?.quota;
    const usesNativeQuota = l.provider === 'antigravity' && !l.direct;
    return html`<li key=${l.id}><div class="what">
      <div class="row"><span class="grow"><${Agent} p=${l.provider} /></span>
        ${!preview && state && html`<${Pill} tone=${state[0]}>${state[1]}<//>`}
        ${l.shared && html`<button type="button" class="share-switch" role="switch"
          aria-checked=${String(l.enabled)} aria-label=${`Share ${l.name} login`} disabled=${pending != null}
          onClick=${async () => {
            setPending(l.id);
            await act('set_login', { id: l.id, enabled: !l.enabled });
            setPending(null);
          }}><span aria-hidden="true">Share</span><span class="switch-track" aria-hidden="true"></span>
          <span class="switch-state" aria-hidden="true">${l.enabled ? 'On' : 'Off'}</span></button>`}
      </div>
      ${(l.email || l.plan) && html`<span class="acct" id=${`account-${l.id}`}>
        ${l.email && html`<${Email} key=${l.email} text=${l.email} />`}${l.email && l.plan ? ' · ' : ''}${l.plan?.includes('@') ? html`<${Email} key=${l.plan} text=${l.plan} />` : l.plan}</span>`}
      ${l.found && !l.email && !l.plan && html`<span class="acct">${l.folder.includes('@') ? html`<${Email} text=${l.folder} />` : l.folder}</span>`}
      ${(!l.found || l.renew_failed) && html`<p class=${`t-${tone}`}>${text}</p>`}
      ${!preview && l.view?.state === 'duplicate' && html`<p class="note">Paused here because another device started sharing this account earlier. It takes over automatically if that device stops.</p>`}
      ${!preview && (l.shared || l.direct) && html`<${LoginMode} v=${v} l=${l} act=${act} />`}
      ${!preview && usesNativeQuota && (l.found || quota) && l.view?.state !== 'duplicate' && html`<${QuotaSummary} quota=${quota || {}} />`}
      ${l.shared && html`<${LoginShares} login=${l} admin=${v.admin[l.provider]} act=${act} preview=${preview} hideWindows=${usesNativeQuota} />`}
      <details class="login-options"><summary>Login details</summary>
      ${l.found && !l.renew_failed && html`<p class="note">${text}</p>`}
      <span class="sub">${l.folder.includes('@') ? html`<${Email} key=${l.folder} text=${l.folder} />` : l.folder}
        ${l.duplicates ? ' · This account was found in more than one folder.' : ''}</span></details>
    </div></li>`;
  };
  // Logins that are signed in and shared, or need a new sign-in, stay in view; the rest fold away.
  const running = (l) => l.direct || l.renew_failed || (l.found && l.shared && l.enabled);
  const shown = v.logins.filter(running);
  const folded = v.logins.filter((l) => !running(l));
  return html`${shown.length ? html`<ul class="list login-list">${shown.map(row)}</ul>` : null}
  ${folded.length ? (shown.length
    ? html`<details class="idle-logins" open=${idleOpen} onToggle=${(e) => setIdleOpen(e.currentTarget.open)}><summary>${folded.length} not in use</summary><ul class="list login-list">${folded.map(row)}</ul></details>`
    : html`<ul class="list login-list">${folded.map(row)}</ul>`) : null}
  <div class="row">
    <button type="button" class="small" onClick=${() => { setAdding(!adding); setMessage(''); }} aria-expanded=${adding}>Add a folder…</button>
    <${Copy} label="Copy prompt" text=${`Read the Find login folders section of the Agent Relay skill at "${v.skill}". Find the folders where my Claude Code, Codex and Antigravity logins live, including custom homes in environment variables, shell setup and CLI wrappers. Report the agent and absolute path for each folder so I can add it in Agent Relay. Do not open, print, copy or refresh any credentials.`} />
  </div>
  ${adding && html`<form class="login-folder" onSubmit=${add}>
    <label>Agent <select value=${selected} onChange=${(e) => setProvider(e.target.value)}>
      ${addable.map((id) => html`<option value=${id}>${NAMES[id] ?? id}</option>`)}
    </select></label>
    <label>Login folder <input type="text" value=${path} required onInput=${(e) => setPath(e.target.value)} /></label>
    <button type="submit">Add</button>
  </form>`}
  ${message && html`<p class="note" role="status">${message}</p>`}`;
}

function Welcome({ v }) {
  const d = v.device;
  const [fresh, setFresh] = useState(v.settings.keep_fresh);
  const [auto, setAuto] = useState(true);
  const [err, setErr] = useState('');
  const [busy, setBusy] = useState(false);
  const act = async (cmd, args) => {
    setErr('');
    try {
      const answer = await call(cmd, args);
      window.dispatchEvent(new Event('relay-refresh'));
      return answer;
    } catch (e) { setErr(String(e)); }
  };
  const start = async () => {
    setBusy(true); setErr('');
    try { await call('start', { keepFresh: fresh, autostart: auto }); } catch (x) { setErr(String(x)); }
    setBusy(false);
  };
  return html`<main>
    <${Intro} id="welcome" title=${`Welcome, ${d.person}`}>Joining <b>${d.gateway_host}</b> as <b>${d.name}</b><//>
    ${v.fatal && html`<p class="err">${v.fatal}</p>`}
    ${d.shares && html`<section class="card"><header><h2>Logins on this computer</h2></header>
      ${!v.welcomed && html`<p class="note">Connecting to ${d.gateway_host} for your share…</p>`}
      ${v.welcomed && html`<p class="note">You can adjust each share up to the admin's limit.</p>`}
      <${Logins} v=${v} act=${act} preview=${true} /></section>`}
    ${d.uses && html`<section class="card"><header><h2>Relay account</h2></header>
      <p class="note">A second account from the pool for when your own limit runs out. Start it in a terminal with:</p>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /><${Cmd} text="relay agy" /></div>
      <p class="note">Your own claude, codex and agy keep using your own account.</p></section>`}
    ${(d.shares || !v.headless) && html`<section class="card checks">
      ${d.shares && html`<label class="check"><span><b>Keep logins fresh</b><span class="sub">so sharing keeps working when nobody opens Claude Code, Codex or Antigravity</span></span>
        <input type="checkbox" id="keep-fresh" checked=${fresh} onChange=${(e) => setFresh(e.target.checked)} /></label>`}
      ${!v.headless && html`<label class="check"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
        <input type="checkbox" id="autostart" checked=${auto} onChange=${(e) => setAuto(e.target.checked)} /></label>`}</section>`}
    <button class="main big" id="start" disabled=${busy || v.starting || (d.shares && !v.welcomed && !v.fatal)} onClick=${start}>Start</button>
    ${(err || v.start_error) && html`<p class="err">${err || v.start_error}</p>`}
  </main>`;
}

// --- Tabs ---------------------------------------------------------------------------------

// Where sharing stops in the account's use of a window (percent of the account): the share on
// top of where the account stood when the relay began, or the gateway's ceiling. `val` is the
// share as set here, which may be a slider position not saved yet. None before the relay used
// the window.
function stopsAt(d, val) {
  if (d?.base == null) return null;
  const ceiling = d.account_ceiling ?? (d.stops_at != null && d.stops_at < d.base + d.share ? d.stops_at : 100);
  return Math.min(d.base + val, ceiling);
}

// The account's whole use of the window against where sharing stops. Both are percent of the
// account, as the provider reports them, so they match what Codex or Claude Code show.
function reportedPct(d) {
  return d && 'reported_pct' in d ? d.reported_pct : d?.account_pct;
}

export function usedText(d, stop, val) {
  const used = reportedPct(d);
  if (used != null && d?.stale) return `${used}% last reported · reading is out of date`;
  if (used != null) return stop == null ? `${used}% used` : `${used}% used · stops at ${pct(stop)}`;
  let reason = 'no reading yet';
  if (d?.blocked_by) {
    reason = `not used while the ${d.blocked_by === 'week' ? 'weekly' : '5-hour'} sharing limit is reached`;
  } else if (d?.not_reported) {
    reason = 'provider did not report this window';
  } else if (d?.reset_at) {
    reason = `reset at ${clock(d.reset_at)} · not read since`;
  } else if (d?.has_reading) {
    reason = 'no current reading';
  }
  return `${reason} · share ${pct(val)}`;
}

function Bar({ d, stop }) {
  // Grey: the account's use before the relay began; accent: its use since (the pool's and the
  // owner's); the mark: where sharing stops.
  const used = Math.min(100, reportedPct(d) ?? 0), base = Math.min(used, d?.base ?? used), mark = Math.min(100, stop ?? 0);
  return html`<div class="bar"><i class="own" style=${`width:${base}%`}></i><i class="pool" style=${`left:${base}%;width:${used - base}%`}></i>
    ${stop != null && html`<b style=${`left:${mark}%`}></b>`}</div>`;
}

const DONOR_STATES = {
  ok: ['ok', 'ready'], paused: ['warn', 'paused'], exhausted: ['warn', 'limit used'], ceiling: ['warn', 'account sharing ceiling reached'],
  duplicate: ['mute', 'already shared elsewhere'],
  login_rejected: ['bad', 'login rejected'], unreachable: ['bad', 'provider unreachable'], no_login: ['mute', 'not signed in'], off: ['mute', 'not shared'],
};

function ThisComputer({ v, act }) {
  const d = v.device;
  if (!d.shares) {
    return html`<section class="card"><header><h2>This computer only uses the pool</h2></header>
      <p class="note">Its logins are not shared. Ask the admin for an invite that shares if you want to give some back.</p></section>`;
  }
  const served = v.served_today;
  const paused = v.paused || v.paused_by_admin;
  return html`
    <section class="card"><header class="card-head"><h2>Sharing</h2>
      <${Pill} tone=${paused ? 'warn' : v.connected ? 'ok' : 'live'} id="sharing-state">${v.paused_by_admin ? 'Paused by the admin' : v.paused ? 'Paused by you' : v.connected ? 'On' : 'Connecting'}<//>
      <span class="grow"></span>
      <button id="pause" class=${v.paused ? 'main' : ''} onClick=${() => act('set_paused', { paused: !v.paused })}>${v.paused ? 'Resume sharing' : 'Pause sharing'}</button></header>
      <p class="note">${paused ? 'Nothing new is sent to this computer. Running answers finish.' : 'Others use this computer\'s logins up to your share.'}</p>
    </section>
    <section class="card accounts"><header><h2>Logins</h2></header><${Logins} v=${v} act=${act} />
      <label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">renews a login shortly before it runs out, with the agent's own CLI</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label></section>
    <section class="card activity"><header class="card-head"><h2>Served locally for the pool today</h2>
      ${v.last_served && html`<span class="sub">last ${ago(v.last_served)}</span>`}</header>
      <div class="figures" id="served"><div><span>Requests</span><b class="num">${served.requests}</b></div>
        <div><span>Tokens</span><b class="num">${tokens(served.input + served.output)}</b></div></div></section>`;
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
      <details><summary>Who handles your requests?</summary><${ModeNote} /></details>
      <p class="note">A second account from the pool, for when your own limit runs out.</p></section>
    <${AskDonors} v=${v} />
    <section class="card"><header><h2>Use it in a terminal</h2></header>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /><${Cmd} text="relay agy" /></div>
      ${cli.installed ? html`<p class="note">The relay command is at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note">The relay command is not installed yet.</p>
          <button onClick=${() => act('install_cli')}>Install the relay command</button>`
        : html`<p class="note">The relay command is not on this computer's PATH.</p>`}
      <p class="note">Your own claude, codex and agy keep using your own account.</p></section>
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

// Notices that ask the person to do something (come online, sign in again, update), until dismissed.
function Notices({ v, setTab }) {
  const [gone, setGone] = useState([]);
  const key = (n) => `${n.kind}:${n.at}`;
  return (v.notices || []).filter((n) => !gone.includes(key(n))).map((n) => html`<p class="notice" id=${`notice-${n.kind}`}>
    <span class="grow">${n.text} <span class="sub">${clock(n.at)}</span></span>
    ${n.kind === 'update_available' && setTab && html`<button class="small" onClick=${() => setTab('settings')}>Settings</button>`}
    <button class="small" onClick=${() => setGone([...gone, key(n)])}>Dismiss</button></p>`);
}

// Persistent notice board for version warnings and available updates, with a direct update action.
export function UpdateNotice({ v, act, setTab }) {
  const u = v.update || {};
  if (v.warning) {
    return html`<div class="err update-banner" id="version-warning" role="alert">
      <span class="grow">${v.warning}</span>
      <span class="row">
        ${u.enabled && u.available ? html`<${UpdateButton} v=${v} act=${act} />`
          : setTab ? html`<button class="small" onClick=${() => setTab('settings')}>Open Settings</button>` : null}
      </span>
    </div>`;
  }
  if (u.enabled && u.available) {
    return html`<div class="notice update-banner" id="update-available" role="status">
      <span class="grow">Agent Relay <b>${u.available}</b> is available. Update in Settings to stay current.</span>
      <${UpdateButton} v=${v} act=${act} />
    </div>`;
  }
  return null;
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
      : !r ? '' : r.ok ? `Everything works for ${r.checks?.some((c) => c.id === 'client:agy') ? 'Claude Code, Codex and Antigravity' : 'Claude Code and Codex'}${client ? ` (as "${client}")` : ''}. No tokens used.` : `${bad.length} thing${bad.length > 1 ? 's' : ''} to fix`}</span>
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
  const block = a ? [...(agent === 'antigravity' ? [] : [`home ${a.home}`]), ...a.env.map(([k, x]) => `${k}=${x}`)].join('\n') : '';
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
      <${Chips} id="agent-chips" items=${[['claude', NAMES.claude], ['codex', NAMES.codex], ['antigravity', NAMES.antigravity]]} value=${agent} set=${setAgent} />
      ${a ? html`<p class="note">Add an account named <b>${a.name}</b> with ${agent === 'antigravity' ? 'these gateway environment variables' : 'this home folder and environment'}.</p>
        <${Cmd} id="account-block" block text=${block} shown=${hide(block)} />
        <p class="lab">Or start it in a terminal</p>
        <${Cmd} id="account-command" text=${a.command} shown=${hide(a.command)} />
        ${agent === 'antigravity' && html`<p class="note">In T3 Code, add a separate Antigravity provider instance and select Google account. The gateway variables let it start without a sign-in.</p>`}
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
  const [confirmLeave, setConfirmLeave] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [leaveErr, setLeaveErr] = useState('');
  const savedSource = v.settings?.update_source || 'official';
  const [updSource, setUpdSource] = useState(savedSource);
  const [updUrl, setUpdUrl] = useState(v.settings?.update_url || '');
  const [updErr, setUpdErr] = useState('');
  const [updBusy, setUpdBusy] = useState(false);
  const d = v.device;
  const leave = async () => {
    setLeaving(true); setLeaveErr('');
    try {
      await call('leave_relay');
      setConfirmLeave(false);
      window.dispatchEvent(new Event('relay-refresh'));
    } catch (x) { setLeaveErr(String(x)); }
    setLeaving(false);
  };
  const saveUpdateSource = async (source, url) => {
    setUpdBusy(true); setUpdErr('');
    try {
      await call('set_update_source', { source, url: url ?? null });
      window.dispatchEvent(new Event('relay-refresh'));
    } catch (x) { setUpdErr(String(x)); }
    setUpdBusy(false);
  };
  const updateHost = v.settings?.update_host;
  const defaultHost = v.settings?.default_update_host || 'agent-relay.debopamchowdhury.com';
  const defaultUrl = v.settings?.default_update_url || 'https://agent-relay.debopamchowdhury.com';
  const overridden = !!v.settings?.update_overridden;
  return html`
    ${(!v.headless || d.shares) && html`<section class="card"><header><h2>This app</h2></header>
      ${!v.headless && html`<label class="check ruled"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
        <input type="checkbox" id="set-autostart" checked=${v.settings.autostart} onChange=${(e) => act('set_autostart', { on: e.target.checked })} /></label>`}
      ${d.shares && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">on by default</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label>`}</section>`}
    <section class="card"><header><h2>Relay</h2></header>
      <dl class="kv"><div><dt>Gateway</dt><dd id="gateway" class="code">${d.gateway}</dd></div><div><dt>Person</dt><dd>${d.person}</dd></div>
        <div><dt>Computer</dt><dd>${d.name}</dd></div><div><dt>Device</dt><dd class="code">${d.device_id}</dd></div>
        <div><dt>Version</dt><dd>Agent Relay ${v.version}</dd></div></dl>
      ${confirmLeave ? html`<p class="note">Disconnect this computer from <span class="code">${d.gateway}</span> and return to the Gateway / Circles screen. Your local provider logins are untouched.</p>
        <div class="row">
          <button id="confirm-leave-relay" class="danger" disabled=${leaving} onClick=${leave}>${leaving ? 'Leaving…' : 'Confirm leave'}</button>
          <button id="cancel-leave-relay" disabled=${leaving} onClick=${() => { setConfirmLeave(false); setLeaveErr(''); }}>Cancel</button>
        </div>`
        : html`<button id="leave-relay" onClick=${() => setConfirmLeave(true)}>Leave this relay</button>`}
      ${leaveErr && html`<p class="err">${leaveErr}</p>`}</section>
    <section class="card"><header class="card-head"><h2>Updates</h2>
      <span class="sub" id="update-state">${!v.update?.enabled ? 'manual download' : !updateHost ? 'off' : v.update.available ? `${v.update.available} available` : v.update.checked_at ? 'up to date' : ''}</span></header>
      ${!v.headless && html`<label class="field">Update source
        <select id="update-source" value=${updSource} disabled=${updBusy || overridden} onChange=${(e) => {
          const next = e.target.value;
          setUpdSource(next);
          setUpdErr('');
          if (next !== 'custom') saveUpdateSource(next, null);
        }}>
          <option value="official">Official (${defaultHost})</option>
          <option value="gateway">Joined gateway (${d.gateway_host})</option>
          <option value="custom">Custom HTTPS URL</option>
          <option value="off">Off (manual only)</option>
        </select></label>
        ${updSource === 'custom' && !overridden && html`<form class="row" onSubmit=${(e) => { e.preventDefault(); saveUpdateSource('custom', updUrl); }}>
          <input type="text" id="update-url" class="grow" value=${updUrl} onInput=${(e) => setUpdUrl(e.target.value)} placeholder="https://updates.example.com" autocomplete="off" spellcheck="false" />
          <button type="submit" id="save-update-url" disabled=${updBusy || !updUrl.trim()}>Save</button>
        </form>`}
        ${overridden && html`<p class="note">Overridden by <code>RELAY_UPDATE_URL</code>.</p>`}
        ${updErr && html`<p class="err">${updErr}</p>`}`}
      ${v.update?.enabled
        ? (updateHost
          ? html`<p class="note">Updates come from ${updateHost}. The app checks each one is signed with the Agent Relay key before installing it.</p>
            <${UpdateButton} v=${v} act=${act} />`
          : html`<p class="note">Automatic updates are off. Download new releases from ${defaultHost}.</p>`)
        : html`<p class="note">This build updates by hand: download the latest release from ${defaultHost}.</p><${Cmd} text=${defaultUrl} />`}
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
// A donor's share and what it can still give are percent of their own account: the owner's
// own use counts too, so nobody's tokens can be promised from them. The budget card says that.
const left = (w) => (w ? `can give ${pct(w.left)} more of their account (share ${pct(w.share)})${w.resets_at ? `, resets ${when(w.resets_at)}` : ''}` : '-');
const canServe = (d) => !d.mine && (d.state === 'ready' || d.state === 'busy');

function PoolAgent({ a }) {
  const name = NAMES[a.agent] || a.agent;
  // Your own logins never serve you through the pool, so they are not listed here.
  const others = a.donors.filter((d) => !d.mine);
  const online = others.length;
  const ready = others.filter(canServe).length;
  return html`<section class="card" id=${`pool-${a.agent}`}><header class="card-head"><h2><${Agent} p=${a.agent} /></h2>
    <span class="sub">${online ? `${online} donor${online === 1 ? '' : 's'} online` : ''}</span></header>
    ${!online ? html`<p class="note">Nobody else is sharing ${name} right now.</p>` : html`
      <p class="note pool-ready">${ready ? `${ready} of ${online} can take your ${name} requests now.` : `None of the ${online} can take your ${name} requests right now.`}</p>
      <ul class="list">${others.map((d) => {
        const [tone, said] = POOL_STATES[d.state] || ['mute', d.state];
        return html`<li><span class=${`dot ${tone}`}></span><span class="what"><span><b>${d.name}</b>${`${d.device ? ` · ${d.device}` : ''} · `}<span class=${`t-${tone}`}>${said}${d.state === 'limited' && d.until ? ` until ${when(d.until)}` : ''}</span></span>
          <span class="acct">${d.hosted ? 'Gateway-direct (verified upstream)' : 'Local machine'}</span>
          ${WINDOWS.map(([w, label]) => html`<span class="acct">${label}: ${left(d.windows[w])}</span>`)}</span></li>`;
      })}</ul>`}
  </section>`;
}

// The tokens the admin allows this person, over all agents and donors: what is left of them is
// the one figure the pool can promise.
function PoolBudget({ b }) {
  const free = (x) => Math.max(0, x.limit - x.used);
  const row = (label, x) => html`<div><span>${label}</span><b class="num">${tokens(free(x))}</b><em class="sub">left of ${tokens(x.limit)}</em></div>`;
  return html`<section class="card" id="pool-budget"><header class="card-head"><h2>Your tokens</h2><span class="sub">set by your admin, for every agent</span></header>
    <div class="figures three">${row('Last hour', b.hour)}${row('Last 24 hours', b.day)}
      <div><span>At once</span><b class="num">${b.parallel.used}</b><em class="sub">running of ${b.parallel.limit}</em></div></div>
    <p class="note">Donors' percentages are of their own accounts, which they also use themselves, so they are not tokens set aside for you.</p></section>`;
}

// The dashboard's map, overview and activity on the gateway's read-only board. A click only
// highlights; nothing here opens an editor or changes anything.
function PoolBoard({ board, gateway }) {
  const [pf, setPf] = useState('');
  const [sel, setSel] = useState(null);
  // A pulse per device when one of its requests finishes, as on the dashboard.
  const seen = useRef(null), pulses = useRef(new Map());
  const recent = useMemo(() => [...board.recent].sort((a, b) => b.at - a.at), [board]);
  const snap = useMemo(() => ({ ...board, gateway: { ...board.gateway, public_url: gateway } }), [board, gateway]);
  const inflight = useMemo(() => new Map(board.inflight.map((e) => [e.id, e])), [board]);
  const view = useMemo(() => Board.derive(snap, inflight, recent, pf), [snap, inflight, recent, pf]);
  useMemo(() => {
    const fresh = seen.current;
    seen.current = new Set(recent.map((e) => e.id));
    if (!fresh) return;
    const bump = new Set();
    for (const e of recent) if (e.phase === 'done' && !fresh.has(e.id)) {
      bump.add('c:' + e.consumer_id);
      if (e.donor_id) bump.add('d:' + Board.donorDevice(view.donors, e.donor_id));
    }
    for (const k of bump) pulses.current.set(k, (pulses.current.get(k) || 0) + 1);
  }, [recent, view.donors]);
  const picked = sel && (sel.kind === 'donor' ? view.donors.has(sel.id) : view.consumers.has(sel.id)) ? sel : null;
  const related = Board.mapRelations(view, picked);
  const select = (kind, id) => setSel(kind === 'donor' ? { kind, id: Board.donorDevice(view.donors, id) } : kind === 'consumer' ? { kind, id } : null);
  const events = recent.filter((e) => (!pf || e.provider === pf) && (!picked || (picked.kind === 'donor' ? Board.donorDevice(view.donors, e.donor_id) === picked.id : e.consumer_id === picked.id)));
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
    ${pool.budget && html`<${PoolBudget} b=${pool.budget} />`}
    <section class="card"><details><summary>Who handles your requests?</summary><${ModeNote} /></details></section>
    ${pool.agents.map((a) => html`<${PoolAgent} a=${a} />`)}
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
  return html`<main class="workspace">
    <aside class="navigation"><header class="head"><div class="row"><div class="brand grow"><${Mark} /><h1 class="name">Agent Relay</h1></div>
      <${Pill} tone=${tone} id="tray-state" state=${v.tray}>${label}<//></div>
      <div class="headline" id="headline">${v.headline}</div></header>
    <nav class="tabs" role="tablist">${tabs.map(([k, t]) => html`<button class=${tab === k ? 'on' : ''} id=${`tab-${k}`} role="tab" aria-selected=${tab === k} onClick=${() => setTab(k)}>${t}</button>`)}</nav></aside>
    <div class="workspace-body"><h2 class="page-title">${tabs.find(([key]) => key === tab)?.[1]}</h2>
    ${v.fatal && html`<p class="err">${v.fatal}</p>`}
    <${UpdateNotice} v=${v} act=${act} setTab=${setTab} />
    ${v.start_error && html`<p class="err">${v.start_error}</p>`}
    <${Notices} v=${v} setTab=${setTab} />
    <div class=${`tab-content tab-${tab}`}>

    ${tab === 'computer' && html`<${ThisComputer} v=${v} act=${act} />`}
    ${tab === 'account' && html`<${RelayAccount} v=${v} act=${act} setTab=${setTab} />`}
    ${tab === 'pool' && v.pool && html`<${Pool} v=${v} />`}
    ${tab === 'apps' && v.device.uses && html`<${OtherApps} v=${v} act=${act} />`}
    ${tab === 'settings' && html`<${Settings} v=${v} act=${act} />`}
    </div>
    ${err && err !== v.update?.error && html`<p class="err">${err}</p>`}
    <div class="foot">Agent Relay ${v.version}${v.settings.autostart ? ' · starts with this computer' : ''}</div></div>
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

const root = typeof document !== 'undefined' && document.getElementById('root');
if (root) render(html`<${App} />`, root);
