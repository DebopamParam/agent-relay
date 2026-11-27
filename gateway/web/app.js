/* Agent Relay dashboard.
   A map (consumers, gateway, donors) and an inspector. Choosing a consumer or a donor dims everything
   it has no relation with. Live traffic is drawn per device, never per request, and the page redraws
   at most a few times a second, so heavy traffic costs the same to draw as light traffic. */
import { html, render, useState, useEffect, useLayoutEffect, useRef, useMemo, useReducer } from './preact.js';
import { initWizards } from './wizards.js';
import { Email, initPeople } from './people.js';

const DASH = '—';
const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
const nowS = () => Date.now() / 1000;

const Fmt = {
  int(n) { return n == null || !isFinite(n) ? DASH : Math.round(n).toLocaleString('en-US'); },
  compact(n) {
    if (n == null || !isFinite(n)) return DASH;
    const a = Math.abs(n);
    if (a < 1000) return String(Math.round(n));
    if (a < 1e6) return (n / 1e3).toFixed(a < 1e4 ? 1 : 0).replace(/\.0$/, '') + 'k';
    if (a < 1e9) return (n / 1e6).toFixed(a < 1e7 ? 1 : 0).replace(/\.0$/, '') + 'M';
    return (n / 1e9).toFixed(1).replace(/\.0$/, '') + 'B';
  },
  pct(x, d = 0) { return x == null || !isFinite(x) ? DASH : x.toFixed(d) + '%'; },
  ms(ms) {
    if (ms == null || !isFinite(ms)) return DASH;
    return ms < 1000 ? Math.round(ms) + ' ms' : (ms / 1000).toFixed(ms < 10000 ? 1 : 0) + ' s';
  },
  span(sec) {
    if (sec == null || !isFinite(sec)) return DASH;
    sec = Math.max(0, Math.round(sec));
    const d = Math.floor(sec / 86400), h = Math.floor((sec % 86400) / 3600), m = Math.floor((sec % 3600) / 60);
    if (d) return `${d}d ${h}h`;
    if (h) return `${h}h ${m}m`;
    if (m) return `${m}m`;
    return `${sec}s`;
  },
  ago(t) {
    if (t == null) return 'never';
    const s = nowS() - t;
    if (s < 5) return 'just now';
    if (s < 60) return `${Math.floor(s)}s ago`;
    return `${Fmt.span(s)} ago`;
  },
  clock(t) {
    return t == null ? DASH : new Date(t * 1000).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  },
  host(url) { try { return new URL(url).host; } catch { return url || DASH; } },
};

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

const AGENTS = { codex: 'Codex', claude: 'Claude Code' };
const SHORT = { codex: 'Codex', claude: 'Claude' };
const STATE_TEXT = {
  ready: 'Ready', busy: 'Serving', exhausted: 'Share used', paused: 'Paused', offline: 'Offline', no_login: 'Not signed in',
  owner_off: 'Not shared by owner', login_rejected: 'Login rejected', unreachable: 'Provider unreachable', ceiling: 'At ceiling', ok: 'Ready', limited: 'Limit reached',
};
// How loudly a state should show: ok, live, warn, bad or off.
const TONE = {
  ready: 'ok', ok: 'ok', busy: 'live', exhausted: 'warn', ceiling: 'warn', limited: 'warn', paused: 'off', owner_off: 'off', offline: 'off',
  no_login: 'bad', login_rejected: 'bad', unreachable: 'bad',
};
const tone = (s) => TONE[s] || 'off';
// The owner shares 0% of this agent in a window: its "Share used" is their choice, not a problem.
const ownerOff = (a) => a.state === 'exhausted' && ['5h', 'week'].some((w) => a.donation && a.donation[w] && a.donation[w].owner_share === 0);
const agentState = (a) => (ownerOff(a) ? 'owner_off' : a.state);
const ROUTE_TEXT = { pinned: 'Pinned', new: 'New', switched: 'Switched', rebalanced: 'Rebalanced', queued: 'Queued' };
const FLAG_TEXT = {
  unsigned: 'Unsigned request', unknown_device: 'Unknown device', bad_signature: 'Bad signature', stale: 'Old signature',
  replay: 'Replayed request', reused_key: 'Setup key reused', new_network: 'New network', no_session: 'No session id',
  no_system: 'No system prompt', budget_hour: 'Hourly budget reached', budget_day: 'Daily budget reached',
  budget_parallel: 'Too many at once', refused_model: 'Wrong model', refused_field: 'Unknown field',
  refused_tools: 'Hosted tool', refused_path: 'Endpoint not relayed', refused_client: 'Not the agent',
  refused_body: 'Ambiguous body', refused_encoding: 'Compressed body', refused_stream: 'Not streaming', refused_header: 'Bad header',
};
const flagText = (f) => FLAG_TEXT[f.kind] || String(f.kind).replace(/_/g, ' ');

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
    if (ev.phase === 'done' || ev.phase === 'failed') {
      this.inflight.delete(ev.id);
      this.remember(ev);
      this.trim();
      if (ev.phase === 'done') { this.pulse('c:' + ev.consumer_id); if (ev.donor_id) this.pulse('d:' + donorDevice(ev.donor_id)); }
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

/* ---------------- derived view ---------------- */
// Account records keep their own details and share one node on the traffic map.
const donorDevice = (id) => id.split('~', 1)[0];
const inc = (m, k, n = 1) => m.set(k, (m.get(k) || 0) + n);
function derive(snap, inflight, recent, pf) {
  const want = (p) => !pf || p === pf;
  const cLive = new Map(), dLive = new Map(), deviceLive = new Map(), pairs = new Map();
  const pair = (c, d) => {
    const k = c + '|' + d;
    let p = pairs.get(k);
    if (!p) pairs.set(k, p = { consumer_id: c, donor_id: d, live: 0, sessions: 0, turns: 0, input: 0, cached: 0, last: 0, providers: new Set() });
    return p;
  };
  let flying = 0, waiting = 0;
  for (const e of inflight.values()) {
    if (!want(e.provider)) continue;
    flying++;
    inc(cLive, e.consumer_id);
    if (!e.donor_id) { waiting++; continue; }
    inc(dLive, e.donor_id);
    inc(deviceLive, donorDevice(e.donor_id));
    const p = pair(e.consumer_id, e.donor_id);
    p.live++; p.last = Math.max(p.last, e.at); p.providers.add(e.provider);
  }
  for (const x of snap.sessions) {
    if (!want(x.provider)) continue;
    const p = pair(x.consumer_id, x.donor_id);
    p.sessions++; p.turns += x.turns || 0; p.input += x.input_tokens || 0; p.cached += x.cached_tokens || 0;
    p.last = Math.max(p.last, x.last_at || 0); p.providers.add(x.provider);
  }
  for (const e of recent) {
    if (!e.donor_id || !want(e.provider)) continue;
    const p = pair(e.consumer_id, e.donor_id);
    p.last = Math.max(p.last, e.at); p.providers.add(e.provider);
  }
  const consumers = new Map(snap.consumers.map((c) => [c.id, c]));
  const donors = new Map(snap.donors.map((d) => [d.id, d]));
  for (const [k, p] of pairs) if (!consumers.has(p.consumer_id) || !donors.has(p.donor_id)) pairs.delete(k);
  const devices = new Map(snap.donors.filter((d) => !d.account_of).map((d) => [d.id, d]));
  for (const account of snap.donors.filter((d) => d.account_of)) {
    const base = devices.get(account.account_of);
    if (!base || !['ready', 'busy'].includes(account.state)) continue;
    devices.set(base.id, { ...base, state: deviceLive.get(base.id) ? 'busy' : 'ready',
      providers: { ...account.providers, ...base.providers } });
  }
  return { cLive, dLive, deviceLive, pairs, flying, waiting, consumers, donors, devices: [...devices.values()] };
}
// live: a request is in flight. warm: used within the cache window, so the session is still pinned.
const relState = (p, warmFor) => (p.live ? 'live' : nowS() - p.last < warmFor ? 'warm' : 'expired');

function groupEvents(list) {
  const out = [];
  for (const e of list) {
    const failed = e.phase === 'failed';
    const k = [e.consumer_id, e.donor_id, e.provider, failed ? 'f' + e.status : e.route].join('|');
    const g = out[out.length - 1];
    const tok = failed ? 0 : (e.input_tokens || 0) + (e.output_tokens || 0);
    if (g && g.k === k && g.first - e.at < 30) {
      g.n++; g.id = e.id; g.tokens += tok; g.input += e.input_tokens || 0; g.cached += e.cached_tokens || 0; g.first = e.at; g.ms = Math.max(g.ms || 0, e.ms || 0);
    } else {
      out.push({ k, id: e.id, n: 1, at: e.at, first: e.at, failed, status: e.status, reason: e.reason, route: e.route, provider: e.provider,
        consumer_id: e.consumer_id, donor_id: e.donor_id, tokens: tok, input: e.input_tokens || 0, cached: e.cached_tokens || 0, ms: e.ms });
    }
  }
  return out;
}

/* ---------------- small parts ---------------- */
const Chip = ({ p, bare }) => html`<span class="chip ${p}" title=${AGENTS[p] || p}><i></i>${bare ? null : SHORT[p] || p}</span>`;
const Pill = ({ t, children, title }) => html`<span class="pill ${t}" title=${title}>${children}</span>`;
const StatePill = ({ state }) => html`<${Pill} t=${tone(state)}><i class="dot"></i>${STATE_TEXT[state] || state}<//>`;

function Ring({ v, t = '' }) {
  const r = 7, c = 2 * Math.PI * r;
  const f = clamp(v || 0, 0, 1);
  const cls = t || (f >= 1 ? 'bad' : f >= 0.85 ? 'warn' : '');
  return html`<svg class="ring ${cls}" viewBox="0 0 18 18" aria-hidden="true">
    <circle cx="9" cy="9" r=${r} class="bg" />
    <circle cx="9" cy="9" r=${r} class="fg" stroke-dasharray="${(f * c).toFixed(2)} ${c.toFixed(2)}" transform="rotate(-90 9 9)" />
  </svg>`;
}

const Icon = {
  pause: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M5.5 3.5v9M10.5 3.5v9" /></svg>`,
  play: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M5 3.5v9l7-4.5z" /></svg>`,
  trash: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5" /></svg>`,
  key: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="5.5" cy="10.5" r="2.5" /><path d="M7.3 8.7 13 3M11 5l1.5 1.5" /></svg>`,
  limits: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 4.5h6M12 4.5h1M3 11.5h1M7 11.5h6" /><circle cx="10.5" cy="4.5" r="1.5" /><circle cx="5.5" cy="11.5" r="1.5" /></svg>`,
  close: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8M12 4l-8 8" /></svg>`,
  plus: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M8 3.5v9M3.5 8h9" /></svg>`,
  search: () => html`<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="7" cy="7" r="4" /><path d="M10 10l3 3" /></svg>`,
};

// A button that asks once: the first click arms it for a few seconds, the second acts.
function Confirm({ label, ask, icon, onConfirm }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => { if (!armed) return; const t = setTimeout(() => setArmed(false), 4000); return () => clearTimeout(t); }, [armed]);
  if (armed) return html`<button class="btn btn-sm btn-danger" type="button" onClick=${() => { setArmed(false); onConfirm(); }}>${ask}</button>`;
  return html`<button class="btn btn-sm btn-icon" type="button" aria-label=${label} title=${label} onClick=${() => setArmed(true)}>${icon}</button>`;
}

function Seg({ value, options, onChange, label }) {
  return html`<div class="seg" role="radiogroup" aria-label=${label}>
    ${options.map(([v, text, n]) => html`<button type="button" role="radio" aria-checked=${String(value === v)} onClick=${() => onChange(v)}>
      ${text}${n != null ? html`<span class="n num">${n}</span>` : null}</button>`)}
  </div>`;
}

/* ---------------- map ---------------- */
const ROW_H = 50;  // a row and the gap under it, in px
const donorShare = (d) => {
  let v = 0;
  for (const a of Object.values(d.providers || {})) {
    const w = a.donation && a.donation['5h'];
    if (w && w.share) v = Math.max(v, (w.donated || 0) / w.share);
  }
  return v;
};

function MapView({ snap, view, sel, related, relFilter, pf, onSelect, onList, warmFor }) {
  const root = useRef(null);
  const [geo, setGeo] = useState({});
  const [cap, setCap] = useState(8);
  const [size, bump] = useReducer((x) => x + 1, 0);
  const consumers = snap.consumers, donors = view.devices;
  const cGrid = consumers.length > cap, dGrid = donors.length > cap;

  useEffect(() => {
    const ro = new ResizeObserver(() => bump());
    ro.observe(root.current);
    if (document.fonts && document.fonts.ready) document.fonts.ready.then(() => bump());
    return () => ro.disconnect();
  }, []);
  const shape = `${consumers.map((c) => c.id).join()}|${donors.map((d) => d.id).join()}|${cGrid}${dGrid}`;
  useLayoutEffect(() => {
    const el = root.current, R = el.getBoundingClientRect();
    const body = el.querySelector('.col-body');
    if (body) { const n = Math.max(3, Math.floor((body.clientHeight + 6) / ROW_H)); if (n !== cap) setCap(n); }
    const g = {};
    for (const a of el.querySelectorAll('[data-anchor]')) {
      const r = a.getBoundingClientRect();
      g[a.dataset.anchor] = [Math.round(r.left - R.left), Math.round(r.top - R.top), Math.round(r.width), Math.round(r.height)];
    }
    setGeo((prev) => (JSON.stringify(prev) === JSON.stringify(g) ? prev : g));
  }, [shape, size, cap]);

  // What each device shows: on (related to the selection, or nothing selected), and how its wire is drawn.
  const look = (kind, id, liveN) => {
    if (!sel) return { on: true, wire: liveN ? 'live' : 'idle' };
    if (sel.kind === kind && (kind === 'donor' ? donorDevice(sel.id) : sel.id) === id) return { on: true, wire: liveN ? 'live' : 'warm', picked: true };
    if (sel.kind === kind) return { on: false, wire: 'idle' };
    const p = related.get(id);
    if (!p) return { on: false, wire: 'idle' };
    const st = relState(p, warmFor);
    if (relFilter !== 'all' && relFilter !== st) return { on: false, wire: 'idle' };
    return { on: true, wire: st };
  };
  const offers = (d) => !pf || (d.providers && d.providers[pf]);

  const hub = geo.hub;
  const wires = [];
  const wire = (key, a, toHub, lk, n) => {
    if (!a || !hub) return;
    const hy = hub[1] + hub[3] / 2;
    const [x1, y1, x2, y2] = toHub ? [a[0] + a[2], a[1] + a[3] / 2, hub[0], hy] : [hub[0] + hub[2], hy, a[0], a[1] + a[3] / 2];
    const mx = (x1 + x2) / 2;
    wires.push({ key, d: `M${x1} ${y1} C${mx} ${y1} ${mx} ${y2} ${x2} ${y2}`, lk, w: 1.25 + Math.min(2.25, Math.log2(1 + (n || 0)) * 0.75), back: toHub });
  };
  if (cGrid) wire('c:*', geo['c:*'], true, { on: true, wire: view.flying ? 'live' : 'idle' }, view.flying);
  else for (const c of consumers) wire('c:' + c.id, geo['c:' + c.id], true, look('consumer', c.id, view.cLive.get(c.id)), view.cLive.get(c.id));
  if (dGrid) wire('d:*', geo['d:*'], false, { on: true, wire: view.flying - view.waiting > 0 ? 'live' : 'idle' }, view.flying - view.waiting);
  else for (const d of donors) wire('d:' + d.id, geo['d:' + d.id], false, look('donor', d.id, view.deviceLive.get(d.id)), view.deviceLive.get(d.id));

  const column = (kind, list, grid, liveMap) => {
    const isC = kind === 'consumer', prefix = isC ? 'c:' : 'd:';
    const liveCount = list.filter((x) => liveMap.get(x.id)).length;
    return html`<div class="col ${isC ? 'col-c' : 'col-d'}">
      <button class="col-head" type="button" onClick=${() => onList(kind)} title="Open the full list">
        <span>${isC ? 'Consumers' : 'Donors'}</span><span class="n num">${list.length}</span>
        ${liveCount ? html`<span class="live-n num"><i class="dot"></i>${liveCount} live</span>` : null}
      </button>
      <div class="col-body ${grid ? 'is-grid' : ''}">
        ${!list.length ? html`<button class="slot" type="button" data-anchor=${prefix + '_'} onClick=${() => peopleUi.openAddPerson()}>
            ${Icon.plus()}<span>Add a person</span></button>` : null}
        ${grid ? html`<div class="cells" data-anchor=${prefix + '*'}>
          ${list.map((x) => {
            const n = liveMap.get(x.id) || 0, lk = look(kind, x.id, n);
            const st = isC ? (x.device ? (n ? 'live' : 'ok') : 'off') : (n && tone(x.state) === 'ok' ? 'live' : tone(x.state));
            return html`<button key=${x.id} type="button" class="cell t-${st} ${lk.on ? '' : 'dim'} ${lk.picked ? 'picked' : sel && lk.on ? 'linked' : ''} ${isC || offers(x) ? '' : 'dim'}"
              title="${x.name}${isC ? '' : ' · ' + (STATE_TEXT[x.state] || x.state)}${n ? ` · ${n} live` : ''}" aria-label=${x.name}
              onClick=${() => onSelect(kind, x.id)}><i></i></button>`;
          })}
        </div>` : list.map((x) => {
          const n = liveMap.get(x.id) || 0, lk = look(kind, x.id, n);
          const dim = !lk.on || (!isC && !offers(x));
          const st = isC ? (x.device ? (n ? 'live' : 'ok') : 'off') : (n && tone(x.state) === 'ok' ? 'live' : tone(x.state));
          const sub = isC ? (x.device ? (x.flag_count ? `${x.flag_count} flag${x.flag_count === 1 ? '' : 's'}` : `${Fmt.compact(x.requests)} requests`) : 'No device')
            : (STATE_TEXT[x.state] || x.state);
          return html`<button key=${x.id} type="button" class="node t-${st} ${dim ? 'dim' : ''} ${lk.picked ? 'picked' : ''}" data-anchor=${prefix + x.id}
            aria-pressed=${String(!!lk.picked)} onClick=${() => onSelect(kind, x.id)}>
            <i class="dot"></i>
            <span class="who"><b>${x.name}</b><em class=${isC && x.flag_count ? 'flagged' : ''}>${sub}</em></span>
            ${n ? html`<span class="count num" key="n">${n}</span>` : null}
            ${isC ? html`<${Ring} v=${x.budget && x.budget.hour ? (x.used && x.used.hour || 0) / x.budget.hour : 0} />`
              : html`<span class="agents">${Object.keys(x.providers || {}).map((p) => html`<i class="a ${p}" title=${AGENTS[p] || p}></i>`)}</span><${Ring} v=${donorShare(x)} />`}
          </button>`;
        })}
      </div>
    </div>`;
  };

  const queued = pf ? view.waiting : Math.max(view.waiting, snap.gateway.queued || 0);
  return html`<section class="map ${sel ? 'has-sel' : ''}" ref=${root} aria-label="Relay map">
    <svg class="wires" aria-hidden="true">
      ${wires.map((w) => html`<g key=${w.key} class="wire ${w.lk.wire} ${w.lk.on ? '' : 'dim'}" style="--w:${w.w.toFixed(2)}px">
        <path class="base" d=${w.d} />
        ${w.lk.wire === 'live' ? html`<path class="run ${w.back ? '' : 'out'}" d=${w.d} />` : null}
        ${store.pulses.get(w.key) ? html`<path key=${store.pulses.get(w.key)} class="pulse ${w.back ? 'back' : ''}" d=${w.d} pathLength="100" />` : null}
      </g>`)}
    </svg>
    ${column('consumer', consumers, cGrid, view.cLive)}
    <div class="hub-wrap">
      <button class="hub ${view.flying ? 'busy' : ''} ${sel ? '' : 'picked'}" type="button" data-anchor="hub" onClick=${() => onSelect(null)} title="Show everything">
        <span class="matrix" aria-hidden="true">${Array.from({ length: 25 }, (_, i) => html`<i style="--i:${(i * 7) % 25}"></i>`)}</span>
        <b>Gateway</b>
        <em>${Fmt.host(snap.gateway.public_url)}</em>
        <span class="hub-stats">
          <span><b class="num">${view.flying}</b> in flight</span>
          ${queued ? html`<span class="warn"><b class="num">${queued}</b> waiting</span>` : null}
        </span>
      </button>
    </div>
    ${column('donor', donors, dGrid, view.deviceLive)}
  </section>`;
}

/* ---------------- inspector ---------------- */
function Meter({ label, right, used, base = 0, cap = null, reset }) {
  const full = cap != null && used >= cap;
  const warn = cap != null && used >= cap * 0.85;
  const tip = reset ? `Window resets ${new Date(reset * 1000).toLocaleString()}` : undefined;
  return html`<div class="meter" title=${tip}>
    <div class="meter-top"><span>${label}${reset ? html`<em>resets in ${Fmt.span(reset - nowS())}</em>` : null}</span><span class="num">${right}</span></div>
    <div class="track ${full ? 'full' : warn ? 'warn' : ''}">
      ${base ? html`<i class="own" style="width:${clamp(base, 0, 100)}%"></i>` : null}
      <i class="given" style="left:${clamp(base, 0, 100)}%;width:${clamp(used, 0, 100 - clamp(base, 0, 100))}%"></i>
      ${cap != null ? html`<b class="cap" style="left:${clamp(base + cap, 0, 100)}%"></b>` : null}
    </div>
  </div>`;
}

function Activity({ events, snap, hide, limit = 40 }) {
  const groups = useMemo(() => groupEvents(events).slice(0, limit), [events, limit]);
  if (!groups.length) return html`<p class="none">No requests yet</p>`;
  const name = (list, id) => { const x = list.find((v) => v.id === id); return x ? x.name : DASH; };
  return html`<ul class="feed">
    ${groups.map((g, i) => {
      const hit = !g.failed && g.input > 0 ? (g.cached / g.input) * 100 : null;
      return html`<li key=${g.id} style="--i:${Math.min(i, 8)}">
        <time class="num">${Fmt.clock(g.at)}</time>
        <span class="path" title=${g.failed ? g.reason || '' : AGENTS[g.provider] || ''}><${Chip} p=${g.provider} bare />
          ${hide === 'consumer' ? null : html`<span>${name(snap.consumers, g.consumer_id)}</span>`}
          ${hide ? null : html`<i class="arrow">→</i>`}
          ${hide === 'donor' ? null : html`<span>${g.donor_id ? name(snap.donors, g.donor_id) : 'No donor'}</span>`}
          ${g.n > 1 ? html`<span class="times num">×${g.n}</span>` : null}
        </span>
        ${g.failed ? html`<${Pill} t="bad" title=${g.reason || ''}>${g.status || 'Failed'}<//>` : html`<${Pill} t=${g.route === 'pinned' ? 'quiet' : 'note'}>${ROUTE_TEXT[g.route] || DASH}<//>`}
        <span class="tok num">${g.failed ? '' : Fmt.compact(g.tokens)}</span>
        <span class="hit num ${hit != null && hit >= 50 ? 'good' : ''}">${hit == null ? '' : Fmt.pct(hit)}</span>
      </li>`;
    })}
  </ul>`;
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
  const account = snap.v2?.devices?.flatMap((device) => device.accounts || [])
    .find((a) => a.donor_id === d.id && d.account_of);
  const identity = account && (account.email || account.folder);
  const paused = d.paused_by === 'admin';
  const toggle = async () => {
    setBusy(true);
    try {
      const r = await api('POST', `/api/donors/${encodeURIComponent(d.id)}/${paused ? 'resume' : 'pause'}`, {});
      if (r.ok && r.data && r.data.donor) patchSnap((s) => { s.donors = s.donors.map((x) => (x.id === d.id ? { ...x, ...r.data.donor } : x)); });
    } catch { /* the next state push shows the truth */ }
    setBusy(false);
  };
  const remove = async () => {
    const r = await api('DELETE', `/api/donors/${encodeURIComponent(d.id)}`);
    if (r.ok || r.status === 404) {
      patchSnap((s) => { s.donors = s.donors.filter((x) => x.id !== d.id); s.sessions = s.sessions.filter((x) => x.donor_id !== d.id); });
      onClose();
    }
  };
  const rels = [...view.pairs.values()].filter((p) => p.donor_id === d.id);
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
        <div><dt>Requests</dt><dd class="num">${Fmt.compact(d.requests)}</dd></div>
        <div><dt>Tokens</dt><dd class="num">${Fmt.compact(d.used_tokens)}</dd></div>
        <div><dt>Seen</dt><dd>${Fmt.ago(d.last_seen)}</dd></div>
      </dl>
      ${Object.entries(d.providers || {}).map(([p, a]) => {
        const q = a.quota, h = a.donation['5h'], w = a.donation.week;
        const row = (label, don, pct, reset) => html`<${Meter} label=${label} reset=${reset} base=${don.base ?? pct ?? 0} used=${don.donated || 0} cap=${don.share}
          right=${html`<b>${Fmt.pct(don.donated || 0, don.donated > 0 && don.donated < 10 ? 1 : 0)}</b> of ${Fmt.pct(don.share)}${
            don.owner_share != null && don.owner_share < don.admin_share ? html`<span class="sub"> (owner's limit, you set ${Fmt.pct(don.admin_share)})</span>` : null}`} />`;
        return html`<section class="block share" key=${p}>
          <header><${Chip} p=${p} />${a.state === 'ok' ? null : html`<${StatePill} state=${agentState(a)} />`}<span class="sub num">${Fmt.compact(a.used_tokens)} tokens</span></header>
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
        <div><dt>Flags</dt><dd class="num ${c.flag_count ? 'warn' : ''}">${Fmt.int(c.flag_count || 0)}</dd></div>
        <div><dt>Seen</dt><dd>${Fmt.ago(c.last_seen)}</dd></div>
      </dl>
      <section class="block share">
        <header><h3>Budget</h3></header>
        <${Meter} label="This hour" used=${b.hour ? ((u.hour || 0) / b.hour) * 100 : 0} cap=${100} right=${html`<b>${Fmt.compact(u.hour || 0)}</b> of ${Fmt.compact(b.hour)}`} />
        <${Meter} label="Today" used=${b.day ? ((u.day || 0) / b.day) * 100 : 0} cap=${100} right=${html`<b>${Fmt.compact(u.day || 0)}</b> of ${Fmt.compact(b.day)}`} />
      </section>
      ${c.flags && c.flags.length ? html`<section class="block"><header><h3>Flags</h3></header><ul class="flags">
        ${c.flags.map((f) => html`<li title=${f.detail || ''}><i class="dot"></i><span>${flagText(f)}${f.n > 1 ? html` <em class="num">×${f.n}</em>` : null}</span><time>${Fmt.ago(f.at)}</time></li>`)}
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

function Overview({ snap, view, events, onSelect }) {
  const t = snap.totals;
  const tok = (t.input_tokens || 0) + (t.output_tokens || 0);
  const hit = t.input_tokens > 0 ? (t.cached_tokens / t.input_tokens) * 100 : null;
  const fb = t.first_byte_ms_p50;
  const issues = [];
  for (const d of snap.donors) {
    const agents = Object.values(d.providers || {});
    const bad = Object.entries(d.providers || {}).filter(([, a]) => a.state !== 'ok' && !ownerOff(a));
    if (['ready', 'busy'].includes(d.state) && !bad.length) continue;
    if (d.state === 'exhausted' && agents.length && agents.every((a) => a.state === 'ok' || ownerOff(a))) continue;
    const why = ['ready', 'busy'].includes(d.state) ? bad.map(([p, a]) => `${SHORT[p] || p}: ${STATE_TEXT[a.state] || a.state}`).join(' · ') : STATE_TEXT[d.state] || d.state;
    issues.push({ kind: 'donor', id: d.id, name: d.name, why, t: ['ready', 'busy'].includes(d.state) ? 'warn' : tone(d.state) });
  }
  if (snap.v2) issues.push(...peopleUi.attention(snap));
  for (const c of snap.consumers) if (c.flag_count) issues.push({ kind: 'consumer', id: c.id, name: c.name, why: `${c.flag_count} flag${c.flag_count === 1 ? '' : 's'} · ${c.flags && c.flags[0] ? flagText(c.flags[0]) : ''}`, t: 'warn' });
  issues.sort((a, b) => (a.t === 'bad' ? 0 : a.t === 'warn' ? 1 : 2) - (b.t === 'bad' ? 0 : b.t === 'warn' ? 1 : 2));
  return html`<div class="pane">
    <header class="pane-head"><div class="title"><span class="kind">Gateway</span><h2>Overview</h2></div></header>
    <div class="pane-body">
      <div class="kpis">
        <div><span>Requests</span><b class="num">${Fmt.compact(t.requests)}</b><em>${Fmt.int(t.failed)} failed</em></div>
        <div><span>Tokens relayed</span><b class="num">${Fmt.compact(tok)}</b><em>${Fmt.compact(t.input_tokens)} in · ${Fmt.compact(t.output_tokens)} out</em></div>
        <div><span>Cache hits</span><b class="num ${hit != null && hit >= 50 ? 'good' : ''}">${hit == null ? DASH : Fmt.pct(hit, 1)}</b><em>of input tokens</em></div>
        <div><span>First token</span><b class="num">${fb == null ? DASH : Fmt.ms(fb)}</b><em>median</em></div>
      </div>
      ${issues.length ? html`<section class="block"><header><h3>Needs attention</h3><span class="sub num">${issues.length}</span></header><ul class="rels">
        ${issues.slice(0, 6).map((x) => html`<li key=${x.kind + x.id}><button type="button" class="rel t-${x.t}" onClick=${() => onSelect(x.kind, x.id)}>
          <i class="dot"></i><span class="who"><b>${x.name}</b><em>${x.why}</em></span><span class="when">${x.kind === 'donor' ? 'Donor' : x.kind === 'person' ? 'Person' : 'Consumer'}</span></button></li>`)}
        ${issues.length > 6 ? html`<li class="more">and ${issues.length - 6} more</li>` : null}
      </ul></section>` : null}
      <section class="block grow"><header><h3>Activity</h3><span class="sub">Bursts are merged</span></header><${Activity} events=${events} snap=${snap} /></section>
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
  const select = (kind, id) => go(kind === 'person' ? { page: 'person', id } : kind ? { kind, id } : null);

  const snap = store.snap;
  const view = useMemo(() => (snap ? derive(snap, store.inflight, store.recent, pf) : null), [store.version, snap, pf]);
  if (!snap) return html`<div class="boot"><span class="matrix on" aria-hidden="true">${Array.from({ length: 25 }, (_, i) => html`<i style="--i:${(i * 7) % 25}"></i>`)}</span>Connecting</div>`;

  const warmFor = (snap.gateway.policy && snap.gateway.policy.cache_seconds) || 300;
  const page = nav && nav.page ? nav.page : null;
  let sel = nav && nav.kind ? nav : null;
  const picked = sel && (sel.kind === 'donor' ? view.donors.get(sel.id) : view.consumers.get(sel.id));
  if (sel && !picked) sel = null;
  const related = new Map();
  if (sel) for (const p of view.pairs.values()) {
    if (sel.kind === 'donor' && p.donor_id === sel.id) related.set(p.consumer_id, p);
    if (sel.kind === 'consumer' && p.consumer_id === sel.id) {
      const device = donorDevice(p.donor_id), prev = related.get(device);
      related.set(device, { live: p.live + (prev?.live || 0), last: Math.max(p.last, prev?.last || 0) });
    }
  }
  const events = store.recent.filter((e) => (!pf || e.provider === pf) && (!sel || (sel.kind === 'donor' ? e.donor_id === sel.id : e.consumer_id === sel.id)));
  const relProps = { filter: relFilter, setFilter: setRelFilter, onSelect: select, warmFor };
  const offered = new Set(snap.donors.flatMap((d) => Object.keys(d.providers || {})));

  return html`<div class="app">
    <header class="top">
      <a class="brand" href="/" aria-label="Agent Relay">
        <svg class="mark" viewBox="0 0 24 24" fill="none" aria-hidden="true">
          <path class="out" d="M3.6 12.2A8.5 8.5 0 0 1 17.8 5.6" /><path class="back" d="M20.4 11.8A8.5 8.5 0 0 1 6.2 18.4" /></svg>
        <h1>Agent Relay</h1>
      </a>
      <div class="status ${store.live ? 'on' : 'off'}" role="status">
        <i class="dot"></i><span>${store.live ? 'Live' : 'Reconnecting'}</span>
        <span class="sep">·</span><span class="num">up ${Fmt.span(nowS() - snap.gateway.started_at)}</span>
      </div>
      ${offered.size > 1 ? html`<${Seg} label="Agent" value=${pf} onChange=${setPf} options=${[['', 'All'], ...[...offered].map((p) => [p, SHORT[p] || p])]} />` : null}
      <span class="grow"></span>
      <a class="btn btn-quiet" href="/present">Present</a>
      <button class="btn ${page === 'settings' ? 'on' : ''}" type="button" onClick=${() => go(page === 'settings' ? null : { page: 'settings' })}>Settings</button>
      <button class="btn ${page === 'people' || page === 'person' ? 'on' : ''}" type="button" onClick=${() => go(page === 'people' ? null : { page: 'people' })}>People</button>
      <button class="btn btn-primary" type="button" onClick=${() => peopleUi.openAddPerson()}>Add person</button>
    </header>
    <main class="work">
      <${MapView} snap=${snap} view=${view} sel=${sel} related=${related} relFilter=${relFilter} pf=${pf} warmFor=${warmFor}
        onSelect=${select} onList=${(kind) => go({ list: kind })} />
      <aside class="side" key=${sel ? sel.kind + sel.id : page ? page + (nav.id || '') : nav && nav.list ? 'list' + nav.list : 'overview'}>
        ${page === 'people' ? html`<${peopleUi.PeoplePanel} snap=${snap} onClose=${() => go(null)} onOpen=${(id) => select('person', id)} />`
          : page === 'person' ? html`<${peopleUi.PersonPanel} name=${nav.id} snap=${snap} onClose=${() => go({ page: 'people' })} onSelect=${select} />`
          : page === 'settings' ? html`<${peopleUi.SettingsPanel} snap=${snap} onClose=${() => go(null)} />`
          : sel && sel.kind === 'donor' ? html`<${DonorPanel} d=${picked} snap=${snap} view=${view} events=${events} relProps=${relProps} onClose=${() => go(null)} />`
          : sel ? html`<${ConsumerPanel} c=${picked} snap=${snap} view=${view} events=${events} relProps=${relProps} onClose=${() => go(null)} />`
          : nav && nav.list ? html`<${ListPanel} kind=${nav.list} snap=${snap} view=${view} onSelect=${select} onClose=${() => go(null)} />`
          : html`<${Overview} snap=${snap} view=${view} events=${events} onSelect=${select} />`}
      </aside>
    </main>
    <${peopleUi.AddPerson} snap=${snap} />
  </div>`;
}

const wizards = initWizards({ api, store, Fmt });
const peopleUi = initPeople({ api, errText, Fmt, AGENTS, SHORT, patchSnap, Pill, Chip, Confirm, Seg, Icon });
render(html`<${App} />`, document.getElementById('root'));
refetch().then(connect);
