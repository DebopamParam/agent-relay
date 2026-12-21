/* The flow diagram and number formats for the presentation deck: window.RelayFlow, window.RelayFmt
   and window.RelayApi. present.html loads this before present.js. The dashboard itself is app.js. */
(() => {
  'use strict';

  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const SVGNS = 'http://www.w3.org/2000/svg';
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  function element(tag, cls, ...children) {
    const el = document.createElement(tag);
    el.className = cls;
    el.append(...children);
    return el;
  }
  const DASH = '—';

  /* ---------------- formats ---------------- */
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
      if (t == null) return DASH;
      const s = Date.now() / 1000 - t;
      if (s < 5) return 'just now';
      if (s < 60) return `${Math.floor(s)}s ago`;
      return `${Fmt.span(s)} ago`;
    },
    clock(t) {
      if (t == null) return DASH;
      const d = new Date(t * 1000);
      return d.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
    },
    host(url) { try { return new URL(url).host; } catch { return url || DASH; } },
  };
  window.RelayFmt = Fmt;

  /* ---------------- flow diagram ---------------- */
  const Flow = (() => {
    const RANK = { received: 0, routed: 1, dispatched: 2, streaming: 3, done: 4, failed: 4, cancelled: 4 };
    const S = { TO_G: 0, AT_G: 1, TO_D: 2, SWAP: 3, TO_O: 4, AT_O: 5, STREAM: 6, DRAIN: 7 };
    const STEP_RANK = [0, 1, 1, 2, 2, 3, 3, 4];
    const ROUTE_TEXT = { pinned: 'Pinned', new: 'New session', switched: 'Switched', rebalanced: 'Rebalanced', queued: 'Waiting for a slot' };
    const LOGIN = { codex: 'Codex login', claude: 'Claude login' };
    const PROVIDERS = [
      { id: 'codex', name: 'OpenAI', sub: 'Responses API' },
      { id: 'claude', name: 'Anthropic', sub: 'Messages API' },
    ];

    function create(root, opts = {}) {
      const o = Object.assign({ speed: 1, slots: false, onSlot: null, notes: true, maxLive: 8 }, opts);
      root.classList.add('flow');
      root.textContent = '';
      const svg = document.createElementNS(SVGNS, 'svg');
      svg.setAttribute('class', 'edges');
      svg.setAttribute('aria-hidden', 'true');
      const dotsSvg = document.createElementNS(SVGNS, 'svg');
      dotsSvg.setAttribute('class', 'dots');
      dotsSvg.setAttribute('aria-hidden', 'true');
      const layer = document.createElement('div');
      layer.className = 'layer';
      const caption = document.createElement('div');
      caption.className = 'caption';
      caption.setAttribute('aria-live', 'polite');
      caption.append(element('span', 'txt'), element('span', 'count num'));
      root.append(svg, layer, dotsSvg, caption);

      let topo = { consumers: [], donors: [], providers: PROVIDERS, gatewaySub: '' };
      const nodes = new Map();
      const edges = new Map();
      const reqs = new Map();
      const dots = new Set();
      const flash = new Map();
      let W = 0, H = 0, NW = 180, NH = 60;
      let raf = 0, explaining = null, loopTimer = 0, synN = 0;

      /* nodes */
      function nodeEl(key, kind) {
        let n = nodes.get(key);
        if (n && n.kind === kind) return n;
        if (n) { n.el.remove(); nodes.delete(key); }
        const el = document.createElement(kind === 'slot' ? 'button' : 'div');
        el.className = 'node ' + kind;
        if (kind === 'slot') el.type = 'button';
        const flash = element('div', 'n-flash');
        flash.setAttribute('aria-hidden', 'true');
        el.append(element('div', 'n-name'), element('div', 'n-sub'), flash);
        if (key.startsWith('d:')) {
          const swap = element('div', 'swap', element('span', 'k-relay', 'Relay key'), element('span', 'k-login', 'Login'));
          swap.setAttribute('aria-hidden', 'true');
          el.append(swap);
        }
        layer.append(el);
        n = { key, kind, el, x: 0, y: 0, name: '', sub: '' };
        nodes.set(key, n);
        return n;
      }
      function fill(n, name, sub, cls) {
        if (n.name !== name) { n.el.querySelector('.n-name').textContent = name; n.name = name; }
        if (n.sub !== sub) { n.el.querySelector('.n-sub').textContent = sub; n.sub = sub; }
        const base = 'node ' + n.kind + (cls ? ' ' + cls : '');
        n.base = base;
      }

      function setTopology(t) {
        topo = Object.assign({ consumers: [], donors: [], providers: PROVIDERS, gatewaySub: '' }, t);
        const keep = new Set(['g']);
        const col = (list, prefix, kind, slotName, slotSub) => {
          const keys = [];
          if (!list.length) {
            if (o.slots || slotName) {
              const k = prefix + '_slot';
              const n = nodeEl(k, o.slots ? 'slot' : kind);
              fill(n, slotName, slotSub);
              if (o.slots && !n.bound) { n.bound = true; n.el.addEventListener('click', () => o.onSlot && o.onSlot(prefix === 'c:' ? 'consumer' : 'donor')); }
              keys.push(k);
            }
            return keys;
          }
          const shown = list.length > 4 ? list.slice(0, 3) : list;
          for (const item of shown) {
            const k = prefix + item.id;
            const n = nodeEl(k, kind);
            fill(n, item.name, item.sub || '', item.state ? 'is-' + item.state : '');
            keys.push(k);
          }
          if (list.length > 4) {
            const k = prefix + '_more';
            const n = nodeEl(k, 'more');
            fill(n, `+${list.length - 3} more`, kind === 'consumer' ? 'consumers' : 'donors');
            keys.push(k);
          }
          return keys;
        };
        const cKeys = col(topo.consumers, 'c:', 'consumer', 'Add consumer', 'No consumer yet');
        const dKeys = col(topo.donors, 'd:', 'donor', 'Add donor', 'No donor yet');
        cKeys.forEach((k) => keep.add(k));
        dKeys.forEach((k) => keep.add(k));
        fill(nodeEl('g', 'gateway'), 'Gateway', topo.gatewaySub || 'Routing');
        const pKeys = topo.providers.map((p) => {
          const k = 'o:' + p.id;
          fill(nodeEl(k, 'provider'), p.name, p.sub || '');
          keep.add(k);
          return k;
        });
        // Which provider nodes each donor node links to: the agents it shares, or all of them.
        topo.links = new Map(dKeys.map((k) => {
          const d = topo.donors.find((x) => 'd:' + x.id === k);
          const offered = d && d.providers ? pKeys.filter((pk) => d.providers.includes(pk.slice(2))) : pKeys;
          return [k, offered.length ? offered : pKeys];
        }));
        for (const [k, n] of nodes) if (!keep.has(k)) { n.el.remove(); nodes.delete(k); }
        topo.cKeys = cKeys;
        topo.dKeys = dKeys;
        topo.pKeys = pKeys;
        layout();
      }

      function layout() {
        W = root.clientWidth; H = root.clientHeight;
        if (!W || !H) return;
        NW = clamp(W * 0.168, 140, 310);
        const any = nodes.values().next().value;
        NH = any ? any.el.offsetHeight || 60 : 60;
        const pad = Math.max(20, W * 0.03);
        const x0 = pad + NW / 2, x3 = W - pad - NW / 2;
        const xs = [0, 1, 2, 3].map((i) => x0 + (i * (x3 - x0)) / 3);
        const cy = H * 0.5;
        const place = (keys, x) => {
          const n = keys.length;
          const pitch = Math.min(NH + 16, (H - 24) / Math.max(1, n));
          keys.forEach((k, i) => {
            const nd = nodes.get(k);
            if (!nd) return;
            nd.x = x; nd.y = cy + (i - (n - 1) / 2) * pitch;
            nd.el.style.width = NW + 'px';
            nd.el.style.transform = `translate(${(nd.x - NW / 2).toFixed(1)}px, ${(nd.y - NH / 2).toFixed(1)}px)`;
          });
        };
        place(topo.cKeys || [], xs[0]);
        place(['g'], xs[1]);
        place(topo.dKeys || [], xs[2]);
        place(topo.pKeys || [], xs[3]);
        drawEdges();
      }

      function edgePath(a, b) {
        const x1 = a.x + NW / 2, y1 = a.y, x2 = b.x - NW / 2, y2 = b.y;
        const mx = (x1 + x2) / 2;
        return `M${x1.toFixed(1)} ${y1.toFixed(1)} C${mx.toFixed(1)} ${y1.toFixed(1)} ${mx.toFixed(1)} ${y2.toFixed(1)} ${x2.toFixed(1)} ${y2.toFixed(1)}`;
      }
      function drawEdges() {
        const want = new Map();
        const g = nodes.get('g');
        for (const k of topo.cKeys || []) want.set('cg:' + k, [nodes.get(k), g, k.endsWith('_slot')]);
        for (const k of topo.dKeys || []) {
          want.set('gd:' + k, [g, nodes.get(k), k.endsWith('_slot')]);
          for (const pk of topo.links.get(k) || []) want.set(`do:${k}>${pk}`, [nodes.get(k), nodes.get(pk), k.endsWith('_slot')]);
        }
        for (const [k, e] of edges) if (!want.has(k)) { e.path.remove(); edges.delete(k); }
        for (const [k, [a, b, ghost]] of want) {
          let e = edges.get(k);
          if (!e) {
            const p = document.createElementNS(SVGNS, 'path');
            svg.append(p);
            e = { path: p, len: 0 };
            edges.set(k, e);
          }
          e.path.setAttribute('d', edgePath(a, b));
          if (ghost) e.path.setAttribute('stroke-dasharray', '4 6'); else e.path.removeAttribute('stroke-dasharray');
          e.len = e.path.getTotalLength();
        }
      }

      const ro = new ResizeObserver(() => layout());
      ro.observe(root);

      /* geometry helpers */
      function pointOn(edgeKey, p) {
        const e = edges.get(edgeKey);
        if (!e) return null;
        const pt = e.path.getPointAtLength(clamp(p, 0, 1) * e.len);
        return pt;
      }
      const ease = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

      /* overlays */
      function overlay(cls, content, explain) {
        const el = element('div', cls + (explain ? ' explain' : ''), content);
        el.style.opacity = '0';
        layer.append(el);
        return el;
      }
      function showAt(el, x, y, anchor) {
        const tr = anchor === 'above' ? 'translate(-50%, -100%)' : anchor === 'below' ? 'translate(-50%, 0)' : 'translate(-50%, -50%)';
        el.style.transform = `translate(${x.toFixed(1)}px, ${y.toFixed(1)}px) ${tr}`;
      }
      function pop(el, holdMs, then) {
        const a = el.animate([{ opacity: 0, translate: '0 6px' }, { opacity: 1, translate: '0 0' }], { duration: 260, easing: 'cubic-bezier(0.22,1,0.36,1)', fill: 'forwards' });
        const t = setTimeout(() => {
          const b = el.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 420, easing: 'ease', fill: 'forwards' });
          b.onfinish = () => { el.remove(); then && then(); };
        }, holdMs);
        el._kill = () => { clearTimeout(t); a.cancel(); el.remove(); };
      }
      const nodeNotes = new Map();
      function noteAbove(key, parts, cls, holdMs) {
        const n = nodes.get(key);
        if (!n) return;
        const f = n.el.querySelector('.n-flash');
        if (!f) return;
        clearTimeout(n.flashT);
        f.className = 'n-flash on' + (cls.includes('fail') ? ' fail' : '');
        f.replaceChildren(...parts);
        n.el.classList.add('noting');
        n.noting = true;
        f.animate([{ opacity: 0, transform: 'translateY(5px)' }, { opacity: 1, transform: 'none' }], { duration: 280, easing: 'cubic-bezier(0.22,1,0.36,1)' });
        n.flashT = setTimeout(() => {
          const a = f.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 360, fill: 'forwards' });
          a.onfinish = () => { a.cancel(); f.className = 'n-flash'; n.noting = false; kick(); };
        }, holdMs);
        kick();
      }

      /* requests */
      function keyFor(prefix, id) {
        const keys = prefix === 'c:' ? topo.cKeys : topo.dKeys;
        if (id && nodes.has(prefix + id)) return prefix + id;
        if (keys && keys.length && !keys[0].endsWith('_more')) return keys.find((k) => !k.endsWith('_more')) || null;
        return null;
      }
      function providerKey(id) {
        const keys = topo.pKeys || [];
        return keys.includes('o:' + id) ? 'o:' + id : keys[0] || null;
      }
      function newReq(ev, extra = {}) {
        const tag = overlay('tag t-relay', 'Relay key', extra.explain);
        const pKey = providerKey(extra.provider || ev.provider || 'codex');
        const r = Object.assign({
          pKey, login: LOGIN[pKey ? pKey.slice(2) : 'codex'] || 'Login',
          id: ev.id, ev, rank: -1, prevRank: -1, done: false, failed: false, failStep: null,
          cKey: keyFor('c:', ev.consumer_id), dKey: ev.donor_id ? keyFor('d:', ev.donor_id) : null,
          step: S.TO_G, t0: performance.now(), holdUntil: 0, tag, route: ev.route, lastDot: 0, streamStart: 0, swapStarted: 0,
          explain: false, auto: false, speed: 1,
        }, extra);
        reqs.set(r.id, r);
        return r;
      }
      function event(ev) {
        if (!ev || !ev.id) return;
        let r = reqs.get(ev.id);
        if (!r) {
          if (ev.phase === 'done' || ev.phase === 'failed' || ev.phase === 'cancelled') return;
          if (reqs.size >= o.maxLive) return;
          r = newReq(ev);
          if (!r.cKey) { r.tag.remove(); reqs.delete(r.id); return; }
        }
        r.ev = Object.assign({}, r.ev, ev);
        if (ev.donor_id) r.dKey = keyFor('d:', ev.donor_id) || r.dKey;
        if (ev.route) r.route = ev.route;
        if (ev.phase === 'failed') {
          r.failed = true;
          const before = Math.max(r.rank, 0);
          r.failStep = before <= 0 ? S.AT_G : before === 1 ? S.SWAP : before === 2 ? S.AT_O : S.STREAM;
        } else if (ev.phase === 'done' || ev.phase === 'cancelled') {
          r.done = true;
        }
        r.prevRank = r.rank;
        r.rank = Math.max(r.rank, RANK[ev.phase] ?? r.rank);
        kick();
      }

      function kick() { if (!raf) raf = requestAnimationFrame(frame); }

      function travelDur(r) {
        const lag = r.rank - STEP_RANK[r.step];
        const base = 720 / (o.speed * r.speed);
        return reduced ? base * 0.4 : lag >= 2 && !r.auto ? base * 0.55 : base;
      }
      function go(r, step, now) { r.step = step; r.t0 = now; r.holdUntil = 0; }
      function ready(r, need) { return r.auto || r.rank >= need; }

      function travel(r, edgeKey, now, next) {
        const d = travelDur(r);
        const p = clamp((now - r.t0) / d, 0, 1);
        const pt = pointOn(edgeKey, 0.1 + 0.8 * ease(p));
        if (!pt) { endReq(r); return; }
        showAt(r.tag, pt.x, pt.y);
        const fade = p < 0.14 ? p / 0.14 : p > 0.84 ? Math.max(0, (1 - p) / 0.16) : 1;
        r.tag.style.opacity = String(fade);
        hot.edge.add(edgeKey + '|req');
        if (p >= 1) go(r, next, now);
      }

      function failAt(r, key, now) {
        if (r.failShown) return;
        r.failShown = true;
        const n = nodes.get(key);
        r.tag.className = 'tag t-fail' + (r.explain ? ' explain' : '');
        if (n) {
          showAt(r.tag, n.x - NW / 2 - 10, n.y);
          r.tag.style.opacity = '1';
          flash.set(key, { cls: 'hot-fail', until: now + 4200 });
          if (o.notes) noteAbove(key, [element('b', '', r.ev.status || ''), ' ', r.ev.reason || 'Request failed'], 'fail', 3800);
        }
        const tag = r.tag;
        setTimeout(() => {
          const a = tag.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 500, fill: 'forwards' });
          a.onfinish = () => tag.remove();
        }, 3800);
        r.tag = null;
        reqs.delete(r.id);
      }

      function endReq(r) {
        if (r.tag) r.tag.remove();
        reqs.delete(r.id);
        if (r.onEnd) r.onEnd();
      }

      function spawnDot(r, now) {
        const segs = [`do:${r.dKey}>${r.pKey}`, 'gd:' + r.dKey, 'cg:' + r.cKey];
        if (!segs.every((k) => edges.has(k))) return;
        const lens = segs.map((k) => edges.get(k).len);
        const total = lens.reduce((a, b) => a + b, 0);
        const c = document.createElementNS(SVGNS, 'circle');
        c.setAttribute('r', '2.6');
        c.setAttribute('cx', '-20');
        dotsSvg.append(c);
        const jitter = (Math.random() - 0.5) * 3;
        dots.add({ c, segs, lens, total, t0: now, dur: (total / (0.42 * o.speed * r.speed)), jitter, req: r });
      }
      function moveDots(now) {
        for (const d of dots) {
          const p = (now - d.t0) / d.dur;
          if (p >= 1) { d.c.remove(); dots.delete(d); continue; }
          let along = p * d.total;
          let i = 0;
          while (i < d.lens.length - 1 && along > d.lens[i]) { along -= d.lens[i]; i++; }
          const e = edges.get(d.segs[i]);
          if (!e) { d.c.remove(); dots.delete(d); continue; }
          const pt = e.path.getPointAtLength(e.len - Math.min(along, e.len));
          d.c.setAttribute('cx', pt.x.toFixed(1));
          d.c.setAttribute('cy', (pt.y + d.jitter).toFixed(1));
          hot.edge.add(d.segs[i] + '|res');
        }
      }

      const hot = { node: new Map(), edge: new Set() };
      function setHot(key, cls) { if (key && !hot.node.has(key)) hot.node.set(key, cls); }

      function step(r, now) {
        const g = 'g';
        switch (r.step) {
          case S.TO_G:
            if (r.explain && !r.cap0) { r.cap0 = true; say(0); }
            travel(r, 'cg:' + r.cKey, now, S.AT_G);
            break;
          case S.AT_G:
            setHot(g, 'hot-req');
            if (r.failed && r.failStep === S.AT_G) { failAt(r, g, now); return; }
            if (!r.holdUntil) {
              if (!ready(r, 1)) break;
              if (!r.dKey) r.dKey = keyFor('d:', r.ev.donor_id);
              if (!r.dKey) { endReq(r); return; }
              const route = r.route || 'pinned';
              const label = ROUTE_TEXT[route] || route;
              const pill = element('span', 'pill ' + route, label);
              if (r.ev.session) pill.append(' ', element('span', 'mono', String(r.ev.session).slice(0, 4)));
              const n = nodes.get(g);
              const b = overlay('badge', pill, r.explain);
              showAt(b, n.x, n.y - NH / 2 - 10, 'above');
              const prev = nodeNotes.get('gbadge');
              if (prev && prev._kill) prev._kill();
              nodeNotes.set('gbadge', b);
              b._place = () => showAt(b, n.x, n.y - NH / 2 - 10, 'above');
              pop(b, r.explain ? 2600 : 1500);
              if (r.explain) say(1);
              r.holdUntil = now + (r.explain ? 1500 : r.auto ? 520 : 380) / o.speed;
            }
            if (now >= r.holdUntil) go(r, S.TO_D, now);
            break;
          case S.TO_D:
            travel(r, 'gd:' + r.dKey, now, S.SWAP);
            break;
          case S.SWAP: {
            const n = nodes.get(r.dKey);
            setHot(r.dKey, 'hot-req');
            if (r.failed && r.failStep === S.SWAP) { failAt(r, r.dKey, now); return; }
            if (!r.swapStarted) {
              if (!ready(r, 2)) break;
              r.swapStarted = now;
              if (r.explain) say(2);
              const dur = (r.explain ? 1500 : 900) / o.speed;
              if (n && n.el.querySelector('.swap')) {
                n.el.classList.add('swapping');
                const relay = n.el.querySelector('.k-relay'), login = n.el.querySelector('.k-login');
                login.textContent = r.login;
                relay.animate([
                  { opacity: 0, transform: 'translateY(6px)' }, { opacity: 1, transform: 'none', offset: 0.2 },
                  { opacity: 1, transform: 'none', offset: 0.45 }, { opacity: 0, transform: 'translateY(8px) scale(0.92)', offset: 0.65 }, { opacity: 0 },
                ], { duration: dur, easing: 'cubic-bezier(0.22,1,0.36,1)' });
                login.animate([
                  { opacity: 0, transform: 'translateY(-8px)' }, { opacity: 0, transform: 'translateY(-8px)', offset: 0.5 },
                  { opacity: 1, transform: 'none', offset: 0.72 }, { opacity: 1, transform: 'none', offset: 0.92 }, { opacity: 0 },
                ], { duration: dur, easing: 'cubic-bezier(0.22,1,0.36,1)' });
                r.swapEl = n.el;
              }
              r.swapDur = dur;
            }
            if (now - r.swapStarted >= r.swapDur) {
              if (r.swapEl) r.swapEl.classList.remove('swapping');
              r.tag.className = 'tag t-login' + (r.explain ? ' explain' : '');
              r.tag.textContent = r.login;
              go(r, S.TO_O, now);
            }
            break;
          }
          case S.TO_O:
            travel(r, `do:${r.dKey}>${r.pKey}`, now, S.AT_O);
            break;
          case S.AT_O:
            setHot(r.pKey, 'hot-req');
            if (r.tag) r.tag.style.opacity = '0';
            if (r.failed && (r.failStep === S.AT_O || r.failStep === S.STREAM)) { failAt(r, r.pKey, now); return; }
            if (!r.holdUntil) r.holdUntil = now + (r.auto ? 420 : 120) / o.speed;
            if (now >= r.holdUntil && ready(r, 3)) { go(r, S.STREAM, now); r.streamStart = now; if (r.explain) say(3); }
            break;
          case S.STREAM: {
            setHot(r.pKey, 'hot-res');
            if (r.failed) { failAt(r, r.pKey, now); return; }
            const gapMs = reduced ? 320 : 95;
            if (now - r.lastDot > gapMs / o.speed) { spawnDot(r, now); r.lastDot = now; }
            const minStream = (r.explain ? 2800 : r.auto ? 1700 : 900) / o.speed;
            if ((r.auto || r.done) && now - r.streamStart >= minStream) go(r, S.DRAIN, now);
            break;
          }
          case S.DRAIN: {
            let left = 0;
            for (const d of dots) if (d.req === r) left++;
            if (left === 0) finish(r, now);
            break;
          }
        }
      }

      function finish(r, now) {
        if (r.cKey) flash.set(r.cKey, { cls: 'hot-res', until: now + 900 });
        if (o.notes && r.cKey) {
          if (r.explain || r.auto) {
            if (r.explain) noteAbove(r.cKey, [element('b', '', 'Answer delivered')], 'ok', 2200);
          } else {
            const e = r.ev;
            const tok = (e.input_tokens || 0) + (e.output_tokens || 0);
            const hit = e.input_tokens > 0 ? Math.round((e.cached_tokens / e.input_tokens) * 100) : null;
            const parts = [element('b', 'num', Fmt.int(tok)), ' tokens'];
            if (hit != null) parts.push(' · ', element('span', 'hit num', hit + '% cached'));
            noteAbove(r.cKey, parts, 'ok', 3400);
          }
        }
        endReq(r);
      }

      function frame(now) {
        raf = 0;
        hot.node.clear(); hot.edge.clear();
        for (const r of [...reqs.values()]) step(r, now);
        moveDots(now);
        for (const [k, f] of flash) { if (now > f.until) flash.delete(k); else setHot(k, f.cls); }
        for (const [k, n] of nodes) {
          const cls = hot.node.get(k);
          const want = (n.base || 'node ' + n.kind) + (cls ? ' ' + cls : '') + (n.el.classList.contains('swapping') ? ' swapping' : '') + (n.noting ? ' noting' : '') + (explaining && explaining.keys.has(k) ? ' in-explain' : '');
          if (n.el.className !== want) n.el.className = want;
        }
        for (const [k, e] of edges) {
          const cls = hot.edge.has(k + '|res') ? 'hot-res' : hot.edge.has(k + '|req') ? 'hot-req' : '';
          if ((e.cls || '') !== cls) { e.cls = cls; e.path.setAttribute('class', cls); }
        }
        if (reqs.size || dots.size || flash.size) raf = requestAnimationFrame(frame);
        if (o.onCount) o.onCount([...reqs.values()].filter((r) => !r.explain && !r.auto).length);
      }

      /* captions for the explainer */
      const CAPTIONS = [
        'The agent sends a request with a relay key',
        'Gateway keeps the session on the same donor',
        'Donor swaps in its own login',
        'The answer streams back',
      ];
      function say(i) {
        if (o.onCaption) o.onCaption(i);
        if (!o.captions) return;
        const txt = caption.querySelector('.txt');
        caption.querySelector('.count').textContent = `${i + 1} of ${CAPTIONS.length}`;
        caption.classList.add('on');
        txt.animate([{ opacity: 0, transform: 'translateY(6px)' }, { opacity: 1, transform: 'none' }], { duration: 320, easing: 'cubic-bezier(0.22,1,0.36,1)' });
        txt.textContent = CAPTIONS[i];
      }

      function synthetic(extra) {
        const cKey = keyFor('c:', null), dKey = keyFor('d:', null);
        if (!cKey || !dKey) return null;
        const id = 'syn_' + Math.random().toString(36).slice(2, 8);
        // Explain uses the first agent; the idle loop alternates between agents the donor shares.
        const offered = topo.links.get(dKey) || topo.pKeys || [];
        if (!extra.provider && offered.length) extra.provider = offered[extra.explain ? 0 : synN++ % offered.length].slice(2);
        const r = newReq({ id, consumer_id: null, donor_id: null, session: extra.explain ? '8c1e' : null, route: 'pinned' }, Object.assign({ auto: true, rank: 4, cKey, dKey, route: 'pinned' }, extra));
        return r;
      }

      function explain() {
        if (explaining) return explaining.promise;
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        const r = synthetic({ explain: true, speed: 0.72 });
        if (!r) return Promise.resolve();
        explaining = { promise, keys: new Set([r.cKey, 'g', r.dKey, r.pKey]) };
        root.classList.add('explaining');
        r.onEnd = () => {
          setTimeout(() => {
            caption.classList.remove('on');
            root.classList.remove('explaining');
            explaining = null;
            kick();
            if (o.onCaption) o.onCaption(-1);
            resolve();
          }, 1700);
        };
        kick();
        return promise;
      }

      function loop(every = 3600) {
        stopLoop();
        const fire = () => { const r = synthetic({ speed: 0.9 }); if (r) kick(); };
        fire();
        loopTimer = setInterval(fire, every);
      }
      function stopLoop() { if (loopTimer) clearInterval(loopTimer); loopTimer = 0; }

      return { setTopology, event, explain, loop, stopLoop, layout, get explaining() { return !!explaining; } };
    }

    return { create };
  })();
  window.RelayFlow = Flow;

  /* ---------------- api ---------------- */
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
  window.RelayApi = api;
})();
