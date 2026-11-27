/* The limits dialog: a device's token budget, parallel requests and own donor. Plain DOM on
   the <dialog> markup in index.html. Devices are added with invites (people.js, Add person).
   app.js calls initWizards() once and gets { limits }, with open(consumer). */
export function initWizards({ api, store, Fmt }) {
  const $ = (s, r = document) => r.querySelector(s);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const dlg = $('#limits-dialog');
  const btn = (a) => dlg.querySelector(`[data-act="${a}"]`);
  const M = 1e6;
  const num = (v) => Number(String(v).replace(/[^\d.]/g, ''));
  const readLimits = () => ({
    hour: Math.round(num($('#cw-hour').value) * M), day: Math.round(num($('#cw-day').value) * M),
    parallel: Math.round(num($('#cw-par').value)),
  });
  const validLimits = (b) => b.hour >= 1 && b.day >= 1 && b.parallel >= 1 && b.parallel <= 1000 && b.hour <= b.day;
  let editing = null;
  let busy = false;

  function open(c) {
    editing = c;
    const snap = store.snap;
    const b = c.budget || { hour: 20 * M, day: 100 * M, parallel: 50 };
    $('#cw-hour').value = +(b.hour / M).toFixed(3); $('#cw-day').value = +(b.day / M).toFixed(3); $('#cw-par').value = b.parallel;
    $('#cw-limit-err').hidden = true;
    const own = $('#cw-own');
    own.textContent = '';
    own.append(new Option('None', ''));
    for (const d of (snap ? snap.donors : [])) own.append(new Option(d.name, d.id));
    own.value = c.donor_id || '';
    const pol = snap && snap.gateway.policy;
    const caps = pol ? [pol.max_effort && `${pol.max_effort} effort`, pol.max_output_tokens && `${Fmt.compact(pol.max_output_tokens)} output tokens`].filter(Boolean) : [];
    $('#cw-policy').textContent = pol ? `Cache reads count a tenth.${caps.length ? ` Every request is also capped at ${caps.join(' and ')}.` : ''}` : '';
    $('#cw-title').textContent = `Limits for ${c.name}`;
    setBusy(false);
    dlg.showModal();
    setTimeout(() => $('#cw-hour').focus(), 30);
  }

  function setBusy(on) {
    busy = on;
    const n = btn('next');
    n.disabled = on;
    n.innerHTML = on ? `<span class="spinner"></span>${esc('Saving')}` : 'Save limits';
  }

  async function save() {
    if (busy || !editing) return;
    const budget = readLimits();
    $('#cw-limit-err').hidden = validLimits(budget);
    if (!validLimits(budget)) return;
    setBusy(true);
    let r;
    try {
      r = await api('POST', `/api/consumers/${encodeURIComponent(editing.id)}/limits`, { budget, donor_id: $('#cw-own').value || null });
    } catch { setBusy(false); return; }
    setBusy(false);
    if (!r.ok) { $('#cw-limit-err').hidden = false; return; }
    const snap = store.snap;
    if (snap) { snap.consumers = snap.consumers.map((c) => (c.id === r.data.consumer.id ? r.data.consumer : c)); store.touch(); }
    dlg.close();
  }

  btn('cancel').addEventListener('click', () => dlg.close());
  btn('next').addEventListener('click', save);
  dlg.addEventListener('keydown', (e) => { if (e.key === 'Enter' && e.target.matches('input')) { e.preventDefault(); save(); } });
  dlg.addEventListener('close', () => { editing = null; });

  return { limits: { open } };
}
