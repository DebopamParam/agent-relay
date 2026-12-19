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

function Copy({ text, label = 'Copy', ariaLabel }) {
  const [state, setState] = useState('idle');
  const onCopy = async () => {
    const ok = await copy(text);
    setState(ok ? 'done' : 'fail');
    setTimeout(() => setState('idle'), 1800);
  };
  const shown = state === 'done' ? 'Copied' : state === 'fail' ? 'Copy failed' : label;
  return html`<button type="button" class=${`small copy${state === 'done' ? ' done' : ''}`}
    aria-label=${ariaLabel || label} onClick=${onCopy}>${shown}</button>`;
}

// One choice of a few, as an accessible keyboard-navigable radio group.
function Chips({ id, items, value, set, label }) {
  const idx = items.findIndex(([k]) => k === value);
  const onKeyDown = (e) => {
    if (!['ArrowRight', 'ArrowLeft', 'ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    e.preventDefault();
    const last = items.length - 1;
    let next = idx < 0 ? 0 : idx;
    if (e.key === 'ArrowRight' || e.key === 'ArrowDown') next = (next + 1) % items.length;
    else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') next = (next - 1 + items.length) % items.length;
    else if (e.key === 'Home') next = 0;
    else if (e.key === 'End') next = last;
    set(items[next][0]);
    const el = e.currentTarget.parentElement?.querySelectorAll('button[role="radio"]')[next];
    if (el) el.focus();
  };
  return html`<div class="chips" role="radiogroup" aria-label=${label || id} id=${id}>${items.map(([k, text]) => html`<button type="button" class=${`chip${value === k ? ' on' : ''}`}
    role="radio" aria-checked=${value === k} tabIndex=${value === k ? 0 : -1} data-k=${k}
    onKeyDown=${onKeyDown} onClick=${() => set(k)}>${text}</button>`)}</div>`;
}

// A copy field. `shown` is what the field displays when it differs from what Copy copies
// (a masked key).
function Cmd({ text, shown, id, block, copyLabel }) {
  return html`<div class=${`cmd${block ? ' block' : ''}`} id=${id}><code>${shown ?? text}</code><${Copy} text=${text} ariaLabel=${copyLabel || `Copy ${shown || text}`} /></div>`;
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

const STATUS_PILL = {
  sharing: ['ok', 'Sharing'],
  ready: ['ok', 'Ready'],
  connected_no_logins: ['warn', 'No logins ready'],
  benched: ['warn', 'Rate-limited (429)'],
  limited: ['warn', 'At quota cap'],
  duplicate: ['warn', 'Shared elsewhere'],
  connecting: ['live', 'Connecting'],
  paused: ['warn', 'Paused'],
  stopped: ['mute', 'Stopped'],
  offline: ['mute', 'Offline'],
  attention: ['bad', 'Needs you'],
  setup: ['mute', 'Not connected'],
};

// --- Private Circles -------------------------------------------------------------------

export function validateCircleLimits(raw) {
  const errors = {};
  const parseIntField = (val, max, label) => {
    const s = String(val ?? '').trim();
    if (!s || !/^\d+$/.test(s)) return { err: `Enter a whole number (0–${max.toLocaleString()}) for ${label}.` };
    const n = Number(s);
    if (!Number.isSafeInteger(n) || n < 0 || n > max) return { err: `${label} must be between 0 and ${max.toLocaleString()}.` };
    return { value: n };
  };
  const f5 = parseIntField(raw?.five_hours, 1_000_000_000, '5-hour tokens');
  const fw = parseIntField(raw?.week, 1_000_000_000, 'Weekly tokens');
  if (f5.err) errors.five_hours = f5.err;
  if (fw.err) errors.week = fw.err;
  if (!f5.err && !fw.err && f5.value > fw.value) {
    errors.five_hours = '5-hour cap cannot exceed the weekly cap.';
  }
  const ok = Object.keys(errors).length === 0;
  return {
    ok,
    errors,
    limits: ok ? { five_hours: f5.value, week: fw.value, slots: 0 } : null,
  };
}

function limitsToDraft(l) {
  return {
    five_hours: String(l?.five_hours ?? 0),
    week: String(l?.week ?? 0),
  };
}

function CircleLimits({ idPrefix, value, set, errors = {} }) {
  const fields = [
    ['five_hours', '5-hour tokens', 1_000_000_000],
    ['week', 'Weekly tokens', 1_000_000_000],
  ];
  return html`<div>
    <div class="circle-limits">${fields.map(([key, title, max]) => {
      const errId = `${idPrefix}-${key}-err`;
      const hasErr = !!errors[key];
      return html`<label class="field">${title}
        <input type="number" inputMode="numeric" min="0" max=${max} step="1"
          value=${value[key] ?? ''} aria-invalid=${hasErr ? 'true' : 'false'}
          aria-describedby=${hasErr ? errId : null}
          onInput=${(e) => set({ ...value, [key]: e.target.value })} />
        ${hasErr && html`<span id=${errId} class="field-err" role="alert">${errors[key]}</span>`}
      </label>`;
    })}</div>
    <p class="note">Rolling token windows across requests (0 disables sharing for that window).</p>
  </div>`;
}

function formatRelativeAge(ts, nowSec) {
  if (!ts) return '';
  const diff = Math.max(0, Math.floor(nowSec - ts));
  if (diff < 5) return 'just now';
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

function formatDurationMs(ms) {
  if (ms == null) return '';
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

function UsageBar({ used = 0, limit = 0, label }) {
  const pct = limit > 0 ? Math.min(100, (used / limit) * 100) : 0;
  const tone = pct >= 95 ? 'bad' : pct >= 80 ? 'warn' : 'ok';
  return html`<div class="circle-meter">
    <div class="circle-meter-top">
      <span>${label}</span>
      <b>${tokens(used)}${limit > 0 ? ` / ${tokens(limit)}` : ''}</b>
    </div>
    ${limit > 0 && html`<div class="meter-track"><span class=${`meter-fill ${tone}`} style=${`width:${pct.toFixed(1)}%`}></span></div>`}
  </div>`;
}

export function CircleFriend({ peer, circleLimits, revision, run, busy, nowSec = Math.floor(Date.now() / 1000) }) {
  const [share, setShare] = useState(() => (peer.approved ? !!peer.may_consume : true));
  const [receive, setReceive] = useState(!!peer.may_receive_prompts);
  const [customLimits, setCustomLimits] = useState(!!peer.custom_limits);
  const [limits, setLimits] = useState(() => limitsToDraft(peer.limits));
  const [verified, setVerified] = useState(false);
  const [label, setLabel] = useState(peer.label || '');
  const [dirty, setDirty] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [confirmRevoke, setConfirmRevoke] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const lastRev = useRef(revision);
  const id = peer.id;

  // Keep untouched forms in sync with saved policy; warn instead of clobbering dirty edits.
  useEffect(() => {
    const revChanged = revision != null && lastRev.current != null && revision !== lastRev.current;
    if (!dirty) {
      setShare(peer.approved ? !!peer.may_consume : true);
      setReceive(!!peer.may_receive_prompts);
      setCustomLimits(!!peer.custom_limits);
      setLimits(limitsToDraft(peer.limits));
      setLabel(peer.label || '');
      setConflict(false);
      lastRev.current = revision;
    } else if (revChanged) {
      setConflict(true);
      setSettingsOpen(true);
    }
  }, [revision, peer.approved, peer.may_consume, peer.may_receive_prompts, peer.custom_limits, peer.label, peer.limits?.five_hours, peer.limits?.week, peer.limits?.slots, dirty]);

  const reloadLatest = () => {
    setShare(peer.approved ? !!peer.may_consume : true);
    setReceive(!!peer.may_receive_prompts);
    setCustomLimits(!!peer.custom_limits);
    setLimits(limitsToDraft(peer.limits));
    setLabel(peer.label || '');
    setDirty(false);
    setConflict(false);
    lastRev.current = revision;
  };

  const check = (share && customLimits)
    ? validateCircleLimits(limits)
    : { ok: true, errors: {}, limits: peer.limits };
  const displayName = peer.label || id.slice(0, 12);
  const save = async (force = false) => {
    if (!check.ok) return;
    const action = {
      op: 'approve',
      id,
      label,
      phrase: peer.phrase,
      may_consume: share,
      may_receive_prompts: receive,
      custom_limits: customLimits,
    };
    if (customLimits) action.limits = check.limits;
    if (!force && lastRev.current != null) action.expected_revision = lastRev.current;
    const ok = await run(action);
    if (ok) {
      setDirty(false);
      setConflict(false);
      lastRev.current = revision != null ? revision + 1 : null;
    }
  };

  const served5h = peer.served_5h ?? 0;
  const servedWeek = peer.served_week ?? peer.served ?? 0;
  const activeSlots = peer.active ?? 0;
  const effectiveLimits = peer.custom_limits ? peer.limits : (circleLimits || peer.limits);
  const byProv = Object.entries(peer.by_provider || {}).filter(([, st]) => (st?.week || 0) > 0);
  const myOffers = peer.my_offers || [];

  const controls = html`
    ${conflict && html`<div class="notice" role="alert">
      <span class="grow">Saved settings for ${displayName} changed elsewhere while you were editing.</span>
      <button type="button" class="small" onClick=${reloadLatest}>Reload latest</button>
    </div>`}
    <label class="field">Friend’s name on this computer<input type="text" maxLength="40" value=${label} placeholder=${id.slice(0, 12)}
      onInput=${(e) => { setLabel(e.target.value); setDirty(true); }} /></label>
    <div class="row">
      <label><input type="checkbox" checked=${share} onChange=${(e) => { setShare(e.target.checked); setDirty(true); }} /> Contribute to Pool</label>
      <label><input type="checkbox" checked=${receive} onChange=${(e) => { setReceive(e.target.checked); setDirty(true); }} /> Use Pool</label>
    </div>
    ${receive && html`<p class="note">Lets this friend’s machine see your code and prompts and return tool calls when routing your requests to their quota. If their limit runs out, requests automatically fail over to another available friend in this circle.</p>`}
    ${share && peer.approved && html`<div class="circle-custom-limits">
      <label><input type="checkbox" checked=${customLimits} onChange=${(e) => { setCustomLimits(e.target.checked); setDirty(true); }} /> Use custom token limits for ${displayName}</label>
      ${customLimits
        ? html`<${CircleLimits} idPrefix=${`peer-${id.slice(0, 8)}`} value=${limits} set=${(next) => { setLimits(next); setDirty(true); }} errors=${check.errors} />`
        : html`<p class="note">Sharing from this circle’s pool limits. Need separate accounts or rules for another group? Create another circle from <b>+ New connection</b>.</p>`}
    </div>`}
    <div class="row">
      <button type="button" class="main" disabled=${busy || !check.ok || (!peer.approved && !verified)}
        onClick=${() => save(conflict)}>
        ${conflict ? 'Overwrite saved permissions' : peer.approved ? 'Save member settings' : 'Approve friend'}</button>
      ${dirty && peer.approved && html`<button type="button" class="small" disabled=${busy} onClick=${reloadLatest}>Discard edits</button>`}
    </div>
  `;

  return html`<section class="card">
    <header><h2 class="grow">${displayName}</h2>
      ${activeSlots > 0 && html`<${Pill} tone="live">${activeSlots} active<//>`}
      <span class=${'pill ' + (peer.status?.startsWith('Ready') ? 'ok' : '')}>${peer.status}</span>
      ${!confirmRevoke && html`<button type="button" class="small revoke" disabled=${busy} onClick=${() => setConfirmRevoke(true)}>Revoke</button>`}</header>
    ${confirmRevoke && html`<div class="confirm-box" role="alert">
      <p class="note">Remove <b>${displayName}</b> from this circle? They will lose access immediately and need a new invite to pair again.</p>
      <div class="row">
        <button type="button" class="small danger" disabled=${busy} onClick=${async () => { await run({ op: 'revoke', id }); setConfirmRevoke(false); }}>Confirm revoke</button>
        <button type="button" class="small" disabled=${busy} onClick=${() => setConfirmRevoke(false)}>Cancel</button>
      </div>
    </div>`}
    <p class="note">
      ${peer.offers?.length ? `Offering you: ${peer.offers.map((p) => NAMES[p]).join(' · ')}` : 'No active offers from friend'}
      ${peer.may_consume ? ` · ${myOffers.length ? `You share: ${myOffers.map((p) => NAMES[p]).join(' · ')}` : 'Not offering yet'}` : ''}
      ${peer.last_active_at ? ` · last used ${formatRelativeAge(peer.last_active_at, nowSec)}` : ''}
    </p>
    ${peer.approved && peer.offers?.length > 0 && !peer.may_receive_prompts && html`
      <div class="notice" role="status">
        <span class="grow">${displayName} is offering ${peer.offers.map((p) => NAMES[p]).join(' · ')}, but <b>Use Pool</b> is off.</span>
        <button type="button" class="small" disabled=${busy} onClick=${() => run({
          op: 'approve',
          id,
          label: peer.label || '',
          phrase: peer.phrase,
          may_consume: !!peer.may_consume,
          may_receive_prompts: true,
          custom_limits: !!peer.custom_limits,
          ...(peer.custom_limits ? { limits: peer.limits } : {}),
        })}>Enable</button>
      </div>
    `}
    ${peer.approved && peer.may_consume && !myOffers.length && peer.my_offer_reason && html`
      <p class="note t-warn" role="status">${peer.my_offer_reason}</p>
    `}
    ${peer.approved && (peer.may_consume || servedWeek > 0) && html`<div class="circle-friend-usage">
      <${UsageBar} label="5-hour used" used=${served5h} limit=${effectiveLimits?.five_hours ?? 0} />
      <${UsageBar} label="Weekly used" used=${servedWeek} limit=${effectiveLimits?.week ?? 0} />
      <div class="circle-friend-meta">
        <span>Active: <b>${activeSlots}</b>${peer.custom_limits ? ' · custom cap' : ' · circle pool'}</span>
        <span>${tokens(servedWeek)} tokens charged this week${peer.served_requests_week ? ` (${peer.served_requests_week} req)` : ''}</span>
        ${byProv.length > 0 && html`<span class="circle-prov-split">${byProv.map(([p, st]) => `${NAMES[p] || p}: ${tokens(st.week)}`).join(' · ')}</span>`}
      </div>
    </div>`}
    ${!peer.approved ? html`
      <div class="circle-verify">
        <p>Compare these words on a call or in person. If they differ, revoke this friend.</p>
        <strong>${peer.phrase}</strong>
        <label><input type="checkbox" checked=${verified} onChange=${(e) => setVerified(e.target.checked)} /> All four words match</label>
      </div>
      ${controls}
    ` : html`
      ${!peer.may_consume && !peer.may_receive_prompts && html`<p class="note">Paired — neither direction is enabled yet. Open <b>Member settings</b> below to share or use their accounts.</p>`}
      <details class="login-options" open=${settingsOpen || dirty || conflict} onToggle=${(e) => setSettingsOpen(e.currentTarget.open)}>
        <summary>Member settings${peer.custom_limits ? ' · custom limits' : ''}</summary>
        <div class="circle-member-settings">${controls}</div>
      </details>
    `}
  </section>`;
}

const CIRCLE_ACCOUNT_PILL = {
  sharing: ['ok', 'Sharing'],
  paused: ['warn', 'Paused'],
  benched: ['warn', 'Rate-limited (429)'],
  limited: ['warn', 'At quota cap'],
  duplicate: ['warn', 'Shared elsewhere'],
  login_needed: ['warn', 'Login needed'],
  stopped: ['mute', 'Stopped'],
  off: ['mute', 'Off'],
};

function CircleAccountSlider({ label, usedPct, resetAt, stopAt, disabled, onCommit, nowSec }) {
  const [val, setVal] = useState(Math.round(stopAt ?? 85));
  const [dragging, setDragging] = useState(false);
  useEffect(() => {
    if (!dragging) setVal(Math.round(stopAt ?? 85));
  }, [stopAt, dragging]);
  const pct = usedPct != null ? Math.max(0, Math.min(100, usedPct)) : null;
  const resetText = resetAt ? formatResetTime(resetAt, nowSec) : '';
  const atLimit = pct != null && pct >= val;
  return html`<div class="circle-stop-row">
    <div class="circle-stop-head">
      <span class="circle-stop-label">${label}${resetText ? html` <em>resets ${resetText}</em>` : ''}</span>
      <span class=${atLimit ? 't-warn' : ''}>
        ${pct != null ? `${Math.round(pct)}% used · ` : ''}stop at <b>${val}%</b>
      </span>
    </div>
    ${pct != null && html`<div class="meter-track circle-quota-track">
      <span class=${`meter-fill ${atLimit ? 'bad' : pct >= val - 10 ? 'warn' : 'ok'}`} style=${`width:${pct.toFixed(1)}%`}></span>
      <i class="meter-cap" style=${`left:${val}%`} title=${`Stop sharing at ${val}%`}></i>
    </div>`}
    <input type="range" min="5" max="100" step="5" value=${val} disabled=${disabled}
      aria-label=${`${label} stop-at percentage`}
      style=${fill(val, 100)}
      onInput=${(e) => { setDragging(true); setVal(Number(e.target.value)); }}
      onChange=${(e) => { const n = Number(e.target.value); setDragging(false); setVal(n); onCommit(n); }} />
  </div>`;
}

function CircleAccountRow({ account: a, busy, run, nowSec, onTouched }) {
  const pill = CIRCLE_ACCOUNT_PILL[a.state] || ['mute', a.state || 'Off'];
  const benchLeft = a.bench_until ? Math.max(0, Math.floor(a.bench_until - nowSec)) : 0;
  const pillText = a.state === 'benched' && benchLeft > 0 ? `429 · ${benchLeft}s` : pill[1];
  const q = a.quota || null;
  const usesNativeQuota = a.provider === 'antigravity' && q && (q.groups?.length || q.buckets?.length);
  const expired = a.expires != null && a.expires <= nowSec;

  const updateAccount = async (patch) => {
    onTouched(a.id);
    await run({ op: 'account', id: a.id, provider: a.provider, ...patch });
  };

  return html`<li key=${a.id}><div class="what">
    <div class="row">
      <span class="grow"><${Agent} p=${a.provider} /></span>
      ${a.active > 0 && html`<${Pill} tone="live">${a.active} active<//>`}
      <${Pill} tone=${pill[0]}>${pillText}<//>
      <button type="button" class="share-switch" role="switch"
        aria-checked=${String(!!a.enabled)} aria-label=${`Share ${a.name} account`} disabled=${busy}
        onClick=${() => updateAccount({ enabled: !a.enabled })}>
        <span aria-hidden="true">Share</span><span class="switch-track" aria-hidden="true"></span>
        <span class="switch-state" aria-hidden="true">${a.enabled ? 'On' : 'Off'}</span>
      </button>
    </div>
    ${(a.email || a.plan) && html`<span class="acct">
      ${a.email && html`<${Email} key=${a.email} text=${a.email} />`}${a.email && a.plan ? ' · ' : ''}${a.plan || ''}
    </span>`}
    ${!a.email && !a.plan && a.folder && html`<span class="acct">${a.folder}</span>`}
    ${a.enabled && a.reason && html`<p class=${`note ${['benched', 'limited', 'login_needed', 'duplicate'].includes(a.state) ? 't-warn' : ''}`}>${a.reason}</p>`}
    ${a.renew_failed && html`<p class="t-bad">Login could not be renewed — sign in again in this folder.</p>`}
    ${a.enabled && html`
      <div class="row circle-acct-actions">
        <button type="button" class="small" disabled=${busy} onClick=${() => updateAccount({ paused: !a.paused })}>
          ${a.paused ? 'Resume account' : 'Pause account'}
        </button>
        <span class="sub">
          Served: <b>${tokens(a.served_5h || 0)}</b> (5h) · <b>${tokens(a.served_week || 0)}</b> (week)${a.requests_week ? ` · ${a.requests_week} req` : ''}
        </span>
      </div>
      ${usesNativeQuota && html`<${QuotaSummary} quota=${q} nowSec=${nowSec} />`}
      <div class="circle-stop-sliders">
        <${CircleAccountSlider} label="5-hour limit" usedPct=${q?.primary_pct} resetAt=${q?.primary_reset_at}
          stopAt=${a.stop_at_5h} disabled=${busy} nowSec=${nowSec}
          onCommit=${(n) => updateAccount({ stop_at_5h: n })} />
        <${CircleAccountSlider} label="Weekly limit" usedPct=${q?.secondary_pct} resetAt=${q?.secondary_reset_at}
          stopAt=${a.stop_at_week} disabled=${busy} nowSec=${nowSec}
          onCommit=${(n) => updateAccount({ stop_at_week: n })} />
      </div>
    `}
    <details class="login-options"><summary>Account details</summary>
      <span class="sub">${a.primary ? 'Default login folder' : 'Extra login folder'}: ${a.folder || a.id}${a.duplicates ? ' · duplicate folder' : ''}</span>
      ${a.found && a.expires && html`<p class="note">${expired ? `Expired at ${clock(a.expires)}` : `Fresh until ${clock(a.expires)}`}</p>`}
      ${!a.found && html`<p class="note t-warn">Not signed in on this computer.</p>`}
    </details>
  </div></li>`;
}

export function CircleLiveActivity({ view, nowSec = Math.floor(Date.now() / 1000) }) {
  const usage = view?.usage || {};
  const inFlight = view?.in_flight || [];
  const activity = view?.recent_activity || [];
  const peers = (view?.peers || []).filter((p) => p.approved && (p.may_consume || (p.served_week ?? p.served ?? 0) > 0 || (p.active ?? 0) > 0));
  const activeSlots = usage.active_slots ?? inFlight.length;

  return html`<section class="card" id="circle-live-activity">
    <header class="card-head">
      <h2 class="grow">Live usage & activity</h2>
      <${Pill} tone=${activeSlots > 0 ? 'live' : 'mute'}>${activeSlots > 0 ? `${activeSlots} active` : 'Idle'}<//>
    </header>
    <div class="circle-summary-grid">
      <div class="circle-kpi">
        <span>Active requests</span>
        <b>${activeSlots}</b>
        <em>no concurrency cap</em>
      </div>
      <div class="circle-kpi">
        <span>5-hour served</span>
        <b>${tokens(usage.five_hours || 0)}</b>
        <em>${usage.requests_5h || 0} req${view?.limits?.five_hours ? ` · cap ${tokens(view.limits.five_hours)}` : ''}</em>
      </div>
      <div class="circle-kpi">
        <span>Weekly served</span>
        <b>${tokens(usage.week || 0)}</b>
        <em>${usage.requests_week || 0} req${view?.limits?.week ? ` · cap ${tokens(view.limits.week)}` : ''}</em>
      </div>
    </div>

    ${inFlight.length > 0 && html`<div class="circle-inflight">
      <h3>In progress right now</h3>
      <ul class="circle-activity-list">${inFlight.map((req) => html`<li key=${req.id} class="inflight-row">
        <span class="dot live"></span>
        <b class="who">${req.peer_label}</b>
        <span class="what">${NAMES[req.provider] || req.provider} · ${req.account_label}</span>
        <span class="meta">${Math.max(0, Math.floor(nowSec - req.started_at))}s</span>
      </li>`)}</ul>
    </div>`}

    ${peers.length > 0 && html`<div class="circle-peer-totals">
      <h3>Usage by friend</h3>
      <ul class="circle-peer-list">${peers.map((p) => {
        const name = p.label || (p.id || '').slice(0, 12);
        const eff = p.custom_limits ? p.limits : (view?.limits || p.limits);
        const byProv = Object.entries(p.by_provider || {}).filter(([, st]) => (st?.week || 0) > 0);
        return html`<li key=${p.id} class="circle-peer-row">
          <div class="row">
            <b class="grow">${name}</b>
            ${(p.active || 0) > 0 && html`<${Pill} tone="live">${p.active} active<//>`}
            <span class="sub">5h: <b>${tokens(p.served_5h || 0)}</b> / ${tokens(eff?.five_hours || 0)} · week: <b>${tokens(p.served_week ?? p.served ?? 0)}</b> / ${tokens(eff?.week || 0)}</span>
          </div>
          ${byProv.length > 0 && html`<span class="sub">${byProv.map(([pr, st]) => `${NAMES[pr] || pr}: ${tokens(st.week)} (${st.requests} req)`).join(' · ')}</span>`}
        </li>`;
      })}</ul>
    </div>`}

    ${activity.length > 0 ? html`<div class="circle-recent">
      <h3>Recent requests</h3>
      <ul class="circle-activity-list">${activity.slice(0, 15).map((ev) => {
        const badgeTone = ev.status === 'ok' ? 'ok' : ev.status === '429' ? 'warn' : 'bad';
        const badgeLabel = ev.status === 'ok' ? 'OK' : ev.status === '429' ? '429' : ev.status;
        return html`<li key=${ev.id}>
          <span class="when">${formatRelativeAge(ev.at, nowSec)}</span>
          <b class="who">${ev.peer_label}</b>
          <span class="what">${NAMES[ev.provider] || ev.provider} · ${ev.account_label}</span>
          <span class="tok">${ev.tokens > 0 ? `${tokens(ev.tokens)} tok` : '—'}</span>
          <span class="dur">${formatDurationMs(ev.duration_ms)}</span>
          <span class=${`pill mini ${badgeTone}`}>${badgeLabel}</span>
        </li>`;
      })}</ul>
    </div>` : html`<p class="note">No requests served to friends yet in this session.</p>`}
  </section>`;
}

export function CircleSharing({ view, localLogins = [], v, act, run, busy, nowSec = Math.floor(Date.now() / 1000) }) {
  const [limits, setLimits] = useState(() => limitsToDraft(view.limits));
  const [dirty, setDirty] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [adding, setAdding] = useState(false);
  const [addProvider, setAddProvider] = useState('codex');
  const [addPath, setAddPath] = useState('');
  const [addMsg, setAddMsg] = useState('');
  const [idleOpen, setIdleOpen] = useState(false);
  const [recentIds, setRecentIds] = useState([]);
  const lastRev = useRef(view.revision);

  useEffect(() => {
    const revChanged = view.revision != null && lastRev.current != null && view.revision !== lastRev.current;
    if (!dirty) {
      setLimits(limitsToDraft(view.limits));
      setConflict(false);
      lastRev.current = view.revision;
    } else if (revChanged) {
      setConflict(true);
    }
  }, [view.revision, view.limits?.five_hours, view.limits?.week, view.limits?.slots, dirty]);

  const reloadLatest = () => {
    setLimits(limitsToDraft(view.limits));
    setDirty(false);
    setConflict(false);
    lastRev.current = view.revision;
  };

  const check = validateCircleLimits(limits);
  const accounts = (view.accounts && view.accounts.length)
    ? view.accounts
    : Object.entries(NAMES).map(([p, name]) => {
      const local = localLogins.find((l) => l.provider === p);
      const enabled = (view.providers || []).includes(p);
      return {
        id: p,
        provider: p,
        name,
        primary: true,
        folder: local?.folder || p,
        email: local?.email || null,
        plan: local?.plan || null,
        found: (view.ready_logins || []).includes(p) || !!local?.found,
        enabled,
        paused: false,
        stop_at_5h: 85,
        stop_at_week: 85,
        state: enabled ? (view.paused ? 'paused' : 'sharing') : 'off',
        reason: null,
        active: 0,
        served_5h: 0,
        served_week: 0,
        requests_week: 0,
        quota: null,
      };
    });

  const enabledCount = accounts.filter((a) => a.enabled).length;
  const offeringProviders = view.offering_providers || [];
  const pillState = !enabledCount
    ? ['', 'Off']
    : view.paused
      ? ['warn', 'Paused']
      : offeringProviders.length
        ? ['ok', `${enabledCount} shared · ${offeringProviders.map((p) => NAMES[p]).join(' · ')}`]
        : ['warn', 'No accounts offering'];

  const isShown = (a) => a.enabled || a.renew_failed || recentIds.includes(a.id);
  const shown = accounts.filter(isShown);
  const folded = accounts.filter((a) => !isShown(a));
  const markTouched = (id) => setRecentIds((prev) => (prev.includes(id) ? prev : [...prev, id]));

  const saveCaps = async (force = false) => {
    if (!check.ok) return;
    const action = { op: 'limits', providers: view.providers || [], limits: check.limits };
    if (!force && lastRev.current != null) action.expected_revision = lastRev.current;
    const ok = await run(action);
    if (ok) {
      setDirty(false);
      setConflict(false);
      lastRev.current = view.revision != null ? view.revision + 1 : null;
    }
  };

  const submitAddFolder = async (e) => {
    e.preventDefault();
    if (!act) return;
    const answer = await act('add_login', { provider: addProvider, path: addPath });
    if (answer) {
      setAddMsg(answer);
      setAddPath('');
      setAdding(false);
      setIdleOpen(true);
      window.dispatchEvent(new Event('relay-refresh'));
    }
  };

  return html`<section class="card" id="circle-shared-accounts">
    <header><h2 class="grow">Shared accounts & limits</h2>
      <span class=${`pill ${pillState[0]}`}>${pillState[1]}</span></header>
    <p class="note">Share one or more accounts per agent. When an account hits 429 or its stop-at ceiling, requests automatically fail over to your other shared accounts for that agent. Credentials never leave this computer.</p>

    ${shown.length > 0 && html`<ul class="list login-list circle-account-list">
      ${shown.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
    </ul>`}
    ${folded.length > 0 && (shown.length > 0
      ? html`<details class="idle-logins" open=${idleOpen} onToggle=${(e) => setIdleOpen(e.currentTarget.open)}>
          <summary>${folded.length} ${folded.length === 1 ? 'account' : 'accounts'} not shared</summary>
          <ul class="list login-list circle-account-list">
            ${folded.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
          </ul>
        </details>`
      : html`<ul class="list login-list circle-account-list">
          ${folded.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
        </ul>`)}

    ${act && html`<div class="row">
      <button type="button" class="small" onClick=${() => { setAdding(!adding); setAddMsg(''); }} aria-expanded=${adding}>Add a folder…</button>
      ${v?.skill && html`<${Copy} label="Copy prompt" text=${`Read the Find login folders section of the Agent Relay skill at "${v.skill}". Find the folders where my Claude Code, Codex and Antigravity logins live, including custom homes in environment variables, shell setup and CLI wrappers. Report the agent and absolute path for each folder so I can add it in Agent Relay. Do not open, print, copy or refresh any credentials.`} />`}
    </div>`}
    ${adding && html`<form class="login-folder" onSubmit=${submitAddFolder}>
      <label>Agent <select value=${addProvider} onChange=${(e) => setAddProvider(e.target.value)}>
        ${Object.entries(NAMES).map(([id, label]) => html`<option value=${id}>${label}</option>`)}
      </select></label>
      <label>Login folder <input type="text" value=${addPath} required placeholder="/path/to/login-home" onInput=${(e) => setAddPath(e.target.value)} /></label>
      <button type="submit">Add</button>
    </form>`}
    ${addMsg && html`<p class="note" role="status">${addMsg}</p>`}

    <details class="login-options circle-caps-divider" open=${dirty || conflict || !check.ok}>
      <summary>Advanced pool caps · ${tokens(view.limits?.five_hours || 0)} / 5h · ${tokens(view.limits?.week || 0)} / week</summary>
      ${conflict && html`<div class="notice" role="alert">
        <span class="grow">Sharing limits were updated elsewhere while you were editing.</span>
        <button type="button" class="small" onClick=${reloadLatest}>Reload latest</button>
      </div>`}
      <${CircleLimits} idPrefix="circle-global" value=${limits} set=${(next) => { setLimits(next); setDirty(true); }} errors=${check.errors} />
      <div class="row">
        <button type="button" class="main" disabled=${busy || !check.ok} onClick=${() => saveCaps(conflict)}>
          ${conflict ? 'Overwrite saved limits' : 'Save pool caps'}</button>
        ${dirty && html`<button type="button" class="small" disabled=${busy} onClick=${reloadLatest}>Discard edits</button>`}
      </div>
    </details>
  </section>`;
}

function formatCountdown(expiresAt, nowSec) {
  if (!expiresAt) return '';
  const left = Math.max(0, Math.floor(expiresAt - nowSec));
  if (left === 0) return 'expired';
  const m = Math.floor(left / 60), s = left % 60;
  return `${m}:${String(s).padStart(2, '0')} left`;
}

function describePeersForLeave(peers) {
  if (!peers.length) return 'You can create another circle or switch to a Team Gateway afterwards.';
  const names = peers.map((p) => p.label || (p.id || '').slice(0, 10)).filter(Boolean);
  if (peers.length === 1) {
    return `Your paired friend ${names[0] || 'on this circle'} will need to pair again if you rejoin.`;
  }
  const preview = names.length <= 3 ? ` (${names.join(', ')})` : '';
  return `All ${peers.length} paired friends${preview} will need to pair again if you rejoin.`;
}

function activeWorkspaceLabel(v) {
  if (v.mode === 'gateway' && (v.has_gateway || v.device)) {
    return `Team Gateway (${v.gateway_summary?.gateway_host || v.device?.gateway_host || 'gateway'})`;
  }
  if (v.mode === 'circle') {
    const live = (v.circles || []).find((c) => c.running);
    if (live) return `Circle “${live.name || 'Private circle'}”`;
    if (v.circle_summary?.running) return `Circle “${v.circle_summary.name || 'Private circle'}”`;
  }
  return '';
}

function CircleView({ v, act, circleId, isNew = false, onCreated, onLeft, setTab }) {
  const initialSummary = isNew
    ? null
    : (v.circle_summary?.circle_id === circleId ? v.circle_summary : null);
  const [view, setView] = useState(initialSummary);
  const [err, setErr] = useState('');
  const [statusMsg, setStatusMsg] = useState('');
  const [busy, setBusy] = useState(false);
  const [name, setName] = useState('');
  const [code, setCode] = useState('');
  const [invite, setInvite] = useState(null); // { code, expiresAt, copied, showCode, peersBefore, sawPending }
  const [confirmLeave, setConfirmLeave] = useState(false);
  const [confirmReset, setConfirmReset] = useState(false);
  const [tickNow, setTickNow] = useState(() => Math.floor(Date.now() / 1000));
  const generation = useRef(0);

  // Reset per-screen local state whenever switching between circle screens.
  useEffect(() => {
    generation.current += 1;
    setView(isNew ? null : (v.circle_summary?.circle_id === circleId ? v.circle_summary : null));
    setErr('');
    setStatusMsg('');
    setInvite(null);
    setConfirmLeave(false);
    setConfirmReset(false);
    setName('');
    setCode('');
  }, [circleId, isNew]);

  useEffect(() => {
    const t = setInterval(() => setTickNow(Math.floor(Date.now() / 1000)), 1000);
    return () => clearInterval(t);
  }, []);

  // Auto-clear an active invite once a peer uses it (peer count grows or pending count drops to 0).
  useEffect(() => {
    if (!invite || !view) return;
    const peerCount = (view.peers || []).length;
    const pending = view.pending_invites || 0;
    if (peerCount > invite.peersBefore) {
      setInvite(null);
      setStatusMsg('Invite used — compare the four words on the new friend card below.');
      return;
    }
    if (pending > 0 && !invite.sawPending) {
      setInvite((prev) => (prev ? { ...prev, sawPending: true } : null));
    } else if (invite.sawPending && pending === 0) {
      setInvite(null);
    }
  }, [view?.peers?.length, view?.pending_invites, !!invite]);

  const run = async (action) => {
    const current = ++generation.current;
    setBusy(true); setErr(''); setStatusMsg('');
    const payload = { ...action };
    if (isNew && (action.op === 'create' || action.op === 'join')) {
      payload.new = true;
    } else if (circleId) {
      payload.circle_id = circleId;
    }
    try {
      const result = await call('circle', { action: payload });
      if (current !== generation.current) return false;
      if (result.code) {
        const copied = await copy(result.code);
        setInvite({
          code: result.code,
          expiresAt: result.expires_at || Math.floor(Date.now() / 1000) + 600,
          copied,
          showCode: !copied,
          peersBefore: (view?.peers || []).length,
          sawPending: false,
        });
      } else {
        setView(result);
        setCode('');
        if (['revoke', 'stop', 'leave', 'clear_invites'].includes(action.op)) setInvite(null);
        if (isNew && (action.op === 'create' || action.op === 'join') && result.circle_id && onCreated) {
          onCreated(result.circle_id);
        }
        if (action.op === 'leave' && onLeft) {
          onLeft(circleId);
        }
      }
      window.dispatchEvent(new Event('relay-refresh'));
      return true;
    } catch (e) {
      if (current === generation.current) setErr(String(e));
      return false;
    } finally {
      if (current === generation.current) setBusy(false);
    }
  };

  useEffect(() => {
    if (isNew || !circleId) return;
    let live = true;
    const refresh = async () => {
      const stamp = generation.current;
      try {
        const next = await call('circle', { action: { op: 'peers', circle_id: circleId } });
        if (live && stamp === generation.current) {
          setView(next);
          setErr('');
        }
      } catch (e) { if (live) setErr(String(e)); }
    };
    if (busy) return;
    refresh();
    const timer = setInterval(refresh, 1000);
    return () => { live = false; clearInterval(timer); };
  }, [busy, circleId, isNew]);

  const activeLabel = activeWorkspaceLabel(v);
  const configured = !isNew && !!(view?.configured || (v.circles || []).some((c) => c.id === circleId));
  const corrupt = !isNew && !!(view?.corrupt || (v.circles || []).find((c) => c.id === circleId)?.corrupt);
  const running = !!(view?.running);
  const external = !!(view?.external);
  const peers = view?.peers || [];
  const pendingInvites = view?.pending_invites || 0;
  const maxFriends = view?.max_friends || 10;
  const slotsLeft = Math.max(0, maxFriends - peers.length - pendingInvites);
  const hasProviders = (view?.providers || []).length > 0;
  const inviteExpired = invite && invite.expiresAt <= tickNow;
  const otherActive = !running && !!activeLabel;

  if (corrupt) {
    return html`<div class="circles">
      ${err && html`<p class="err" role="alert">${err}</p>`}
      <section class="card" id="corrupt-circle-recovery">
        <header class="card-head"><h2>Unreadable Private Circle state</h2><${Pill} tone="bad">Needs recovery<//></header>
        <p class="note">The saved <code>circle.json</code> file for this circle could not be read. Resetting saves a backup (<code>circle.json.bak</code>) and removes the damaged record without touching your local provider logins.</p>
        ${confirmReset ? html`<div class="confirm-box" role="alert">
          <p class="note">Back up the unreadable file to <code>circle.json.bak</code> and remove this damaged circle profile?</p>
          <div class="row">
            <button type="button" class="danger" disabled=${busy} onClick=${async () => { await run({ op: 'leave' }); setConfirmReset(false); }}>Confirm reset</button>
            <button type="button" disabled=${busy} onClick=${() => setConfirmReset(false)}>Cancel</button>
          </div>
        </div>`
        : html`<div><button type="button" class="danger" disabled=${busy} onClick=${() => setConfirmReset(true)}>Reset damaged circle</button></div>`}
      </section>
    </div>`;
  }

  return html`<div class="circles">
    ${!configured && html`<p class="note">Connect directly with up to ten friends. No VPN or gateway setup. An encrypted relay helps when direct connections fail.</p>`}
    ${!configured && activeLabel && html`<div class="ws-banner">
      <div class="ws-banner-text">
        <b>${activeLabel} is currently active</b>
        <span>Creating or joining a new circle pauses ${activeLabel} automatically (your saved memberships stay intact). Only one workspace runs at a time.</span>
      </div>
    </div>`}
    ${!configured && v.unresolved_hosted && v.mode === 'gateway' && html`<p class="note t-warn">Note: Gateway-direct hosted tokens on your Team Gateway stay active on the gateway until wiped or expired; local sharing stops when switching.</p>`}
    ${(err || (!isNew && v.active_circle === circleId && v.circle_boot_error)) && html`<p class="err" role="alert">${err || v.circle_boot_error}</p>`}
    ${statusMsg && html`<p class="notice" role="status">${statusMsg}</p>`}

    ${!configured ? html`
      <form class="card" onSubmit=${(e) => { e.preventDefault(); if (!busy && name.trim()) run({ op: 'create', name: name.trim() }); }}>
        <header><h2>Create a Private Circle</h2></header>
        <label class="field">Circle name<input type="text" maxLength="64" placeholder="Friday Club" value=${name} onInput=${(e) => setName(e.target.value)} /></label>
        <button id="circle-create" type="submit" class="main" disabled=${busy || !name.trim()}>Create circle</button>
      </form>
      <form class="card" onSubmit=${(e) => { e.preventDefault(); if (!busy && code.trim()) run({ op: 'join', code: code.trim() }); }}>
        <header><h2>Join a friend’s circle</h2></header>
        <label class="field">Circle invite code<input type="text" autoComplete="off" spellcheck="false" placeholder="circle1_…" value=${code} onInput=${(e) => setCode(e.target.value)} /></label>
        <button type="submit" disabled=${busy || !code.trim()}>Pair with a friend</button>
      </form>
    ` : html`
      ${otherActive && html`<div class="ws-banner" id="circle-switch-banner">
        <div class="ws-banner-text">
          <b>${activeLabel} is currently active</b>
          <span>Only one workspace can run at a time. Switching pauses ${activeLabel} without removing its membership or friends.</span>
          ${v.unresolved_hosted && v.mode === 'gateway' && html`<span class="t-warn">Gateway-direct hosted tokens remain active on the gateway until wiped or expired.</span>`}
        </div>
        <button type="button" class="main" disabled=${busy} onClick=${() => run({ op: 'start' })}>Pause & switch here</button>
      </div>`}

      <section class="card">
        <header class="card-head">
          <h2 class="grow">${view?.name || (v.circles || []).find((c) => c.id === circleId)?.name || 'Private circle'}</h2>
          ${(() => {
            const offering = (view?.offering_providers || []).length > 0;
            const anyBenched = (view?.accounts || []).some((a) => a.enabled && a.state === 'benched');
            const anyLimited = (view?.accounts || []).some((a) => a.enabled && a.state === 'limited');
            const anyDuplicate = (view?.accounts || []).some((a) => a.enabled && a.state === 'duplicate');
            const tone = !running ? 'mute' : view?.paused && hasProviders ? 'warn' : hasProviders && !offering && (anyBenched || anyLimited || anyDuplicate) ? 'warn' : 'ok';
            const label = !running ? 'Stopped'
              : external ? `Running via CLI (:${view.port})`
              : view?.paused && hasProviders ? 'Sharing paused'
              : hasProviders && !offering && anyBenched ? 'Rate-limited (429)'
              : hasProviders && !offering && anyLimited ? 'At quota cap'
              : hasProviders && !offering && anyDuplicate ? 'Shared elsewhere'
              : 'Running';
            return html`<${Pill} tone=${tone}>${label}<//>`;
          })()}
        </header>
        <p class="note">${peers.length} of ${maxFriends} friends${pendingInvites ? ` · ${pendingInvites} pending invite${pendingInvites === 1 ? '' : 's'}` : ''}${slotsLeft === 0 ? ' · Circle capacity full' : ''}. Everyone approved here shares one pool — if one account or friend hits a limit, requests automatically fail over to another available one. Want separate rules for another group? Create another circle from <b>+ New connection</b>.${external ? html` Managed by a terminal <code>relay circle start</code> process; changes here sync directly with it.` : ''}</p>
        <div class="row">
          ${running ? html`
            <button type="button" class="main" disabled=${busy || slotsLeft === 0} onClick=${() => run({ op: 'invite' })}>Copy a new invite</button>
            ${hasProviders && html`<button type="button" class="small" disabled=${busy} onClick=${() => run({ op: 'pause', paused: !view.paused })}>${view.paused ? 'Resume sharing' : 'Pause sharing'}</button>`}
            ${pendingInvites > 0 && html`<button type="button" class="small" disabled=${busy} onClick=${() => run({ op: 'clear_invites' })}>Clear unused invites</button>`}
            <button type="button" class="small" disabled=${busy} onClick=${() => run({ op: 'stop' })}>Stop circle</button>
          ` : html`
            <button type="button" class="main" id="circle-start" disabled=${busy} onClick=${() => run({ op: 'start' })}>${otherActive ? 'Switch to this circle' : 'Start circle'}</button>
          `}
        </div>
        ${invite && html`<div class="circle-verify">
          <div class="row">
            <p class="note grow">${inviteExpired ? 'This invite has expired. Generate a new one to pair another friend.' : `${invite.copied ? 'Invite copied to clipboard' : 'Invite generated (copy or reveal below)'} · single use · ${formatCountdown(invite.expiresAt, tickNow)}`}</p>
            ${!inviteExpired && html`<button type="button" class="small" onClick=${() => setInvite((prev) => (prev ? { ...prev, showCode: !prev.showCode } : null))}>${invite.showCode ? 'Hide code' : 'Show code'}</button>`}
          </div>
          ${!inviteExpired && html`<${Cmd} text=${invite.code} shown=${invite.showCode ? invite.code : `Single use · ${formatCountdown(invite.expiresAt, tickNow)}`} copyLabel="Copy circle invite code" />`}
        </div>`}
      </section>

      ${running && (hasProviders || peers.length > 0 || (view?.recent_activity || []).length > 0) && html`
        <${CircleLiveActivity} view=${view} nowSec=${tickNow} />
      `}

      ${running && html`<form class="card" onSubmit=${(e) => { e.preventDefault(); if (!busy && code.trim()) run({ op: 'join', code: code.trim() }); }}>
        <label class="field">Pair with another friend<input type="text" autoComplete="off" spellcheck="false" placeholder="Paste a circle1_… invite code" value=${code} onInput=${(e) => setCode(e.target.value)} /></label>
        <button type="submit" disabled=${busy || !code.trim()}>Pair with a friend</button>
      </form>`}

      ${peers.map((peer) => html`<${CircleFriend} key=${peer.id + peer.phrase} peer=${peer} circleLimits=${view?.limits} revision=${view?.revision} run=${run} busy=${busy} nowSec=${tickNow} />`)}

      ${view?.limits && html`<${CircleSharing} view=${view} localLogins=${v.local_logins || []} v=${v} act=${act} run=${run} busy=${busy} nowSec=${tickNow} />`}

      ${running && html`<section class="card">
        <header><h2>Use this circle</h2></header>
        <p class="note">Run <code>relay codex</code>, <code>relay claude</code>, or <code>relay agy</code> in a terminal, or open <b>Other apps</b> to connect T3 Code, Cursor, or Zed.</p>
        ${setTab && html`<div class="row"><button type="button" class="small" onClick=${() => setTab('apps')}>Open Other apps</button></div>`}
      </section>`}

      <section class="card">
        <header><h2>Leave this circle</h2></header>
        ${confirmLeave ? html`<div class="confirm-box" role="alert">
          <p class="note">Leave <b>${view?.name || 'this circle'}</b> and remove its local key? ${describePeersForLeave(peers)} Active rolling budget records stay protected; your local provider logins and other workspaces are untouched.</p>
          <div class="row">
            <button type="button" id="confirm-leave-circle" class="danger" disabled=${busy} onClick=${async () => { await run({ op: 'leave' }); setConfirmLeave(false); }}>Confirm leave circle</button>
            <button type="button" id="cancel-leave-circle" disabled=${busy} onClick=${() => setConfirmLeave(false)}>Cancel</button>
          </div>
        </div>`
        : html`<p class="note">Stop this circle and remove its local membership. Your other saved circles and Team Gateway stay untouched.</p>
          <div><button type="button" id="leave-circle" disabled=${busy} onClick=${() => setConfirmLeave(true)}>Leave circle</button></div>`}
      </section>
    `}
  </div>`;
}

function GatewayJoin({ v, act }) {
  const [link, setLink] = useState('');
  const [name, setName] = useState(v.host_name || '');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');
  const joining = v.joining || busy;
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setErr('');
    try { await call('join', { link: link.trim(), name }); window.dispatchEvent(new Event('relay-refresh')); }
    catch (x) { setErr(String(x)); }
    setBusy(false);
  };
  const cancel = async () => {
    await act('cancel_join');
    setBusy(false);
    setErr('');
  };
  return html`<div class="join-shell">
    <p class="note">Open the invite link your team admin sent, or paste it below. Nothing is shared until you press Start on the next screen.</p>
    ${joining ? html`<section class="card"><header class="card-head"><span class="dot live"></span><h2>Connecting${v.hint_gateway ? ` to ${v.hint_gateway}` : ''}…</h2></header>
      <p class="note">Creating this computer’s key locally and exchanging the one-time invite with the gateway (times out after 20 seconds).</p>
      <div><button type="button" id="cancel-join" onClick=${cancel}>Cancel</button></div></section>`
    : html`<form class="card" onSubmit=${go}>
      <label class="field">Invite link<input type="text" id="invite" value=${link} onInput=${(e) => setLink(e.target.value)} placeholder="https://relay.example.com/join#inv_…" autoComplete="off" spellcheck="false" /></label>
      <label class="field">This computer's name<input type="text" id="name" value=${name} onInput=${(e) => setName(e.target.value)} maxLength="40" /></label>
      <button class="main big" id="join" disabled=${!link.trim()}>Join</button>
    </form>`}
    ${(err || v.join_error) && html`<p class="err" id="join-error" role="alert">${err || v.join_error}</p>`}
  </div>`;
}

function PendingRevocationsCard({ v, act }) {
  const list = v.pending_revocations || [];
  const [copiedId, setCopiedId] = useState('');
  if (!list.length) return null;
  const copyLink = async (id) => {
    const url = await act('pending_revocation_link', { id });
    if (url && await copy(url)) {
      setCopiedId(id);
      setTimeout(() => setCopiedId(''), 2500);
    }
  };
  return html`<section class="card span-all" id="pending-revocations"><header class="card-head"><h2>Unconfirmed Gateway-direct revocations</h2>
    <${Pill} tone="warn">${list.length} pending<//></header>
    <p class="note">These Gateway-direct grants were disconnected locally while the gateway could not confirm token removal. Open the remote wipe link once the gateway is reachable, or revoke access with your provider directly.</p>
    <ul class="list">${list.map((r) => html`<li key=${r.id}><div class="what">
      <div class="row"><b>${r.provider_name}</b><span class="sub">on ${r.gateway_host} · ${r.expired ? 'token window expired' : `expires ${dateWhen(r.expires_at)}`}</span></div>
      <div class="row">
        <button type="button" class="small" onClick=${() => copyLink(r.id)}>${copiedId === r.id ? 'Remote wipe link copied' : 'Copy remote wipe link'}</button>
        <button type="button" class="small" onClick=${() => act('dismiss_revocation', { id: r.id })}>Dismiss</button>
      </div>
    </div></li>`)}</ul>
  </section>`;
}

function LeaveRelayControl({ v, act, gateway, idSuffix = '' }) {
  const [confirmLeave, setConfirmLeave] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const [leaveErr, setLeaveErr] = useState('');
  const d = gateway || v.device || v.gateway_summary;
  const gwId = gateway?.id || d?.id || null;
  const unresolved = gateway ? !!gateway.unresolved_hosted : !!v.unresolved_hosted;
  const leave = async () => {
    setLeaving(true); setLeaveErr('');
    try {
      await call('leave_relay', gwId ? { gatewayId: gwId } : {});
      setConfirmLeave(false);
      window.dispatchEvent(new Event('relay-refresh'));
    } catch (x) { setLeaveErr(String(x)); }
    setLeaving(false);
  };
  return html`${confirmLeave ? html`<div class="confirm-box" role="alert">
    <p class="note">Disconnect this computer from ${d?.gateway ? html`<span class="code">${d.gateway}</span>` : 'this Team Gateway'} and clear its local gateway credentials. Your local provider logins and other saved workspaces are untouched.</p>
    ${unresolved && html`<p class="note t-warn"><b>Gateway-direct warning:</b> At least one hosted grant has not been confirmed wiped remotely. Leaving disconnects locally and saves your remote wipe link in Settings so you can wipe the token once the gateway is reachable.</p>`}
    <div class="row">
      <button type="button" id=${`confirm-leave-relay${idSuffix}`} class="danger" disabled=${leaving} onClick=${leave}>${leaving ? 'Leaving…' : unresolved ? 'Disconnect locally' : 'Confirm leave'}</button>
      <button type="button" id=${`cancel-leave-relay${idSuffix}`} disabled=${leaving} onClick=${() => { setConfirmLeave(false); setLeaveErr(''); }}>Cancel</button>
    </div>
  </div>`
  : html`<div><button type="button" id=${`leave-relay${idSuffix}`} onClick=${() => setConfirmLeave(true)}>Leave this relay</button></div>`}
  ${leaveErr && html`<p class="err" role="alert">${leaveErr}</p>`}`;
}

function NewConnectionScreen({ v, act, onCircleCreated, setTab }) {
  const [choice, setChoice] = useState('gateway');
  const activeLabel = activeWorkspaceLabel(v);
  return html`<div class="span-all join-shell">
    ${activeLabel && html`<div class="ws-banner">
      <div class="ws-banner-text">
        <b>${activeLabel} is currently active</b>
        <span>Adding a new Team Gateway or Private Circle pauses ${activeLabel} automatically while keeping all saved workspaces intact. Only one workspace runs at a time.</span>
      </div>
    </div>`}
    <nav class="tabs join-tabs" aria-label="Connection type">
      <button type="button" id="tab-gateway" class=${choice === 'gateway' ? 'on' : ''} aria-current=${choice === 'gateway' ? 'page' : null} onClick=${() => setChoice('gateway')}>Team Gateway</button>
      <button type="button" id="tab-circles" class=${choice === 'circle' ? 'on' : ''} aria-current=${choice === 'circle' ? 'page' : null} onClick=${() => setChoice('circle')}>Private Circle</button>
    </nav>
    ${choice === 'circle'
      ? html`<${CircleView} v=${v} act=${act} isNew=${true} onCreated=${onCircleCreated} setTab=${setTab} />`
      : html`<${GatewayJoin} v=${v} act=${act} />`}
    <${PendingRevocationsCard} v=${v} act=${act} />
  </div>`;
}

function GatewayScreen({ v, act, gateway }) {
  const [busy, setBusy] = useState(false);
  const [confirmCorruptReset, setConfirmCorruptReset] = useState(false);
  const d = gateway || v.device || v.gateway_summary;
  const gwId = gateway?.id || d?.id || null;
  const activeLabel = activeWorkspaceLabel(v);

  if (v.mode === 'conflict') {
    const pick = async (keep) => {
      setBusy(true);
      await act('resolve_conflict', { keep });
      setBusy(false);
    };
    return html`<section class="card span-all" id="conflict-recovery">
      <header class="card-head"><h2>Choose which workspace to activate</h2><${Pill} tone="warn">Paused<//></header>
      <p class="note">Both a Team Gateway (${d?.gateway_host || 'gateway'}) and a Private Circle (${v.circle_summary?.name || 'circle'}) are saved in this app folder. Agent Relay runs one workspace at a time so logins are never double-shared; both stay saved so you can switch anytime.</p>
      <div class="row">
        <button type="button" class="main" disabled=${busy} onClick=${() => pick('gateway')}>Activate Team Gateway</button>
        <button type="button" disabled=${busy} onClick=${() => pick('circle')}>Activate Private Circle</button>
      </div>
    </section>`;
  }

  if (gateway?.corrupt || v.corrupt_gateway || v.mode === 'corrupt_gateway') {
    const reset = async () => {
      setBusy(true);
      await act('leave_relay', gwId ? { gatewayId: gwId } : {});
      setConfirmCorruptReset(false);
      setBusy(false);
    };
    return html`<section class="card span-all" id="corrupt-gateway-recovery">
      <header class="card-head"><h2>Incomplete Team Gateway credentials</h2><${Pill} tone="bad">Needs reset<//></header>
      <p class="note">The saved gateway device record is missing its local key. Resetting clears the broken gateway entry so you can join with a fresh invite without touching your local logins or other workspaces.</p>
      ${confirmCorruptReset ? html`<div class="confirm-box" role="alert">
        <p class="note">Clear the incomplete gateway credentials now?</p>
        <div class="row">
          <button type="button" class="danger" disabled=${busy} onClick=${reset}>Confirm reset</button>
          <button type="button" disabled=${busy} onClick=${() => setConfirmCorruptReset(false)}>Cancel</button>
        </div>
      </div>`
      : html`<div><button type="button" class="danger" disabled=${busy} onClick=${() => setConfirmCorruptReset(true)}>Reset gateway credentials</button></div>`}
    </section>`;
  }

  if (!d) {
    return html`<div class="span-all join-shell">
      <${GatewayJoin} v=${v} act=${act} />
      <${PendingRevocationsCard} v=${v} act=${act} />
    </div>`;
  }

  // Gateway is saved, currently paused or another workspace is active.
  const switchToGateway = async () => {
    setBusy(true);
    await act('switch_connection', { target: 'gateway', gatewayId: gwId });
    setBusy(false);
  };
  return html`
    <div class="ws-banner span-all" id="gateway-switch-banner">
      <div class="ws-banner-text">
        <b>${activeLabel ? `${activeLabel} is currently active` : `${d.gateway_host || 'Team Gateway'} is paused`}</b>
        <span>${activeLabel ? `Only one workspace runs at a time. Switching pauses ${activeLabel} and activates ${d.gateway_host} without removing any saved workspaces.` : `Resume ${d.gateway_host} whenever you’re ready to share or use this team pool.`}</span>
      </div>
      <button type="button" class="main" id="switch-to-gateway" disabled=${busy} onClick=${switchToGateway}>${activeLabel ? 'Pause & switch to Gateway' : 'Resume Team Gateway'}</button>
    </div>
    <section class="card">
      <header class="card-head"><h2>Team Gateway</h2><${Pill} tone=${v.mode === 'paused' ? 'warn' : 'mute'}>${v.mode === 'paused' ? 'Paused' : 'Inactive'}<//></header>
      <dl class="kv">
        <div><dt>Gateway</dt><dd class="code">${d.gateway}</dd></div>
        <div><dt>Person</dt><dd>${d.person}</dd></div>
        <div><dt>Computer</dt><dd>${d.name}</dd></div>
        <div><dt>Device</dt><dd class="code">${d.device_id}</dd></div>
      </dl>
      <${LeaveRelayControl} v=${v} act=${act} gateway=${d} idSuffix="-conn" />
    </section>
    <${PendingRevocationsCard} v=${v} act=${act} />`;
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
  const [recentIds, setRecentIds] = useState([]);
  const add = async (e) => {
    e.preventDefault();
    const answer = await act('add_login', { provider: selected, path });
    if (answer) { setMessage(answer); setPath(''); setAdding(false); setIdleOpen(true); }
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
            setRecentIds((prev) => (prev.includes(l.id) ? prev : [...prev, l.id]));
            await act('set_login', { id: l.id, enabled: !l.enabled });
            setPending(null);
          }}><span aria-hidden="true">Share</span><span class="switch-track" aria-hidden="true"></span>
          <span class="switch-state" aria-hidden="true">${l.enabled ? 'On' : 'Off'}</span></button>`}
      </div>
      ${(l.email || l.plan) && html`<span class="acct" id=${`account-${l.id}`}>
        ${l.email && html`<${Email} key=${l.email} text=${l.email} />`}${l.email && l.plan ? ' · ' : ''}${l.plan?.includes('@') ? html`<${Email} key=${l.plan} text=${l.plan} />` : l.plan}</span>`}
      ${l.found && !l.email && !l.plan && html`<span class="acct">${l.folder.includes('@') ? html`<${Email} text=${l.folder} />` : l.folder}</span>`}
      ${(!l.found && state?.[1] !== 'not signed in' || l.renew_failed) && html`<p class=${`t-${tone}`}>${text}</p>`}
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
  // Logins that are signed in and shared, recently touched, or need a new sign-in stay in view; the rest fold away.
  const running = (l) => l.direct || l.renew_failed || recentIds.includes(l.id) || (l.found && l.shared && l.enabled);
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

function LocalLoginsCard({ v, act }) {
  const cs = v.circle_summary;
  const inCircle = v.mode === 'circle';
  const list = inCircle && cs?.accounts?.length ? cs.accounts : (v.local_logins || []);
  const shared = new Set(cs?.providers || []);
  const ready = new Set(cs?.ready_logins || []);
  return html`
    <section class="card accounts"><header class="card-head"><h2>Logins on this computer</h2>
      <span class="sub">${inCircle ? 'available to share in your Private Circle' : 'discovered locally'}</span></header>
      ${list.length ? html`<ul class="list login-list">${list.map((l) => {
        const isShared = inCircle ? (l.enabled ?? shared.has(l.provider)) : false;
        const isReady = ready.has(l.provider) || l.found;
        const pill = inCircle && l.state
          ? (CIRCLE_ACCOUNT_PILL[l.state] || ['mute', l.state])
          : !l.found
            ? ['mute', 'Not signed in']
            : isShared
              ? (cs?.paused ? ['warn', 'Paused'] : isReady ? ['ok', 'Shared in circle'] : ['warn', 'Login needed'])
              : ['ok', 'Signed in'];
        return html`<li key=${l.id}><div class="what">
          <div class="row"><span class="grow"><${Agent} p=${l.provider} /></span>
            <${Pill} tone=${pill[0]}>${pill[1]}<//></div>
          ${(l.email || l.plan) && html`<span class="acct">${l.email && html`<${Email} key=${l.email} text=${l.email} />`}${l.email && l.plan ? ' · ' : ''}${l.plan || ''}</span>`}
          <span class="sub">${l.folder}</span>
          ${inCircle && l.enabled && l.reason && html`<p class="note t-warn">${l.reason}</p>`}
        </div></li>`;
      })}</ul>` : html`<p class="note">No local Claude Code, Codex, or Antigravity logins detected yet.</p>`}
      ${inCircle && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">renews shared logins shortly before they expire</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label>`}
      <p class="note">Add extra folders or adjust per-account stop-at limits in the Circle tab. Your credentials never leave this computer.</p>
    </section>`;
}

function Welcome({ v, act: shellAct }) {
  const d = v.device;
  const [fresh, setFresh] = useState(v.settings.keep_fresh);
  const [auto, setAuto] = useState(true);
  const [err, setErr] = useState('');
  const [busy, setBusy] = useState(false);
  const [slowWait, setSlowWait] = useState(false);
  useEffect(() => {
    if (v.welcomed || v.fatal || v.connected) { setSlowWait(false); return; }
    const t = setTimeout(() => setSlowWait(true), 8000);
    return () => clearTimeout(t);
  }, [v.welcomed, v.fatal, v.connected]);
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
    try { await call('start', { keepFresh: fresh, autostart: auto }); window.dispatchEvent(new Event('relay-refresh')); }
    catch (x) { setErr(String(x)); }
    setBusy(false);
  };
  if (!d) return null;
  const waitGateway = d.shares && !v.welcomed && !v.fatal;
  const offline = !v.welcomed && !v.connected && (v.tray === 'offline' || v.offline_for >= 10 || slowWait);
  const pillTone = v.fatal ? 'bad' : v.welcomed ? 'ok' : offline ? 'warn' : 'live';
  const pillLabel = v.fatal ? 'Error' : v.welcomed ? 'Connected' : offline ? 'Offline · retrying' : 'Connecting';
  return html`<div class="join-shell">
    <section class="card">
      <header class="card-head"><h2 id="welcome">Welcome, ${d.person}</h2>
        <${Pill} tone=${pillTone}>${pillLabel}<//></header>
      <p class="note">Joined <b>${d.gateway_host}</b> as <b>${d.name}</b>. Nothing is shared until you press Start.</p>
      ${v.fatal && html`<p class="err" role="alert">${v.fatal}</p>`}
      ${waitGateway && html`<p class="note">${offline ? html`Can’t reach <b>${d.gateway_host}</b> right now — still retrying. If this gateway is offline or wrong, you can leave it below.` : html`Waiting for <b>${d.gateway_host}</b> to send your share limits… If this gateway is offline or wrong, you can leave it below.`}</p>`}
      ${(d.shares || !v.headless) && html`<div class="checks">
        ${d.shares && html`<label class="check"><span><b>Keep logins fresh</b><span class="sub">renews logins automatically before they expire</span></span>
          <input type="checkbox" id="keep-fresh" checked=${fresh} onChange=${(e) => setFresh(e.target.checked)} /></label>`}
        ${!v.headless && html`<label class="check"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
          <input type="checkbox" id="autostart" checked=${auto} onChange=${(e) => setAuto(e.target.checked)} /></label>`}
      </div>`}
      <div class="welcome-actions">
        <button type="button" class="main big grow" id="start" disabled=${busy || v.starting || waitGateway} onClick=${start}>Start</button>
      </div>
      ${(err || v.start_error) && html`<p class="err" role="alert">${err || v.start_error}</p>`}
      <${LeaveRelayControl} v=${v} act=${shellAct} idSuffix="-welcome" />
    </section>
    ${d.shares && html`<section class="card"><details>
      <summary><b>Logins & share limits</b> <span class="sub">(${(v.logins || []).filter((l) => l.found).length} signed in · optional to customize before Start)</span></summary>
      ${v.welcomed ? html`<p class="note">Adjust each share up to your admin’s limit.</p>` : html`<p class="note">Share sliders appear once ${d.gateway_host} answers.</p>`}
      <${Logins} v=${v} act=${act} preview=${true} />
    </details></section>`}
    ${d.uses && html`<section class="card"><header><h2>Relay account</h2></header>
      <p class="note">Start a second account from the pool in a terminal with:</p>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /><${Cmd} text="relay agy" /></div>
      <p class="note">Your own claude, codex and agy keep using your own account.</p></section>`}
  </div>`;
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
  if (!v.device || v.mode !== 'gateway') {
    return html`<${LocalLoginsCard} v=${v} act=${act} />`;
  }
  const d = v.device;
  if (!d.shares) {
    return html`<section class="card"><header><h2>This computer only uses the pool</h2></header>
      <p class="note">Its logins are not shared. Ask the admin for an invite that shares if you want to give some back.</p></section>`;
  }
  const served = v.served_today;
  const paused = v.paused || v.paused_by_admin;
  const anyReady = (v.logins || []).some((l) => l.found && l.enabled);
  const pill = paused
    ? ['warn', v.paused_by_admin ? 'Paused by the admin' : 'Paused by you']
    : !v.connected
      ? [v.tray === 'offline' ? 'mute' : 'live', v.tray === 'offline' ? 'Offline' : 'Connecting']
      : !anyReady
        ? ['warn', 'No logins ready']
        : ['ok', 'On'];
  return html`
    <section class="card"><header class="card-head"><h2>Sharing</h2>
      <${Pill} tone=${pill[0]} id="sharing-state">${pill[1]}<//>
      <span class="grow"></span>
      <button type="button" id="pause" class=${v.paused ? 'main' : ''} disabled=${v.paused_by_admin && !v.paused} onClick=${() => act('set_paused', { paused: !v.paused })}>${v.paused ? 'Resume sharing' : v.paused_by_admin ? 'Paused by admin' : 'Pause sharing'}</button></header>
      <p class="note">${paused ? 'Nothing new is sent to this computer. Running answers finish.' : !v.connected ? 'Waiting to reconnect to the gateway before sharing resumes.' : !anyReady ? 'Connected, but no signed-in login is currently enabled for sharing below.' : 'Others use this computer\'s logins up to your share.'}</p>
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
  const poolAgents = v.pool?.agents || [];
  const hasPoolInfo = poolAgents.length > 0;
  const onlineDonors = poolAgents.reduce((n, a) => n + (a.donors || []).filter((x) => !x.mine && (x.state === 'ready' || x.state === 'busy')).length, 0);
  const acctPill = v.fatal
    ? ['bad', 'Stopped']
    : !v.connected
      ? [v.tray === 'offline' ? 'mute' : 'live', v.tray === 'offline' ? 'Offline' : 'Connecting']
      : hasPoolInfo && onlineDonors === 0
        ? ['warn', 'Connected · No donors']
        : ['ok', 'Connected'];
  return html`
    <section class="card"><header class="card-head"><h2>Relay account</h2><span class="grow"></span>
      <${Pill} tone=${acctPill[0]} id="account-state">${acctPill[1]}<//></header>
      <details><summary>Who handles your requests?</summary><${ModeNote} /></details>
      <p class="note">${hasPoolInfo && onlineDonors === 0 ? 'Connected to the gateway, but no other donor is available right now. Check the Pool tab or ask donors below.' : 'A second account from the pool, for when your own limit runs out. Actual availability depends on online donors.'}</p></section>
    <${AskDonors} v=${v} />
    <section class="card"><header><h2>Use it in a terminal</h2></header>
      <div class="cmds"><${Cmd} text="relay claude" /><${Cmd} text="relay codex" /><${Cmd} text="relay agy" /></div>
      ${cli.installed ? html`<p class="note">The relay command is at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note">The relay command is not installed yet.</p>
          <button type="button" onClick=${() => act('install_cli')}>Install the relay command</button>`
        : html`<p class="note">The relay command is not on this computer's PATH.</p>`}
      <p class="note">Your own claude, codex and agy keep using your own account.</p></section>
    <section class="card"><header class="card-head"><h2>In other apps</h2><span class="grow"></span>
      <${Pill} tone=${v.proxy.running ? 'ok' : 'warn'} id="proxy-state">${v.proxy.running ? 'Running' : 'Off'}<//></header>
      <p class="note">T3 Code, herdr, Zed and other apps can use the relay as a separate account, next to your own.</p>
      <button type="button" id="go-apps" onClick=${() => setTab('apps')}>Set up another app</button></section>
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
          : setTab ? html`<button type="button" class="small" onClick=${() => setTab('settings')}>Open Settings</button>` : null}
      </span>
    </div>`;
  }
  if (u.enabled && u.available) {
    return html`<div class="notice update-banner" id="update-available" role="status">
      <span class="grow">Agent Relay <b>${u.available}</b> is available.</span>
      <span class="row">
        <${UpdateButton} v=${v} act=${act} />
        ${setTab && html`<button type="button" class="small" onClick=${() => setTab('settings')}>Settings</button>`}
      </span>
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
function AccountCheck({ v, act, client, agent }) {
  const [r, setR] = useState(null);
  const [busy, setBusy] = useState(false);
  const reqGen = useRef(0);
  const proxy = v.proxy || { url: 'http://127.0.0.1:47800', running: false, external: false };
  const run = async () => {
    const gen = ++reqGen.current;
    setBusy(true);
    const res = await act('account_check', { clientName: client });
    if (gen === reqGen.current) {
      setR(res);
      setBusy(false);
    }
  };
  useEffect(() => { run(); }, [client, proxy.running, proxy.url]);
  const checks = r?.checks || [];
  const requiredFails = checks.filter((c) => c.status === 'fail');
  const optionalWarns = checks.filter((c) => c.status === 'warn');
  const selectedCliId = agent === 'antigravity' ? 'cli:agy' : `cli:${agent}`;
  const selectedClientId = agent === 'antigravity' ? 'client:agy' : `client:${agent}`;
  const selectedFail = requiredFails.find((c) => c.id === selectedClientId);
  const selectedWarn = optionalWarns.find((c) => c.id === selectedCliId);
  const okSummary = `Local setup & policy check passed${client ? ` (as "${client}")` : ''}. No tokens used; requests depend on online ${v.mode === 'circle' ? 'friends' : 'donors'}.`;
  const proxyPill = proxy.running ? ['ok', 'Running'] : proxy.external ? ['live', 'External'] : ['warn', 'Off'];
  return html`<section class="card"><header class="card-head"><h2>Local address</h2><span class="grow"></span>
      <${Pill} tone=${proxyPill[0]} id="apps-proxy-state">${proxyPill[1]}<//></header>
    <p class="note">${proxy.external && !proxy.running ? html`Using an external proxy recorded at <code>${proxy.url}</code>.` : html`Apps reach the relay at <code>${proxy.url}</code> while this app runs.`}</p>
    ${v.proxy_error && html`<p class="err" role="alert">${v.proxy_error}</p>`}
    ${!proxy.running && html`<button type="button" id="retry-proxy" onClick=${() => act('retry_proxy')}>${v.mode === 'circle' ? 'Start circle local address' : 'Turn on the local address'}</button>`}
    <div class="row check-row"><span class="grow note" id="check-result" data-ok=${r ? String(requiredFails.length === 0) : ''}>${busy && !r ? 'Checking…'
      : !r ? ''
      : requiredFails.length === 0
        ? `${okSummary}${optionalWarns.length ? ` (${optionalWarns.length} optional CLI note${optionalWarns.length > 1 ? 's' : ''})` : ''}`
        : `${requiredFails.length} required fix${requiredFails.length > 1 ? 'es' : ''}${selectedFail ? ` (affects ${NAMES[agent] || agent})` : ''}`}</span>
      <button type="button" class="small" id="run-check" disabled=${busy} onClick=${run}>${busy ? 'Checking…' : 'Check again'}</button></div>
    ${requiredFails.length > 0 && html`<ul class="list" id="check-list">${requiredFails.map((c) => html`<li><span class="dot bad"></span>
      <div class="what"><b>${c.detail.charAt(0).toUpperCase() + c.detail.slice(1)}</b><span>${c.hint}</span></div></li>`)}</ul>`}
    ${optionalWarns.length > 0 && html`<details class="login-options" open=${!!selectedWarn}><summary>Optional local CLIs (${optionalWarns.length})</summary>
      <ul class="list">${optionalWarns.map((c) => html`<li><span class="dot warn"></span>
        <div class="what"><b>${c.detail.charAt(0).toUpperCase() + c.detail.slice(1)}</b><span>${c.hint}</span></div></li>`)}</ul></details>`}
    ${r?.admin_line && html`<p class="note">Send this line to your relay admin:</p><${Cmd} id="admin-line" text=${r.admin_line} copyLabel="Copy admin allowlist line" />`}</section>`;
}

function OtherApps({ v, act }) {
  const [app, setApp] = useState('T3 Code');
  const [agent, setAgent] = useState('claude');
  const [reveal, setReveal] = useState(false);
  // The whole skill, for agents that cannot read files on this computer.
  const [skillText, setSkillText] = useState('');
  useEffect(() => { call('skill_text').then(setSkillText, () => {}); }, []);
  const downloadPage = v.device?.gateway
    ? `${v.device.gateway.replace(/\/$/, '')}/get/app`
    : (v.settings?.default_update_url || 'https://agent-relay.debopamchowdhury.com');
  const target = app === 'Other' ? 'the app I run coding agents in (ask me which)' : app;
  // The skill lives in this app's folder; the prompt names it (quoted when it has spaces).
  const path = / /.test(v.skill || '') ? `"${v.skill}"` : (v.skill || '');
  const prompt = `Read the skill at ${path} and follow it to set up Agent Relay as a separate account in ${target}.`;
  const client = APPS.find(([k]) => k === app)[1];
  const cli = v.cli || { installed: false, bundled: false };
  const a = v.accounts?.[agent];
  const hide = (t) => (reveal || !v.local_key ? t : t.split(v.local_key).join(MASK));
  const block = a ? [...(agent === 'antigravity' ? [] : [`home ${a.home}`]), ...a.env.map(([k, x]) => `${k}=${x}`)].join('\n') : '';
  return html`
    <section class="card"><header><h2>Ask your coding agent</h2></header>
      <p class="note">Give this to Claude Code, Codex or another agent on this computer. It adds the relay as a separate account in your app; your own accounts stay as they are.</p>
      <${Chips} id="app-chips" label="Target app" items=${APPS.map(([k]) => [k, k])} value=${app} set=${setApp} />
      <${Cmd} id="agent-prompt" block text=${prompt} copyLabel="Copy setup prompt" />
      <div class="row"><span class="grow note">The skill is kept in this app's folder and stays current with it. For an agent that cannot read files here, copy it instead.</span>
        <span id="copy-skill">${skillText && html`<${Copy} text=${skillText} label="Copy skill" ariaLabel="Copy full Agent Relay skill" />`}</span></div>
      ${cli.installed ? html`<p class="note">Both use the relay command at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not installed yet.</p>
          <button type="button" class="main" id="install-cli" onClick=${() => act('install_cli')}>Install the relay command</button>`
        : html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not on this computer's PATH. Install the Agent Relay package from ${downloadPage}.</p>`}</section>
    <${AccountCheck} v=${v} act=${act} client=${client} agent=${agent} />
    <section class="card"><header class="card-head"><h2>Set it up by hand</h2><span class="grow"></span>
      ${a && html`<button type="button" class="small" id="reveal" onClick=${() => setReveal(!reveal)}>${reveal ? 'Hide key' : 'Show key'}</button>`}</header>
      <${Chips} id="agent-chips" label="Coding agent" items=${[['claude', NAMES.claude], ['codex', NAMES.codex], ['antigravity', NAMES.antigravity]]} value=${agent} set=${setAgent} />
      ${a ? html`<p class="note">Add an account named <b>${a.name}</b> with ${agent === 'antigravity' ? 'these gateway environment variables' : 'this home folder and environment'}.</p>
        <${Cmd} id="account-block" block text=${block} shown=${hide(block)} copyLabel=${`Copy ${NAMES[agent]} configuration`} />
        <p class="lab">Or start it in a terminal</p>
        <${Cmd} id="account-command" text=${a.command} shown=${hide(a.command)} copyLabel=${`Copy ${NAMES[agent]} terminal command`} />
        ${agent === 'antigravity' && html`<p class="note">In T3 Code, add a separate Antigravity provider instance and select Google account. The gateway variables let it start without a sign-in.</p>`}
        ${agent === 'codex' && html`<p class="note">${v.mode === 'circle' ? 'Apps that run Codex themselves send their own name. Set RELAY_CODEX_CLIENTS on both computers if the check above refuses it.' : 'Apps that run Codex themselves send their own name. Your relay admin allows it; the check above shows whether it is.'}</p>`}
        <p class="note">The key only opens the relay on this computer. Keep it out of chats and shared files.</p>`
        : html`<p class="note">${v.mode === 'circle' ? 'Start the circle first to generate the local address and account settings.' : 'The account appears once the local address is on.'}</p>`}</section>`;
}

// --- Updates ------------------------------------------------------------------------------

export function updateStatusLabel(v) {
  const u = v.update || {};
  const host = v.settings?.update_host;
  if (!u.enabled) return 'manual download';
  if (u.installing) return 'updating…';
  if (u.checking) return 'checking…';
  if (u.error) return 'check failed';
  if (u.available) return `${u.available} available`;
  if (!host) return 'off';
  if (u.checked_ok_at || (u.checked_at && !u.error)) return 'up to date';
  return '';
}

function UpdateButton({ v, act, big }) {
  const u = v.update || {};
  if (!u.enabled) return null;
  if (u.installing) return html`<button type="button" class=${`main${big ? ' big' : ''}`} id="update" disabled>Updating…</button>`;
  if (u.available) return html`<button type="button" class=${`main${big ? ' big' : ''}`} id="update" onClick=${() => act('install_update')}>Update to ${u.available}</button>`;
  return html`<button type="button" class=${big ? 'big' : ''} id="check-update" disabled=${u.checking} onClick=${() => act('check_update')}>${u.checking ? 'Checking…' : 'Check for updates'}</button>`;
}

// The gateway closed the link: this version is older than the admin's minimum.
// Rendered inside the persistent shell so Settings and Leave remain accessible.
function UpdateRequiredCard({ v, act, setTab }) {
  const u = v.update || {};
  const d = v.device || v.gateway_summary || {};
  const source = v.settings?.update_source || 'official';
  const defaultUrl = v.settings?.default_update_url || 'https://agent-relay.debopamchowdhury.com';
  const updateHost = v.settings?.update_host;
  const page = source === 'gateway' && d.gateway
    ? `${d.gateway.replace(/\/$/, '')}/get/app`
    : (v.settings?.update_target || defaultUrl);
  const noNewerText = source === 'gateway'
    ? `${d.gateway_host || 'Your gateway'} has no newer signed release yet. Ask the admin to publish one, or switch Update source to Official in Settings.`
    : `${updateHost || 'The selected update source'} has no newer signed release yet. Check Settings to switch update source or download manually.`;
  return html`<section class="card span-all">
    <header class="card-head"><h2 id="update-required">Update required</h2><${Pill} tone="bad">Blocked<//></header>
    <p class="note">${d.gateway_host || 'Your gateway'} requires Agent Relay ${v.upgrade === 'a newer version' ? 'to be updated' : html`<b>${v.upgrade}</b> or later`}. This computer is on version ${v.version}. Sharing and the relay account stay paused until updated.</p>
    <div class="row">
      ${u.enabled && updateHost && html`<${UpdateButton} v=${v} act=${act} />`}
      <button type="button" class="small" onClick=${() => setTab('settings')}>Update settings</button>
    </div>
    ${u.enabled && !updateHost && html`<p class="note">Automatic updates are turned off in Settings. Switch Update source on in Settings, or download manually below.</p>`}
    ${u.enabled && updateHost && !u.available && (u.checked_ok_at || (u.checked_at && !u.error)) && !u.checking && !u.error && html`<p class="note">${noNewerText}</p>`}
    ${u.error && html`<p class="err" id="update-error" role="alert">${u.error}</p>`}
    ${(!u.enabled || !updateHost) && html`<p class="note">Download the latest release manually and install it over this one:</p><${Cmd} text=${page} copyLabel="Copy download URL" />`}
    <${LeaveRelayControl} v=${v} act=${act} idSuffix="-upgrade" />
  </section>`;
}

export function Settings({ v, act }) {
  const [logs, setLogs] = useState('');
  const savedSource = v.settings?.update_source || 'official';
  const savedUrl = v.settings?.update_url || '';
  const [updSource, setUpdSource] = useState(savedSource);
  const [updUrl, setUpdUrl] = useState(savedUrl);
  const [urlDirty, setUrlDirty] = useState(false);
  const [updErr, setUpdErr] = useState('');
  const [updBusy, setUpdBusy] = useState(false);
  const d = v.device || v.gateway_summary;

  // Keep selector synchronized with persisted settings when not mid-edit on a custom URL draft.
  useEffect(() => {
    if (!updBusy && !(updSource === 'custom' && urlDirty)) {
      setUpdSource(savedSource);
      setUpdUrl(savedUrl);
    }
  }, [savedSource, savedUrl, updBusy, urlDirty]);

  const saveUpdateSource = async (source, url) => {
    setUpdBusy(true); setUpdErr('');
    try {
      await call('set_update_source', { source, url: url ?? null });
      setUrlDirty(false);
      window.dispatchEvent(new Event('relay-refresh'));
    } catch (x) {
      setUpdErr(String(x));
      if (source !== 'custom') setUpdSource(savedSource);
    }
    setUpdBusy(false);
  };

  const updateHost = v.settings?.update_host;
  const defaultHost = v.settings?.default_update_host || 'agent-relay.debopamchowdhury.com';
  const defaultUrl = v.settings?.default_update_url || 'https://agent-relay.debopamchowdhury.com';
  const manualUrl = savedSource === 'gateway' && d?.gateway
    ? `${d.gateway.replace(/\/$/, '')}/get/app`
    : (v.settings?.update_target || defaultUrl);
  const manualHost = savedSource === 'gateway' && d?.gateway_host
    ? d.gateway_host
    : (updateHost || defaultHost);
  const overridden = !!v.settings?.update_overridden;
  const statusText = updateStatusLabel(v);
  const canKeepFresh = !!(d?.shares || (v.circles || []).length > 0 || v.mode === 'circle');

  return html`
    <${PendingRevocationsCard} v=${v} act=${act} />
    ${(!v.headless || canKeepFresh) && html`<section class="card"><header><h2>This app</h2></header>
      ${!v.headless && html`<label class="check ruled"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray and resumes your active connection.</span></span>
        <input type="checkbox" id="set-autostart" checked=${v.settings.autostart} onChange=${(e) => act('set_autostart', { on: e.target.checked })} /></label>`}
      ${canKeepFresh && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">renews shared logins before they expire</span></span>
        <input type="checkbox" checked=${v.settings.keep_fresh} onChange=${(e) => act('set_keep_fresh', { on: e.target.checked })} /></label>`}</section>`}
    ${d && html`<section class="card"><header><h2>Relay</h2></header>
      <dl class="kv"><div><dt>Gateway</dt><dd id="gateway" class="code">${d.gateway}</dd></div><div><dt>Person</dt><dd>${d.person}</dd></div>
        <div><dt>Computer</dt><dd>${d.name}</dd></div><div><dt>Device</dt><dd class="code">${d.device_id}</dd></div>
        <div><dt>Version</dt><dd>Agent Relay ${v.version}</dd></div></dl>
      <${LeaveRelayControl} v=${v} act=${act} /></section>`}
    ${!d && html`<section class="card"><header><h2>About</h2></header>
      <dl class="kv"><div><dt>Mode</dt><dd>${v.mode === 'circle' ? `Private Circle (${v.circle_summary?.name || 'configured'})` : v.mode === 'paused' ? 'Paused' : 'Not connected'}</dd></div>
        <div><dt>Computer</dt><dd>${v.host_name}</dd></div>
        <div><dt>Version</dt><dd>Agent Relay ${v.version}</dd></div></dl></section>`}
    <section class="card"><header class="card-head"><h2>Updates</h2>
      <span class="sub" id="update-state">${statusText}</span></header>
      ${!v.headless && html`<label class="field">Update source
        <select id="update-source" value=${updSource} disabled=${updBusy || overridden} onChange=${(e) => {
          const next = e.target.value;
          setUpdSource(next);
          setUpdErr('');
          if (next === 'custom') {
            setUrlDirty(true);
          } else {
            setUrlDirty(false);
            saveUpdateSource(next, null);
          }
        }}>
          <option value="official">Official (${defaultHost})</option>
          ${d && html`<option value="gateway">Joined gateway (${d.gateway_host})</option>`}
          <option value="custom">Custom HTTPS URL</option>
          <option value="off">Off (manual only)</option>
        </select></label>
        ${updSource === 'custom' && !overridden && html`<form class="row" onSubmit=${(e) => { e.preventDefault(); saveUpdateSource('custom', updUrl); }}>
          <label for="update-url" class="sr-only">Custom HTTPS update server URL</label>
          <input type="text" id="update-url" class="grow" value=${updUrl} onInput=${(e) => { setUpdUrl(e.target.value); setUrlDirty(true); }} placeholder="https://updates.example.com" autoComplete="off" spellcheck="false" />
          <button type="submit" id="save-update-url" disabled=${updBusy || !updUrl.trim()}>Save</button>
        </form>`}
        ${overridden && html`<p class="note">Overridden by <code>RELAY_UPDATE_URL</code>.</p>`}
        ${updErr && html`<p class="err" role="alert">${updErr}</p>`}`}
      ${v.update?.enabled
        ? (updateHost
          ? html`<p class="note">Updates come from ${updateHost}. The app checks each one is signed with the Agent Relay key before installing it.</p>
            <${UpdateButton} v=${v} act=${act} />`
          : html`<p class="note">Automatic updates are off. Download new releases from ${manualHost}.</p><${Cmd} text=${manualUrl} copyLabel="Copy download URL" />`)
        : html`<p class="note">This build updates by hand: download the latest release from ${manualHost}.</p><${Cmd} text=${manualUrl} copyLabel="Copy download URL" />`}
      ${v.update?.error && html`<p class="err" role="alert">${v.update.error}</p>`}</section>
    <section class="card"><header><h2>${d ? 'Problems?' : 'Diagnostic logs'}</h2></header>
      <p class="note">${d ? 'Send logs sends this app\'s log to your relay admin. It holds ids and timings, never prompts or logins.' : 'Save a local diagnostic log archive (ids and timings only, never prompts or logins).'}</p>
      <button type="button" id="send-logs" onClick=${async () => { setLogs(d ? 'Sending…' : 'Saving…'); try { setLogs(await call('send_logs')); } catch (x) { setLogs(String(x)); } }}>${d ? 'Send logs' : 'Save diagnostic logs'}</button>
      ${logs && html`<p class="note" id="logs-result" role="status">${logs}</p>`}</section>`;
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
  const isEmpty = board.donors.length === 0 && recent.length === 0 && board.inflight.length === 0;
  const boardEl = html`<div class="board" id="pool-board">
    <div class="board-top"><h3>The whole pool</h3><span class="grow"></span>
      ${offered.length > 1 ? html`<${Board.Seg} label="Agent" value=${pf} onChange=${setPf} options=${[['', 'All'], ...offered.map((p) => [p, Board.SHORT[p] || p])]} />` : null}</div>
    <${Board.MapView} snap=${snap} view=${view} sel=${picked} related=${related} relFilter="all" pf=${pf} warmFor=${warmFor}
      onSelect=${select} pulses=${pulses.current} />
    <div class="side"><${Board.Overview} snap=${snap} view=${view} events=${events} onSelect=${select} /></div>
  </div>`;
  return html`${isEmpty ? html`<details class="pool-board-empty span-all"><summary>Pool map (no active donors or recent traffic yet)</summary>${boardEl}</details>` : boardEl}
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

function savedGatewaysOf(v) {
  if (Array.isArray(v.gateways)) return v.gateways;
  const fallback = v.gateway_summary || v.device;
  if (fallback) {
    return [{
      id: fallback.id || v.active_gateway || 'default',
      ...fallback,
      active: v.mode === 'gateway',
      corrupt: !!v.corrupt_gateway,
    }];
  }
  if (v.corrupt_gateway || v.mode === 'corrupt_gateway') {
    return [{ id: v.active_gateway || 'default', gateway_host: 'Team Gateway', corrupt: true, active: false }];
  }
  return [];
}

export function defaultWorkspaceFor(v) {
  const gateways = savedGatewaysOf(v);
  const circles = v.circles || [];
  const mode = v.mode || (v.device ? 'gateway' : v.circle_configured ? 'circle' : 'none');
  if (mode === 'circle' || mode === 'corrupt_circle') {
    const id = v.active_circle || v.circle_summary?.circle_id || circles[0]?.id || 'default';
    return { kind: 'circle', id };
  }
  if (gateways.length > 0) {
    const id = v.active_gateway || gateways[0].id || 'default';
    return { kind: 'gateway', id };
  }
  if (circles.length > 0) {
    return { kind: 'circle', id: circles[0].id };
  }
  return { kind: 'new_connection' };
}

export function tabsFor(v, ws = defaultWorkspaceFor(v)) {
  const mode = v.mode || (v.device ? 'gateway' : v.circle_configured ? 'circle' : 'none');
  if (ws.kind === 'new_connection') {
    return [['new_connection', 'New connection'], ['computer', 'This computer'], ['settings', 'Settings']];
  }
  if (ws.kind === 'circle') {
    const isActiveCircle = mode === 'circle' && (v.active_circle || v.circle_summary?.circle_id || 'default') === ws.id;
    return [
      ['circle', 'Circle'],
      ['computer', 'This computer'],
      ...(isActiveCircle ? [['apps', 'Other apps']] : []),
      ['settings', 'Settings'],
    ];
  }
  // ws.kind === 'gateway'
  const gateways = savedGatewaysOf(v);
  const activeGwId = v.active_gateway || gateways[0]?.id || 'default';
  const isThisGwActive = mode === 'gateway' && (!ws.id || ws.id === activeGwId);
  const viewedGw = gateways.find((g) => g.id === ws.id) || gateways[0];
  if (mode === 'conflict' || viewedGw?.corrupt || v.corrupt_gateway || mode === 'corrupt_gateway') {
    return [['gateway', 'Team Gateway'], ['settings', 'Settings']];
  }
  if (!viewedGw || !isThisGwActive) {
    return [['gateway', 'Team Gateway'], ['computer', 'This computer'], ['settings', 'Settings']];
  }
  if (v.upgrade) {
    return [['upgrade', 'Update required'], ['settings', 'Settings']];
  }
  if (v.phase === 'welcome') {
    return [['welcome', 'Welcome'], ['settings', 'Settings']];
  }
  return [
    ['computer', 'This computer'],
    ['account', 'Relay account'],
    ...(v.pool ? [['pool', 'Pool']] : []),
    ...(v.device?.uses ? [['apps', 'Other apps']] : []),
    ['settings', 'Settings'],
  ];
}

function defaultTabFor(v, ws, tabs) {
  const mode = v.mode || (v.device ? 'gateway' : v.circle_configured ? 'circle' : 'none');
  const activeGwId = v.active_gateway || savedGatewaysOf(v)[0]?.id || 'default';
  if (ws.kind === 'gateway' && mode === 'gateway' && (!ws.id || ws.id === activeGwId) && v.phase === 'main' && !v.upgrade) {
    return v.device?.shares ? 'computer' : 'account';
  }
  return tabs[0][0];
}

function workspaceDotTone(kind, v, item) {
  if (kind === 'gateway') {
    if (item?.corrupt || (item?.active && v.upgrade)) return 'bad';
    if (item?.active && v.mode === 'gateway') {
      if (v.paused || v.paused_by_admin) return 'warn';
      if (v.connected) return 'ok';
      return v.tray === 'offline' ? '' : 'live';
    }
    return v.mode === 'paused' ? 'warn' : '';
  }
  if (!item) return '';
  if (item.corrupt) return 'bad';
  if (item.running) return item.paused && (item.providers || []).length ? 'warn' : 'ok';
  return '';
}

export function Workspace({ v, pollErr, lastOkAt, onRetryPoll }) {
  const gateways = savedGatewaysOf(v);
  const circles = v.circles || [];
  const [ws, setWs] = useState(() => defaultWorkspaceFor(v));
  const tabs = tabsFor(v, ws);
  const [tab, setTab] = useState(() => defaultTabFor(v, ws, tabs));
  const [err, setErr] = useState('');
  const [switching, setSwitching] = useState(false);
  const prevActiveKey = useRef(`${v.mode}:${v.active_gateway || ''}:${v.active_circle || ''}`);
  const prevGateways = useRef(gateways.map((g) => g.id));
  const prevCircles = useRef(circles.map((c) => c.id));
  const prevPhaseKey = useRef(`${ws.kind}:${ws.id || ''}:${v.mode}:${v.phase}:${!!v.upgrade}`);

  // Follow server-initiated active workspace changes (e.g. joining a new gateway, switching via
  // CLI, resolving conflict), while leaving manual sidebar browsing undisturbed.
  useEffect(() => {
    const activeKey = `${v.mode}:${v.active_gateway || ''}:${v.active_circle || ''}`;
    if (prevActiveKey.current !== activeKey) {
      prevActiveKey.current = activeKey;
      if (v.mode === 'gateway' && gateways.length > 0) {
        setWs({ kind: 'gateway', id: v.active_gateway || gateways[0].id });
      } else if (v.mode === 'circle') {
        setWs(defaultWorkspaceFor(v));
      }
    }
  }, [v.mode, v.active_gateway, v.active_circle, gateways.length]);

  // If a previously present gateway or circle was deleted (left), return cleanly to another saved
  // workspace or New connection. Never bounce away from a freshly created workspace before poll.
  useEffect(() => {
    const gwIds = gateways.map((g) => g.id);
    const cIds = circles.map((c) => c.id);
    if (ws.kind === 'gateway' && prevGateways.current.includes(ws.id) && !gwIds.includes(ws.id)) {
      if (gwIds.length > 0) setWs({ kind: 'gateway', id: gwIds[0] });
      else if (cIds.length > 0) setWs({ kind: 'circle', id: cIds[0] });
      else setWs({ kind: 'new_connection' });
    }
    if (ws.kind === 'circle' && prevCircles.current.includes(ws.id) && !cIds.includes(ws.id)) {
      if (cIds.length > 0) setWs({ kind: 'circle', id: cIds[0] });
      else if (gwIds.length > 0) setWs({ kind: 'gateway', id: gwIds[0] });
      else setWs({ kind: 'new_connection' });
    }
    prevGateways.current = gwIds;
    prevCircles.current = cIds;
  }, [ws.kind, ws.id, gateways.map((g) => g.id).join(','), circles.map((c) => c.id).join(',')]);

  useEffect(() => {
    const key = `${ws.kind}:${ws.id || ''}:${v.mode}:${v.phase}:${!!v.upgrade}`;
    const valid = tabs.some(([k]) => k === tab);
    if (!valid || prevPhaseKey.current !== key) {
      prevPhaseKey.current = key;
      setTab(defaultTabFor(v, ws, tabs));
      setErr('');
    }
  }, [ws.kind, ws.id, v.mode, v.phase, !!v.upgrade, tabs.map(([k]) => k).join(','), tab]);

  const act = async (cmd, args) => {
    setErr('');
    try {
      const r = await call(cmd, args);
      window.dispatchEvent(new Event('relay-refresh'));
      return r;
    } catch (x) {
      setErr(String(x));
    }
    return null;
  };
  useEffect(() => { if (typeof window !== 'undefined' && window.scrollTo) window.scrollTo(0, 0); }, [tab, ws.kind, ws.id]);

  const selectWorkspace = (nextWs) => {
    setWs(nextWs);
    setErr('');
  };

  const pauseActive = async () => {
    setSwitching(true);
    await act('switch_connection', { target: 'paused' });
    setSwitching(false);
  };

  const anyCircleRunning = circles.some((c) => c.running) || !!v.circle_summary?.running;
  const canPauseConnection = (v.mode === 'gateway' && gateways.length > 0) || (v.mode === 'circle' && anyCircleRunning);
  const statusKey = v.ui_status || v.tray || 'offline';
  const [tone, label] = STATUS_PILL[statusKey] || STATUS_PILL.offline;
  const viewedGateway = ws.kind === 'gateway' ? (gateways.find((g) => g.id === ws.id) || gateways[0]) : null;
  const viewedCircle = ws.kind === 'circle' ? circles.find((c) => c.id === ws.id) : null;
  const wsHeading = ws.kind === 'new_connection'
    ? 'New connection'
    : ws.kind === 'circle'
      ? (viewedCircle?.name || (v.circle_summary?.circle_id === ws.id ? v.circle_summary?.name : null) || 'Private circle')
      : (viewedGateway?.gateway_host ? `Team Gateway · ${viewedGateway.gateway_host}` : 'Team Gateway');
  const currentTabTitle = tabs.find(([key]) => key === tab)?.[1] || 'Agent Relay';
  const pageTitle = tab === 'gateway' || tab === 'circle' || tab === 'new_connection' ? wsHeading : currentTabTitle;

  return html`<main class="workspace">
    <aside class="navigation">
      <header class="head">
        <div class="head-top"><div class="brand"><${Mark} /><h1 class="name">Agent Relay</h1></div>
          <${Pill} tone=${tone} id="tray-state" state=${v.tray}>${label}<//></div>
        <div class="headline" id="headline" title=${v.headline}>${v.headline}</div>
      </header>

      <div class="ws-section" aria-label="Workspaces">
        <span class="ws-label">Workspaces</span>
        <div class="ws-list">
          ${gateways.map((g) => html`<button type="button" key=${`gw-${g.id}`} id=${`ws-gateway-${g.id}`}
            class=${`ws-item${ws.kind === 'gateway' && ws.id === g.id ? ' on' : ''}`}
            aria-current=${ws.kind === 'gateway' && ws.id === g.id ? 'page' : null}
            onClick=${() => selectWorkspace({ kind: 'gateway', id: g.id })}>
            <span class=${`dot ${workspaceDotTone('gateway', v, g)}`}></span>
            <span class="ws-meta">
              <span class="ws-name">${g.gateway_host || 'Team Gateway'}</span>
              <span class="ws-sub">${g.corrupt ? 'Gateway · needs reset' : g.active ? 'Gateway · Active' : 'Gateway · paused'}</span>
            </span>
          </button>`)}

          ${circles.map((c) => html`<button type="button" key=${`c-${c.id}`} id=${`ws-circle-${c.id}`}
            class=${`ws-item${ws.kind === 'circle' && ws.id === c.id ? ' on' : ''}`}
            aria-current=${ws.kind === 'circle' && ws.id === c.id ? 'page' : null}
            onClick=${() => selectWorkspace({ kind: 'circle', id: c.id })}>
            <span class=${`dot ${workspaceDotTone('circle', v, c)}`}></span>
            <span class="ws-meta">
              <span class="ws-name">${c.name || 'Private circle'}</span>
              <span class="ws-sub">${c.corrupt ? 'Circle · needs recovery' : c.running ? 'Circle · Active' : `Circle · ${c.peers || 0} friend${c.peers === 1 ? '' : 's'}`}</span>
            </span>
          </button>`)}

          <button type="button" id="ws-new"
            class=${`ws-item ws-new${ws.kind === 'new_connection' ? ' on' : ''}`}
            aria-current=${ws.kind === 'new_connection' ? 'page' : null}
            onClick=${() => selectWorkspace({ kind: 'new_connection' })}>
            <span>+ New connection</span>
          </button>
        </div>

        ${canPauseConnection && html`<button type="button" id="ws-pause" class="ws-pause-btn" disabled=${switching}
          onClick=${pauseActive}>${switching ? 'Pausing…' : 'Pause active workspace'}</button>`}
      </div>

      <div class="ws-divider"></div>

      <nav class="tabs" aria-label="Sections">${tabs.map(([k, t]) => html`<button type="button" class=${tab === k ? 'on' : ''} id=${`tab-${k}`} aria-current=${tab === k ? 'page' : null} onClick=${() => setTab(k)}>${t}</button>`)}</nav>
    </aside>

    <div class="workspace-body"><h2 class="page-title">${pageTitle}</h2>
    ${pollErr && html`<div class="err update-banner" id="poll-error" role="alert">
      <span class="grow">Cannot refresh Agent Relay state${lastOkAt ? ` (last updated ${clock(lastOkAt)})` : ''}: ${pollErr}</span>
      <button type="button" class="small" onClick=${onRetryPoll}>Retry</button>
    </div>`}
    ${v.notice && html`<div class="notice update-banner" id="global-notice" role="status">
      <span class="grow">${v.notice}</span>
      <span class="row">
        <button type="button" class="small" onClick=${() => act('clear_notice')}>Dismiss</button>
      </span>
    </div>`}
    ${v.fatal && !v.upgrade && ws.kind === 'gateway' && v.mode === 'gateway' && html`<p class="err" role="alert">${v.fatal}</p>`}
    ${!v.upgrade && html`<${UpdateNotice} v=${v} act=${act} setTab=${setTab} />`}
    ${v.start_error && ws.kind === 'gateway' && html`<p class="err" role="alert">${v.start_error}</p>`}
    <${Notices} v=${v} setTab=${setTab} />
    <div class=${`tab-content tab-${tab}`}>
      ${tab === 'upgrade' && v.upgrade && html`<${UpdateRequiredCard} v=${v} act=${act} setTab=${setTab} />`}
      ${tab === 'welcome' && v.phase === 'welcome' && v.device && html`<${Welcome} v=${v} act=${act} />`}
      ${tab === 'new_connection' && html`<${NewConnectionScreen} v=${v} act=${act} onCircleCreated=${(id) => selectWorkspace({ kind: 'circle', id })} setTab=${setTab} />`}
      ${tab === 'gateway' && html`<${GatewayScreen} v=${v} act=${act} gateway=${viewedGateway} />`}
      ${tab === 'circle' && html`<${CircleView} v=${v} act=${act} circleId=${ws.kind === 'circle' ? ws.id : null} isNew=${false}
        onLeft=${() => selectWorkspace(defaultWorkspaceFor(v))}
        setTab=${setTab} />`}
      ${tab === 'computer' && html`<${ThisComputer} v=${v} act=${act} />`}
      ${tab === 'account' && v.device && html`<${RelayAccount} v=${v} act=${act} setTab=${setTab} />`}
      ${tab === 'pool' && v.pool && html`<${Pool} v=${v} />`}
      ${tab === 'apps' && html`<${OtherApps} v=${v} act=${act} />`}
      ${tab === 'settings' && html`<${Settings} v=${v} act=${act} />`}
    </div>
    ${err && err !== v.update?.error && html`<p class="err" role="alert">${err}</p>`}
    <div class="foot">Agent Relay ${v.version}${v.settings?.autostart ? ' · starts with this computer' : ''}</div></div>
  </main>`;
}

function App() {
  const [v, setV] = useState(null);
  const [err, setErr] = useState('');
  const [lastOkAt, setLastOkAt] = useState(null);
  const timer = useRef(0);
  const pollGen = useRef(0);
  const tickRef = useRef(null);

  useEffect(() => {
    let live = true;
    const tick = async () => {
      clearTimeout(timer.current);
      const gen = ++pollGen.current;
      try {
        const next = await call('view', { midnight: midnight() });
        if (live && gen === pollGen.current) {
          setV(next);
          setErr('');
          setLastOkAt(Date.now() / 1000);
        }
      } catch (x) {
        if (live && gen === pollGen.current) setErr(String(x));
      }
      if (live) timer.current = setTimeout(tick, 1000);
    };
    tickRef.current = tick;
    tick();
    window.addEventListener('relay-refresh', tick);
    return () => { live = false; clearTimeout(timer.current); window.removeEventListener('relay-refresh', tick); };
  }, []);

  const phase = v && (v.upgrade ? 'upgrade' : v.phase);
  useEffect(() => { if (typeof window !== 'undefined' && window.scrollTo) window.scrollTo(0, 0); }, [phase]);
  if (!v) return html`<p class="loading">${err || 'Starting…'}</p>`;
  document.body.dataset.phase = v.phase;
  document.body.dataset.mode = v.mode || '';
  return html`${v.misplaced && html`<p class="err misplaced" id="misplaced">Agent Relay is running from its disk image or a temporary copy. Quit it, drag Agent Relay onto Applications in Finder, and open it from there.</p>`}
    <${Workspace} v=${v} pollErr=${err} lastOkAt=${lastOkAt} onRetryPoll=${() => tickRef.current && tickRef.current()} />`;
}

const root = typeof document !== 'undefined' && document.getElementById('root');
if (root) render(html`<${App} />`, root);
