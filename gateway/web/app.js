/* Agent Relay dashboard.
   A map (consumers, gateway, donors) and an inspector. Choosing a consumer or a donor dims everything
   it has no relation with. Live traffic is drawn per device, never per request, and the page redraws
   at most a few times a second, so heavy traffic costs the same to draw as light traffic. */
import { html, render, useState, useEffect, useMemo, useReducer } from './preact.js';
import {
  DASH, clamp, nowS, Fmt, AGENTS, SHORT, STATE_TEXT, tone, agentState, flagText, isRecentFlag, derive, mapRelations, relState, donorDevice, devicePairs,
  Chip, Pill, StatePill, Icon, Confirm, Seg, MapView, Activity, Overview,
} from './board.js';
import { initWizards } from './wizards.js';
import { Email, initPeople } from './people.js';


async function api(method, path, body) {
  const init = { method, credentials: 'same-origin', headers: {} };
  if (method !== 'GET') { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body || {}); }
  const res = await fetch(path, init);
  if (res.status === 401 && path !== '/api/login') { location.href = '/login'; throw new Error('login'); }
  let data = null;
  if (res.status !== 204) { try { data = await res.json(); } catch { data = null; } }
  return { ok: res.ok, status: res.status, data };
}
const errText = (data, fallback) => {
  if (!data) return fallback;
  if (typeof data.error === 'object' && data.error) return data.error.message || fallback;
  return data.message || (typeof data.error === 'string' ? data.error : fallback);
};


/* ---------------- store ----------------
   Holds the last snapshot and what the event stream added since. Changes are announced at most once
   every REDRAW_MS, and not at all while the tab is hidden, however many events arrive. */
const REDRAW_MS = 250;
const PULSE_MS = 900;
const store = {
  snap: null, inflight: new Map(), recent: [], seen: new Set(), pulses: new Map(), pulseAt: new Map(),
  live: false, heard: 0, version: 0, subs: new Set(), timer: 0, last: 0,
  touch() {
    if (this.timer || document.hidden) { this.dirty = true; return; }
    const wait = Math.max(0, REDRAW_MS - (performance.now() - this.last));
    this.timer = setTimeout(() => {
      this.timer = 0; this.dirty = false; this.last = performance.now(); this.version++;
      for (const f of this.subs) f(this.version);
    }, wait);
  },
  remember(ev) {
    if (this.seen.has(ev.id)) return;
    this.seen.add(ev.id);
    this.recent.push(ev);
  },
  setSnap(snap, fresh) {
    if (!snap) return;
    this.snap = snap;
    if (fresh) this.inflight.clear();  // a new stream: finished requests may have been missed
    for (const ev of snap.recent || []) { this.remember(ev); this.inflight.delete(ev.id); }
    this.trim();
    this.touch();
  },
  trim() {
    this.recent.sort((a, b) => b.at - a.at);
    if (this.recent.length > 400) for (const ev of this.recent.splice(400)) this.seen.delete(ev.id);
    const old = nowS() - 1800;
    for (const [id, ev] of this.inflight) if (ev.at < old) this.inflight.delete(id);
  },
  pulse(key) {
    const t = performance.now();
    if (t - (this.pulseAt.get(key) || 0) < PULSE_MS) return;  // one pulse per device at a time
    this.pulseAt.set(key, t);
    this.pulses.set(key, (this.pulses.get(key) || 0) + 1);
  },
  onRequest(ev) {
    if (ev.phase === 'done' || ev.phase === 'failed' || ev.phase === 'cancelled') {
      this.inflight.delete(ev.id);
      this.remember(ev);
      this.trim();
      if (ev.phase === 'done') { this.pulse('c:' + ev.consumer_id); if (ev.donor_id) this.pulse('d:' + ev.donor_id.split('~', 1)[0]); }
    } else {
      this.inflight.set(ev.id, ev);
    }
    this.touch();
  },
};
document.addEventListener('visibilitychange', () => { if (!document.hidden && store.dirty) store.touch(); });

function connect() {
  if (store.es) store.es.close();
  const es = new EventSource('/api/events');
  store.es = es;
  const heard = () => { store.heard = Date.now(); if (!store.live) { store.live = true; store.touch(); } };
  es.addEventListener('hello', (e) => { store.retry = 0; heard(); store.setSnap(JSON.parse(e.data), true); });
  es.addEventListener('state', (e) => { heard(); store.setSnap(JSON.parse(e.data)); });
  es.addEventListener('request', (e) => { heard(); store.onRequest(JSON.parse(e.data)); });
  es.onerror = () => {
    store.live = false; store.touch();
    if (es.readyState === EventSource.CLOSED) {
      es.close();
      setTimeout(async () => { await refetch(); connect(); }, Math.min(10000, 1000 * Math.pow(2, store.retry = (store.retry || 0) + 1)));
    }
  };
}
async function refetch() {
  try {
    const r = await api('GET', '/api/state');
    if (r.ok) store.setSnap(r.data);
  } catch { /* login redirect or network; the caller retries */ }
}
// The gateway pushes state at least every 5 s. Some proxies (Cloudflare quick tunnels) hold the
// stream back, so when it goes quiet, fetch the state instead.
setInterval(() => { if (!document.hidden && Date.now() - store.heard >= 8000) refetch(); }, 4000);


/* ---------------- inspector ---------------- */
// stop: where sharing ends in the account's use (the share on top of base, or the ceiling).
function Meter({ label, right, used, base = 0, cap = null, stop = null, reset }) {
  const room = stop != null ? stop - base : cap;
  const full = room != null && used >= room;
  const warn = room != null && used >= room * 0.85;
  const tip = reset ? `Window resets ${new Date(reset * 1000).toLocaleString()}` : undefined;
  return html`<div class="meter" title=${tip}>
    <div class="meter-top"><span>${label}${reset ? html`<em>resets in ${Fmt.span(reset - nowS())}</em>` : null}</span><span class="num">${right}</span></div>
    <div class="track ${full ? 'full' : warn ? 'warn' : ''}">
      ${base ? html`<i class="own" style="width:${clamp(base, 0, 100)}%"></i>` : null}
      <i class="given" style="left:${clamp(base, 0, 100)}%;width:${clamp(used, 0, 100 - clamp(base, 0, 100))}%"></i>
      ${cap != null ? html`<b class="cap" style="left:${clamp(stop ?? base + cap, 0, 100)}%"></b>` : null}
    </div>
  </div>`;
}


function Relations({ kind, list, snap, filter, setFilter, onSelect, warmFor }) {
  const other = kind === 'donor' ? 'consumer' : 'donor';
  const rows = list.map((p) => ({ p, st: relState(p, warmFor) })).sort((a, b) => b.p.live - a.p.live || b.p.last - a.p.last);
  const count = (s) => rows.filter((r) => r.st === s).length;
  const shown = rows.filter((r) => filter === 'all' || r.st === filter);
  const lookup = other === 'consumer' ? snap.consumers : snap.donors;
  return html`<section class="block">
    <header><h3>${other === 'consumer' ? 'Consumers served' : 'Donors used'}</h3>
      <${Seg} label="Relations" value=${filter} onChange=${setFilter}
        options=${[['all', 'All', rows.length], ['live', 'Live', count('live')], ['warm', 'Pinned', count('warm')], ['expired', 'Expired', count('expired')]]} /></header>
    ${!shown.length ? html`<p class="none">${rows.length ? 'Nothing matches this filter' : 'No relations yet'}</p>` : html`<ul class="rels">
      ${shown.map(({ p, st }, i) => {
        const id = other === 'consumer' ? p.consumer_id : p.donor_id;
        const x = lookup.find((v) => v.id === id);
        const hit = p.input > 0 ? (p.cached / p.input) * 100 : null;
        return html`<li key=${id} style="--i:${Math.min(i, 8)}"><button type="button" class="rel ${st}" onClick=${() => onSelect(other, id)}>
          <i class="dot"></i>
          <span class="who"><b>${x ? x.name : DASH}</b>
            <em>${p.sessions ? `${p.sessions} session${p.sessions === 1 ? '' : 's'} · ${Fmt.int(p.turns)} turn${p.turns === 1 ? '' : 's'}` : st === 'live' ? 'First request in flight' : 'Session ended'}${hit == null ? '' : ` · ${Fmt.pct(hit)} cached`}</em></span>
          <span class="agents">${[...p.providers].map((a) => html`<i class="a ${a}" title=${AGENTS[a] || a}></i>`)}</span>
          <span class="when">${st === 'live' ? html`<b class="num">${p.live} live</b>` : Fmt.ago(p.last)}</span>
        </button></li>`;
      })}
    </ul>`}
  </section>`;
}

function patchSnap(fn) { if (store.snap) { fn(store.snap); store.touch(); } }

function DonorPanel({ d, snap, view, events, relProps, onClose }) {
  const [busy, setBusy] = useState(false);
  // The owner's pause is theirs to lift, from their own device. The admin can still pause on top.
  const accounts = snap.v2?.devices?.flatMap((device) => device.accounts || []) || [];
  const account = accounts.find((a) => a.donor_id === d.id && d.account_of);
  const identity = account && (account.email || account.folder);
  // Every login the device shares, each with its own meters: two Codex logins are two sections.
  const logins = view.devices.find((x) => x.id === d.id)?.logins || [d];
  const sections = logins.flatMap((l) => Object.entries(l.providers || {}).map(([p, a]) => [l, p, a]));
  const several = (p) => sections.filter(([, q]) => q === p).length > 1;
  const who = (l, p) => {
    const a = accounts.find((x) => x.donor_id === l.id && x.provider === p);
    return a && (a.email || a.folder);
  };
  const sum = (k) => logins.reduce((n, l) => n + (l[k] || 0), 0);
  const paused = d.paused_by === 'admin';
  // Pause and resume hold for every login of the device.
  const toggle = async () => {
    setBusy(true);
    for (const l of logins) {
      try {
        const r = await api('POST', `/api/donors/${encodeURIComponent(l.id)}/${paused ? 'resume' : 'pause'}`, {});
        if (r.ok && r.data && r.data.donor) patchSnap((s) => { s.donors = s.donors.map((x) => (x.id === l.id ? { ...x, ...r.data.donor } : x)); });
      } catch { /* the next state push shows the truth */ }
    }
    setBusy(false);
  };
  const remove = async () => {
    const r = await api('DELETE', `/api/donors/${encodeURIComponent(d.id)}`);
    if (r.ok || r.status === 404) {
      patchSnap((s) => { s.donors = s.donors.filter((x) => x.id !== d.id); s.sessions = s.sessions.filter((x) => x.donor_id !== d.id); });
      onClose();
    }
  };
  const rels = devicePairs(view, d.id);
  return html`<div class="pane">
    <header class="pane-head">
      <div class="title"><span class="kind">${account ? AGENTS[account.provider] : 'Donor'}</span><h2>${d.name}</h2>
        ${identity && (identity.includes('@') ? html`<${Email} key=${identity} text=${identity} />` : identity)}</div>
      <${StatePill} state=${d.state} />${d.paused_by === 'owner' ? html`<span class="sub">by its owner</span>` : null}
      <span class="acts">
        <button class="btn btn-sm" type="button" disabled=${busy} onClick=${toggle}>${paused ? Icon.play() : Icon.pause()}${paused ? 'Resume' : 'Pause'}</button>
        ${!d.account_of && html`<${Confirm} label="Remove donor" ask="Remove?" icon=${Icon.trash()} onConfirm=${remove} />`}
        <button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button>
      </span>
    </header>
    <div class="pane-body">
      <dl class="facts">
        <div><dt>Serving</dt><dd class="num">${view.dLive.get(d.id) || 0}<span> of ${d.slots ?? DASH}</span></dd></div>
        <div><dt>Requests</dt><dd class="num">${Fmt.compact(sum('requests'))}</dd></div>
        <div><dt>Tokens</dt><dd class="num">${Fmt.compact(sum('used_tokens'))}</dd></div>
        <div><dt>Seen</dt><dd>${Fmt.ago(d.last_seen)}</dd></div>
      </dl>
      ${sections.map(([l, p, a]) => {
        const q = a.quota, h = a.donation['5h'], w = a.donation.week;
        const row = (label, don, pct, reset) => html`<${Meter} label=${label} reset=${reset} base=${don.base ?? pct ?? 0} used=${don.donated || 0} cap=${don.share} stop=${don.stops_at}
          right=${html`<b>${Fmt.pct(don.donated || 0, don.donated > 0 && don.donated < 10 ? 1 : 0)}</b> of ${Fmt.pct(don.share)}${
            don.share < don.admin_share ? html`<span class="sub"> (${don.owner_share == null ? 'default share' : "owner's limit"}, cap ${Fmt.pct(don.admin_share)})</span>` : null}${
            don.stops_at != null && don.base != null && don.stops_at < don.base + don.share - 0.01 ? html`<span class="sub"> · account at ${Fmt.pct(don.account_pct ?? 0)}, stops at ${Fmt.pct(don.stops_at)}</span>` : null}`} />`;
        const login = several(p) && who(l, p);
        return html`<section class="block share" key=${l.id + p}>
          <header><${Chip} p=${p} />${login ? (login.includes('@') ? html`<${Email} key=${login} text=${login} />` : html`<span class="sub">${login}</span>`) : null}${a.state === 'ok' ? null : html`<${StatePill} state=${agentState(a)} />`}<span class="sub num">${Fmt.compact(a.used_tokens)} tokens</span></header>
          <p class="hint">${a.hosted ? 'Gateway-direct (verified upstream) · The gateway holds an access token in memory and verifies provider HTTPS. Requests use its IP, even while this computer sleeps.' : 'Local machine · The login stays on this device. It must be online, sees prompts and can change responses.'}</p>
          ${row('5-hour share', h, q ? q.primary_pct : null, q && q.primary_reset_at)}
          ${row('Weekly share', w, q ? q.secondary_pct : null, q && q.secondary_reset_at)}
        </section>`;
      })}
      <${Relations} kind="donor" list=${rels} snap=${snap} ...${relProps} />
      <section class="block"><header><h3>Activity</h3></header><${Activity} events=${events} snap=${snap} hide="donor" limit=${20} /></section>
    </div>
  </div>`;
}

function ConsumerPanel({ c, snap, view, events, relProps, onClose }) {
  const b = c.budget || {}, u = c.used || {};
  const remove = async () => {
    const r = await api('DELETE', `/api/consumers/${encodeURIComponent(c.id)}`);
    if (r.ok || r.status === 404) {
      patchSnap((s) => { s.consumers = s.consumers.filter((x) => x.id !== c.id); s.sessions = s.sessions.filter((x) => x.consumer_id !== c.id); });
      onClose();
    }
  };
  const dismiss = async () => {
    const r = await api('POST', `/api/consumers/${encodeURIComponent(c.id)}/flags/dismiss`, {});
    if (r.ok && r.data && r.data.consumer) patchSnap((s) => { s.consumers = s.consumers.map((x) => (x.id === c.id ? r.data.consumer : x)); });
  };
  const rels = [...view.pairs.values()].filter((p) => p.consumer_id === c.id);
  return html`<div class="pane">
    <header class="pane-head">
      <div class="title"><span class="kind">Consumer</span><h2>${c.name}</h2></div>
      <${Pill} t=${c.device ? 'ok' : 'off'}><i class="dot"></i>${c.device ? 'Joined' : 'No device'}<//>
      <span class="acts">
        <button class="btn btn-sm btn-icon" type="button" aria-label="Limits" title="Change limits" onClick=${() => wizards.limits.open(c)}>${Icon.limits()}</button>
        <${Confirm} label="Remove consumer" ask="Remove?" icon=${Icon.trash()} onConfirm=${remove} />
        <button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button>
      </span>
    </header>
    <div class="pane-body">
      <dl class="facts">
        <div><dt>At once</dt><dd class="num">${view.cLive.get(c.id) || c.active || 0}<span> of ${b.parallel ?? DASH}</span></dd></div>
        <div><dt>Requests</dt><dd class="num">${Fmt.compact(c.requests)}</dd></div>
        <div><dt>Flags</dt><dd class="num ${c.recent_flags ? 'warn' : ''}">${Fmt.int(c.flag_count || 0)}</dd></div>
        <div><dt>Seen</dt><dd>${Fmt.ago(c.last_seen)}</dd></div>
      </dl>
      <section class="block share">
        <header><h3>Budget</h3></header>
        <${Meter} label="This hour" used=${b.hour ? ((u.hour || 0) / b.hour) * 100 : 0} cap=${100} right=${html`<b>${Fmt.compact(u.hour || 0)}</b> of ${Fmt.compact(b.hour)}`} />
        <${Meter} label="Today" used=${b.day ? ((u.day || 0) / b.day) * 100 : 0} cap=${100} right=${html`<b>${Fmt.compact(u.day || 0)}</b> of ${Fmt.compact(b.day)}`} />
      </section>
      ${c.flags && c.flags.length ? html`<section class="block"><header><h3>Flags</h3><button class="btn btn-sm" type="button" title="Forget these flags" onClick=${dismiss}>Dismiss</button></header><ul class="flags">
        ${c.flags.map((f) => html`<li class=${isRecentFlag(f) ? '' : 'old'} title=${f.detail || ''}><i class="dot"></i><span>${flagText(f)}${f.n > 1 ? html` <em class="num">×${f.n}</em>` : null}</span><time>Last seen ${Fmt.ago(f.at)}</time></li>`)}
      </ul></section>` : null}
      <${Relations} kind="consumer" list=${rels} snap=${snap} ...${relProps} />
      <section class="block"><header><h3>Activity</h3></header><${Activity} events=${events} snap=${snap} hide="consumer" limit=${20} /></section>
    </div>
  </div>`;
}

function ListPanel({ kind, snap, view, onSelect, onClose }) {
  const [q, setQ] = useState('');
  const isC = kind === 'consumer';
  const live = isC ? view.cLive : view.dLive;
  const list = (isC ? snap.consumers : snap.donors).filter((x) => x.name.toLowerCase().includes(q.trim().toLowerCase()));
  return html`<div class="pane">
    <header class="pane-head">
      <div class="title"><span class="kind">All</span><h2>${isC ? 'Consumers' : 'Donors'}</h2></div>
      <span class="acts"><button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button></span>
    </header>
    <div class="pane-body">
      <label class="search">${Icon.search()}<input class="input" placeholder="Search by name" value=${q} onInput=${(e) => setQ(e.target.value)} /></label>
      ${!list.length ? html`<p class="none">Nothing found</p>` : html`<ul class="rels">
        ${list.map((x) => {
          const n = live.get(x.id) || 0;
          const st = isC ? (x.device ? 'ok' : 'off') : tone(x.state);
          return html`<li key=${x.id}><button type="button" class="rel t-${n && st === 'ok' ? 'live' : st}" onClick=${() => onSelect(kind, x.id)}>
            <i class="dot"></i>
            <span class="who"><b>${x.name}</b><em>${isC ? (x.device ? `${Fmt.compact(x.requests)} requests` : 'No device') : (STATE_TEXT[x.state] || x.state)}</em></span>
            ${isC ? null : html`<span class="agents">${Object.keys(x.providers || {}).map((p) => html`<i class="a ${p}"></i>`)}</span>`}
            <span class="when">${n ? html`<b class="num">${n} live</b>` : Fmt.ago(x.last_seen)}</span>
          </button></li>`;
        })}
      </ul>`}
    </div>
  </div>`;
}


/* ---------------- app ---------------- */
function readHash() {
  if (location.hash === '#people' || location.hash === '#settings') return { page: location.hash.slice(1) };
  const p = /^#person=(.+)$/.exec(location.hash);
  if (p) return { page: 'person', id: decodeURIComponent(p[1]) };
  const m = /^#(donor|consumer)=(.+)$/.exec(location.hash);
  if (m) return { kind: m[1], id: decodeURIComponent(m[2]) };
  const l = /^#(donor|consumer)s$/.exec(location.hash);
  return l ? { list: l[1] } : null;
}

function App() {
  const [, setV] = useState(0);
  const [, tick] = useReducer((x) => x + 1, 0);
  const [nav, setNav] = useState(readHash);
  const [relFilter, setRelFilter] = useState('all');
  const [pf, setPf] = useState('');
  const [relayBusy, setRelayBusy] = useState(false);

  useEffect(() => { store.subs.add(setV); return () => store.subs.delete(setV); }, []);
  useEffect(() => { const t = setInterval(() => { if (!document.hidden) tick(); }, 1000); return () => clearInterval(t); }, []);
  useEffect(() => {
    const onHash = () => setNav(readHash());
    const onKey = (e) => { if (e.key === 'Escape' && !document.querySelector('dialog[open]')) go(null); };
    addEventListener('hashchange', onHash);
    addEventListener('keydown', onKey);
    return () => { removeEventListener('hashchange', onHash); removeEventListener('keydown', onKey); };
  }, []);
  const go = (n) => {
    setNav(n);
    setRelFilter('all');
    const hash = !n ? '' : n.page ? (n.page === 'person' ? `#person=${encodeURIComponent(n.id)}` : `#${n.page}`)
      : n.list ? `#${n.list}s` : `#${n.kind}=${encodeURIComponent(n.id)}`;
    history.replaceState(null, '', hash || location.pathname);
  };
  // A login's records open its device, which shows every login it shares.
  const select = (kind, id) => go(kind === 'person' ? { page: 'person', id } : kind ? { kind, id: kind === 'donor' && view ? donorDevice(view.donors, id) : id } : null);

  const snap = store.snap;
  const view = useMemo(() => (snap ? derive(snap, store.inflight, store.recent, pf) : null), [store.version, snap, pf]);
  if (!snap) return html`<div class="boot"><span class="matrix on" aria-hidden="true">${Array.from({ length: 25 }, (_, i) => html`<i style="--i:${(i * 7) % 25}"></i>`)}</span>Connecting</div>`;

  const warmFor = (snap.gateway.policy && snap.gateway.policy.cache_seconds) || 300;
  const page = nav && nav.page ? nav.page : null;
  let sel = nav && nav.kind ? nav : null;
  const picked = sel && (sel.kind === 'donor' ? view.donors.get(sel.id) : view.consumers.get(sel.id));
  if (sel && !picked) sel = null;
  const related = mapRelations(view, sel);
  const events = store.recent.filter((e) => (!pf || e.provider === pf) && (!sel || (sel.kind === 'donor' ? donorDevice(view.donors, e.donor_id) === sel.id : e.consumer_id === sel.id)));
  const relProps = { filter: relFilter, setFilter: setRelFilter, onSelect: select, warmFor };
  const offered = new Set(snap.donors.flatMap((d) => Object.keys(d.providers || {})));
  const relayPaused = !!(snap.v2 && snap.v2.paused);
  const toggleRelay = async () => {
    setRelayBusy(true);
    try {
      const r = await api('POST', '/api/relay/pause', { paused: !relayPaused });
      if (r.ok && r.data && 'paused' in r.data) patchSnap((sn) => { if (sn.v2) sn.v2.paused = !!r.data.paused; });
    } finally { setRelayBusy(false); }
  };

  return html`<div class="app">
    <header class="top">
      <a class="brand" href="/" aria-label="Agent Relay">
        <svg class="mark" viewBox="0 0 24 24" fill="none" aria-hidden="true">
          <path class="out" d="M3.6 12.2A8.5 8.5 0 0 1 17.8 5.6" /><path class="back" d="M20.4 11.8A8.5 8.5 0 0 1 6.2 18.4" /></svg>
        <h1>Agent Relay</h1>
      </a>
      <div class="status ${store.live && !relayPaused ? 'on' : 'off'}" role="status">
        <i class="dot"></i><span>${!store.live ? 'Reconnecting' : relayPaused ? 'Paused' : 'Live'}</span>
        <span class="sep">·</span><span class="num">up ${Fmt.span(nowS() - snap.gateway.started_at)}</span>
      </div>
      ${offered.size > 1 ? html`<${Seg} label="Agent" value=${pf} onChange=${setPf} options=${[['', 'All'], ...[...offered].map((p) => [p, SHORT[p] || p])]} />` : null}
      <span class="grow"></span>
      ${snap.v2 ? html`<button class="btn ${relayPaused ? 'btn-primary' : ''}" type="button" disabled=${relayBusy} onClick=${toggleRelay}>${relayPaused ? Icon.play() : Icon.pause()}${relayPaused ? 'Resume relay' : 'Pause relay'}</button>` : null}
      <a class="btn btn-quiet" href="/present">Present</a>
      <button class="btn ${page === 'settings' ? 'on' : ''}" type="button" onClick=${() => go(page === 'settings' ? null : { page: 'settings' })}>Settings</button>
      <button class="btn ${page === 'people' || page === 'person' ? 'on' : ''}" type="button" onClick=${() => go(page === 'people' ? null : { page: 'people' })}>People</button>
      <button class="btn btn-primary" type="button" onClick=${() => peopleUi.openAddPerson()}>Add person</button>
    </header>
    <main class="work">
      <${MapView} snap=${snap} view=${view} sel=${sel} related=${related} relFilter=${relFilter} pf=${pf} warmFor=${warmFor}
        onSelect=${select} onList=${(kind) => go({ list: kind })} onAdd=${() => peopleUi.openAddPerson()} pulses=${store.pulses} />
      <aside class="side" key=${sel ? sel.kind + sel.id : page ? page + (nav.id || '') : nav && nav.list ? 'list' + nav.list : 'overview'}>
        ${page === 'people' ? html`<${peopleUi.PeoplePanel} snap=${snap} onClose=${() => go(null)} onOpen=${(id) => select('person', id)} />`
          : page === 'person' ? html`<${peopleUi.PersonPanel} name=${nav.id} snap=${snap} onClose=${() => go({ page: 'people' })} onSelect=${select} />`
          : page === 'settings' ? html`<${peopleUi.SettingsPanel} snap=${snap} onClose=${() => go(null)} />`
          : sel && sel.kind === 'donor' ? html`<${DonorPanel} d=${picked} snap=${snap} view=${view} events=${events} relProps=${relProps} onClose=${() => go(null)} />`
          : sel ? html`<${ConsumerPanel} c=${picked} snap=${snap} view=${view} events=${events} relProps=${relProps} onClose=${() => go(null)} />`
          : nav && nav.list ? html`<${ListPanel} kind=${nav.list} snap=${snap} view=${view} onSelect=${select} onClose=${() => go(null)} />`
          : html`<${Overview} snap=${snap} view=${view} events=${events} onSelect=${select} extra=${snap.v2 ? peopleUi.attention(snap) : null} />`}
      </aside>
    </main>
    <${peopleUi.AddPerson} snap=${snap} />
  </div>`;
}

const wizards = initWizards({ api, store, Fmt });
const peopleUi = initPeople({ api, errText, Fmt, AGENTS, SHORT, patchSnap, Pill, Chip, Confirm, Seg, Icon });
render(html`<${App} />`, document.getElementById('root'));
refetch().then(connect);
