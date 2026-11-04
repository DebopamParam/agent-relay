/* Agent Relay dashboard.
   Also exposes window.RelayFlow (the flow diagram) and window.RelayFmt (number formats) for the deck,
   which loads this file before present.js. The dashboard itself boots only on <body data-page="dashboard">. */
(() => {
  'use strict';

  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const SVGNS = 'http://www.w3.org/2000/svg';
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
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
    const RANK = { received: 0, routed: 1, dispatched: 2, streaming: 3, done: 4, failed: 4 };
    const S = { TO_G: 0, AT_G: 1, TO_D: 2, SWAP: 3, TO_O: 4, AT_O: 5, STREAM: 6, DRAIN: 7 };
    const STEP_RANK = [0, 1, 1, 2, 2, 3, 3, 4];
    const ROUTE_TEXT = { pinned: 'Pinned', new: 'New session', switched: 'Switched' };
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
      caption.innerHTML = '<span class="txt"></span><span class="count num"></span>';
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
        el.innerHTML = '<div class="n-name"></div><div class="n-sub"></div><div class="n-flash" aria-hidden="true"></div>';
        if (key.startsWith('d:')) el.insertAdjacentHTML('beforeend', '<div class="swap" aria-hidden="true"><span class="k-relay">Relay key</span><span class="k-login">Login</span></div>');
        layer.append(el);
        n = { key, kind, el, x: 0, y: 0, name: '', sub: '' };
        nodes.set(key, n);
        return n;
      }
      function fill(n, name, subHtml, cls) {
        if (n.name !== name) { n.el.querySelector('.n-name').textContent = name; n.name = name; }
        if (n.sub !== subHtml) { n.el.querySelector('.n-sub').innerHTML = subHtml; n.sub = subHtml; }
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
              fill(n, slotName, esc(slotSub));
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
            fill(n, `+${list.length - 3} more`, esc(kind === 'consumer' ? 'consumers' : 'donors'));
            keys.push(k);
          }
          return keys;
        };
        const cKeys = col(topo.consumers, 'c:', 'consumer', 'Add consumer', 'No consumer yet');
        const dKeys = col(topo.donors, 'd:', 'donor', 'Add donor', 'No donor yet');
        cKeys.forEach((k) => keep.add(k));
        dKeys.forEach((k) => keep.add(k));
        fill(nodeEl('g', 'gateway'), 'Gateway', esc(topo.gatewaySub || 'Routing'));
        const pKeys = topo.providers.map((p) => {
          const k = 'o:' + p.id;
          fill(nodeEl(k, 'provider'), p.name, esc(p.sub));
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
      function overlay(cls, html, explain) {
        const el = document.createElement('div');
        el.className = cls + (explain ? ' explain' : '');
        el.innerHTML = html;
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
      function noteAbove(key, html, cls, holdMs) {
        const n = nodes.get(key);
        if (!n) return;
        const f = n.el.querySelector('.n-flash');
        if (!f) return;
        clearTimeout(n.flashT);
        f.className = 'n-flash on' + (cls.includes('fail') ? ' fail' : '');
        f.innerHTML = html;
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
          if (ev.phase === 'done' || ev.phase === 'failed') return;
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
        } else if (ev.phase === 'done') {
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
          if (o.notes) noteAbove(key, `<b>${esc(r.ev.status || '')}</b> ${esc(r.ev.reason || 'Request failed')}`, 'fail', 3800);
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
              const key = r.ev.session ? ` <span class="mono">${esc(String(r.ev.session).slice(0, 4))}</span>` : '';
              const n = nodes.get(g);
              const b = overlay('badge', `<span class="pill ${esc(route)}">${esc(label)}${key}</span>`, r.explain);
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
            if (r.explain) noteAbove(r.cKey, '<b>Answer delivered</b>', 'ok', 2200);
          } else {
            const e = r.ev;
            const tok = (e.input_tokens || 0) + (e.output_tokens || 0);
            const hit = e.input_tokens > 0 ? Math.round((e.cached_tokens / e.input_tokens) * 100) : null;
            noteAbove(r.cKey, `<b class="num">${Fmt.int(tok)}</b> tokens${hit == null ? '' : ` · <span class="hit num">${hit}% cached</span>`}`, 'ok', 3400);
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

  if (document.body.dataset.page !== 'dashboard') return;

  /* ---------------- dashboard ---------------- */
  const D = { snap: null, inflight: new Map(), seen: new Set(), firstRender: true, es: null, retry: 0, live: false };
  const flow = Flow.create($('#flow'), {
    slots: true, captions: true,
    onSlot: (kind) => (kind === 'consumer' ? consumerWizard.open() : donorWizard.open()),
    onCount: (n) => { const t = `${n} in flight`; if (inflightEl.textContent !== t) inflightEl.textContent = t; },
  });
  const inflightEl = $('#inflight');

  const donorById = (id) => D.snap && D.snap.donors.find((d) => d.id === id);
  const consumerById = (id) => D.snap && D.snap.consumers.find((c) => c.id === id);
  const nameOf = (list, id) => { const x = list && list.find((v) => v.id === id); return x ? x.name : DASH; };
  const STATE_TEXT = { ready: 'Ready', busy: 'Serving', exhausted: 'Limit reached', paused: 'Paused', offline: 'Offline', no_login: 'Not signed in' };
  const AGENTS = { codex: 'Codex', claude: 'Claude Code' };
  const SHORT = { codex: 'Codex', claude: 'Claude' };
  const chip = (p) => `<span class="agent-chip ${esc(p)}">${esc(SHORT[p] || p)}</span>`;

  function apply(snap) {
    if (!snap) return;
    D.snap = snap;
    renderTopology();
    renderKpis();
    renderDonors();
    renderConsumers();
    renderSessions();
    renderActivity();
    tick();
    donorWizard.watch();
    consumerWizard.watch();
  }

  function renderTopology() {
    const s = D.snap;
    // Show the providers the donors share; with no donor yet, show both.
    const offered = new Set(s.donors.flatMap((d) => Object.keys(d.providers || {})));
    const ids = Object.keys(AGENTS).filter((p) => !offered.size || offered.has(p));
    const API = { codex: ['OpenAI', 'Responses API'], claude: ['Anthropic', 'Messages API'] };
    flow.setTopology({
      consumers: s.consumers.map((c) => ({ id: c.id, name: c.name, sub: c.last_seen ? `<span class="num">${Fmt.int(c.requests)}</span> requests` : 'Waiting for first request' })),
      donors: s.donors.map((d) => ({
        id: d.id, name: d.name, state: d.state, providers: Object.keys(d.providers || {}),
        sub: `<span class="dot"></span>${esc(STATE_TEXT[d.state] || d.state)} · ${Object.keys(d.providers || {}).map((p) => esc(SHORT[p] || p)).join(' + ')}`,
      })),
      providers: ids.map((p) => {
        const last = s.recent && s.recent.find((e) => e.model && e.provider === p);
        return { id: p, name: API[p][0], sub: last ? last.model : API[p][1] };
      }),
      gatewaySub: Fmt.host(s.gateway.public_url),
    });
  }

  function setKpi(id, html, sub) {
    const el = $('#' + id);
    if (el.innerHTML !== html) el.innerHTML = html;
    const s = $('#' + id + '-sub');
    if (s.textContent !== sub) s.textContent = sub;
  }
  function renderKpis() {
    const t = D.snap.totals;
    const tok = (t.input_tokens || 0) + (t.output_tokens || 0);
    setKpi('k-req', Fmt.int(t.requests), `${Fmt.int(t.failed)} failed`);
    setKpi('k-tok', Fmt.int(tok), `${Fmt.compact(t.input_tokens)} in · ${Fmt.compact(t.output_tokens)} out`);
    if (t.input_tokens > 0) setKpi('k-hit', `${((t.cached_tokens / t.input_tokens) * 100).toFixed(1)}<span class="unit">%</span>`, `${Fmt.compact(t.cached_tokens)} of ${Fmt.compact(t.input_tokens)} input tokens`);
    else setKpi('k-hit', '<span class="dash">—</span>', 'No input tokens yet');
    if (t.first_byte_ms_p50 != null) {
      const v = t.first_byte_ms_p50;
      setKpi('k-fb', v < 1000 ? `${Fmt.int(v)}<span class="unit">ms</span>` : `${(v / 1000).toFixed(2)}<span class="unit">s</span>`, 'Median time to first byte');
    } else setKpi('k-fb', '<span class="dash">—</span>', 'No completed requests yet');
  }

  // One bar per usage window: the account's own use, the relay's donated part, and the share's ceiling.
  function donationMeter(label, don, pct, resetAt) {
    const reset = resetAt ? `<span class="faint reset" data-reset="${resetAt}"></span>` : '';
    const base = don.base ?? pct ?? 0;
    const used = don.donated || 0;
    const full = used >= don.share;
    const cap = clamp(base + don.share, 0, 100);
    const tip = resetAt ? ` title="Window resets ${new Date(resetAt * 1000).toLocaleString()}"` : '';
    return `<div class="meter-row"${tip}><div class="meter-label"><span>${label}${reset}</span>
        <span class="pct"><b class="num">${Fmt.pct(used, used > 0 && used < 10 ? 1 : 0)}</b> <span class="faint">of</span> <span class="num">${Fmt.pct(don.share)}</span></span></div>
      <div class="track donation ${full ? 'full' : used >= don.share * 0.85 ? 'warn' : ''}">
        <i class="own" style="width:${clamp(base, 0, 100)}%"></i>
        <i class="given" style="left:${clamp(base, 0, 100)}%;width:${clamp(used, 0, 100 - base)}%"></i>
        <b class="ceiling" style="left:${cap}%"></b>
      </div></div>`;
  }
  function renderDonors() {
    const s = D.snap, box = $('#donors');
    $('#donors-meta').textContent = `${s.donors.length} of ${s.gateway.max_donors}`;
    box.classList.toggle('compact', s.donors.length > 1);
    if (!s.donors.length) {
      const html = `<div class="empty"><span>No donor yet</span><button class="btn btn-sm" type="button" data-open="donor">Add donor</button></div>`;
      if (box._html !== html) { box.innerHTML = html; box._html = html; }
      return;
    }
    const html = s.donors.map((d) => {
      const paused = d.state === 'paused';
      const mine = s.sessions.filter((x) => x.donor_id === d.id);
      const pinned = mine.length;
      const inTok = mine.reduce((t, x) => t + (x.input_tokens || 0), 0);
      const hit = inTok > 0 ? (mine.reduce((t, x) => t + (x.cached_tokens || 0), 0) / inTok) * 100 : null;
      return `<div class="dcard" data-id="${esc(d.id)}">
        <div class="donor-head">
          <span class="d-name">${esc(d.name)}</span>
          <span class="pill ${esc(d.state)}">${esc(STATE_TEXT[d.state] || d.state)}</span>
          <button class="btn btn-sm" type="button" data-toggle="${esc(d.id)}" data-action="${paused ? 'resume' : 'pause'}">${paused ? 'Resume' : 'Pause'}</button>
          ${D.removing === d.id
            ? `<button class="btn btn-sm btn-danger" type="button" data-remove="${esc(d.id)}">Remove?</button>`
            : `<button class="btn btn-sm btn-icon" type="button" data-remove="${esc(d.id)}" aria-label="Remove ${esc(d.name)}" title="Remove donor"><svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true"><path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg></button>`}
        </div>
        ${Object.entries(d.providers || {}).map(([p, a]) => {
          const q = a.quota;
          const note = a.state === 'ok' ? '' : `<span class="pill ${esc(a.state)}">${esc(STATE_TEXT[a.state] || a.state)}</span>`;
          return `<div class="agent-share">
            <div class="agent-head">${chip(p)}${note}<span class="faint num">${Fmt.compact(a.used_tokens)} tokens</span></div>
            <div class="windows">
              ${donationMeter('5h', a.donation['5h'], q ? q.primary_pct : null, q && q.primary_reset_at)}
              ${donationMeter('Weekly', a.donation.week, q ? q.secondary_pct : null, q && q.secondary_reset_at)}
            </div></div>`;
        }).join('')}
        <dl class="donor-foot">
          <div><dt>Requests</dt><dd class="num">${Fmt.int(d.requests)}</dd></div>
          <div><dt>Sessions</dt><dd class="num">${Fmt.int(pinned)}</dd></div>
          <div><dt>Cached</dt><dd class="num ${hit != null && hit >= 50 ? 'hit' : ''}">${hit == null ? DASH : Fmt.pct(hit)}</dd></div>
          <div><dt>Seen</dt><dd data-ago="${d.last_seen ?? ''}"></dd></div>
        </dl>
      </div>`;
    }).join('');
    if (box._html !== html) { box.innerHTML = html; box._html = html; tick(); }
  }

  const FLAG_TEXT = {
    unsigned: 'Unsigned request', unknown_device: 'Unknown device', bad_signature: 'Bad signature', stale: 'Old signature',
    replay: 'Replayed request', reused_key: 'Setup key reused', new_network: 'New network', no_session: 'No session id',
    no_system: 'No system prompt', budget_hour: 'Hourly budget reached', budget_day: 'Daily budget reached',
    budget_parallel: 'Too many at once', refused_model: 'Wrong model', refused_field: 'Unknown field',
    refused_tools: 'Hosted tool', refused_path: 'Endpoint not relayed', refused_client: 'Not the agent',
    refused_body: 'Ambiguous body', refused_encoding: 'Compressed body', refused_stream: 'Not streaming', refused_header: 'Bad header',
  };
  const flagText = (f) => FLAG_TEXT[f.kind] || f.kind.replace(/_/g, ' ');
  function budgetMeter(label, used, limit) {
    const pct = limit ? (used / limit) * 100 : 0;
    return `<div class="meter-row"><div class="meter-label"><span>${label}</span>
        <span class="pct"><b class="num">${Fmt.compact(used)}</b> <span class="faint">of</span> <span class="num">${Fmt.compact(limit)}</span></span></div>
      <div class="track ${pct >= 100 ? 'full' : pct >= 85 ? 'warn' : ''}"><i style="width:${clamp(pct, 0, 100)}%"></i></div></div>`;
  }
  const ICON = {
    limits: '<path d="M3 4.5h6M12 4.5h1M3 11.5h1M7 11.5h6" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/><circle cx="10.5" cy="4.5" r="1.5" stroke="currentColor" stroke-width="1.4"/><circle cx="5.5" cy="11.5" r="1.5" stroke="currentColor" stroke-width="1.4"/>',
    key: '<circle cx="5.5" cy="10.5" r="2.5" stroke="currentColor" stroke-width="1.4"/><path d="M7.3 8.7 13 3M11 5l1.5 1.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>',
    trash: '<path d="M3 4.5h10M6.5 4.5V3h3v1.5M4.5 4.5l.6 8.5h5.8l.6-8.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>',
  };
  const iconBtn = (attr, id, icon, label) => `<button class="btn btn-sm btn-icon" type="button" ${attr}="${esc(id)}" aria-label="${esc(label)}" title="${esc(label)}"><svg viewBox="0 0 16 16" width="14" height="14" fill="none" aria-hidden="true">${ICON[icon]}</svg></button>`;
  function renderConsumers() {
    const s = D.snap, box = $('#consumers');
    $('#consumers-meta').textContent = s.consumers.length ? `${s.consumers.length}` : '';
    if (!s.consumers.length) {
      const html = `<div class="empty"><span>No consumer yet</span><button class="btn btn-sm" type="button" data-open="consumer">Add consumer</button></div>`;
      if (box._html !== html) { box.innerHTML = html; box._html = html; }
      return;
    }
    const html = s.consumers.map((c) => {
      const b = c.budget || {}, u = c.used || {};
      const pill = c.device ? '<span class="pill enrolled">Enrolled</span>' : '<span class="pill waiting">Awaiting setup</span>';
      const flags = c.flag_count ? `<span class="pill flagged" title="${esc((c.flags || []).map((f) => `${flagText(f)}${f.n > 1 ? ` ×${f.n}` : ''}`).join('\n'))}">${Fmt.int(c.flag_count)} flag${c.flag_count === 1 ? '' : 's'}</span>` : '';
      const confirm = (what) => D.cconfirm && D.cconfirm.id === c.id && D.cconfirm.what === what;
      const last = c.flags && c.flags[0];
      return `<div class="ccard" data-id="${esc(c.id)}">
        <div class="donor-head">
          <span class="d-name">${esc(c.name)}</span>${pill}${flags}
          <span class="acts">
            ${iconBtn('data-climits', c.id, 'limits', `Limits for ${c.name}`)}
            ${confirm('reset') ? `<button class="btn btn-sm btn-danger" type="button" data-creset="${esc(c.id)}">New key?</button>` : iconBtn('data-creset', c.id, 'key', 'Revoke the device and issue a new setup key')}
            ${confirm('remove') ? `<button class="btn btn-sm btn-danger" type="button" data-cremove="${esc(c.id)}">Remove?</button>` : iconBtn('data-cremove', c.id, 'trash', `Remove ${c.name}`)}
          </span>
        </div>
        <div class="windows">${budgetMeter('Hour', u.hour || 0, b.hour)}${budgetMeter('Day', u.day || 0, b.day)}</div>
        <div class="c-foot"><span class="num">${Fmt.int(c.active || 0)} of ${Fmt.int(b.parallel || 0)} at once</span>
          ${last ? `<span class="sep">·</span><span class="flag" title="${esc(last.detail || '')}">${esc(flagText(last))}${last.n > 1 ? ` <span class="n">×${Fmt.int(last.n)}</span>` : ''} <span class="faint" data-ago="${last.at}"></span></span>` : `<span class="sep">·</span><span>seen <span data-ago="${c.last_seen ?? ''}"></span></span>`}
        </div>
      </div>`;
    }).join('');
    if (box._html !== html) { box.innerHTML = html; box._html = html; tick(); }
  }

  function fitRows(box, rowH, headH) {
    const h = box.clientHeight;
    return Math.max(1, Math.floor((h - headH) / rowH));
  }
  const remPx = () => parseFloat(getComputedStyle(document.documentElement).fontSize);

  function renderSessions() {
    const s = D.snap, box = $('#sessions');
    $('#sessions-meta').textContent = s.sessions.length ? `${s.sessions.length}` : '';
    if (!s.sessions.length) {
      box.innerHTML = `<div class="empty"><span>${s.consumers.length ? 'Sessions appear after the first request' : 'Add a consumer to start a session'}</span></div>`;
      box._html = '';
      return;
    }
    const liveSessions = new Set([...D.inflight.values()].map((e) => e.session));
    const n = fitRows(box, 2.57 * remPx(), 2 * remPx());
    const rows = s.sessions.slice(0, n).map((x) => {
      const hit = x.input_tokens > 0 ? (x.cached_tokens / x.input_tokens) * 100 : null;
      return `<tr class="${liveSessions.has(x.key) ? 'live' : ''}">
        <td class="mono">${esc(String(x.key).slice(0, 8))}</td>
        <td>${chip(x.provider)}${esc(nameOf(s.consumers, x.consumer_id))}<span class="arrow">→</span>${esc(nameOf(s.donors, x.donor_id))}</td>
        <td class="r">${Fmt.int(x.turns)}</td>
        <td class="r ${hit != null && hit >= 50 ? 'hit' : ''}">${hit == null ? DASH : Fmt.pct(hit)}</td></tr>`;
    }).join('');
    const html = `<table class="rows"><colgroup><col style="width:20%"><col><col style="width:11%"><col style="width:14%"></colgroup>
      <thead><tr><th>Session</th><th>Consumer → donor</th><th class="r">Turns</th><th class="r">Cached</th></tr></thead><tbody>${rows}</tbody></table>`;
    if (box._html !== html) { box.innerHTML = html; box._html = html; }
  }

  function renderActivity() {
    const s = D.snap, box = $('#activity');
    $('#activity-meta').textContent = s.recent.length ? `Last ${s.recent.length}` : '';
    if (!s.recent.length) {
      box.innerHTML = `<div class="empty"><span>No requests yet</span></div>`;
      box._html = '';
      return;
    }
    const n = fitRows(box, 2.57 * remPx(), 2 * remPx());
    const rows = s.recent.slice(0, n).map((e) => {
      const fresh = !D.firstRender && !D.seen.has(e.id);
      const failed = e.phase === 'failed';
      const tok = failed ? null : (e.input_tokens || 0) + (e.output_tokens || 0);
      const hit = !failed && e.input_tokens > 0 ? (e.cached_tokens / e.input_tokens) * 100 : null;
      const badge = failed
        ? `<span class="pill failed" title="${esc(e.reason || '')}">${esc(e.status || 'Failed')}</span>`
        : `<span class="pill ${esc(e.route || '')}">${esc({ pinned: 'Pinned', new: 'New', switched: 'Switched' }[e.route] || DASH)}</span>`;
      return `<tr class="${fresh ? 'fresh' : ''}">
        <td class="dim num">${Fmt.clock(e.at)}</td>
        <td>${chip(e.provider)}${esc(nameOf(s.consumers, e.consumer_id))}</td>
        <td>${badge}</td>
        <td class="r">${tok == null ? `<span class="faint">${DASH}</span>` : Fmt.int(tok)}</td>
        <td class="r ${hit != null && hit >= 50 ? 'hit' : ''}">${hit == null ? `<span class="faint">${DASH}</span>` : Fmt.pct(hit)}</td>
        <td class="r">${Fmt.ms(e.ms)}</td></tr>`;
    }).join('');
    for (const e of s.recent) D.seen.add(e.id);
    D.firstRender = false;
    const html = `<table class="rows"><colgroup><col style="width:17%"><col><col style="width:17%"><col style="width:15%"><col style="width:13%"><col style="width:13%"></colgroup>
      <thead><tr><th>Time</th><th>Consumer</th><th>Route</th><th class="r">Tokens</th><th class="r">Cached</th><th class="r">Latency</th></tr></thead><tbody>${rows}</tbody></table>`;
    if (box._html !== html) { box.innerHTML = html; box._html = html; }
  }

  /* live indicator and ages */
  function setLive(on) {
    D.live = on;
    const el = $('#live');
    el.classList.toggle('on', on);
    el.classList.toggle('off', !on);
    el.querySelector('.state').textContent = on ? 'Live' : 'Reconnecting';
  }
  function tick() {
    if (!D.snap) return;
    $('#gw-host').textContent = Fmt.host(D.snap.gateway.public_url);
    $('#gw-up').textContent = 'up ' + Fmt.span(Date.now() / 1000 - D.snap.gateway.started_at);
    for (const el of $$('[data-ago]')) { const v = el.dataset.ago; const t = v === '' ? null : Number(v); const txt = t == null ? 'never' : Fmt.ago(t); if (el.textContent !== txt) el.textContent = txt; }
    for (const el of $$('[data-reset]')) { const t = Number(el.dataset.reset); const txt = `resets in ${Fmt.span(t - Date.now() / 1000)}`; if (el.textContent !== txt) el.textContent = txt; }
  }
  setInterval(tick, 1000);

  /* events */
  function onRequest(ev) {
    if (ev.phase === 'done' || ev.phase === 'failed') {
      D.inflight.delete(ev.id);
      if (D.snap && !D.snap.recent.some((r) => r.id === ev.id)) {
        D.snap.recent = [ev, ...D.snap.recent].slice(0, 30);
        renderActivity();
      }
    } else {
      D.inflight.set(ev.id, ev);
    }
    flow.event(ev);
    if (D.snap) renderSessions();
  }

  function connect() {
    if (D.es) D.es.close();
    const es = new EventSource('/api/events');
    D.es = es;
    es.addEventListener('hello', (e) => { D.retry = 0; D.heard = Date.now(); setLive(true); apply(JSON.parse(e.data)); });
    es.addEventListener('state', (e) => { D.heard = Date.now(); setLive(true); apply(JSON.parse(e.data)); });
    es.addEventListener('request', (e) => { D.heard = Date.now(); setLive(true); onRequest(JSON.parse(e.data)); });
    es.onopen = () => setLive(true);
    es.onerror = () => {
      setLive(false);
      if (es.readyState === EventSource.CLOSED) { es.close(); recover(); }
    };
  }
  async function recover() {
    const wait = Math.min(10000, 1000 * Math.pow(2, D.retry++));
    setTimeout(async () => {
      try {
        const r = await api('GET', '/api/state');
        if (r.ok) apply(r.data);
      } catch (err) { if (err.message === 'login') return; }
      connect();
    }, wait);
  }

  /* pause / resume, remove, empty-state actions */
  document.addEventListener('click', async (e) => {
    const rm = e.target.closest('[data-remove]');
    if (rm) {
      const id = rm.dataset.remove;
      if (D.removing !== id) {
        // First click asks; a second click within a few seconds removes the donor and revokes its key.
        D.removing = id;
        clearTimeout(D.removingTimer);
        D.removingTimer = setTimeout(() => { D.removing = null; renderDonors(); }, 4000);
        renderDonors();
        return;
      }
      clearTimeout(D.removingTimer);
      D.removing = null;
      rm.disabled = true;
      const r = await api('DELETE', `/api/donors/${encodeURIComponent(id)}`);
      if ((r.ok || r.status === 404) && D.snap) {
        D.snap.donors = D.snap.donors.filter((d) => d.id !== id);
        D.snap.sessions = D.snap.sessions.filter((x) => x.donor_id !== id);
        apply(D.snap);
      } else renderDonors();
      return;
    }
    const t = e.target.closest('[data-toggle]');
    if (t) {
      t.disabled = true;
      const r = await api('POST', `/api/donors/${encodeURIComponent(t.dataset.toggle)}/${t.dataset.action}`, {});
      if (r.ok && r.data && r.data.donor && D.snap) {
        D.snap.donors = D.snap.donors.map((d) => (d.id === r.data.donor.id ? r.data.donor : d));
        renderDonors(); renderTopology();
      } else t.disabled = false;
      return;
    }
    const lim = e.target.closest('[data-climits]');
    if (lim) { consumerWizard.open({ edit: consumerById(lim.dataset.climits) }); return; }
    const cr = e.target.closest('[data-creset],[data-cremove]');
    if (cr) {
      const what = cr.dataset.creset ? 'reset' : 'remove', id = cr.dataset.creset || cr.dataset.cremove;
      if (!D.cconfirm || D.cconfirm.id !== id || D.cconfirm.what !== what) {
        // First click asks; a second click within a few seconds acts.
        D.cconfirm = { id, what };
        clearTimeout(D.cconfirmTimer);
        D.cconfirmTimer = setTimeout(() => { D.cconfirm = null; renderConsumers(); }, 4000);
        renderConsumers();
        return;
      }
      clearTimeout(D.cconfirmTimer);
      D.cconfirm = null;
      cr.disabled = true;
      if (what === 'remove') {
        const r = await api('DELETE', `/api/consumers/${encodeURIComponent(id)}`);
        if ((r.ok || r.status === 404) && D.snap) {
          D.snap.consumers = D.snap.consumers.filter((c) => c.id !== id);
          D.snap.sessions = D.snap.sessions.filter((x) => x.consumer_id !== id);
          apply(D.snap);
        } else renderConsumers();
        return;
      }
      const r = await api('POST', `/api/consumers/${encodeURIComponent(id)}/reset`, {});
      if (r.ok && r.data) {
        if (D.snap) { D.snap.consumers = D.snap.consumers.map((c) => (c.id === id ? r.data.consumer : c)); renderConsumers(); }
        consumerWizard.open({ issued: r.data });
      } else renderConsumers();
      return;
    }
    const o = e.target.closest('[data-open]');
    if (o) (o.dataset.open === 'donor' ? donorWizard : consumerWizard).open();
  });
  $('#explain').addEventListener('click', async (e) => {
    const b = e.currentTarget;
    b.disabled = true;
    await flow.explain();
    b.disabled = false;
  });

  /* ---------------- wizards ---------------- */
  function copyButton(text, label = 'Copy') {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'btn btn-sm copy';
    b.textContent = label;
    b.addEventListener('click', async () => {
      try { await navigator.clipboard.writeText(text); } catch {
        const ta = document.createElement('textarea'); ta.value = text; document.body.append(ta); ta.select();
        try { document.execCommand('copy'); } catch { /* ignore */ }
        ta.remove();
      }
      b.textContent = 'Copied'; b.classList.add('done');
      setTimeout(() => { b.textContent = label; b.classList.remove('done'); }, 1600);
    });
    return b;
  }
  function commandList(commands, token, tokenLabel) {
    const frag = document.createDocumentFragment();
    const ul = document.createElement('ul');
    ul.className = 'cmds';
    for (const c of commands || []) {
      const li = document.createElement('li');
      li.className = 'cmd';
      const code = document.createElement('code');
      code.textContent = c;
      li.append(code, copyButton(c));
      ul.append(li);
    }
    frag.append(ul);
    if (token) {
      const box = document.createElement('div');
      box.className = 'secret';
      box.innerHTML = `<div class="s-head"><b>${esc(tokenLabel)}</b><span>Shown once</span></div>`;
      const row = document.createElement('div');
      row.className = 'cmd';
      const code = document.createElement('code');
      code.textContent = token;
      row.append(code, copyButton(token));
      box.append(row);
      frag.append(box);
    }
    return frag;
  }

  function wizard(dlg, panes, cfg) {
    const W = { step: 0, busy: false, result: null };
    const btn = (a) => dlg.querySelector(`[data-act="${a}"]`);
    function show(i) {
      W.step = i;
      dlg.querySelectorAll('[data-pane]').forEach((p) => { p.hidden = Number(p.dataset.pane) !== i; });
      dlg.querySelectorAll('.steps li').forEach((li) => {
        const k = Number(li.dataset.step);
        li.classList.toggle('on', k === i);
        li.classList.toggle('done', k < i);
        if (k === i) li.setAttribute('aria-current', 'step'); else li.removeAttribute('aria-current');
      });
      cfg.render(i, W);
    }
    W.show = show;
    W.btn = btn;
    W.open = (opts) => {
      cfg.reset(W, opts || {});
      show(W.start || 0);
      dlg.showModal();
      const first = dlg.querySelector('[data-pane="0"] input');
      if (first) setTimeout(() => first.focus(), 30);
    };
    W.close = () => dlg.close();
    W.watch = () => cfg.watch && dlg.open && cfg.watch(W);
    btn('cancel').addEventListener('click', () => dlg.close());
    if (btn('back')) btn('back').addEventListener('click', () => { if (W.step > 0 && !W.busy) show(W.step - 1); });
    btn('next').addEventListener('click', () => { if (!W.busy) cfg.next(W); });
    dlg.addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target.matches('input')) { e.preventDefault(); if (!W.busy) cfg.next(W); } });
    dlg.addEventListener('close', () => cfg.closed && cfg.closed(W));
    return W;
  }

  function setBusy(W, on, label) {
    W.busy = on;
    const n = W.btn('next');
    n.disabled = on;
    if (on) n.innerHTML = `<span class="spinner"></span>${esc(label)}`;
  }

  /* add donor */
  const agentRows = $$('#donor-wizard .agent-row');
  const parseShare = (v) => Number(String(v).replace(/[^\d.]/g, ''));
  const validShare = (v) => v > 0 && v <= 100;
  const rowOn = (row) => row.querySelector('.switch').getAttribute('aria-checked') === 'true';
  const rowShare = (row) => ({ '5h': parseShare(row.querySelector('[data-w="5h"]').value), week: parseShare(row.querySelector('[data-w="week"]').value) });
  function setRow(row, on) {
    row.querySelector('.switch').setAttribute('aria-checked', String(on));
    row.classList.toggle('off', !on);
    row.querySelectorAll('input').forEach((i) => { i.disabled = !on; });
  }
  const markPreset = () => {
    const on = agentRows.filter(rowOn);
    $$('.preset').forEach((q) => q.setAttribute('aria-checked', String(on.length > 0 && on.every((row) => {
      const v = rowShare(row);
      return Number(q.dataset.h) === v['5h'] && Number(q.dataset.w) === v.week;
    }))));
  };
  const donorWizard = wizard($('#donor-wizard'), 3, {
    reset(W) {
      W.name = ''; W.shares = null; W.result = null; W.full = false;
      $('#dw-name').value = '';
      $('#dw-name-err').hidden = true; $('#dw-cap-err').hidden = true;
      for (const row of agentRows) {
        row.querySelector('[data-w="5h"]').value = 20;
        row.querySelector('[data-w="week"]').value = 10;
        setRow(row, true);
      }
      markPreset();
      $('#dw-connect').textContent = '';
      $('#dw-pool').hidden = true;
      $('#dw-status').textContent = '';
      $('#dw-status').className = 'left';
    },
    render(i, W) {
      const back = W.btn('back'), cancel = W.btn('cancel'), next = W.btn('next');
      back.hidden = i === 0 || i === 2;
      cancel.hidden = i === 2;
      next.disabled = false;
      next.textContent = i === 0 ? 'Continue' : i === 1 ? 'Create donor' : 'Done';
    },
    async next(W) {
      if (W.step === 0) {
        W.name = $('#dw-name').value.trim();
        $('#dw-name-err').hidden = !!W.name;
        if (W.name) W.show(1);
        return;
      }
      if (W.step === 1) {
        const on = agentRows.filter(rowOn);
        W.shares = Object.fromEntries(on.map((row) => [row.dataset.agent, rowShare(row)]));
        if (!on.length || !Object.values(W.shares).every((v) => validShare(v['5h']) && validShare(v.week))) { $('#dw-cap-err').hidden = false; return; }
        $('#dw-cap-err').hidden = true;
        const s = D.snap;
        if (s && s.donors.length >= s.gateway.max_donors) { W.show(2); showPool(W, s.donors.length, s.gateway.max_donors); return; }
        setBusy(W, true, 'Creating');
        let r;
        try { r = await api('POST', '/api/donors', { name: W.name, shares: W.shares }); } catch { setBusy(W, false); W.show(1); return; }
        setBusy(W, false);
        W.show(2);
        if (r.status === 409) { const max = s ? s.gateway.max_donors : 1; showPool(W, Math.max(max, s ? s.donors.length : max), max); return; }
        if (!r.ok) {
          $('#dw-connect').innerHTML = `<p class="hint err">${esc(errText(r.data, 'The gateway could not create the donor.'))}</p>`;
          W.btn('back').hidden = false;
          return;
        }
        W.result = r.data;
        const box = $('#dw-connect');
        box.textContent = '';
        const lede = document.createElement('p');
        lede.className = 'oneline';
        const names = Object.keys(W.shares).map((p) => AGENTS[p]);
        lede.innerHTML = `Run these on <b>${esc(W.name)}</b>, signed in to ${esc(names.join(' and '))}.`;
        box.append(lede, commandList(r.data.commands, r.data.token, 'Donor token'));
        const st = $('#dw-status');
        st.className = 'left';
        st.innerHTML = '<span class="dot"></span>Waiting for the device';
        if (D.snap && r.data.donor && !D.snap.donors.some((d) => d.id === r.data.donor.id)) { D.snap.donors.push(r.data.donor); apply(D.snap); }
        W.watch();
        return;
      }
      W.close();
    },
    watch(W) {
      if (!W.result || !W.result.donor || !D.snap) return;
      const d = donorById(W.result.donor.id);
      if (d && (d.last_seen != null && d.state !== 'offline')) {
        const st = $('#dw-status');
        st.className = 'left ok';
        st.innerHTML = '<span class="dot"></span>Connected';
      }
    },
  });
  function showPool(W, have, max) {
    $('#dw-connect').textContent = '';
    $('#pool-count').textContent = `${have} of ${max}`;
    $('#pool-fill').style.width = `${clamp(max ? have / max : 1, 0, 1) * 100}%`;
    $('#dw-pool').hidden = false;
    $('#donor-wizard .wz').classList.add('pooled');
    W.btn('next').hidden = true;
    setTimeout(() => $('[data-act="pool-ok"]').focus(), 30);
  }
  $('[data-act="pool-ok"]').addEventListener('click', () => donorWizard.close());
  $('#donor-wizard').addEventListener('close', () => { donorWizard.btn('next').hidden = false; $('#dw-pool').hidden = true; $('#donor-wizard .wz').classList.remove('pooled'); });
  $$('.preset').forEach((p) => p.addEventListener('click', () => {
    for (const row of agentRows.filter(rowOn)) {
      row.querySelector('[data-w="5h"]').value = p.dataset.h;
      row.querySelector('[data-w="week"]').value = p.dataset.w;
    }
    markPreset();
    $('#dw-cap-err').hidden = true;
  }));
  for (const row of agentRows) {
    row.querySelector('.switch').addEventListener('click', () => { setRow(row, !rowOn(row)); markPreset(); $('#dw-cap-err').hidden = true; });
    row.querySelectorAll('input').forEach((el) => el.addEventListener('input', markPreset));
  }

  /* add consumer, edit its limits, or issue a new setup key */
  const M = 1e6;
  const readLimits = () => ({
    hour: Math.round(parseShare($('#cw-hour').value) * M), day: Math.round(parseShare($('#cw-day').value) * M),
    parallel: Math.round(parseShare($('#cw-par').value)),
  });
  const validLimits = (b) => b.hour >= 1 && b.day >= 1 && b.parallel >= 1 && b.parallel <= 50 && b.hour <= b.day;
  function showIssued(W, data, lede) {
    W.result = data;
    const box = $('#cw-connect');
    box.textContent = '';
    const p = document.createElement('p');
    p.className = 'oneline';
    p.textContent = lede;
    box.append(p, commandList(data.commands, data.token, 'Setup key'));
    const st = $('#cw-status');
    st.className = 'left';
    st.innerHTML = '<span class="dot"></span>Waiting for the device';
  }
  const consumerWizard = wizard($('#consumer-wizard'), 3, {
    reset(W, opts) {
      W.name = ''; W.result = null; W.edit = opts.edit || null; W.issued = opts.issued || null;
      W.start = W.issued ? 2 : W.edit ? 1 : 0;
      const b = (W.edit && W.edit.budget) || { hour: 2 * M, day: 10 * M, parallel: 3 };
      $('#cw-name').value = '';
      $('#cw-hour').value = +(b.hour / M).toFixed(3); $('#cw-day').value = +(b.day / M).toFixed(3); $('#cw-par').value = b.parallel;
      $('#cw-name-err').hidden = true; $('#cw-limit-err').hidden = true;
      const pol = D.snap && D.snap.gateway.policy;
      $('#cw-policy').textContent = pol ? `Cache reads count a tenth. Every request is also capped at ${pol.max_effort} effort and ${Fmt.compact(pol.max_output_tokens)} output tokens.` : '';
      $('#cw-title').textContent = W.edit ? `Limits for ${W.edit.name}` : W.issued ? `New setup key for ${W.issued.consumer.name}` : 'Add consumer';
      $('#consumer-wizard .steps').hidden = !!(W.edit || W.issued);
      $('#cw-connect').textContent = '';
      $('#cw-status').textContent = '';
      $('#cw-status').className = 'left';
      if (W.issued) showIssued(W, W.issued, 'The old device is revoked. Run setup on the device that should use this consumer.');
    },
    render(i, W) {
      W.btn('back').hidden = i !== 1 || !!W.edit;
      W.btn('cancel').hidden = i === 2;
      W.btn('next').disabled = false;
      W.btn('next').textContent = i === 0 ? 'Continue' : i === 1 ? (W.edit ? 'Save limits' : 'Create consumer') : 'Done';
    },
    async next(W) {
      if (W.step === 0) {
        W.name = $('#cw-name').value.trim();
        $('#cw-name-err').hidden = !!W.name;
        if (W.name) W.show(1);
        return;
      }
      if (W.step === 1) {
        const budget = readLimits();
        $('#cw-limit-err').hidden = validLimits(budget);
        if (!validLimits(budget)) return;
        setBusy(W, true, W.edit ? 'Saving' : 'Creating');
        let r;
        try {
          r = W.edit ? await api('POST', `/api/consumers/${encodeURIComponent(W.edit.id)}/limits`, { budget })
            : await api('POST', '/api/consumers', { name: W.name, budget });
        } catch { setBusy(W, false); W.show(1); return; }
        setBusy(W, false);
        if (W.edit) {
          if (!r.ok) { W.show(1); $('#cw-limit-err').hidden = false; return; }
          if (D.snap) { D.snap.consumers = D.snap.consumers.map((c) => (c.id === r.data.consumer.id ? r.data.consumer : c)); renderConsumers(); }
          W.close();
          return;
        }
        W.show(2);
        if (!r.ok) { $('#cw-connect').innerHTML = `<p class="hint err">${esc(errText(r.data, 'The gateway could not create the consumer.'))}</p>`; return; }
        showIssued(W, r.data, 'Creates separate Codex and Claude Code profiles and binds this consumer to the device. The setup key works once.');
        if (D.snap && r.data.consumer && !D.snap.consumers.some((c) => c.id === r.data.consumer.id)) { D.snap.consumers.push(r.data.consumer); apply(D.snap); }
        return;
      }
      W.close();
    },
    watch(W) {
      if (!W.result || !W.result.consumer) return;
      const c = consumerById(W.result.consumer.id);
      if (c && c.device) { const st = $('#cw-status'); st.className = 'left ok'; st.innerHTML = '<span class="dot"></span>Device enrolled'; }
    },
  });

  function showTab(name) {
    for (const t of $$('.tab')) t.setAttribute('aria-selected', String(t.dataset.tab === name));
    $('#consumers').hidden = name !== 'consumers';
    $('#sessions').hidden = name !== 'sessions';
    try { localStorage.setItem('relay-tab', name); } catch { /* ignore */ }
    if (D.snap && name === 'sessions') { $('#sessions')._html = ''; renderSessions(); }
  }
  for (const t of $$('.tab')) t.addEventListener('click', () => showTab(t.dataset.tab));
  try { if (localStorage.getItem('relay-tab') === 'sessions') showTab('sessions'); } catch { /* ignore */ }

  $('#add-donor').addEventListener('click', () => donorWizard.open());
  $('#add-consumer').addEventListener('click', () => consumerWizard.open());
  let resizeT = 0;
  addEventListener('resize', () => { clearTimeout(resizeT); resizeT = setTimeout(() => { if (D.snap) { $('#sessions')._html = ''; $('#activity')._html = ''; renderSessions(); renderActivity(); } }, 120); });

  // The gateway pushes state at least every 5 s. Some proxies (Cloudflare quick tunnels) hold the
  // stream back, so when it goes quiet, fetch the state instead.
  setInterval(async () => {
    if (document.hidden || Date.now() - (D.heard || 0) < 8000) return;
    try {
      const r = await api('GET', '/api/state');
      if (r.ok) apply(r.data);
    } catch (err) { /* login redirect or network; the next tick retries */ }
  }, 4000);

  /* boot */
  (async () => {
    try {
      const r = await api('GET', '/api/state');
      if (r.ok) apply(r.data);
    } catch (err) { if (err.message === 'login') return; }
    connect();
  })();
})();
