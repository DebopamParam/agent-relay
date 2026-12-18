/* Agent Relay dashboard, v2 people (M5): the Add person dialog, the People and person panels,
   and the Settings panel (app updates, minimum version, models). Only shown when the gateway
   sends `v2` in its state (the Rust gateway). These draw from the snapshot the store already
   holds, so they redraw with the rest of the page, at most every REDRAW_MS, never per request.

   A person is the `person` name their invites and computers carry. Each computer joins with its
   own invite; the gateway never routes a person's requests to any of their own computers. */
import { html, useState, useEffect, useRef } from './preact.js';

export function Email({ text }) {
  const [shown, setShown] = useState(false);
  return html`<button type="button" class="email" aria-label=${shown ? 'Hide email' : 'Show email'}
    aria-pressed=${shown} onClick=${() => setShown(!shown)}>
    <span class=${shown ? '' : 'blurred'} aria-hidden=${!shown}>${text}</span>
  </button>`;
}

export function initPeople(ctx) {
  const { api, errText, Fmt, AGENTS, SHORT, patchSnap, Pill, Chip, Confirm, Seg, Icon } = ctx;
  const DASH = '—';
  const M = 1e6;
  const MAX_SHARE = 90;
  const validShare = (value) => value >= 1 && value <= MAX_SHARE;

  /* ---------------- model of people ---------------- */
  const ver = (s) => {
    const m = /^v?(\d+)\.(\d+)\.(\d+)/.exec(String(s || ''));
    return m ? [+m[1], +m[2], +m[3]] : null;
  };
  const older = (a, b) => {
    const x = ver(a), y = ver(b);
    if (!x || !y) return false;
    for (let i = 0; i < 3; i++) if (x[i] !== y[i]) return x[i] < y[i];
    return false;
  };
  const zero = () => ({ requests: 0, failed: 0, refused: 0, tokens: 0 });
  const add = (into, u) => {
    if (!u) return;
    into.requests += u.requests || 0; into.failed += u.failed || 0; into.refused += u.refused || 0;
    into.tokens += (u.input_tokens || 0) + (u.output_tokens || 0);
  };

  const KIND = { deb: '.deb', appimage: '.AppImage', rpm: '.rpm', dmg: '.dmg', msi: '.msi', nsis: '.exe' };

  // What a minimum version means for an app below it, and whether it already applies.
  const minText = (mv) => {
    const now = Date.now() / 1000;
    if (mv.enforce === 'never') return { t: 'warn', text: `Older than ${mv.version}, which the admin recommends. It still connects.` };
    if (mv.enforce === 'now' || (typeof mv.enforce === 'number' && mv.enforce <= now)) {
      return { t: 'bad', text: `Older than the required ${mv.version}: it cannot connect until it updates.` };
    }
    return { t: 'warn', text: `Older than ${mv.version}, required from ${new Date(mv.enforce * 1000).toLocaleString()}. The app asks to update.` };
  };

  // The computer's name as the admin typed it (its consumer's or donor's), not the host name
  // the device sent at join.
  const label = (snap, d) => {
    const of = (list, id) => id && (list || []).find((x) => x.id === id);
    return (of(snap.consumers, d.consumer_id) || of(snap.donors, d.donor_id) || d).name;
  };

  // Everyone the gateway knows from its devices and invites, grouped by person.
  function people(snap) {
    const v2 = snap.v2;
    if (!v2) return [];
    const by = new Map();
    const get = (name) => {
      const key = name || '(no name)';
      let p = by.get(key);
      if (!p) by.set(key, p = { name: key, devices: [], invites: [], expired: [], used: { hour: zero(), day: zero() }, gave: { hour: zero(), day: zero() } });
      return p;
    };
    const usage = v2.usage || {};
    const extras = new Map();
    for (const d of snap.donors) {
      if (!d.account_of) continue;
      if (!extras.has(d.account_of)) extras.set(d.account_of, []);
      extras.get(d.account_of).push(d.id);
    }
    for (const d of v2.devices) {
      const p = get(d.person);
      p.devices.push({ ...d, label: label(snap, d) });
      for (const w of ['hour', 'day']) {
        if (d.consumer_id && usage[d.consumer_id]) add(p.used[w], usage[d.consumer_id][w]);
        for (const id of [d.donor_id, ...(extras.get(d.donor_id) || [])]) {
          if (id && usage[id]) add(p.gave[w], usage[id][w]);
        }
      }
    }
    for (const i of v2.invites) get(i.person).invites.push(i);
    for (const i of v2.invite_history || []) if (i.expired) get(i.person).expired.push(i);
    const min = v2.min_version && v2.min_version.version;
    const latest = v2.release && v2.release.version;
    for (const p of by.values()) {
      p.online = p.devices.filter((d) => d.online).length;
      p.renew = [...new Set(p.devices.flatMap((d) => [...(d.renew_failed || []), ...(d.accounts || []).filter((a) => a.renew_failed).map((a) => a.provider)]))];
      p.behind = p.devices.filter((d) => (min && older(d.version, min)) || (latest && older(d.version, latest)));
      p.last = Math.max(0, ...p.devices.map((d) => d.last_seen || 0));
      p.state = p.online ? 'online' : p.devices.length ? 'offline' : p.invites.some((i) => i.opened_at) ? 'opened' : p.invites.length ? 'invited' : 'expired';
    }
    return [...by.values()].sort((a, b) => (b.online > 0) - (a.online > 0) || a.name.localeCompare(b.name));
  }
  const PERSON_STATE = {
    online: ['ok', 'Online'], offline: ['off', 'Offline'], opened: ['live', 'Invite opened'], invited: ['note', 'Invited'], expired: ['warn', 'Invite expired'],
  };
  const roleText = (roles) => (roles || []).map((r) => (r === 'shares' ? 'Shares' : r === 'uses' ? 'Uses' : r)).join(' · ');
  const renewText = (list) => `Login could not be renewed: ${list.map((p) => AGENTS[p] || p).join(', ')}`;

  function attention(snap) {
    const out = [];
    for (const p of people(snap)) {
      if (p.renew.length) out.push({ kind: 'person', id: p.name, name: p.name, why: renewText(p.renew), t: 'bad' });
      else if (p.behind.length && snap.v2.min_version) out.push({ kind: 'person', id: p.name, name: p.name, why: `App ${p.behind[0].version || 'unknown'} is out of date`, t: 'warn' });
    }
    return out;
  }

  /* ---------------- small parts ---------------- */
  function Copy({ text, label = 'Copy' }) {
    const [done, setDone] = useState(false);
    useEffect(() => { if (!done) return; const t = setTimeout(() => setDone(false), 1600); return () => clearTimeout(t); }, [done]);
    const copy = async () => {
      try { await navigator.clipboard.writeText(text); } catch {
        const ta = document.createElement('textarea'); ta.value = text; document.body.append(ta); ta.select();
        try { document.execCommand('copy'); } catch { /* the text is selectable anyway */ }
        ta.remove();
      }
      setDone(true);
    };
    return html`<button class="btn btn-sm copy ${done ? 'done' : ''}" type="button" onClick=${copy}>${done ? 'Copied' : label}</button>`;
  }
  const Switch = ({ on, label, onChange }) => html`<button type="button" class="switch" role="switch" aria-checked=${String(!!on)} aria-label=${label} onClick=${() => onChange(!on)}></button>`;
  const usageLine = (u) => (u.requests ? `${Fmt.compact(u.tokens)} tokens · ${Fmt.int(u.requests)} request${u.requests === 1 ? '' : 's'}` : 'None');

  /* ---------------- Add person ---------------- */
  let opener = null;
  const openAddPerson = (opts) => { if (opener) opener(opts || {}); };
  const fresh = (o) => ({
    step: 0, person: o.person || '', name: '', err: '', busy: false, result: null,
    shares: !!o.shares, uses: o.uses !== false,
    agents: { codex: { on: true, h: String(MAX_SHARE), w: String(MAX_SHARE) }, claude: { on: true, h: String(MAX_SHARE), w: String(MAX_SHARE) }, antigravity: { on: false, h: String(MAX_SHARE), w: String(MAX_SHARE) } },
    hour: '5', day: '10', par: '30',
  });

  function AddPerson({ snap }) {
    const dlg = useRef(null);
    const [s, setS] = useState(null);
    useEffect(() => { opener = (o) => setS(fresh(o)); return () => { opener = null; }; }, []);
    useEffect(() => {
      const el = dlg.current;
      if (s && el && !el.open) { el.showModal(); setTimeout(() => { const i = el.querySelector('input'); if (i) i.focus(); }, 30); }
    }, [s]);
    const set = (patch) => setS((x) => ({ ...x, ...patch, err: patch.err || '' }));
    const close = () => { if (dlg.current && dlg.current.open) dlg.current.close(); };
    const onClose = () => setS(null);

    const shares = () => {
      const out = {};
      for (const [p, a] of Object.entries(s.agents)) {
        if (!a.on) continue;
        const h = Number(a.h), w = Number(a.w);
        if (!validShare(h) || !validShare(w)) return null;
        out[p] = { '5h': h, week: w };
      }
      return Object.keys(out).length ? out : null;
    };
    const budget = () => {
      const hour = Math.round(Number(s.hour) * M), day = Math.round(Number(s.day) * M), parallel = Math.round(Number(s.par));
      return hour >= 1 && day >= hour && parallel >= 1 && parallel <= 1000 ? { hour, day, parallel } : null;
    };
    const next = async () => {
      if (s.step === 0) {
        if (!s.person.trim()) return set({ err: 'Give the person a name.' });
        return set({ step: 1 });
      }
      if (s.step === 1) {
        if (!s.shares && !s.uses) return set({ err: 'Pick at least one: shares or uses.' });
        const sh = s.shares ? shares() : null;
        if (s.shares && !sh) return set({ err: `Share at least one agent, with caps between 1 and ${MAX_SHARE}%.` });
        const b = s.uses ? budget() : null;
        if (s.uses && !b) return set({ err: 'Use positive limits, with the hourly limit no more than the daily one.' });
        set({ busy: true });
        const body = { person: s.person.trim(), name: s.name.trim() || s.person.trim(), uses: s.uses };
        if (sh) body.shares = sh;
        if (b) body.budget = b;
        try {
          const r = await api('POST', '/api/invites', body);
          if (!r.ok) return setS((x) => ({ ...x, busy: false, err: errText(r.data, `The gateway answered ${r.status}.`) }));
          patchSnap((sn) => { if (sn.v2) sn.v2.invites = [...sn.v2.invites, r.data.invite]; });
          setS((x) => ({ ...x, busy: false, step: 2, result: r.data }));
        } catch {
          setS((x) => ({ ...x, busy: false, err: 'Can’t reach the gateway.' }));
        }
        return;
      }
      close();
    };

    // Where the invite is now: sent, opened on the invite page, joined, and the app connected.
    const progress = () => {
      const id = s.result && s.result.invite.id;
      const v2 = snap.v2 || {};
      const pending = (v2.invites || []).find((i) => i.id === id);
      const done = (v2.invite_history || []).find((i) => i.id === id);
      const inv = pending || done || s.result.invite;
      const device = done && done.device_id && (v2.devices || []).find((d) => d.id === done.device_id);
      return { opened: !!(inv.opened_at || inv.used), joined: !!inv.used, online: !!(device && device.online), expired: !!(done && done.expired) };
    };

    const body = () => {
      if (s.step === 0) return html`<div class="wz-body">
        <p class="lede">Each person gets a link for each computer. The app on that computer joins with it.</p>
        <div class="field"><label for="ap-person">Person</label>
          <input class="input" id="ap-person" maxlength="40" autocomplete="off" placeholder="Riya" value=${s.person} onInput=${(e) => set({ person: e.target.value })} /></div>
        <div class="field"><label for="ap-name">Computer</label>
          <input class="input" id="ap-name" maxlength="40" autocomplete="off" placeholder="Desk PC" value=${s.name} onInput=${(e) => set({ name: e.target.value })} />
          <p class="hint">Optional. A person can have several computers; add each with its own invite.</p></div>
      </div>`;
      if (s.step === 1) return html`<div class="wz-body">
        <div class="role">
          <div class="role-head"><${Switch} on=${s.shares} label="Shares" onChange=${(v) => set({ shares: v })} /><b>Shares</b><span class="hint">Set the most this computer may share in each window.</span></div>
          ${s.shares ? html`<div class="agents">
            ${Object.entries(s.agents).map(([p, a]) => html`<div class="agent-row ${a.on ? '' : 'off'}" key=${p}>
              <${Switch} on=${a.on} label=${`Share ${AGENTS[p]}`} onChange=${(v) => set({ agents: { ...s.agents, [p]: { ...a, on: v } } })} />
              <span class="a-name">${AGENTS[p]}</span>
              <input class="input num" inputmode="decimal" aria-label=${`${AGENTS[p]} share cap for the 5-hour limit`} value=${a.h} disabled=${!a.on}
                onInput=${(e) => set({ agents: { ...s.agents, [p]: { ...a, h: e.target.value } } })} /><span>% of 5h</span>
              <input class="input num" inputmode="decimal" aria-label=${`${AGENTS[p]} share cap for the weekly limit`} value=${a.w} disabled=${!a.on}
                onInput=${(e) => set({ agents: { ...s.agents, [p]: { ...a, w: e.target.value } } })} /><span>% weekly</span>
            </div>`)}
          </div>` : null}
        </div>
        <div class="role">
          <div class="role-head"><${Switch} on=${s.uses} label="Uses" onChange=${(v) => set({ uses: v })} /><b>Uses</b><span class="hint">Runs Codex, Claude Code and Antigravity on the group’s plans.</span></div>
          ${s.uses ? html`<div class="limits">
            <label class="limit"><span>Tokens per hour</span><span class="in"><input class="input num" inputmode="decimal" value=${s.hour} onInput=${(e) => set({ hour: e.target.value })} /><em>M</em></span></label>
            <label class="limit"><span>Tokens per day</span><span class="in"><input class="input num" inputmode="decimal" value=${s.day} onInput=${(e) => set({ day: e.target.value })} /><em>M</em></span></label>
            <label class="limit"><span>Requests at once</span><span class="in"><input class="input num" inputmode="numeric" value=${s.par} onInput=${(e) => set({ par: e.target.value })} /><em></em></span></label>
          </div>` : null}
        </div>
        <p class="hint">Their requests never go to their own computers.</p>
      </div>`;
      const pr = progress();
      const step = (on, text) => html`<li class=${on ? 'on' : ''}><i class="dot"></i>${text}</li>`;
      return html`<div class="wz-body">
        <p class="lede">Send <b>${s.result.invite.person}</b> this link. It works once, for one computer, and expires in ${Fmt.span(s.result.invite.expires_at - Date.now() / 1000)}.</p>
        <div class="cmd"><code>${s.result.link}</code><${Copy} text=${s.result.link} /></div>
        <p class="hint">It opens a page with the app download and an Open in Agent Relay button. The person needs nothing else.</p>
        <ul class="progress">
          ${step(true, 'Invite made')}
          ${step(pr.opened, 'Invite opened')}
          ${step(pr.joined, 'App joined')}
          ${step(pr.online, 'App connected')}
        </ul>
        ${pr.expired ? html`<p class="hint err">The invite expired. Make a new one.</p>` : null}
      </div>`;
    };
    const pr = s && s.step === 2 ? progress() : null;
    return html`<dialog class="wizard" ref=${dlg} onClose=${onClose} aria-labelledby="ap-title">
      ${s ? html`<div class="wz">
        <div class="wz-top">
          <h2 id="ap-title">Add person</h2>
          <ol class="steps" aria-label="Steps">${['Who', 'Roles', 'Invite'].map((t, i) => html`<li class="${i === s.step ? 'on' : ''} ${i < s.step ? 'done' : ''}">${t}</li>`)}</ol>
        </div>
        ${body()}
        <div class="wz-foot">
          <span class="left ${pr && pr.online ? 'ok' : ''}">${s.err ? html`<span class="hint err" role="alert">${s.err}</span>`
            : pr ? html`<i class="dot"></i>${pr.online ? 'Connected' : pr.joined ? 'Joined, waiting for the app' : pr.opened ? 'Opened, waiting for the app' : 'Waiting for the invite to be opened'}` : null}</span>
          ${s.step === 1 ? html`<button class="btn btn-quiet" type="button" onClick=${() => set({ step: 0 })}>Back</button>` : null}
          ${s.step < 2 ? html`<button class="btn btn-quiet" type="button" onClick=${close}>Cancel</button>` : null}
          <button class="btn btn-primary" type="button" disabled=${s.busy} onClick=${next}>${s.busy ? html`<span class="spinner"></span>` : null}${s.step === 0 ? 'Continue' : s.step === 1 ? 'Make invite' : 'Done'}</button>
        </div>
      </div>` : null}
    </dialog>`;
  }

  /* ---------------- People ---------------- */
  function PeoplePanel({ snap, onClose, onOpen }) {
    const list = people(snap);
    return html`<div class="pane">
      <header class="pane-head">
        <div class="title"><span class="kind">${list.length} ${list.length === 1 ? 'person' : 'people'}</span><h2>People</h2></div>
        <span class="acts">
          <button class="btn btn-sm" type="button" onClick=${() => openAddPerson()}>${Icon.plus()}Add person</button>
          <button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button>
        </span>
      </header>
      <div class="pane-body">
        ${!list.length ? html`<p class="none">Nobody yet. Add a person to send them an invite.</p>` : html`<ul class="rels people">
          ${list.map((p, i) => {
            const [t, text] = PERSON_STATE[p.state];
            const sub = p.renew.length ? renewText(p.renew)
              : p.devices.length ? `${p.devices.length} computer${p.devices.length === 1 ? '' : 's'} · ${roleText([...new Set(p.devices.flatMap((d) => d.roles))])}`
              : p.invites.length ? `Invite for ${[...new Set(p.invites.map((x) => x.name))].join(', ')}` : 'Send a new invite';
            return html`<li key=${p.name} style="--i:${Math.min(i, 8)}"><button type="button" class="rel t-${t}" onClick=${() => onOpen(p.name)}>
              <i class="dot"></i>
              <span class="who"><b>${p.name}</b><em class=${p.renew.length ? 'bad' : p.state === 'expired' ? 'flagged' : ''}>${sub}</em></span>
              <span class="use num" title="Tokens used from the pool and given to it today">
                ${p.used.day.requests ? html`<span>${Fmt.compact(p.used.day.tokens)} used</span>` : null}
                ${p.gave.day.requests ? html`<span>${Fmt.compact(p.gave.day.tokens)} given</span>` : null}
              </span>
              <span class="when">${p.online ? html`<b>${p.online} online</b>` : p.devices.length ? Fmt.ago(p.last) : text}</span>
            </button></li>`;
          })}
        </ul>`}
      </div>
    </div>`;
  }

  function ShareEditor({ device, donor }) {
    const current = () => {
      const out = {};
      for (const p of ['codex', 'claude', 'antigravity']) {
        const a = donor && donor.providers && donor.providers[p];
        out[p] = a ? { on: true, h: String(a.donation['5h'].admin_share), w: String(a.donation.week.admin_share) } : { on: false, h: String(MAX_SHARE), w: String(MAX_SHARE) };
      }
      return out;
    };
    const [edit, setEdit] = useState(null);
    const [msg, setMsg] = useState('');
    if (!donor) return null;
    if (!edit) {
      return html`<div class="shares-now">
        ${Object.entries(donor.providers || {}).map(([p, a]) => html`<span key=${p}><${Chip} p=${p} />up to ${a.donation['5h'].admin_share}% of 5h · ${a.donation.week.admin_share}% weekly</span>`)}
        <button class="btn btn-sm" type="button" onClick=${() => { setEdit(current()); setMsg(''); }}>Change share caps</button>
      </div>`;
    }
    const save = async () => {
      const shares = {};
      for (const [p, a] of Object.entries(edit)) {
        if (!a.on) continue;
        const h = Number(a.h), w = Number(a.w);
        if (!validShare(h) || !validShare(w)) return setMsg(`Share caps are between 1 and ${MAX_SHARE}%.`);
        shares[p] = { '5h': h, week: w };
      }
      if (!Object.keys(shares).length) return setMsg('Share at least one agent, or remove the computer.');
      const r = await api('POST', `/api/devices/${encodeURIComponent(device.id)}/shares`, { shares });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      patchSnap((sn) => { sn.donors = sn.donors.map((x) => (x.id === donor.id ? r.data.donor : x)); });
      setEdit(null);
    };
    return html`<div class="agents">
      ${Object.entries(edit).map(([p, a]) => html`<div class="agent-row ${a.on ? '' : 'off'}" key=${p}>
        <${Switch} on=${a.on} label=${`Share ${AGENTS[p]}`} onChange=${(v) => setEdit({ ...edit, [p]: { ...a, on: v } })} />
        <span class="a-name">${SHORT[p]}</span>
        <input class="input num" inputmode="decimal" aria-label=${`${AGENTS[p]} share cap for the 5-hour limit`} value=${a.h} disabled=${!a.on} onInput=${(e) => setEdit({ ...edit, [p]: { ...a, h: e.target.value } })} /><span>% 5h</span>
        <input class="input num" inputmode="decimal" aria-label=${`${AGENTS[p]} share cap for the weekly limit`} value=${a.w} disabled=${!a.on} onInput=${(e) => setEdit({ ...edit, [p]: { ...a, w: e.target.value } })} /><span>% week</span>
      </div>`)}
      <div class="row-acts">${msg ? html`<span class="hint err">${msg}</span>` : null}
        <button class="btn btn-sm btn-quiet" type="button" onClick=${() => setEdit(null)}>Cancel</button>
        <button class="btn btn-sm btn-primary" type="button" onClick=${save}>Save</button></div>
    </div>`;
  }

  /* A computer's logs (M6): the admin asks the app for its log; uploads the app sent, by the
     admin's ask or its person's Send logs, are kept 30 days. */
  function DeviceLogs({ device, snap }) {
    const [msg, setMsg] = useState('');
    const mine = ((snap.v2 && snap.v2.logs) || []).filter((l) => l.device_id === device.id);
    const ask = async () => {
      const r = await api('POST', `/api/devices/${encodeURIComponent(device.id)}/logs`, {});
      setMsg(r.ok ? 'Asked. The upload shows here when it arrives.' : errText(r.data, `The gateway answered ${r.status}.`));
    };
    const remove = async (l) => {
      const r = await api('DELETE', `/api/logs/${encodeURIComponent(l.id)}`);
      if (r.ok || r.status === 404) patchSnap((sn) => { sn.v2.logs = (sn.v2.logs || []).filter((x) => x.id !== l.id); });
    };
    const kb = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : `${Math.max(1, Math.round(n / 1024))} KB`);
    return html`<div class="dev-logs">
      <div class="row-acts">
        <button class="btn btn-sm" type="button" disabled=${!device.online} title=${device.online ? 'Ask the app to send its log' : 'The computer is offline'} onClick=${ask}>Ask for logs</button>
        ${msg ? html`<span class="hint">${msg}</span>` : null}
      </div>
      ${mine.length ? html`<ul class="rels">${mine.map((l) => html`<li key=${l.id}><div class="rel t-note">
        <i class="dot"></i><span class="who"><b>Logs ${Fmt.ago(l.at)}</b><em>${l.by === 'admin' ? 'you asked' : 'sent by the person'} · ${kb(l.bytes)}</em></span>
        <a class="btn btn-sm btn-quiet" href=${l.url} download>Download</a>
        <${Confirm} label="Delete these logs" ask="Delete?" icon=${Icon.trash()} onConfirm=${() => remove(l)} />
      </div></li>`)}</ul>` : null}
    </div>`;
  }

  /* ---------------- Slack alerts (M9) ---------------- */
  const at = (t) => new Date(t * 1000).toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });
  const slackOf = (snap, name) => (snap.v2.slack && snap.v2.slack.people[name]) || { user_id: null, user_name: null, next_at: null, muted: false, muted_until: null };
  const putSlack = (name, slack) => patchSnap((sn) => {
    if (sn.v2.slack) sn.v2.slack = { ...sn.v2.slack, people: { ...sn.v2.slack.people, [name]: slack } };
  });

  // A person's Slack: who to mention, whether they may ask donors, and when they next can.
  function SlackPerson({ name, snap }) {
    const s = slackOf(snap, name);
    const on = !!(snap.v2.slack && snap.v2.slack.enabled);
    const [user, setUser] = useState('');
    const [msg, setMsg] = useState('');
    const setTo = async (value) => {
      const r = await api('POST', '/api/slack/user', { person: name, user: value });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg(''); setUser(''); putSlack(name, r.data.slack);
    };
    const mute = async (value) => {
      const r = await api('POST', '/api/slack/mute', { person: name, mute: value });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg(''); putSlack(name, r.data.slack);
    };
    const now = Date.now() / 1000;
    const state = s.muted ? (s.muted_until ? `Muted until ${at(s.muted_until)}` : 'Muted until turned back on')
      : s.next_at && s.next_at > now ? `Asked recently · next alert possible at ${at(s.next_at)}` : 'Can ask donors to come online';
    return html`<section class="block share">
      <header><h3>Slack</h3><span class="sub">${on ? state : 'Slack is not set up'}</span></header>
      <div class="field"><label>Slack user</label>
        ${s.user_id ? html`<div class="row-acts left"><span><b>${s.user_name || s.user_id}</b> <span class="mono sub">${s.user_id}</span></span>
            <button class="btn btn-sm btn-quiet" type="button" onClick=${() => setTo('')}>Clear</button></div>`
          : html`<div class="row-acts left"><input class="input" value=${user} placeholder="@name or U0123ABCD" aria-label="Slack user" onInput=${(e) => setUser(e.target.value)} />
            <button class="btn btn-sm" type="button" disabled=${!user.trim()} onClick=${() => setTo(user.trim())}>Set</button></div>`}
        <p class="hint">Mentioned when donors are asked to come online, and when this person's login could not be renewed.</p></div>
      <div class="field"><label>Slack alerts</label>
        <${Seg} label="Slack alerts" value=${!s.muted ? 'off' : s.muted_until ? (s.muted_until - now > 2 * 86400 ? '7d' : '24h') : 'on'} onChange=${mute}
          options=${[['off', 'Allowed'], ['24h', 'Muted 24 hours'], ['7d', 'Muted 7 days'], ['on', 'Muted until on']]} /></div>
      ${msg ? html`<p class="hint"><span class="err">${msg}</span></p>` : null}
    </section>`;
  }

  // Whether Slack is set up, and the admin's own "Ask donors to come online".
  function SlackSettings({ snap }) {
    const sl = snap.v2.slack || { enabled: false };
    const [msg, setMsg] = useState('');
    const ask = async () => {
      const r = await api('POST', '/api/slack/ask', {});
      const o = r.data && r.data.outcome;
      setMsg(o === 'sent' ? 'Asked on Slack. Donors who are not sharing were told in their app too.'
        : o === 'cooldown' ? 'Asked a moment ago. Wait a minute before asking again.'
        : errText(r.data, o === 'failed' ? 'Slack did not take the message. See the gateway log for its error code.' : `The gateway answered ${r.status}.`));
    };
    const wait = sl.admin_next_at && sl.admin_next_at > Date.now() / 1000;
    return html`<section class="block"><header><h3>Slack alerts</h3><span class="sub">${sl.enabled ? 'Set up' : 'Not set up'}</span></header>
      <p class="hint">${sl.enabled ? 'People can ask donors to come online, once every 12 hours each. Logins that could not be renewed are posted too. Mute a person or set their Slack user in their panel.'
        : 'Set RELAY_SLACK_BOT_TOKEN and RELAY_SLACK_CHANNEL on the gateway to post alerts to a Slack channel.'}</p>
      <div class="row-acts"><button class="btn btn-sm" type="button" disabled=${!sl.enabled || wait} onClick=${ask}>Ask donors to come online</button></div>
      ${msg ? html`<p class="hint">${msg}</p>` : null}
    </section>`;
  }

  function PersonPanel({ name, snap, onClose, onSelect }) {
    const p = people(snap).find((x) => x.name === name);
    if (!p) return html`<div class="pane"><header class="pane-head"><div class="title"><span class="kind">Person</span><h2>${name}</h2></div>
      <span class="acts"><button class="btn btn-sm btn-icon" type="button" aria-label="Close" onClick=${onClose}>${Icon.close()}</button></span></header>
      <div class="pane-body"><p class="none">This person has no computers or invites any more.</p></div></div>`;
    const [t, text] = PERSON_STATE[p.state];
    const min = snap.v2.min_version && snap.v2.min_version.version;
    const latest = snap.v2.release && snap.v2.release.version;
    const removeDevice = async (d) => {
      const r = await api('DELETE', `/api/devices/${encodeURIComponent(d.id)}`);
      if (r.ok || r.status === 404) patchSnap((sn) => {
        sn.v2.devices = sn.v2.devices.filter((x) => x.id !== d.id);
        sn.donors = sn.donors.filter((x) => x.id !== d.donor_id && x.account_of !== d.donor_id);
        sn.consumers = sn.consumers.filter((x) => x.id !== d.consumer_id);
      });
    };
    const revoke = async (i) => {
      const r = await api('DELETE', `/api/invites/${encodeURIComponent(i.id)}`);
      if (r.ok || r.status === 404) patchSnap((sn) => { sn.v2.invites = sn.v2.invites.filter((x) => x.id !== i.id); });
    };
    const refused = p.used.day.refused;
    return html`<div class="pane">
      <header class="pane-head">
        <div class="title"><span class="kind">Person</span><h2>${p.name}</h2></div>
        <${Pill} t=${t}><i class="dot"></i>${text}<//>
        <span class="acts">
          <button class="btn btn-sm" type="button" onClick=${() => openAddPerson({ person: p.name })}>${Icon.plus()}Add a computer</button>
          <button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button>
        </span>
      </header>
      <div class="pane-body">
        <div class="kpis">
          <div><span>Used from the pool today</span><b class="num">${Fmt.compact(p.used.day.tokens)}</b><em>${Fmt.int(p.used.day.requests)} requests · ${Fmt.compact(p.used.hour.tokens)} this hour</em></div>
          <div><span>Gave to the pool today</span><b class="num">${Fmt.compact(p.gave.day.tokens)}</b><em>${Fmt.int(p.gave.day.requests)} requests · ${Fmt.compact(p.gave.hour.tokens)} this hour</em></div>
        </div>
        ${refused || p.used.day.failed ? html`<p class="hint">${refused ? `${Fmt.int(refused)} request${refused === 1 ? '' : 's'} refused today` : ''}${refused && p.used.day.failed ? ' · ' : ''}${p.used.day.failed ? `${Fmt.int(p.used.day.failed)} failed` : ''}</p>` : null}
        ${p.devices.map((d) => {
          const donor = d.donor_id && snap.donors.find((x) => x.id === d.donor_id);
          const below = min && older(d.version, min) ? minText(snap.v2.min_version) : null;
          const behind = below ? below.t : (latest && older(d.version, latest)) ? 'warn' : '';
          return html`<section class="block device" key=${d.id}>
            <header>
              <i class="dot ${d.online ? 'on' : ''}"></i><span class="dev-title"><h3 class="dev-name">${d.label}</h3>${d.name !== d.label ? html`<span class="host mono" title="Host name">${d.name}</span>` : null}</span>
              <${Pill} t=${d.online ? 'ok' : 'off'}>${d.online ? 'Online' : `Seen ${Fmt.ago(d.last_seen)}`}<//>
              <${Confirm} label="Remove this computer" ask="Remove?" icon=${Icon.trash()} onConfirm=${() => removeDevice(d)} />
            </header>
            <dl class="facts">
              <div><dt>Roles</dt><dd>${roleText(d.roles) || DASH}</dd></div>
              <div><dt>App</dt><dd class=${behind}>${d.version || DASH}</dd></div>
              <div><dt>System</dt><dd>${d.os || DASH}</dd></div>
              <div><dt>Joined</dt><dd>${Fmt.ago(d.created_at)}</dd></div>
            </dl>
            ${!d.accounts?.length && d.renew_failed?.length ? html`<p class="alert bad">${renewText(d.renew_failed)}. The person should sign in to it again on this computer.</p>` : null}
            ${behind ? html`<p class="alert ${behind}">${below ? below.text : `Version ${latest} is out.`}</p>` : null}
            ${donor ? html`<${ShareEditor} device=${d} donor=${donor} />` : null}
            ${d.accounts?.length ? html`<ul class="rels">
              ${d.accounts.map((a) => {
                const account = snap.donors.find((x) => x.id === a.donor_id);
                const agent = account?.providers?.[a.provider];
                const identity = a.email || a.folder;
                return html`<li class="rel" key=${a.donor_id + a.provider}>
                  <${Chip} p=${a.provider} />
                  <span class="who">
                    ${identity.includes('@') ? html`<${Email} key=${identity} text=${identity} />` : identity}
                    <em>${agent?.hosted ? 'Gateway-direct (verified upstream)' : 'Local machine'}</em>
                    <em>${a.renew_failed ? 'Login could not be renewed' : `${Fmt.compact(agent?.used_tokens || 0)} tokens`}</em>
                  </span>
                  <button class="btn btn-sm btn-quiet" type="button" onClick=${() => onSelect('donor', a.donor_id)}>Share →</button>
                </li>`;
              })}
            </ul>` : null}
            <${DeviceLogs} device=${d} snap=${snap} />
            <div class="links">
              ${d.consumer_id ? html`<button class="btn btn-sm btn-quiet" type="button" onClick=${() => onSelect('consumer', d.consumer_id)}>Its requests →</button>` : null}
              ${d.donor_id && !d.accounts?.length ? html`<button class="btn btn-sm btn-quiet" type="button" onClick=${() => onSelect('donor', d.donor_id)}>What it serves →</button>` : null}
            </div>
          </section>`;
        })}
        <${SlackPerson} name=${p.name} snap=${snap} />
        ${p.invites.length ? html`<section class="block"><header><h3>Invites not used yet</h3></header><ul class="rels">
          ${p.invites.map((i) => html`<li key=${i.id}><div class="rel t-${i.opened_at ? 'live' : 'note'}">
            <i class="dot"></i><span class="who"><b>${i.name}</b><em>${roleText(i.roles)} · ${i.opened_at ? `opened ${Fmt.ago(i.opened_at)}` : 'not opened'} · expires in ${Fmt.span(i.expires_at - Date.now() / 1000)}</em></span>
            <${Confirm} label="Revoke this invite" ask="Revoke?" icon=${Icon.close()} onConfirm=${() => revoke(i)} />
          </div></li>`)}
        </ul></section>` : null}
        ${p.expired.length && !p.invites.length ? html`<section class="block"><header><h3>Invite expired</h3></header>
          <div class="row-acts"><span class="hint">${p.expired.map((i) => i.name).join(', ')}</span>
          <button class="btn btn-sm" type="button" onClick=${() => openAddPerson({ person: p.name })}>Send a new one</button></div></section>` : null}
      </div>
    </div>`;
  }

  /* ---------------- Settings: updates and models ---------------- */
  function Updates({ snap }) {
    const v2 = snap.v2;
    const rel = v2.release;
    const min = v2.min_version;
    const seen = v2.devices.map((d) => d.version).filter(ver);
    const newest = seen.reduce((a, b) => (older(a, b) ? b : a), seen[0] || '');
    const target = rel ? rel.version : newest;
    const [vText, setVText] = useState(min ? min.version : target || '');
    const [msg, setMsg] = useState('');
    const [notifyMsg, setNotifyMsg] = useState('');
    const [notifying, setNotifying] = useState(false);
    const current = !min ? '' : min.enforce === 'now' ? 'now' : min.enforce === 'never' ? 'never' : '24h';
    const behind = v2.devices.filter((d) => target && older(d.version, target));
    const sl = v2.slack || { enabled: false };
    const notifyWait = sl.update_next_at && sl.update_next_at > Date.now() / 1000;
    const pick = async (enforce) => {
      const version = (vText || target || '').trim();
      const r = await api('POST', '/api/min-version', enforce === 'off' ? { version: null } : { version, enforce });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg('');
      patchSnap((sn) => { sn.v2.min_version = r.data && 'min_version' in r.data ? r.data.min_version : sn.v2.min_version; });
    };
    const notifyOutdated = async () => {
      setNotifying(true);
      setNotifyMsg('');
      const r = await api('POST', '/api/slack/update', target ? { version: target } : {});
      setNotifying(false);
      const o = r.data && r.data.outcome;
      if (o === 'sent') {
        const n = r.data.devices || 0;
        setNotifyMsg(`Sent on Slack for ${n} outdated ${n === 1 ? 'computer' : 'computers'}. Connected apps were notified too.`);
      } else if (o === 'up_to_date') {
        setNotifyMsg('Every computer is already up to date.');
      } else if (o === 'cooldown') {
        setNotifyMsg('Sent a moment ago. Wait a minute before sending again.');
      } else {
        setNotifyMsg(errText(r.data, o === 'failed' ? 'Slack did not take the message. See the gateway log for its error code.' : `The gateway answered ${r.status}.`));
      }
    };
    const when = min && typeof min.enforce === 'number' ? (min.enforce > Date.now() / 1000 ? `from ${new Date(min.enforce * 1000).toLocaleString()}` : 'now') : '';
    return html`<section class="block share">
      <header><h3>App updates</h3><span class="sub">${rel ? `Released ${rel.pub_date ? new Date(rel.pub_date).toLocaleDateString() : ''}` : 'No release uploaded'}</span></header>
      <dl class="facts three">
        <div><dt>Latest version</dt><dd>${rel ? rel.version : DASH}</dd></div>
        <div><dt>Up to date</dt><dd class="num">${v2.devices.length - behind.length}<span> of ${v2.devices.length}</span></dd></div>
        <div><dt>Downloads</dt><dd class="num" title=${rel ? [...new Set(rel.downloads.map((d) => KIND[d.kind] || d.kind))].join(', ') : ''}>${rel && rel.downloads.length ? html`${rel.downloads.length}<span> files</span>` : DASH}</dd></div>
      </dl>
      ${behind.length ? html`<ul class="rels">${behind.map((d) => html`<li key=${d.id}><div class="rel t-${min && older(d.version, min.version) ? minText(min).t : 'warn'}">
        <i class="dot"></i><span class="who"><b>${label(snap, d)}</b><em>${d.person} · ${d.version || 'unknown version'}</em></span><span class="when">${d.online ? 'Online' : Fmt.ago(d.last_seen)}</span></div></li>`)}</ul>` : null}
      ${behind.length ? html`<div class="field">
        <div class="row-acts left">
          <button class="btn btn-sm" type="button" disabled=${!sl.enabled || notifyWait || notifying} onClick=${notifyOutdated}>${notifying ? 'Sending…' : `Notify outdated on Slack (${behind.length})`}</button>
        </div>
        <p class="hint">${notifyMsg || (!sl.enabled ? 'Set up Slack alerts to mention people on older versions.' : `Mentions everyone below ${target} on Slack and sends an in-app reminder.`)}</p>
      </div>` : null}
      <div class="field"><label>Require version</label>
        <div class="row-acts left">
          <input class="input num ver" value=${vText} placeholder=${target || '0.2.0'} onInput=${(e) => setVText(e.target.value)} aria-label="Minimum app version" />
          <${Seg} label="When" value=${current} onChange=${pick} options=${[['now', 'Now'], ['24h', 'In 24 hours'], ['never', 'Never'], ['off', 'Off']]} />
        </div>
        <p class="hint">${!min ? 'Every version may connect.' : min.enforce === 'never' ? `Older than ${min.version}: the app shows a reminder, and still connects.`
          : when && when !== 'now' ? `Older than ${min.version}: the app warns, then ${when} shows Update required and connects again once updated.`
          : `Older than ${min.version}: the app shows Update required and connects again once updated.`}</p>
        ${msg ? html`<p class="hint err">${msg}</p>` : null}
      </div>
    </section>`;
  }

  function Models({ snap, provider }) {
    const seen = (snap.v2.models && snap.v2.models[provider]) || [];
    const allowed = (snap.gateway.policy && snap.gateway.policy.models && snap.gateway.policy.models[provider]) || [];
    const [text, setText] = useState(allowed.join(', '));
    const [msg, setMsg] = useState('');
    useEffect(() => setText(allowed.join(', ')), [allowed.join()]);
    const match = (m) => !allowed.length || allowed.some((a) => (a.endsWith('*') ? m.startsWith(a.slice(0, -1)) : a === m));
    const save = async (list) => {
      const r = await api('POST', '/api/models', { provider, models: list });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg('');
      patchSnap((sn) => { if (r.data && r.data.policy) sn.gateway.policy = r.data.policy; });
    };
    const fromText = () => text.split(/[\s,]+/).map((x) => x.trim()).filter(Boolean);
    const toggle = (m) => {
      const list = fromText();
      setText((list.includes(m) ? list.filter((x) => x !== m) : [...list, m]).join(', '));
    };
    return html`<section class="block share" key=${provider}>
      <header><${Chip} p=${provider} /><span class="sub">${allowed.length ? `Only ${allowed.length} allowed` : `Any ${provider === 'claude' ? 'claude-*' : provider === 'antigravity' ? 'Gemini' : 'OpenAI'} model`}</span></header>
      ${seen.length ? html`<ul class="models">${seen.map((m) => html`<li key=${m.model} class=${match(m.model) ? '' : 'refused'}>
        <button type="button" class="model" title="Add to or take from the allowlist" onClick=${() => toggle(m.model)}><code>${m.model}</code></button>
        <span class="num">${Fmt.int(m.requests)}</span><span class="when">${Fmt.ago(m.last_at)}</span></li>`)}</ul>`
        : html`<p class="none">No requests in the last 7 days</p>`}
      <div class="field"><label>Allow only (optional)</label>
        <div class="row-acts left"><input class="input mono" value=${text} placeholder=${provider === 'claude' ? 'claude-sonnet-*, claude-opus-4-1' : provider === 'antigravity' ? 'gemini-*' : 'gpt-5-codex, gpt-5*'} onInput=${(e) => setText(e.target.value)} />
          <button class="btn btn-sm" type="button" onClick=${() => save(fromText())}>Save</button></div>
        <p class="hint">${msg ? html`<span class="err">${msg}</span>` : 'Names, or a prefix ending in *. Empty allows every model of the agent. Refused requests show as Wrong model.'}</p>
      </div>
    </section>`;
  }

  /* Pause or resume routing across the whole relay while keeping the dashboard reachable. */
  function RelayControl({ snap }) {
    const paused = !!snap.v2.paused;
    const [msg, setMsg] = useState('');
    const set = async (v) => {
      const r = await api('POST', '/api/relay/pause', { paused: v === 'paused' });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg('');
      patchSnap((sn) => { sn.v2.paused = !!(r.data && r.data.paused); });
    };
    return html`<section class="block share">
      <header><h3>Relay</h3><${Seg} label="Relay status" value=${paused ? 'paused' : 'running'} onChange=${set} options=${[['running', 'Running'], ['paused', 'Paused']]} /></header>
      <p class="hint">${paused ? 'The relay is paused. All new requests are refused while this dashboard stays reachable so you can resume any time.'
        : 'Pausing stops all new requests across the relay without taking the dashboard offline.'}</p>
      ${msg ? html`<p class="hint err">${msg}</p>` : null}
    </section>`;
  }

  /* Show the pool in the apps: one switch for everyone. Read-only for members. */
  function PoolInApps({ snap }) {
    const on = !!snap.v2.pool_view;
    const [msg, setMsg] = useState('');
    const set = async (v) => {
      const r = await api('POST', '/api/pool-view', { on: v === 'on' });
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg('');
      patchSnap((sn) => { sn.v2.pool_view = !!(r.data && r.data.pool_view); });
    };
    return html`<section class="block share">
      <header><h3>Show the pool in the apps</h3><${Seg} label="Show the pool in the apps" value=${on ? 'on' : 'off'} onChange=${set} options=${[['on', 'On'], ['off', 'Off']]} /></header>
      <p class="hint">${on ? 'Every app shows a Pool tab: who is sharing, what is left, its own budget, and this main view (people, devices, totals, models in use). Read-only. Never keys, logins, invites, addresses or prompts.'
        : 'Apps show only their own computer and account.'}</p>
      ${msg ? html`<p class="hint err">${msg}</p>` : null}
    </section>`;
  }

  /* Error reports and logs (M6): where they are, and a test error to check the path. */
  function Observability({ snap }) {
    const [msg, setMsg] = useState('');
    const test = async () => {
      const r = await api('POST', '/api/test-error', {});
      if (!r.ok) return setMsg(errText(r.data, `The gateway answered ${r.status}.`));
      setMsg(r.data.errors ? `Sent with request id ${r.data.rid}. Find it in Bugsink, and its log line in VictoriaLogs.` : 'Error reports are off: set RELAY_SENTRY_DSN.');
    };
    return html`<section class="block"><header><h3>Errors and logs</h3><span class="sub">${snap.v2.errors ? 'Error reports on' : 'Error reports off'}</span></header>
      <div class="row-acts">
        <a class="btn btn-sm btn-quiet" href="/bugsink/" target="_blank" rel="noopener">Bugsink →</a>
        <a class="btn btn-sm btn-quiet" href="/logs/select/vmui/" target="_blank" rel="noopener">VictoriaLogs →</a>
        <button class="btn btn-sm" type="button" onClick=${test}>Send a test error</button>
      </div>
      ${msg ? html`<p class="hint">${msg}</p>` : null}
    </section>`;
  }

  function SettingsPanel({ snap, onClose }) {
    return html`<div class="pane">
      <header class="pane-head">
        <div class="title"><span class="kind">Gateway</span><h2>Settings</h2></div>
        <span class="acts"><button class="btn btn-sm btn-icon" type="button" aria-label="Close" title="Close (Esc)" onClick=${onClose}>${Icon.close()}</button></span>
      </header>
      <div class="pane-body">
        <${RelayControl} snap=${snap} />
        <${Updates} snap=${snap} />
        <${PoolInApps} snap=${snap} />
        <section class="block"><header><h3>Gateway-direct sharing</h3></header>
          <p>${snap.gateway.hosted_access ? snap.gateway.hosted_access.providers.join(', ') + ' · offline for up to ' + Fmt.span(snap.gateway.hosted_access.max_offline_seconds) : 'Off · the operator must enable each provider.'}</p>
          <p class="hint"><b>Local machine</b> (default) · + Logins and refresh tokens never leave the donor’s computer; the provider sees the donor’s own address. − Sharing stops when that computer sleeps or goes offline, and the donor’s app receives prompts and could change answers.</p>
          <p class="hint"><b>Gateway-direct (verified upstream)</b> (each donor opts in per login) · + Keeps serving while the donor’s computer sleeps, until the access token or offline window ends; the gateway calls the provider over verified HTTPS, so donors cannot fake answers and never see prompts. − This server holds short-lived access tokens in memory (never refresh tokens or state.json), so a compromised server or operator could use them outside donors’ limits until they expire, and all hosted requests leave from this server’s shared address.</p>
          <p class="hint">The gateway sees prompts and answers in both modes. Donors can pause, cap or Stop &amp; wipe a hosted token from their app or their private remote link.</p>
        </section>
        <${Observability} snap=${snap} />
        <${SlackSettings} snap=${snap} />
        <h3 class="pane-sub">Models seen in the last 7 days</h3>
        <${Models} snap=${snap} provider="claude" />
        <${Models} snap=${snap} provider="codex" />
        <${Models} snap=${snap} provider="antigravity" />
      </div>
    </div>`;
  }

  return { AddPerson, PeoplePanel, PersonPanel, SettingsPanel, openAddPerson, attention, people };
}
