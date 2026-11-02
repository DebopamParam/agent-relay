/* Codex Relay deck. Arrow keys, space, page keys or a click advance; the hash keeps the slide (#3).
   Reuses window.RelayFlow from dashboard.js for the title loop and the how-it-works explainer. */
(() => {
  'use strict';
  const $ = (s, r = document) => r.querySelector(s);
  const Fmt = window.RelayFmt;
  const slides = [...document.querySelectorAll('.slide')];
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  let cur = -1;

  /* ---------- flows ---------- */
  const topo = {
    consumers: [{ id: 'cli', name: 'Codex CLI', sub: 'Relay key' }],
    donors: [{ id: 'dev', name: 'Donor device', sub: 'Codex login' }],
    gatewaySub: 'Sticky routing',
    openaiSub: 'Responses API',
  };
  const titleFlow = window.RelayFlow.create($('#title-flow'), { notes: false });
  titleFlow.setTopology(topo);
  const steps = [...document.querySelectorAll('#how-steps li')];
  const howFlow = window.RelayFlow.create($('#how-flow'), {
    notes: true,
    onCaption: (i) => steps.forEach((li, k) => li.classList.toggle('on', k === i)),
  });
  howFlow.setTopology(topo);
  let howActive = false;
  async function playHow() {
    while (howActive) {
      await howFlow.explain();
      if (!howActive) break;
      await new Promise((r) => setTimeout(r, 900));
    }
  }

  /* ---------- sticky routing illustration ---------- */
  const Sticky = (() => {
    const SVGNS = 'http://www.w3.org/2000/svg';
    const root = $('#sticky');
    const svg = document.createElementNS(SVGNS, 'svg');
    root.append(svg);
    const sessions = ['A', 'B', 'C'].map((k) => ({ k }));
    const donors = [{ k: 1 }, { k: 2 }];
    const el = (cls, html) => { const d = document.createElement('div'); d.className = cls; d.innerHTML = html; root.append(d); return d; };
    sessions.forEach((s) => { s.el = el('sn', `<div class="nm">Session ${s.k}</div><div class="sb"></div>`); });
    donors.forEach((d) => { d.el = el('dn', `<div class="nm">Donor ${d.k}</div><div class="sb"></div><div class="track"><i></i></div>`); });
    const links = new Map();
    for (const s of sessions) for (const d of donors) {
      const p = document.createElementNS(SVGNS, 'path');
      p.setAttribute('class', 'link off');
      svg.append(p);
      links.set(s.k + d.k, p);
    }
    const flags = sessions.map(() => el('flag', '<span class="pill switched">Switched</span>'));
    let st, timer = 0, raf = 0, packets = [];

    function reset() {
      st = {
        pin: { A: 1, B: 1, C: 2 }, used: { 1: 0.7, 2: 0.24 }, turns: { A: 5, B: 3, C: 4 },
        hit: { A: 94, B: 91, C: 93 }, moved: {}, full: {}, turn: 0, done: false,
      };
      flags.forEach((f) => { f.style.opacity = '0'; });
      packets.forEach((p) => p.c.remove());
      packets = [];
      render();
    }
    function layout() {
      const W = root.clientWidth, H = root.clientHeight;
      const sw = sessions[0].el.offsetWidth, sh = sessions[0].el.offsetHeight;
      const dw = donors[0].el.offsetWidth, dh = donors[0].el.offsetHeight;
      const sx = W * 0.06, dx = W * 0.94 - dw;
      const sp = Math.min(sh + 44, (H - 20) / 3);
      sessions.forEach((s, i) => { s.x = sx; s.y = H / 2 + (i - 1) * sp - sh / 2; s.el.style.transform = `translate(${s.x}px, ${s.y}px)`; s.cx = s.x + sw; s.cy = s.y + sh / 2; });
      const dp = Math.min(dh + 70, (H - 20) / 2);
      donors.forEach((d, i) => { d.x = dx; d.y = H / 2 + (i - 0.5) * dp - dh / 2; d.el.style.transform = `translate(${d.x}px, ${d.y}px)`; d.cx = d.x; d.cy = d.y + dh / 2; });
      for (const s of sessions) for (const d of donors) {
        const m = (s.cx + d.cx) / 2;
        links.get(s.k + d.k).setAttribute('d', `M${s.cx} ${s.cy} C${m} ${s.cy} ${m} ${d.cy} ${d.cx} ${d.cy}`);
      }
      sessions.forEach((s, i) => { const f = flags[i]; f.style.transform = `translate(${s.cx + 24}px, ${s.cy - 46}px)`; });
    }
    function render() {
      for (const s of sessions) {
        const hit = st.hit[s.k];
        s.el.querySelector('.sb').innerHTML = `Turn <span class="num">${st.turns[s.k]}</span> · <span class="num ${hit >= 50 ? 'hit' : ''}">${hit}% cached</span>`;
        s.el.classList.toggle('moved', !!st.moved[s.k]);
        for (const d of donors) links.get(s.k + d.k).classList.toggle('off', st.pin[s.k] !== d.k);
      }
      for (const d of donors) {
        const u = Math.min(1, st.used[d.k]);
        d.el.classList.toggle('full', !!st.full[d.k]);
        d.el.querySelector('.sb').innerHTML = st.full[d.k] ? '<span class="lim">Limit reached</span>' : `<span class="num">${Math.round(u * 100)}%</span> of donation limit`;
        d.el.querySelector('.track > i').style.width = `${(u * 100).toFixed(1)}%`;
      }
    }
    function send(s) {
      const d = st.pin[s.k];
      const path = links.get(s.k + d);
      const len = path.getTotalLength();
      const c = document.createElementNS(SVGNS, 'circle');
      c.setAttribute('r', '7');
      c.setAttribute('cx', '-9999'); c.setAttribute('cy', '-9999');
      c.setAttribute('class', 'pk');
      svg.append(c);
      packets.push({ c, path, len, t0: performance.now(), dur: 900, back: false, s, d });
      kick();
    }
    function arrive(p) {
      const { s, d } = p;
      if (!p.back) {
        st.used[d] += d === 1 ? 0.075 : 0.03;
        if (st.used[d] >= 1 && !st.full[d]) st.full[d] = true;
        st.turns[s.k] += 1;
        if (st.moved[s.k] === 'cold') { st.hit[s.k] = 0; st.moved[s.k] = 'warm'; }
        else st.hit[s.k] = Math.min(97, st.hit[s.k] + (st.hit[s.k] < 50 ? 88 : 1));
        render();
        const c = document.createElementNS(SVGNS, 'circle');
        c.setAttribute('r', '5.5');
        c.setAttribute('cx', '-9999'); c.setAttribute('cy', '-9999');
        c.setAttribute('class', 'rs');
        svg.append(c);
        packets.push({ c, path: p.path, len: p.len, t0: performance.now(), dur: 900, back: true, s, d });
      }
    }
    function kick() { if (!raf) raf = requestAnimationFrame(frame); }
    function frame(now) {
      raf = 0;
      packets = packets.filter((p) => {
        const t = Math.min(1, (now - p.t0) / p.dur);
        const e = t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2;
        const pt = p.path.getPointAtLength((p.back ? 1 - e : e) * p.len);
        p.c.setAttribute('cx', pt.x); p.c.setAttribute('cy', pt.y);
        if (t >= 1) { p.c.remove(); arrive(p); return false; }
        return true;
      });
      if (packets.length) raf = requestAnimationFrame(frame);
    }
    function turn() {
      const order = ['A', 'C', 'B'];
      const s = sessions.find((x) => x.k === order[st.turn % 3]);
      st.turn += 1;
      if (st.full[st.pin[s.k]] && st.pin[s.k] === 1) {
        st.pin[s.k] = 2;
        st.moved[s.k] = 'cold';
        flags[sessions.indexOf(s)].style.opacity = '1';
        render();
        setTimeout(() => send(s), 500);
      } else {
        send(s);
      }
      if (st.turn > 18) { stop(); setTimeout(() => { if (active) start(); }, 2200); }
    }
    let active = false;
    function start() { active = true; reset(); layout(); clearInterval(timer); timer = setInterval(turn, reduced ? 1600 : 1050); setTimeout(turn, 400); }
    function stop() { clearInterval(timer); timer = 0; }
    function leave() { active = false; stop(); }
    new ResizeObserver(() => { if (st) layout(); }).observe(root);
    reset();
    return { start, leave, layout };
  })();

  /* ---------- live KPIs ---------- */
  let liveTimer = 0;
  const set = (id, html, sub) => { $('#' + id).innerHTML = html; $('#' + id + '-sub').textContent = sub; };
  async function refreshLive() {
    const status = $('#live-status');
    try {
      const r = await fetch('/api/state', { credentials: 'same-origin' });
      if (r.status === 401) { location.href = '/login'; return; }
      if (!r.ok) throw new Error(String(r.status));
      const s = await r.json();
      const t = s.totals;
      const tok = (t.input_tokens || 0) + (t.output_tokens || 0);
      set('l-req', Fmt.int(t.requests), `${Fmt.int(t.failed)} failed`);
      set('l-tok', tok >= 1e6 ? `${(tok / 1e6).toFixed(2)}<span class="unit">M</span>` : Fmt.int(tok), `${Fmt.compact(t.input_tokens)} in · ${Fmt.compact(t.output_tokens)} out`);
      if (t.input_tokens > 0) set('l-hit', `${((t.cached_tokens / t.input_tokens) * 100).toFixed(1)}<span class="unit">%</span>`, `${Fmt.compact(t.cached_tokens)} of ${Fmt.compact(t.input_tokens)} input`);
      else set('l-hit', '<span class="dash">—</span>', 'No input tokens yet');
      if (t.first_byte_ms_p50 != null) {
        const v = t.first_byte_ms_p50;
        set('l-fb', v < 1000 ? `${Fmt.int(v)}<span class="unit">ms</span>` : `${(v / 1000).toFixed(2)}<span class="unit">s</span>`, 'Median time to first byte');
      } else set('l-fb', '<span class="dash">—</span>', 'No completed requests yet');
      const donors = s.donors.length, consumers = s.consumers.length;
      status.className = 'status';
      status.lastElementChild.textContent = `Gateway live at ${Fmt.host(s.gateway.public_url)} · ${donors} ${donors === 1 ? 'donor' : 'donors'} · ${consumers} ${consumers === 1 ? 'consumer' : 'consumers'}`;
    } catch {
      status.className = 'status off';
      status.lastElementChild.textContent = 'Gateway unreachable';
    }
  }

  /* ---------- navigation ---------- */
  function enter(i) {
    if (i === 0) titleFlow.loop(3400); else titleFlow.stopLoop();
    if (i === 1) { if (!howActive) { howActive = true; setTimeout(playHow, 500); } } else { howActive = false; steps.forEach((li) => li.classList.remove('on')); }
    if (i === 2) setTimeout(() => Sticky.start(), 450); else Sticky.leave();
    clearInterval(liveTimer);
    if (i === 3) { refreshLive(); liveTimer = setInterval(refreshLive, 4000); }
  }
  function go(i, push = true) {
    i = Math.max(0, Math.min(slides.length - 1, i));
    if (i === cur) return;
    slides.forEach((s, k) => {
      s.classList.toggle('on', k === i);
      s.classList.toggle('past', k < i);
      s.setAttribute('aria-hidden', String(k !== i));
      s.inert = k !== i;
    });
    cur = i;
    $('#count').textContent = `${i + 1} / ${slides.length}`;
    $('#progress').style.width = `${((i + 1) / slides.length) * 100}%`;
    if (push) history.replaceState(null, '', `#${i + 1}`);
    enter(i);
  }
  addEventListener('keydown', (e) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const k = e.key;
    if (['ArrowRight', 'ArrowDown', 'PageDown', ' ', 'Enter'].includes(k)) {
      if (k === 'Enter' && e.target.closest('a,button')) return;
      e.preventDefault(); go(cur + 1);
    } else if (['ArrowLeft', 'ArrowUp', 'PageUp', 'Backspace'].includes(k)) { e.preventDefault(); go(cur - 1); }
    else if (k === 'Home') go(0);
    else if (k === 'End') go(slides.length - 1);
    else if (/^[1-9]$/.test(k)) go(Number(k) - 1);
  });
  $('#deck').addEventListener('click', (e) => {
    if (e.target.closest('a,button')) return;
    go(e.clientX < innerWidth * 0.2 ? cur - 1 : cur + 1);
  });
  let tx = null;
  addEventListener('touchstart', (e) => { tx = e.touches[0].clientX; }, { passive: true });
  addEventListener('touchend', (e) => { if (tx == null) return; const dx = e.changedTouches[0].clientX - tx; if (Math.abs(dx) > 50) go(cur + (dx < 0 ? 1 : -1)); tx = null; });
  addEventListener('hashchange', () => { const n = parseInt(location.hash.slice(1), 10); if (n) go(n - 1, false); });
  const start = parseInt(location.hash.slice(1), 10);
  go(start ? start - 1 : 0, false);
})();
