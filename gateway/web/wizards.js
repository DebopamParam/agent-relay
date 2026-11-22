/* Add-donor and add-consumer dialogs. Plain DOM on the <dialog> markup in index.html.
   app.js calls initWizards() once and gets { donor, consumer }, each with open() and watch(). */
export function initWizards({ api, store, Fmt, errText, AGENTS }) {
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => [...r.querySelectorAll(s)];
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const D = { get snap() { return store.snap; } };
  const apply = () => store.touch();
  const renderConsumers = apply;
  const donorById = (id) => D.snap && D.snap.donors.find((d) => d.id === id);
  const consumerById = (id) => D.snap && D.snap.consumers.find((c) => c.id === id);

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
        if (s && s.gateway.max_donors && s.donors.length >= s.gateway.max_donors) { W.show(2); showPool(W, s.donors.length, s.gateway.max_donors); return; }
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
        if (D.snap && r.data.donor && !D.snap.donors.some((d) => d.id === r.data.donor.id)) { D.snap.donors.push(r.data.donor); apply(); }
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
  const validLimits = (b) => b.hour >= 1 && b.day >= 1 && b.parallel >= 1 && b.parallel <= 1000 && b.hour <= b.day;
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
      const b = (W.edit && W.edit.budget) || { hour: 5 * M, day: 10 * M, parallel: 30 };
      $('#cw-name').value = '';
      $('#cw-hour').value = +(b.hour / M).toFixed(3); $('#cw-day').value = +(b.day / M).toFixed(3); $('#cw-par').value = b.parallel;
      $('#cw-name-err').hidden = true; $('#cw-limit-err').hidden = true;
      const own = $('#cw-own');
      own.textContent = '';
      own.append(new Option('None', ''));
      for (const d of (D.snap ? D.snap.donors : [])) own.append(new Option(d.name, d.id));
      own.value = (W.edit && W.edit.donor_id) || '';
      const pol = D.snap && D.snap.gateway.policy;
      const caps = pol ? [pol.max_effort && `${pol.max_effort} effort`, pol.max_output_tokens && `${Fmt.compact(pol.max_output_tokens)} output tokens`].filter(Boolean) : [];
      $('#cw-policy').textContent = pol ? `Cache reads count a tenth.${caps.length ? ` Every request is also capped at ${caps.join(' and ')}.` : ''}` : '';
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
          const donor_id = $('#cw-own').value || null;
          r = W.edit ? await api('POST', `/api/consumers/${encodeURIComponent(W.edit.id)}/limits`, { budget, donor_id })
            : await api('POST', '/api/consumers', { name: W.name, budget, donor_id });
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
        if (D.snap && r.data.consumer && !D.snap.consumers.some((c) => c.id === r.data.consumer.id)) { D.snap.consumers.push(r.data.consumer); apply(); }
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

  return { donor: donorWizard, consumer: consumerWizard };
}
