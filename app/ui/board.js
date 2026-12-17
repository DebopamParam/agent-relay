/* Agent Relay: the dashboard's main view, shared by the dashboard (gateway/web) and the app's
   Pool tab (app/ui/board.js, a byte-identical copy that a test checks). The map, the overview and
   the activity feed, drawn from a snapshot shaped like /api/state. Nothing here changes anything:
   every action is a prop the caller passes, or leaves out. */
import { html, useState, useEffect, useLayoutEffect, useRef, useMemo, useReducer } from './preact.js';

export const DASH = '—';
export const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
export const nowS = () => Date.now() / 1000;

export const Fmt = {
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

export const AGENTS = { codex: 'Codex', claude: 'Claude Code', antigravity: 'Antigravity' };
export const SHORT = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };
export const STATE_TEXT = {
  ready: 'Ready', busy: 'Serving', exhausted: 'Share used', paused: 'Paused', offline: 'Offline', no_login: 'Not signed in',
  owner_off: 'Not shared by owner', duplicate: 'Already shared elsewhere', login_rejected: 'Login rejected', unreachable: 'Provider unreachable', ceiling: 'At ceiling', ok: 'Ready', limited: 'Limit reached',
};
// How loudly a state should show: ok, live, warn, bad or off.
export const TONE = {
  ready: 'ok', ok: 'ok', busy: 'live', exhausted: 'warn', ceiling: 'warn', limited: 'warn', paused: 'off', owner_off: 'off', duplicate: 'off', offline: 'off',
  no_login: 'bad', login_rejected: 'bad', unreachable: 'bad',
};
export const tone = (s) => TONE[s] || 'off';
// The owner shares 0% of this agent in a window: its "Share used" is their choice, not a problem.
export const ownerOff = (a) => a.state === 'exhausted' && ['5h', 'week'].some((w) => a.donation && a.donation[w] && a.donation[w].owner_share === 0);
export const agentState = (a) => (ownerOff(a) ? 'owner_off' : a.state);
export const ROUTE_TEXT = { pinned: 'Pinned', new: 'New', switched: 'Switched', rebalanced: 'Rebalanced', queued: 'Queued' };
export const FLAG_TEXT = {
  unsigned: 'Unsigned request', unknown_device: 'Unknown device', bad_signature: 'Bad signature', stale: 'Old signature',
  replay: 'Replayed request', reused_key: 'Setup key reused', new_network: 'New network', no_session: 'No session id',
  no_system: 'No system prompt', budget_hour: 'Hourly budget reached', budget_day: 'Daily budget reached',
  budget_parallel: 'Too many at once', refused_model: 'Wrong model', refused_field: 'Unknown field',
  refused_tools: 'Hosted tool', refused_path: 'Endpoint not relayed', refused_client: 'Not the agent',
  refused_body: 'Ambiguous body', refused_encoding: 'Compressed body', refused_stream: 'Not streaming', refused_header: 'Bad header',
};
export const flagText = (f) => FLAG_TEXT[f.kind] || String(f.kind).replace(/_/g, ' ');
// Flags need attention for a day after they were last seen; budgets only while reached (`budget_reached`).
const FLAG_RECENT_S = 86400;
export const isRecentFlag = (f) => !String(f.kind).startsWith('budget_') && nowS() - f.at < FLAG_RECENT_S;
export const flagsText = (n) => `${n} flag${n === 1 ? '' : 's'}`;

/* ---------------- derived view ---------------- */
const inc = (m, k, n = 1) => m.set(k, (m.get(k) || 0) + n);
export const donorDevice = (donors, id) => {
  const base = donors.get(id)?.account_of;
  return donors.has(base) ? base : id;
};

function modeLabel(device) {
  const modes = new Set((device.logins || [device]).flatMap(d => Object.values(d.providers || {}).map(a => !!a.hosted)));
  return modes.size > 1 ? 'Mixed' : modes.has(true) ? 'Gateway-direct (verified upstream)' : 'Local machine';
}

export function derive(snap, inflight, recent, pf) {
  const want = (p) => !pf || p === pf;
  const cLive = new Map(), dLive = new Map(), deviceLive = new Map(), pairs = new Map();
  const consumers = new Map(snap.consumers.map((c) => [c.id, c]));
  const donors = new Map(snap.donors.map((d) => [d.id, d]));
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
    inc(deviceLive, donorDevice(donors, e.donor_id));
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
  for (const [k, p] of pairs) if (!consumers.has(p.consumer_id) || !donors.has(p.donor_id)) pairs.delete(k);
  // The board keeps the account records, while the map draws traffic per device.
  // A device's card stands for all its logins: it can serve an agent when any of them can.
  const devices = new Map(snap.donors.filter((d) => donorDevice(donors, d.id) === d.id).map((d) => [d.id, { ...d, logins: [d] }]));
  for (const account of snap.donors) {
    const base = devices.get(account.account_of);
    if (!base) continue;
    const ready = ['ready', 'busy'].includes(account.state);
    const providers = { ...base.providers };
    for (const [p, a] of Object.entries(account.providers || {})) if (!providers[p] || (providers[p].state !== 'ok' && a.state === 'ok')) providers[p] = a;
    devices.set(base.id, { ...base, state: ready ? (deviceLive.get(base.id) ? 'busy' : 'ready') : base.state,
      providers, logins: [...base.logins, account] });
  }
  return { cLive, dLive, deviceLive, pairs, flying, waiting, consumers, donors, devices: [...devices.values()] };
}

export function mapRelations(view, sel) {
  const related = new Map();
  if (!sel) return related;
  for (const p of view.pairs.values()) {
    if (sel.kind === 'donor' && donorDevice(view.donors, p.donor_id) === sel.id) {
      const prev = related.get(p.consumer_id);
      related.set(p.consumer_id, prev ? { live: p.live + prev.live, last: Math.max(p.last, prev.last) } : p);
    }
    if (sel.kind === 'consumer' && p.consumer_id === sel.id) {
      const device = donorDevice(view.donors, p.donor_id), prev = related.get(device);
      related.set(device, { live: p.live + (prev?.live || 0), last: Math.max(p.last, prev?.last || 0) });
    }
  }
  return related;
}
// The consumers a device served, over all its logins: one entry per consumer.
export function devicePairs(view, id) {
  const out = new Map();
  for (const p of view.pairs.values()) {
    if (donorDevice(view.donors, p.donor_id) !== id) continue;
    const q = out.get(p.consumer_id);
    if (!q) { out.set(p.consumer_id, { ...p, donor_id: id, providers: new Set(p.providers) }); continue; }
    q.live += p.live; q.sessions += p.sessions; q.turns += p.turns; q.input += p.input; q.cached += p.cached;
    q.last = Math.max(q.last, p.last); for (const a of p.providers) q.providers.add(a);
  }
  return [...out.values()];
}
// live: a request is in flight. warm: used within the cache window, so the session is still pinned.
export const relState = (p, warmFor) => (p.live ? 'live' : nowS() - p.last < warmFor ? 'warm' : 'expired');

export function groupEvents(list) {
  const out = [];
  for (const e of list) {
    const failed = e.phase === 'failed', cancelled = e.phase === 'cancelled';
    const k = [e.consumer_id, e.donor_id, e.provider, failed ? 'f' + e.status : cancelled ? 'c' : e.route].join('|');
    const g = out[out.length - 1];
    const tok = failed ? 0 : (e.input_tokens || 0) + (e.output_tokens || 0);
    if (g && g.k === k && g.first - e.at < 30) {
      g.n++; g.id = e.id; g.tokens += tok; g.input += e.input_tokens || 0; g.cached += e.cached_tokens || 0; g.first = e.at; g.ms = Math.max(g.ms || 0, e.ms || 0);
    } else {
      out.push({ k, id: e.id, n: 1, at: e.at, first: e.at, failed, cancelled, status: e.status, reason: e.reason, route: e.route, provider: e.provider,
        consumer_id: e.consumer_id, donor_id: e.donor_id, tokens: tok, input: e.input_tokens || 0, cached: e.cached_tokens || 0, ms: e.ms });
    }
  }
  return out;
}

/* ---------------- small parts ---------------- */
export const Chip = ({ p, bare }) => html`<span class="chip ${p}" title=${AGENTS[p] || p}><i></i>${bare ? null : SHORT[p] || p}</span>`;
export const Pill = ({ t, children, title }) => html`<span class="pill ${t}" title=${title}>${children}</span>`;
export const StatePill = ({ state }) => html`<${Pill} t=${tone(state)}><i class="dot"></i>${STATE_TEXT[state] || state}<//>`;

export function Ring({ v, t = '' }) {
  const r = 7, c = 2 * Math.PI * r;
  const f = clamp(v || 0, 0, 1);
  const cls = t || (f >= 1 ? 'bad' : f >= 0.85 ? 'warn' : '');
  return html`<svg class="ring ${cls}" viewBox="0 0 18 18" aria-hidden="true">
    <circle cx="9" cy="9" r=${r} class="bg" />
    <circle cx="9" cy="9" r=${r} class="fg" stroke-dasharray="${(f * c).toFixed(2)} ${c.toFixed(2)}" transform="rotate(-90 9 9)" />
  </svg>`;
}

export const Icon = {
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
export function Confirm({ label, ask, icon, onConfirm }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => { if (!armed) return; const t = setTimeout(() => setArmed(false), 4000); return () => clearTimeout(t); }, [armed]);
  if (armed) return html`<button class="btn btn-sm btn-danger" type="button" onClick=${() => { setArmed(false); onConfirm(); }}>${ask}</button>`;
  return html`<button class="btn btn-sm btn-icon" type="button" aria-label=${label} title=${label} onClick=${() => setArmed(true)}>${icon}</button>`;
}

export function Seg({ value, options, onChange, label }) {
  return html`<div class="seg" role="radiogroup" aria-label=${label}>
    ${options.map(([v, text, n]) => html`<button type="button" role="radio" aria-checked=${String(value === v)} onClick=${() => onChange(v)}>
      ${text}${n != null ? html`<span class="n num">${n}</span>` : null}</button>`)}
  </div>`;
}

/* ---------------- map ---------------- */
export const donorShare = (d) => {
  let v = 0;
  for (const a of Object.values(d.providers || {})) {
    const w = a.donation && a.donation['5h'];
    if (w && w.share) v = Math.max(v, (w.donated || 0) / w.share);
  }
  return v;
};

// pulses: a Map of wire key to a counter that changes once per finished request (optional).
// onList and onAdd: open the full list, add a person; without them the heads and the empty slot are plain.
export function MapView({ snap, view, sel, related, relFilter, pf, onSelect, onList, onAdd, pulses, warmFor }) {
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
    if (body) {
      const style = getComputedStyle(body);
      const row = parseFloat(style.getPropertyValue('--map-row-height')) || 44;
      const gap = parseFloat(style.rowGap) || 0;
      const n = Math.max(3, Math.floor((body.clientHeight + gap) / (row + gap)));
      if (n !== cap) setCap(n);
    }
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
    if (sel.kind === kind && (kind === 'donor' ? donorDevice(view.donors, sel.id) : sel.id) === id) {
      return { on: true, wire: liveN ? 'live' : 'warm', picked: true };
    }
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
      ${html`<${onList ? 'button' : 'div'} class="col-head" type=${onList ? 'button' : undefined} onClick=${onList ? () => onList(kind) : undefined} title=${onList ? 'Open the full list' : undefined}>
        <span>${isC ? 'Consumers' : 'Donors'}</span><span class="n num">${list.length}</span>
        ${liveCount ? html`<span class="live-n num"><i class="dot"></i>${liveCount} live</span>` : null}
      <//>`}
      <div class="col-body ${grid ? 'is-grid' : ''}">
        ${!list.length ? (onAdd ? html`<button class="slot" type="button" data-anchor=${prefix + '_'} onClick=${onAdd}>
            ${Icon.plus()}<span>Add a person</span></button>` : html`<span class="slot" data-anchor=${prefix + '_'}>${isC ? 'No consumers yet' : 'Nobody is sharing'}</span>`) : null}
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
          const sub = isC ? (x.device ? (x.recent_flags ? flagsText(x.recent_flags) : `${Fmt.compact(x.requests)} requests`) : 'No device')
            : (STATE_TEXT[x.state] || x.state) + ' · ' + modeLabel(x);
          return html`<button key=${x.id} type="button" class="node t-${st} ${dim ? 'dim' : ''} ${lk.picked ? 'picked' : ''}" data-anchor=${prefix + x.id}
            aria-pressed=${String(!!lk.picked)} onClick=${() => onSelect(kind, x.id)}>
            <i class="dot"></i>
            <span class="who"><b>${x.name}</b><em class=${isC && x.recent_flags ? 'flagged' : ''}>${sub}</em></span>
            ${n ? html`<span class="count num" key="n">${n}</span>` : null}
            ${isC ? html`<${Ring} v=${x.budget && x.budget.hour ? (x.used && x.used.hour || 0) / x.budget.hour : 0} />`
              : html`<span class="agents">${Object.keys(x.providers || {}).map((p) => html`<i class="a ${p}" title=${(AGENTS[p] || p) + ' · ' + (x.providers[p].hosted ? 'Gateway-direct (verified upstream)' : 'Local machine')}></i>`)}</span><${Ring} v=${donorShare(x)} />`}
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
        ${pulses && pulses.get(w.key) ? html`<path key=${pulses.get(w.key)} class="pulse ${w.back ? 'back' : ''}" d=${w.d} pathLength="100" />` : null}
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

export function Activity({ events, snap, hide, limit = 40 }) {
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
        ${g.failed ? html`<${Pill} t="bad" title=${g.reason || ''}>${g.status || 'Failed'}<//>` : g.cancelled ? html`<${Pill} t="quiet" title=${g.reason || ''}>Cancelled<//>` : html`<${Pill} t=${g.route === 'pinned' ? 'quiet' : 'note'}>${ROUTE_TEXT[g.route] || DASH}<//>`}
        <span class="tok num">${g.failed || g.cancelled ? '' : Fmt.compact(g.tokens)}</span>
        <span class="hit num ${hit != null && hit >= 50 ? 'good' : ''}">${hit == null ? '' : Fmt.pct(hit)}</span>
      </li>`;
    })}
  </ul>`;
}

// extra: more issues for Needs attention, as { kind, id, name, why, t }.
export function Overview({ snap, view, events, onSelect, extra }) {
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
    issues.push({ kind: 'donor', id: donorDevice(view.donors, d.id), name: d.name, why, t: ['ready', 'busy'].includes(d.state) ? 'warn' : tone(d.state) });
  }
  if (extra) issues.push(...extra);
  for (const c of snap.consumers) {
    const latest = (c.flags || []).find(isRecentFlag);
    if (c.recent_flags) issues.push({ kind: 'consumer', id: c.id, name: c.name, why: `${flagsText(c.recent_flags)} · ${latest ? flagText(latest) : ''}`, t: 'warn' });
    else if (c.budget_reached) issues.push({ kind: 'consumer', id: c.id, name: c.name, why: flagText({ kind: 'budget_' + c.budget_reached }), t: 'note' });
  }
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
