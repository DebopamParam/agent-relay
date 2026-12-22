// Agent Relay app window. No build step: an ES module on the vendored preact.js, the same
// file the dashboard uses. Everything comes from the app's `view` command, polled each
// second; every change goes through one command and the next poll shows it.
import { html, render, useState, useEffect, useLayoutEffect, useRef, useMemo } from './preact.js';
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
const dispatchRefresh = () => {
  if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function' && typeof Event === 'function') {
    window.dispatchEvent(new Event('relay-refresh'));
  }
};
const isDocHidden = () => typeof document !== 'undefined' && document.hidden === true;

const seenGuides = new Set();
const seenNamePrompts = new Set();
const safeStorage = {
  get(key) {
    try { return typeof localStorage !== 'undefined' ? localStorage.getItem(key) : null; }
    catch { return null; }
  },
  set(key, val) {
    try { if (typeof localStorage !== 'undefined') localStorage.setItem(key, val); }
    catch { /* ignore private mode / Node mini-DOM */ }
  },
};

export function humanizeError(raw) {
  const s = String(raw || '').trim();
  if (!s) return '';
  if (/Failed to fetch|Load failed|NetworkError|ECONNREFUSED|fetch failed/i.test(s)) {
    return 'Can’t reach Agent Relay right now — retrying automatically…';
  }
  return s.replace(/^Error:\s*/i, '');
}

// Keep untrusted display strings free of control and directional formatting characters.
export function sanitizeUntrustedText(raw) {
  return String(raw ?? '').replace(/[\u0000-\u001F\u007F-\u009F\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/g, '').trim();
}

function parsePortConflict(raw) {
  const m = String(raw || '').match(/port\s+(\d+)\s+is already in use/i);
  if (!m) return null;
  const port = Number(m[1]);
  return Number.isInteger(port) && port > 0 && port < 65535 ? port : null;
}

const keepFreshSublabel = (on) => (on
  ? 'Renews shared logins automatically shortly before they expire.'
  : 'Paused — expired logins will require signing in again manually.');

export function shouldUpdateRootView(prevJson, nextView) {
  try {
    const nextJson = JSON.stringify(nextView);
    return { changed: nextJson !== prevJson, json: nextJson };
  } catch {
    return { changed: true, json: null };
  }
}

// --- Toast notification stack ------------------------------------------------------------

const toastListeners = new Set();
let toastSeq = 0;

export function toast(message, opts = {}) {
  const msg = sanitizeUntrustedText(message);
  if (!msg) return;
  const item = {
    id: ++toastSeq,
    message: msg,
    tone: opts.tone || 'ok', // 'ok' | 'info' | 'warn' | 'bad'
    duration: opts.duration ?? (opts.tone === 'bad' ? 5000 : 3200),
  };
  for (const fn of toastListeners) fn(item);
}

export function ToastStack() {
  const [items, setItems] = useState([]);
  const timers = useRef(new Map());
  const paused = useRef(false);
  const exits = useRef(new Map());
  const stackRef = useRef(null);
  const supportsPopover = typeof HTMLElement !== 'undefined' && typeof HTMLElement.prototype?.showPopover === 'function';
  const latestId = items.length ? items[items.length - 1].id : 0;

  useLayoutEffect(() => {
    const el = stackRef.current;
    if (!el || typeof el.showPopover !== 'function') return;
    try {
      const open = typeof el.matches === 'function' && el.matches(':popover-open');
      if (open && typeof document !== 'undefined' && document.querySelector?.('dialog[open]')) {
        el.hidePopover?.();
        el.showPopover();
      } else if (!open) {
        el.showPopover();
      }
    } catch {
      /* ignore detached or unsupported popover state */
    }
  }, [latestId]);

  const removeNow = (id) => {
    exits.current.delete(id);
    setItems((prev) => {
      const next = prev.filter((x) => x.id !== id);
      if (!next.length) paused.current = false;
      return next;
    });
  };

  const dismiss = (id) => {
    if (exits.current.has(id)) return;
    const t = timers.current.get(id);
    if (t) { clearTimeout(t); timers.current.delete(id); }
    setItems((prev) => prev.map((x) => (x.id === id ? { ...x, exiting: true } : x)));
    const exitT = setTimeout(() => removeNow(id), 160);
    exits.current.set(id, exitT);
  };

  const schedule = (item) => {
    if (paused.current || item.duration <= 0) return;
    const prev = timers.current.get(item.id);
    if (prev) clearTimeout(prev);
    timers.current.set(item.id, setTimeout(() => dismiss(item.id), item.duration));
  };

  useEffect(() => {
    const onToast = (item) => {
      setItems((prev) => {
        const next = [...prev.filter((x) => !x.exiting), item];
        while (next.length > 3) {
          const dropped = next.shift();
          const dt = timers.current.get(dropped.id);
          if (dt) { clearTimeout(dt); timers.current.delete(dropped.id); }
        }
        return next;
      });
      schedule(item);
    };
    toastListeners.add(onToast);
    return () => {
      toastListeners.delete(onToast);
      for (const t of exits.current.values()) clearTimeout(t);
      exits.current.clear();
      for (const t of timers.current.values()) clearTimeout(t);
      timers.current.clear();
    };
  }, []);

  const pauseAll = () => {
    if (paused.current) return;
    paused.current = true;
    for (const t of timers.current.values()) clearTimeout(t);
    timers.current.clear();
  };

  const resumeAll = () => {
    paused.current = false;
    for (const item of items) {
      if (!item.exiting) schedule(item);
    }
  };

  if (!items.length) return null;
  return html`<div ref=${stackRef} popover=${supportsPopover ? 'manual' : null} class="toast-stack" role="region" aria-label="Notifications" aria-live="polite"
    onMouseMove=${pauseAll} onMouseLeave=${resumeAll} onFocusIn=${pauseAll} onFocusOut=${resumeAll}>
    ${items.map((item) => html`<div key=${item.id} class=${`toast ${item.tone}${item.exiting ? ' exiting' : ''}`}>
      <span class=${`dot ${item.tone === 'info' ? 'live' : item.tone}`}></span>
      <span class="grow">${item.message}</span>
      <button type="button" class="toast-close" aria-label="Dismiss notification" onClick=${() => dismiss(item.id)}>×</button>
    </div>`)}
  </div>`;
}

// --- Modal focus trap & ConfirmDialog ----------------------------------------------------

// A closed dialog leaves the page at once, so focus and the page behind it are free again. An
// inert copy fades out in its place: opacity and transform only, and none with reduced motion.
function fadeOutCopy(dialog, scrollTop) {
  const box = dialog.querySelector?.('.modal-dialog');
  if (!box?.cloneNode || !document.body || typeof matchMedia !== 'function' ||
      matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  const ghost = document.createElement('div');
  ghost.className = 'modal-backdrop leaving';
  ghost.inert = true;
  ghost.setAttribute('aria-hidden', 'true');
  ghost.append(box.cloneNode(true));
  for (const el of ghost.querySelectorAll('[id]')) el.removeAttribute('id');
  document.body.append(ghost);
  const body = ghost.querySelector('.onboard-body, .sheet-body');
  if (body) body.scrollTop = scrollTop;
  const gone = () => ghost.remove();
  ghost.addEventListener('animationend', (e) => { if (e.target === ghost) gone(); });
  setTimeout(gone, 400);
}

// Open dialogs, topmost last. A confirmation can sit on a settings pop-up; only the top one
// takes keys and focus.
const modalStack = [];
const isTopModal = (dialog) => modalStack[modalStack.length - 1] === dialog;

// Native modal dialogs live in the top layer and make the rest of the document inert.
// Keep the opening focus target stable across action and step updates.
function useModal(open, busy, onCancel, step, go) {
  const ref = useRef(null);
  const latest = useRef(null);
  latest.current = { busy, onCancel, go, step };
  const focusStart = () => {
    const dialog = ref.current;
    const target = dialog?.querySelector?.('.sheet-body [data-autofocus]') || dialog?.querySelector?.('[data-autofocus]')
      || dialog?.querySelector?.('[aria-selected="true"], .modal-foot button:not(:disabled)');
    (target || dialog)?.focus?.();
  };
  useLayoutEffect(() => {
    const dialog = ref.current;
    if (!open || !dialog?.showModal) return;
    const opener = document.activeElement;
    dialog.showModal();
    modalStack.push(dialog);
    focusStart();
    const cancel = (e) => {
      e.preventDefault();
      if (!latest.current.busy) latest.current.onCancel?.();
    };
    const keydown = (e) => {
      if (!isTopModal(dialog)) return;
      const { go, step } = latest.current;
      if (e.key === 'Escape') return cancel(e);
      if (go && !e.target.matches('input, textarea, select, [role="slider"]') &&
          (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
        e.preventDefault();
        go(step + (e.key === 'ArrowRight' ? 1 : -1));
      }
      if (e.key !== 'Tab') return;
      e.preventDefault();
      const items = [...dialog.querySelectorAll('button, a[href], input, select, textarea, summary, [tabindex], [contenteditable]')]
        .filter((el) => el.tabIndex >= 0 && !el.matches(':disabled') && el.getClientRects().length);
      if (!items.length) return dialog.focus();
      const i = items.indexOf(document.activeElement);
      const next = i < 0 ? (e.shiftKey ? items.length - 1 : 0) : (i + (e.shiftKey ? -1 : 1) + items.length) % items.length;
      items[next].focus();
    };
    let scrollTop = 0;
    const scrolled = (e) => { if (e.target.matches?.('.onboard-body, .sheet-body')) scrollTop = e.target.scrollTop; };
    dialog.addEventListener('cancel', cancel);
    dialog.addEventListener('scroll', scrolled, true);
    document.addEventListener('keydown', keydown);
    return () => {
      document.removeEventListener('keydown', keydown);
      dialog.removeEventListener('cancel', cancel);
      dialog.removeEventListener('scroll', scrolled, true);
      modalStack.splice(modalStack.indexOf(dialog), 1);
      dialog.close();
      fadeOutCopy(dialog, scrollTop);
      const fallback = document.querySelector('.tabs [aria-current="page"], .ws-item.on');
      const usable = opener?.isConnected && !opener.disabled && opener !== document.body && opener.getClientRects().length > 0;
      (usable ? opener : fallback)?.focus();
    };
  }, [open]);
  useLayoutEffect(() => {
    if (open && ref.current?.open) focusStart();
  }, [step]);
  useLayoutEffect(() => {
    const dialog = ref.current;
    if (dialog?.open && isTopModal(dialog) && (!dialog.contains(document.activeElement) || document.activeElement.disabled)) focusStart();
  });
  return ref;
}

export function ConfirmDialog({
  open, title, body, warning, error, confirmLabel = 'Confirm', cancelLabel = 'Cancel',
  confirmId, cancelId, tone = 'danger', busy = false, onConfirm, onCancel,
}) {
  const dialogRef = useModal(open, busy, onCancel);
  if (!open) return null;
  return html`<dialog class="modal-backdrop" tabIndex="-1" ref=${dialogRef} role="alertdialog" aria-modal="true"
    aria-labelledby="confirm-dialog-title" aria-describedby="confirm-dialog-body" onClick=${(e) => {
    if (e.target === e.currentTarget && !busy) onCancel?.();
  }}>
    <div class="modal-dialog confirm-dialog">
      <h2 id="confirm-dialog-title">${title}</h2>
      <div id="confirm-dialog-body" class="note">${body}</div>
      ${warning && html`<p class="notice confirm-warning" role="status">${warning}</p>`}
      ${error && html`<p class="err" role="alert">${error}</p>`}
      <div class="modal-foot">
        <button type="button" id=${cancelId} disabled=${busy} onClick=${() => !busy && onCancel?.()}>${cancelLabel}</button>
        <button type="button" id=${confirmId} class=${tone === 'danger' ? 'danger' : 'main'} disabled=${busy} onClick=${() => !busy && onConfirm?.()}>${confirmLabel}</button>
      </div>
    </div>
  </dialog>`;
}

// A focused pop-up for settings and occasional tasks: a title, one body that scrolls, and a foot
// with its buttons. With onSubmit it is a form. An error that was there before it opened stays
// on the page behind it; one that comes up while it is open shows here too.
export function Sheet({ open = true, id, title, busy = false, error = '', onClose, onSubmit, foot, children }) {
  const dialogRef = useModal(open, busy, onClose);
  const before = useRef(error);
  if (!open || !error) before.current = error;
  if (!open) return null;
  const Box = onSubmit ? 'form' : 'div';
  return html`<dialog class="modal-backdrop" tabIndex="-1" ref=${dialogRef} role="dialog" aria-modal="true"
    aria-labelledby="sheet-title" onClick=${(e) => { if (e.target === e.currentTarget && !busy) onClose?.(); }}>
    <${Box} class="modal-dialog sheet" id=${id} onSubmit=${onSubmit}>
      <header class="sheet-head">
        <h2 class="grow" id="sheet-title" tabIndex="-1" data-autofocus>${title}</h2>
        <button type="button" class="small ghost sheet-close" aria-label="Close" disabled=${busy} onClick=${() => onClose?.()}>×</button>
      </header>
      <div class="sheet-body">${children}</div>
      ${error && error !== before.current && html`<p class="err modal-error" role="alert">${error}</p>`}
      ${foot && html`<div class="sheet-foot">${foot}</div>`}
    <//>
  </dialog>`;
}

// --- Optimistic ShareSwitch --------------------------------------------------------------

export function ShareSwitch({ checked, label, busy = false, onToggle }) {
  const [optimistic, setOptimistic] = useState(null);
  const [pending, setPending] = useState(false);
  const [shaking, setShaking] = useState(false);

  useEffect(() => {
    if (optimistic !== null && Boolean(checked) === optimistic) {
      setOptimistic(null);
    }
  }, [checked, optimistic]);

  const current = optimistic !== null ? optimistic : Boolean(checked);
  const click = async () => {
    if (busy || pending) return;
    const next = !current;
    setOptimistic(next);
    setPending(true);
    try {
      const ok = await onToggle?.(next);
      if (ok === false) {
        setOptimistic(null);
        setShaking(true);
        setTimeout(() => setShaking(false), 280);
      }
    } catch {
      setOptimistic(null);
      setShaking(true);
      setTimeout(() => setShaking(false), 280);
    } finally {
      setPending(false);
    }
  };

  return html`<button type="button" class=${`share-switch${shaking ? ' shake' : ''}`} role="switch"
    aria-checked=${String(current)} aria-label=${label} disabled=${busy || pending}
    onClick=${click}>
    <span aria-hidden="true">Share</span><span class="switch-track" aria-hidden="true"></span>
    <span class="switch-state" aria-hidden="true">${current ? 'On' : 'Off'}</span>
  </button>`;
}

// --- Circle Role Helpers & RoleBadge -----------------------------------------------------

export function circleRole(view) {
  if (view?.role && ['admin', 'co_admin', 'member', 'unknown'].includes(view.role)) return view.role;
  return 'unknown';
}

export function circleCapabilities(view) {
  const can = view?.can || {};
  return {
    // Pre-governance circles support local invitations but no admin operations.
    invite: can.invite ?? view?.can_invite ?? (!!view?.configured && !view.role && !view.can),
    edit_policy: ['admin', 'co_admin'].includes(view?.role) && can.edit_policy === true,
    manage_admins: view?.role === 'admin' && can.manage_admins === true,
  };
}

function roleLabel(role) {
  if (role === 'admin') return 'Admin';
  if (role === 'co_admin') return 'Co-admin';
  if (role === 'member') return 'Member';
  if (role === 'unknown') return 'No admin';
  return 'Member';
}

export function peerDisplayName(peer) {
  if (!peer) return '';
  const local = sanitizeUntrustedText(peer.label);
  if (local) return local;
  const remote = sanitizeUntrustedText(peer.remote_name);
  if (remote) return remote;
  return sanitizeUntrustedText(peer.id).slice(0, 12);
}

// The name a friend first used here, once it no longer matches what they are called now.
export function peerJoinedAs(peer) {
  const joined = sanitizeUntrustedText(peer?.joined_name);
  return joined && joined !== sanitizeUntrustedText(peer.remote_name) && joined !== peerDisplayName(peer) ? joined : '';
}

function JoinedAs({ name }) {
  return html`<span class="joined-as">joined as “<bdi>${name}</bdi>”</span>`;
}

function Identity({ person }) {
  const id = sanitizeUntrustedText(person.id);
  const joined = peerJoinedAs(person);
  const rawName = sanitizeUntrustedText(person.label) || sanitizeUntrustedText(person.remote_name);
  const name = rawName && rawName !== id && rawName !== id.slice(0, 12) ? rawName : '';
  return html`<div class="circle-identity">
    ${name && html`<bdi>${name}</bdi>`}
    ${joined && html`<${JoinedAs} name=${joined} />`}
    <details><summary><bdi dir="ltr">${id.slice(0, 12)}</bdi></summary>
      <code><bdi dir="ltr">${id}</bdi></code>
    </details>
  </div>`;
}

export function RoleBadge({ role }) {
  const r = ['admin', 'co_admin', 'member', 'unknown'].includes(role) ? role : 'member';
  const title = r === 'admin'
    ? 'Circle Admin — creates invites & publishes signed welcome/recommendations'
    : r === 'co_admin'
      ? 'Circle Co-admin — creates invites & updates signed welcome/recommendations'
      : r === 'unknown'
        ? 'Legacy circle — no admin recorded yet'
        : 'Circle Member — uses and optionally contributes to the pool';
  if (r === 'admin') {
    return html`<span class="role-badge admin" data-role="admin" title=${title}><svg class="role-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 1.75 13.25 4v4.1c0 3.1-2.2 5.45-5.25 6.4-3.05-.95-5.25-3.3-5.25-6.4V4L8 1.75Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M8 5.4l.75 1.55 1.7.25-1.22 1.18.29 1.68L8 9.26l-1.52.8.29-1.68L5.55 7.2l1.7-.25L8 5.4Z" fill="currentColor"/></svg>Admin</span>`;
  }
  if (r === 'co_admin') {
    return html`<span class="role-badge co-admin" data-role="co_admin" title=${title}><svg class="role-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 1.75 13.25 4v4.1c0 3.1-2.2 5.45-5.25 6.4-3.05-.95-5.25-3.3-5.25-6.4V4L8 1.75Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M5.6 8.1 7.2 9.7 10.6 6.3" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>Co-admin</span>`;
  }
  if (r === 'unknown') {
    return html`<span class="role-badge unknown" data-role="unknown" title=${title}><svg class="role-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="5.5" stroke="currentColor" stroke-width="1.4"/><path d="M8 5.3v3.2m0 2.1v.2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>No admin</span>`;
  }
  return html`<span class="role-badge member" data-role="member" title=${title}><svg class="role-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="5.5" r="2.5" stroke="currentColor" stroke-width="1.4"/><path d="M3.25 13.25c.6-2.2 2.4-3.5 4.75-3.5s4.15 1.3 4.75 3.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>Member</span>`;
}

const pct = (v) => (v == null ? '-' : `${Math.round(v * 10) / 10}%`);
const tokens = (n) => (n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : `${n || 0}`);
function Ago({ t }) {
  const now = Date.now() / 1000;
  const s = Math.max(0, now - t);
  const unit = s < 5400 ? 60 : 3600;
  useDeadline(now, [t + Math.max(90, (Math.round(s / unit) + 0.5) * unit), t + 5400]);
  return s < 90 ? 'just now' : s < 5400 ? `${Math.round(s / 60)} min ago` : `${Math.round(s / 3600)} h ago`;
}
const clock = (t) => new Date(t * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
// A time up to a week ahead, in local time: "Tue 09:30".
const when = (t) => new Date(t * 1000).toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit' });
const dateWhen = (t) => new Date(t * 1000).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

async function copy(text) {
  try {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (_) { /* fall back */ }
  if (typeof document === 'undefined' || !document.body) return false;
  const t = document.createElement('textarea');
  t.value = text; document.body.append(t); t.select();
  const ok = typeof document.execCommand === 'function' ? document.execCommand('copy') : false;
  t.remove();
  return ok;
}

function Copy({ text, label = 'Copy', ariaLabel, toastLabel }) {
  const [state, setState] = useState('idle');
  const onCopy = async () => {
    const ok = await copy(text);
    setState(ok ? 'done' : 'fail');
    toast(ok ? (toastLabel || 'Copied to clipboard') : 'Clipboard blocked — reveal and copy manually', { tone: ok ? 'ok' : 'warn' });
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
function Cmd({ text, shown, id, block, copyLabel, toastLabel }) {
  const masked = shown != null && shown !== text && String(shown).includes('••••');
  const resolvedToast = toastLabel || (masked ? 'Copied with local key' : undefined);
  return html`<div class=${`cmd${block ? ' block' : ''}`} id=${id}><code>${shown ?? text}</code><${Copy} text=${text} ariaLabel=${copyLabel || `Copy ${shown || text}`} toastLabel=${resolvedToast} /></div>`;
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
  awaiting_friends: ['warn', 'Waiting for friends'],
  connected_no_logins: ['warn', 'Sign in to share'],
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

export function describeCircleStatus(view, uiStatus = null) {
  if (!view?.running) return ['mute', 'Stopped'];
  if (view.external) return ['ok', `Running via CLI (:${view.port})`];
  const hasProviders = (view.providers || []).length > 0;
  const offering = (view.offering_providers || []).length > 0;
  const accounts = view.accounts || [];
  if (view.paused && hasProviders) return ['warn', 'Paused'];
  if (hasProviders) {
    if (!offering) {
      if (accounts.some((a) => a.enabled && a.state === 'benched')) return ['warn', 'Rate-limited (429)'];
      if (accounts.some((a) => a.enabled && a.state === 'limited')) return ['warn', 'At quota cap'];
      if (accounts.some((a) => a.enabled && a.state === 'duplicate')) return ['warn', 'Shared elsewhere'];
    }
    const hasReady = (view.ready_logins || []).length > 0 || accounts.some((a) => a.enabled && a.found);
    const hasConsumers = (view.peers || []).some((p) => p.approved && p.may_consume);
    if (uiStatus === 'awaiting_friends' || (hasReady && !hasConsumers)) return ['warn', 'Waiting for friends'];
    if (!offering) {
      if (uiStatus && STATUS_PILL[uiStatus]) return STATUS_PILL[uiStatus];
      if (!hasReady) return ['warn', 'Sign in to share'];
      return ['warn', 'At quota cap'];
    }
    return ['ok', 'Sharing'];
  }
  return ['ok', 'Ready'];
}

// --- Private Circles -------------------------------------------------------------------

// The name you choose for yourself: the same field when you create, join, or read the guide.
function YourName({ id, value, onInput, hint, placeholder = 'Alex', disabled = false }) {
  return html`<label class="field your-name"><span class="field-top">Your name<em id=${`${id}-hint`}>${hint}</em></span>
    <input type="text" id=${id} maxLength="40" autoComplete="off" spellcheck="false" placeholder=${placeholder}
      aria-label="Your name" aria-describedby=${`${id}-hint`} disabled=${disabled} value=${value}
      onInput=${(e) => onInput(e.target.value)} /></label>`;
}

// Only a circle run by an older terminal process cannot take a name.
const canSetMyName = (view) => typeof view?.my_name === 'string' || !view?.external;

// mode: 'ask' when no name is set yet, 'edit' to change one. It is fixed while the pop-up is open.
export function CircleNameSheet({ mode, view, fallback = '', busy = false, error = '', onSave, onClose }) {
  const [draft, setDraft] = useState(null);
  useLayoutEffect(() => setDraft(null), [mode]);
  const saved = sanitizeUntrustedText(view?.my_name);
  const joined = sanitizeUntrustedText(view?.joined_name);
  const editing = mode === 'edit';
  const value = draft ?? (saved || sanitizeUntrustedText(fallback));
  const clean = sanitizeUntrustedText(value);
  const ready = !busy && !!clean && clean !== saved;
  const showsJoined = !!(joined && clean && clean !== joined);
  const revertsJoined = !!(joined && clean && clean === joined && saved && saved !== joined);
  return html`<${Sheet} open=${!!mode} id="circle-name-sheet" title=${editing ? 'Edit your name' : 'What should friends call you?'}
    busy=${busy} error=${error} onClose=${onClose}
    onSubmit=${(e) => { e.preventDefault(); if (ready) onSave(clean); }}
    foot=${html`<button type="button" class="ghost" disabled=${busy} onClick=${() => !busy && onClose()}>${editing ? 'Cancel' : 'Not now'}</button>
      <button type="submit" class="main" disabled=${!ready}>${busy ? 'Saving…' : 'Save name'}</button>`}>
    <p class="note" id="circle-name-note">${editing
      ? html`Updates automatically for friends you’ve both approved.${showsJoined
        ? html` Friends without a local nickname for you may also see that you joined as “<bdi>${joined}</bdi>”.`
        : revertsJoined
          ? html` Matches your original name “<bdi>${joined}</bdi>” — the joined-as note will clear.`
          : ''}`
      : view?.role === 'admin'
        ? 'Shown automatically once you and a friend both approve. Founder names also appear on invite previews.'
        : 'Shown automatically once you and a friend both approve.'}</p>
    <input type="text" id="circle-my-name" data-autofocus maxLength="40" autoComplete="off" spellcheck="false" placeholder="Alex"
      aria-label="Your name" aria-describedby="circle-name-note" disabled=${busy} value=${value}
      onInput=${(e) => { if (!busy) setDraft(e.target.value); }} />
  <//>`;
}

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

function CircleLimits({ idPrefix, value, set, errors = {}, hint = true }) {
  const fields = [
    ['five_hours', '5-hour tokens', 1_000_000_000],
    ['week', 'Weekly tokens', 1_000_000_000],
  ];
  return html`<div>
    <div class="circle-limits">${fields.map(([key, title, max]) => {
      const errId = `${idPrefix}-${key}-err`;
      const hasErr = !!errors[key];
      const n = Number(value[key]);
      return html`<label class="field"><span class="field-top">${title}${!hasErr && n >= 1000 && html` <em class="num">${tokens(n)}</em>`}</span>
        <input type="number" inputMode="numeric" min="0" max=${max} step="1"
          value=${value[key] ?? ''} aria-invalid=${hasErr ? 'true' : 'false'}
          aria-describedby=${hasErr ? errId : null}
          onInput=${(e) => { const nextVal = e.target.value; set((prev) => ({ ...prev, [key]: nextVal })); }} />
        ${hasErr && html`<span id=${errId} class="field-err" role="alert">${errors[key]}</span>`}
      </label>`;
    })}</div>
    ${hint && html`<p class="note">Rolling token windows across requests (0 disables sharing for that window).</p>`}
  </div>`;
}

// Wake just the component displaying a changing time. Always read the wall clock on render.
function useDeadline(now, deadlines) {
  const [, refresh] = useState(0);
  const next = Math.min(...deadlines.filter((t) => t > now));
  useEffect(() => {
    if (!Number.isFinite(next) || typeof document === 'undefined' || !document.addEventListener) return;
    const update = () => { if (!isDocHidden()) refresh((n) => n + 1); };
    let timer;
    const schedule = () => {
      const delay = Math.ceil(next * 1000 - Date.now());
      if (delay <= 0) update();
      else timer = setTimeout(schedule, Math.min(2147483647, delay));
    };
    schedule();
    document.addEventListener('visibilitychange', update);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', update);
    };
  }, [next]);
}

function nextAge(ts, now) {
  if (!ts) return null;
  const age = now - ts;
  const unit = age < 60 ? 1 : age < 3600 ? 60 : age < 86400 ? 3600 : 86400;
  return ts + (Math.floor(age / unit) + 1) * unit;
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
    ${limit > 0 && html`<div class="meter-track"><span class=${`meter-fill ${tone}`} style=${`--p:${(pct / 100).toFixed(4)}`}></span></div>`}
  </div>`;
}

// Use Pool changes only the routing direction. Keep any custom limits set during pairing.
function enableUsePool(peer, revision) {
  return {
    op: 'approve',
    id: peer.id,
    label: sanitizeUntrustedText(peer.label), // a nickname only if there is one, so their own name keeps updating
    phrase: peer.phrase,
    expected_revision: revision,
    may_consume: !!peer.approved && !!peer.may_consume,
    may_receive_prompts: true,
    custom_limits: !!peer.custom_limits,
    ...(peer.custom_limits ? { limits: peer.limits } : {}),
  };
}

export function CircleFriend({ peer, circleLimits, revision, run, busy, nowSec = Math.floor(Date.now() / 1000), canManageAdmins = false, coAdmin = false, error = '', draftKey = '', draftStore = null }) {
  const savedDraft = useRef(draftKey && draftStore ? (draftStore.get(draftKey) || null) : null);
  const [share, setShare] = useState(() => (savedDraft.current ? savedDraft.current.share : (!!peer.approved && !!peer.may_consume)));
  const [receive, setReceive] = useState(() => (savedDraft.current ? savedDraft.current.receive : !!peer.may_receive_prompts));
  const [customLimits, setCustomLimits] = useState(() => (savedDraft.current ? savedDraft.current.customLimits : !!peer.custom_limits));
  const [limits, setLimits] = useState(() => (savedDraft.current ? savedDraft.current.limits : limitsToDraft(peer.limits)));
  const [verified, setVerified] = useState(false);
  const [label, setLabel] = useState(() => (savedDraft.current ? savedDraft.current.label : sanitizeUntrustedText(peer.label)));
  const [hasUserEdit, setHasUserEdit] = useState(() => Boolean(savedDraft.current));
  const [conflict, setConflict] = useState(false);
  const [confirmRevoke, setConfirmRevoke] = useState(false);
  const [confirmTransfer, setConfirmTransfer] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const lastRev = useRef(savedDraft.current ? savedDraft.current.lastRev : revision);
  const id = peer.id;

  const baseShare = !!peer.approved && !!peer.may_consume;
  const baseReceive = !!peer.may_receive_prompts;
  const baseCustom = !!peer.custom_limits;
  const baseLimits = limitsToDraft(peer.limits);
  const baseLabel = sanitizeUntrustedText(peer.label);
  const revokedByRemote = !!peer.revoked_by_remote;
  const peerRole = coAdmin ? 'co_admin' : peer.role && ['admin', 'co_admin', 'member'].includes(peer.role)
    ? peer.role
    : null;
  const canSetRole = canManageAdmins && peerRole !== 'admin' && (peerRole || !peer.is_admin);

  const isDirty = hasUserEdit && (
    share !== baseShare ||
    receive !== baseReceive ||
    customLimits !== baseCustom ||
    label !== baseLabel ||
    (customLimits && (
      String(limits.five_hours ?? '').trim() !== baseLimits.five_hours ||
      String(limits.week ?? '').trim() !== baseLimits.week
    ))
  );

  // Close stale dialogs immediately if the peer revokes remotely or admin authority lapses.
  useEffect(() => {
    if (!revokedByRemote) return;
    setSettingsOpen(false);
    setConfirmTransfer(false);
    if (draftKey) draftStore?.delete(draftKey);
  }, [revokedByRemote, draftKey]);

  useEffect(() => {
    if (!canSetRole) setConfirmTransfer(false);
  }, [canSetRole]);

  // Keep untouched (or reverted) forms in sync with saved policy; warn instead of clobbering dirty edits.
  useEffect(() => {
    const revChanged = revision != null && lastRev.current != null && revision !== lastRev.current;
    if (!isDirty) {
      setShare(baseShare);
      setReceive(baseReceive);
      setCustomLimits(baseCustom);
      setLimits(baseLimits);
      setLabel(baseLabel);
      setHasUserEdit(false);
      setConflict(false);
      lastRev.current = revision;
      if (draftKey) draftStore?.delete(draftKey);
    } else if (revChanged) {
      setConflict(true);
    }
  }, [revision, peer.approved, peer.may_consume, peer.may_receive_prompts, peer.custom_limits, peer.label, peer.limits?.five_hours, peer.limits?.week, peer.limits?.slots, isDirty]);

  // Persist dirty member drafts synchronously across workspace/tab switches with their original conflict token.
  useLayoutEffect(() => {
    if (!draftKey || !draftStore) return;
    if (isDirty && !revokedByRemote) {
      draftStore.set(draftKey, { share, receive, customLimits, limits, label, lastRev: lastRev.current });
    } else {
      draftStore.delete(draftKey);
    }
  }, [draftKey, draftStore, isDirty, revokedByRemote, share, receive, customLimits, limits, label]);

  const reloadLatest = () => {
    if (draftKey) draftStore?.delete(draftKey);
    setShare(baseShare);
    setReceive(baseReceive);
    setCustomLimits(baseCustom);
    setLimits(baseLimits);
    setLabel(baseLabel);
    setHasUserEdit(false);
    setConflict(false);
    lastRev.current = revision;
  };

  const check = (share && customLimits)
    ? validateCircleLimits(limits)
    : { ok: true, errors: {}, limits: peer.limits };
  const displayName = peerDisplayName(peer);
  const save = async (force = false) => {
    if (!check.ok || !run || busy) return;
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
      if (draftKey) draftStore?.delete(draftKey);
      setHasUserEdit(false);
      setConflict(false);
      lastRev.current = revision != null ? revision + 1 : null;
      setSettingsOpen(false);
      const savedName = sanitizeUntrustedText(label) || sanitizeUntrustedText(peer.remote_name);
      toast(peer.approved ? `Saved settings for ${savedName || displayName}` : `${savedName || 'Friend'} approved`, { tone: 'ok' });
    }
  };

  const served5h = peer.served_5h ?? 0;
  const servedWeek = peer.served_week ?? peer.served ?? 0;
  const activeSlots = peer.active ?? 0;
  const effectiveLimits = peer.custom_limits ? peer.limits : (circleLimits || peer.limits);
  const byProv = Object.entries(peer.by_provider || {}).filter(([, st]) => (st?.week || 0) > 0);
  const myOffers = peer.my_offers || [];

  const incomingSummary = `${peer.may_consume ? 'Contribute on' : 'Contribute off'} · ${peer.may_receive_prompts ? 'Use Pool on' : 'Use Pool off'}${peer.custom_limits ? ` · 5h ${tokens(peer.limits?.five_hours || 0)} / week ${tokens(peer.limits?.week || 0)}` : ' · circle pool'}`;

  const directions = html`<div class="circle-directions">
    <label class="check"><span><b>Contribute to Pool</b><span class="sub">This friend can use the accounts you share, up to your limits.</span></span>
      <input type="checkbox" role="switch" disabled=${busy} checked=${share} onChange=${(e) => { if (busy) return; setShare(e.target.checked); setHasUserEdit(true); }} /></label>
    <label class="check"><span><b>Use Pool</b><span class="sub">Your requests run on this friend’s accounts, so their computer sees your prompts and code and returns tool calls.</span></span>
      <input type="checkbox" role="switch" disabled=${busy} checked=${receive} onChange=${(e) => { if (busy) return; setReceive(e.target.checked); setHasUserEdit(true); }} /></label>
  </div>`;
  const remoteName = sanitizeUntrustedText(peer.remote_name);
  const nameField = html`<label class="field">Friend’s name on this computer<input type="text" maxLength="40" disabled=${busy} value=${label} placeholder=${remoteName || id.slice(0, 12)}
    onInput=${(e) => { if (busy) return; setLabel(e.target.value); setHasUserEdit(true); }} />
    ${peer.approved && remoteName && html`<span class="sub">Only you see this. Leave it empty to show the name they chose, “<bdi>${remoteName}</bdi>”.</span>`}</label>`;
  const conflictNotice = conflict && html`<div class="notice" role="alert">
    <div class="grow">
      <div>Saved settings for ${displayName} changed elsewhere while you were editing.</div>
      <div class="sub">Saved now: ${incomingSummary}</div>
    </div>
    <button type="button" class="small" onClick=${reloadLatest}>Reload latest</button>
  </div>`;

  const statusTone = revokedByRemote ? 'bad' : (peer.status?.startsWith('Ready') ? 'ok' : '');
  const statusText = revokedByRemote ? 'Removed by peer' : peer.status;
  const head = html`<header class="circle-friend-head">
    <div class="grow"><${Identity} person=${peer} /></div>
    ${peerRole && html`<${RoleBadge} role=${peerRole} />`}
    ${activeSlots > 0 && html`<${Pill} tone="live">${activeSlots} active<//>`}
    <span class=${`pill ${statusTone}`}>${statusText}</span>
    <span class="friend-actions">
      ${peer.approved && !revokedByRemote && html`<button type="button" class="small" aria-haspopup="dialog" aria-label=${`Member settings for ${displayName}`} onClick=${() => setSettingsOpen(true)}>Settings</button>`}
      <button type="button" class="small ghost revoke" disabled=${busy} onClick=${() => setConfirmRevoke(true)}>Revoke</button>
    </span></header>`;
  const revokeDialog = html`<${ConfirmDialog}
    open=${confirmRevoke}
    title=${`Revoke ${displayName}?`}
    body=${html`Remove this friend from this circle on your computer?<${Identity} person=${peer} /> Your direct link closes immediately and they will need a new invite to pair with you again.`}
    warning=${peerRole === 'co_admin' ? 'Revoking this link leaves their co-admin role intact. Remove the role separately in the co-admin roster.' : null}
    confirmLabel=${busy ? 'Revoking…' : 'Confirm revoke'}
    busy=${busy}
    onCancel=${() => setConfirmRevoke(false)}
    onConfirm=${async () => {
      const ok = await run?.({ op: 'revoke', id });
      setConfirmRevoke(false);
      if (ok) {
        if (draftKey) draftStore?.delete(draftKey);
        toast(`Revoked ${displayName}`, { tone: 'info' });
      }
    }} />`;
  const removedNotice = revokedByRemote && html`<div class="notice" role="status">
    <span class="grow"><b><bdi>${displayName}</bdi></b> removed you from their circle on their side. Revoke them here to clear this entry, or ask for a new invite.</span>
  </div>`;

  // The four words stay in the open: pairing is never verified behind another click.
  if (!peer.approved) {
    const nickname = sanitizeUntrustedText(label);
    return html`<section class="card friend-pending">
      ${head}
      ${revokeDialog}
      ${removedNotice}
      ${conflictNotice}
      <div class="circle-verify">
        <p>Compare these words on a call or in person. If they differ, revoke this friend.</p>
        <strong>${peer.phrase}</strong>
        <label class="check-inline"><input type="checkbox" checked=${verified} onChange=${(e) => setVerified(e.target.checked)} /> All four words match</label>
      </div>
      ${directions}
      <div class="row">
        <button type="button" class="main" disabled=${busy || !check.ok || !verified} onClick=${() => save(conflict)}>
          ${conflict ? 'Overwrite saved permissions' : 'Approve friend'}</button>
      </div>
      <details class="login-options"><summary>Optional local nickname${nickname && html`: <bdi>${nickname}</bdi>`}</summary>
        <p class="note">Their chosen name appears automatically once both sides approve.</p>
        ${nameField}
      </details>
    </section>`;
  }

  const facts = [
    peer.offers?.length ? `Offering you: ${peer.offers.map((p) => NAMES[p]).join(' · ')}` : 'Nothing offered to you yet',
    peer.may_consume && (myOffers.length ? `You share: ${myOffers.map((p) => NAMES[p]).join(' · ')}` : 'Not offering yet'),
    peer.last_active_at && `last used ${formatRelativeAge(peer.last_active_at, nowSec)}`,
  ].filter(Boolean).join(' · ');
  return html`<article class="friend" aria-label=${displayName}>
    ${head}
    ${revokeDialog}
    ${removedNotice}
    <p class="note">${!peer.may_consume && !peer.may_receive_prompts ? 'Paired — neither direction is enabled yet. ' : ''}${facts}</p>
    ${!revokedByRemote && isDirty && html`<p class="note t-warn" role="status">${conflict ? 'Saved settings changed while you were editing — open Settings to resolve.' : 'You have unsaved settings for this friend.'}</p>`}
    ${!revokedByRemote && peer.offers?.length > 0 && !peer.may_receive_prompts && html`
      <div class="notice" role="status">
        <span class="grow"><bdi>${displayName}</bdi> is offering ${peer.offers.map((p) => NAMES[p]).join(' · ')}, but <b>Use Pool</b> is off. Enabling it lets their computer receive prompts and code and return tool calls.</span>
        <button type="button" class="small" disabled=${busy} onClick=${async () => {
          const ok = await run?.(enableUsePool(peer, revision));
          if (ok) toast(`Use Pool enabled for ${displayName}`, { tone: 'ok' });
        }}>Enable</button>
      </div>
    `}
    ${peer.may_consume && !myOffers.length && peer.my_offer_reason && html`
      <p class="note t-warn" role="status">${peer.my_offer_reason}</p>
    `}
    ${(peer.may_consume || servedWeek > 0) && html`<div class="circle-friend-usage">
      <${UsageBar} label="5-hour used" used=${served5h} limit=${effectiveLimits?.five_hours ?? 0} />
      <${UsageBar} label="Weekly used" used=${servedWeek} limit=${effectiveLimits?.week ?? 0} />
    </div>`}
    <${Sheet} open=${settingsOpen && !revokedByRemote} title="Member settings" busy=${busy} error=${error} onClose=${() => setSettingsOpen(false)}
      foot=${html`
        ${isDirty && html`<button type="button" class="ghost" disabled=${busy} onClick=${reloadLatest}>Discard edits</button>`}
        <button type="button" class="main push" disabled=${busy || !check.ok || !(isDirty || conflict)} onClick=${() => save(conflict)}>
          ${conflict ? 'Overwrite saved permissions' : 'Save member settings'}</button>`}>
      <${Identity} person=${peer} />
      ${conflictNotice}
      <fieldset class="sheet-fields" disabled=${busy}>
        ${directions}
        ${share && html`<div class="circle-custom-limits">
          <label class="check-inline"><input type="checkbox" disabled=${busy} checked=${customLimits} onChange=${(e) => { if (busy) return; setCustomLimits(e.target.checked); setHasUserEdit(true); }} /> Use custom token limits for ${displayName}</label>
          ${customLimits
            ? html`<${CircleLimits} idPrefix=${`peer-${id.slice(0, 8)}`} value=${limits} set=${(next) => { if (busy) return; setLimits(next); setHasUserEdit(true); }} errors=${check.errors} />`
            : html`<p class="note">Off: this friend shares the circle’s pool caps.</p>`}
        </div>`}
        ${nameField}
      </fieldset>
      ${servedWeek > 0 && html`<p class="note"><b>${tokens(servedWeek)}</b> tokens served to ${displayName} this week${peer.served_requests_week ? ` (${peer.served_requests_week} req)` : ''}, limited by ${peer.custom_limits ? 'a custom cap' : 'the circle pool cap'}.${byProv.length > 0 ? ` ${byProv.map(([p, st]) => `${NAMES[p] || p}: ${tokens(st.week)}`).join(' · ')}` : ''}</p>`}
      ${canSetRole && html`<div class="circle-admin-actions">
        <span class="sub grow">Circle admin role</span>
        ${peerRole === 'co_admin'
          ? html`<button type="button" class="small" disabled=${busy} onClick=${async () => {
              const ok = await run?.({ op: 'admin_remove', id });
              if (ok) toast(`Removed ${displayName} as co-admin`, { tone: 'info' });
            }}>Remove co-admin</button>`
          : html`<button type="button" class="small" disabled=${busy} onClick=${async () => {
              const ok = await run?.({ op: 'admin_add', id });
              if (ok) toast(`${displayName} promoted to co-admin`, { tone: 'ok' });
            }}>Make co-admin</button>`}
        <button type="button" class="small danger" disabled=${busy} onClick=${() => setConfirmTransfer(true)}>Transfer admin…</button>
      </div>`}
    <//>
    <${ConfirmDialog}
      open=${confirmTransfer && !revokedByRemote && canSetRole}
      title=${`Transfer admin to ${displayName}?`}
      body=${html`Hand over root admin control of this circle to this friend?<${Identity} person=${peer} />`}
      warning="This handoff is irreversible once confirmed. You will become a regular member after they publish the next grant."
      confirmLabel=${busy ? 'Transferring…' : 'Transfer admin'}
      busy=${busy}
      onCancel=${() => setConfirmTransfer(false)}
      onConfirm=${async () => {
        const ok = await run?.({ op: 'admin_transfer', id, confirm: true });
        setConfirmTransfer(false);
        if (ok) toast(`Admin transfer initiated to ${displayName}`, { tone: 'info' });
      }} />
  </article>`;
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
    <div class="stop-slider" style=${`--cap:${val}%`}>
      <div class="meter-track">${pct != null && html`<span class=${`meter-fill ${atLimit ? 'bad' : pct >= val - 10 ? 'warn' : 'ok'}`} style=${`--p:${(pct / 100).toFixed(4)}`}></span>`}</div>
    <input type="range" min="5" max="100" step="5" value=${val} disabled=${disabled}
      aria-label=${`${label} stop-at percentage`} aria-valuetext=${`Stop sharing at ${val}%${pct != null ? `, ${Math.round(pct)}% used now` : ''}`}
      onInput=${(e) => { setDragging(true); setVal(Number(e.target.value)); }}
      onChange=${(e) => { const n = Number(e.target.value); setDragging(false); setVal(n); onCommit(n); }} />
    </div>
  </div>`;
}

function CircleAccountRow({ account: a, circleName, busy, run, nowSec, onTouched }) {
  const pill = CIRCLE_ACCOUNT_PILL[a.state] || ['mute', a.state || 'Off'];
  const benchLeft = a.bench_until ? Math.max(0, Math.floor(a.bench_until - nowSec)) : 0;
  const pillText = a.state === 'benched' && benchLeft > 0 ? `429 · ${benchLeft}s` : pill[1];
  const q = a.quota || null;
  const usesNativeQuota = a.provider === 'antigravity' && q && (q.groups?.length || q.buckets?.length);
  const expired = a.expires != null && a.expires <= nowSec;

  const updateAccount = async (patch) => {
    onTouched(a.id);
    const ok = await run({ op: 'account', id: a.id, provider: a.provider, ...patch });
    if (ok && 'enabled' in patch) {
      toast(patch.enabled
        ? `Sharing ${a.name || NAMES[a.provider] || a.provider}${circleName ? ` in ${circleName}` : ''}`
        : `Stopped sharing ${a.name || NAMES[a.provider] || a.provider}`, { tone: 'ok' });
    } else if (ok && 'paused' in patch) {
      toast(patch.paused ? `Paused ${a.name || NAMES[a.provider]}` : `Resumed ${a.name || NAMES[a.provider]}`, { tone: 'info' });
    } else if (!ok) {
      toast(`Could not update ${a.name || NAMES[a.provider] || a.provider}`, { tone: 'bad' });
    }
    return ok;
  };

  const about = [a.email && html`<${Email} key=${a.email} text=${a.email} />`, a.plan,
    a.found === false ? 'not signed in on this computer' : (!a.primary || (!a.email && !a.plan)) && a.folder].filter(Boolean);
  const usedNow = usesNativeQuota ? '' : [['5-hour', q?.primary_pct], ['weekly', q?.secondary_pct]]
    .filter(([, n]) => n != null).map(([w, n]) => `${w} ${Math.round(n)}% used`).join(' · ');
  return html`<li key=${a.id}><div class="what">
    <div class="row">
      <span class="grow"><${Agent} p=${a.provider} /></span>
      ${a.active > 0 && html`<${Pill} tone="live">${a.active} active<//>`}
      ${a.enabled && html`<${Pill} tone=${pill[0]}>${pillText}<//>`}
      <${ShareSwitch} checked=${!!a.enabled} label=${`Share ${a.name} account`} busy=${busy}
        onToggle=${(next) => updateAccount({ enabled: next })} />
    </div>
    ${about.length > 0 && html`<span class="acct">${about.map((x, i) => html`${i > 0 && ' · '}${x}`)}</span>`}
    ${a.enabled && a.reason && html`<p class=${`note ${['benched', 'limited', 'login_needed', 'duplicate'].includes(a.state) ? 't-warn' : ''}`}>${a.reason}</p>`}
    ${a.renew_failed && html`<p class="t-bad">Login could not be renewed — sign in again in this folder.</p>`}
    ${a.enabled && html`<details class="login-options circle-acct-limits">
      <summary>Limits · ${usedNow ? `${usedNow} · ` : ''}stops at ${a.stop_at_5h === a.stop_at_week ? `${Math.round(a.stop_at_5h ?? 85)}%` : `${Math.round(a.stop_at_5h ?? 85)}% / ${Math.round(a.stop_at_week ?? 85)}%`}</summary>
      <div class="circle-stop-sliders">
        <${CircleAccountSlider} label="5-hour limit" usedPct=${q?.primary_pct} resetAt=${q?.primary_reset_at}
          stopAt=${a.stop_at_5h} disabled=${busy} nowSec=${nowSec}
          onCommit=${(n) => updateAccount({ stop_at_5h: n })} />
        <${CircleAccountSlider} label="Weekly limit" usedPct=${q?.secondary_pct} resetAt=${q?.secondary_reset_at}
          stopAt=${a.stop_at_week} disabled=${busy} nowSec=${nowSec}
          onCommit=${(n) => updateAccount({ stop_at_week: n })} />
      </div>
      ${usesNativeQuota && html`<${QuotaSummary} quota=${q} nowSec=${nowSec} />`}
      <div class="row circle-acct-actions">
        <span class="sub grow">Served <b>${tokens(a.served_5h || 0)}</b> (5h) · <b>${tokens(a.served_week || 0)}</b> (week)${a.requests_week ? ` · ${a.requests_week} req` : ''}</span>
        <button type="button" class="small" disabled=${busy} onClick=${() => updateAccount({ paused: !a.paused })}>
          ${a.paused ? 'Resume account' : 'Pause account'}
        </button>
      </div>
      <p class="note">${a.primary ? 'Default login folder' : 'Extra login folder'}: ${a.folder || a.id}${a.duplicates ? ' · duplicate folder' : ''}${a.found && a.expires ? ` · ${expired ? `expired at ${clock(a.expires)}` : `fresh until ${clock(a.expires)}`}` : ''}</p>
    </details>`}
  </div></li>`;
}

// One served request. The list shows the newest few; the rest wait behind a disclosure.
const RECENT_SHOWN = 5;
function RecentRequests({ events, nowSec }) {
  return html`<ul class="circle-activity-list">${events.map((ev) => {
    const badgeTone = ev.status === 'ok' ? 'ok' : ev.status === '429' ? 'warn' : 'bad';
    const badgeLabel = ev.status === 'ok' ? 'OK' : ev.status;
    const acct = sanitizeUntrustedText(ev.account_label);
    return html`<li key=${ev.id}>
      <span class="when">${formatRelativeAge(ev.at, nowSec)}</span>
      <b class="who"><bdi>${sanitizeUntrustedText(ev.peer_label)}</bdi></b>
      <span class="what">${NAMES[ev.provider] || ev.provider} · ${acct.includes('@') ? html`<${Email} text=${acct} />` : acct}</span>
      <span class="tok num">${ev.tokens > 0 ? `${tokens(ev.tokens)} tok` : '—'}</span>
      <span class="dur num">${formatDurationMs(ev.duration_ms)}</span>
      <span class=${`pill mini ${badgeTone}`}>${badgeLabel}</span>
    </li>`;
  })}</ul>`;
}

export function CircleLiveActivity({ view, nowSec = Math.floor(Date.now() / 1000) }) {
  const usage = view?.usage || {};
  const inFlight = view?.in_flight || [];
  const activity = (view?.recent_activity || []).slice(0, 15);
  const peers = (view?.peers || []).filter((p) => p.approved && (p.may_consume || (p.served_week ?? p.served ?? 0) > 0 || (p.active ?? 0) > 0));
  const activeSlots = usage.active_slots ?? inFlight.length;
  const quiet = !activeSlots && !activity.length && !usage.week && !usage.five_hours;

  return html`<section class="card" id="circle-live-activity">
    <header class="card-head">
      <h2 class="grow">Live usage & activity</h2>
      <${Pill} tone=${activeSlots > 0 ? 'live' : 'mute'}>${activeSlots > 0 ? `${activeSlots} active` : 'Idle'}<//>
    </header>
    ${quiet ? html`<p class="note">No requests served to friends yet in this session.</p>` : html`<div class="circle-summary-grid">
      <div class="circle-kpi">
        <span>Active requests</span>
        <b class="num">${activeSlots}</b>
        <em>right now</em>
      </div>
      <div class="circle-kpi">
        <span>5-hour served</span>
        <b class="num">${tokens(usage.five_hours || 0)}</b>
        <em>${usage.requests_5h || 0} req${view?.limits?.five_hours ? ` · cap ${tokens(view.limits.five_hours)}` : ''}</em>
      </div>
      <div class="circle-kpi">
        <span>Weekly served</span>
        <b class="num">${tokens(usage.week || 0)}</b>
        <em>${usage.requests_week || 0} req${view?.limits?.week ? ` · cap ${tokens(view.limits.week)}` : ''}</em>
      </div>
    </div>`}

    ${inFlight.length > 0 && html`<div class="circle-inflight">
      <h3>In progress right now</h3>
      <ul class="circle-activity-list">${inFlight.map((req) => {
        const acct = sanitizeUntrustedText(req.account_label);
        return html`<li key=${req.id} class="inflight-row">
          <span class="dot live"></span>
          <b class="who"><bdi>${sanitizeUntrustedText(req.peer_label)}</bdi></b>
          <span class="what">${NAMES[req.provider] || req.provider} · ${acct.includes('@') ? html`<${Email} text=${acct} />` : acct}</span>
          <span class="meta num">${Math.max(0, Math.floor(nowSec - req.started_at))}s</span>
        </li>`;
      })}</ul>
    </div>`}

    ${activity.length > 0 && html`<div class="circle-recent">
      <h3>Recent requests</h3>
      <${RecentRequests} events=${activity.slice(0, RECENT_SHOWN)} nowSec=${nowSec} />
      ${activity.length > RECENT_SHOWN && html`<details class="login-options"><summary>${activity.length - RECENT_SHOWN} earlier</summary>
        <${RecentRequests} events=${activity.slice(RECENT_SHOWN)} nowSec=${nowSec} />
      </details>`}
    </div>`}

    ${!quiet && peers.length > 0 && html`<details class="login-options circle-peer-totals"><summary>Usage by friend</summary>
      <ul class="circle-peer-list">${peers.map((p) => {
        const name = peerDisplayName(p);
        const eff = p.custom_limits ? p.limits : (view?.limits || p.limits);
        const byProv = Object.entries(p.by_provider || {}).filter(([, st]) => (st?.week || 0) > 0);
        return html`<li key=${p.id} class="circle-peer-row">
          <div class="row">
            <b class="grow"><bdi>${name}</bdi></b>
            ${(p.active || 0) > 0 && html`<${Pill} tone="live">${p.active} active<//>`}
            <span class="sub num">5h: <b>${tokens(p.served_5h || 0)}</b> / ${tokens(eff?.five_hours || 0)} · week: <b>${tokens(p.served_week ?? p.served ?? 0)}</b> / ${tokens(eff?.week || 0)}</span>
          </div>
          ${byProv.length > 0 && html`<span class="sub">${byProv.map(([pr, st]) => `${NAMES[pr] || pr}: ${tokens(st.week)} (${st.requests} req)`).join(' · ')}</span>`}
        </li>`;
      })}</ul>
    </details>`}
  </section>`;
}

export function CircleSharing({ view, localLogins = [], v, act, run, busy, error = '', nowSec = Math.floor(Date.now() / 1000) }) {
  const [limits, setLimits] = useState(() => limitsToDraft(view.limits));
  const [hasUserEdit, setHasUserEdit] = useState(false);
  const [conflict, setConflict] = useState(false);
  const [adding, setAdding] = useState(false);
  const [addProvider, setAddProvider] = useState('codex');
  const [addPath, setAddPath] = useState('');
  const [addMsg, setAddMsg] = useState('');
  const [addBusy, setAddBusy] = useState(false);
  const [idleOpen, setIdleOpen] = useState(false);
  const [recentIds, setRecentIds] = useState([]);
  const lastRev = useRef(view.revision);

  const baseLimits = limitsToDraft(view.limits);
  const isDirty = hasUserEdit && (
    String(limits.five_hours ?? '').trim() !== baseLimits.five_hours ||
    String(limits.week ?? '').trim() !== baseLimits.week
  );

  useEffect(() => {
    const revChanged = view.revision != null && lastRev.current != null && view.revision !== lastRev.current;
    if (!isDirty) {
      setLimits(baseLimits);
      setHasUserEdit(false);
      setConflict(false);
      lastRev.current = view.revision;
    } else if (revChanged) {
      setConflict(true);
    }
  }, [view.revision, view.limits?.five_hours, view.limits?.week, view.limits?.slots, isDirty]);

  const reloadLatest = () => {
    setLimits(baseLimits);
    setHasUserEdit(false);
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
      setHasUserEdit(false);
      setConflict(false);
      lastRev.current = view.revision != null ? view.revision + 1 : null;
      toast('Pool caps saved', { tone: 'ok' });
    }
  };

  const submitAddFolder = async (e) => {
    e.preventDefault();
    if (!act || addBusy) return;
    setAddBusy(true);
    const answer = await act('add_login', { provider: addProvider, path: addPath });
    setAddBusy(false);
    if (answer) {
      setAddMsg(answer);
      setAddPath('');
      setAdding(false);
      setIdleOpen(true);
      toast('Login folder added', { tone: 'ok' });
      dispatchRefresh();
    }
  };

  return html`<section class="card" id="circle-shared-accounts">
    <header><h2 class="grow">Shared accounts & limits</h2>
      <span class=${`pill ${pillState[0]}`}>${pillState[1]}</span></header>
    <p class="note">Friends can use the accounts you turn on, up to your limits. Logins never leave this computer.</p>

    ${shown.length > 0 && html`<ul class="list login-list circle-account-list">
      ${shown.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} circleName=${sanitizeUntrustedText(view.name)} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
    </ul>`}
    ${folded.length > 0 && (shown.length > 0
      ? html`<details class="idle-logins" open=${idleOpen} onToggle=${(e) => setIdleOpen(e.currentTarget.open)}>
          <summary>${folded.length} ${folded.length === 1 ? 'account' : 'accounts'} not shared</summary>
          <ul class="list login-list circle-account-list">
            ${folded.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} circleName=${sanitizeUntrustedText(view.name)} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
          </ul>
        </details>`
      : html`<ul class="list login-list circle-account-list">
          ${folded.map((a) => html`<${CircleAccountRow} key=${a.id} account=${a} circleName=${sanitizeUntrustedText(view.name)} busy=${busy} run=${run} nowSec=${nowSec} onTouched=${markTouched} />`)}
        </ul>`)}

    ${act && html`<div class="row">
      <button type="button" class="small" aria-haspopup="dialog" onClick=${() => { setAdding(true); setAddMsg(''); }}>Add a folder…</button>
      ${addMsg && html`<p class="note grow" role="status">${addMsg}</p>`}
    </div>
    <${Sheet} open=${adding} id="circle-add-folder" title="Add a login folder" busy=${addBusy} error=${error}
      onClose=${() => setAdding(false)} onSubmit=${submitAddFolder}
      foot=${html`<button type="button" disabled=${addBusy} onClick=${() => setAdding(false)}>Cancel</button>
        <button type="submit" class="main" disabled=${addBusy || !addPath.trim()}>${addBusy ? 'Adding…' : 'Add folder'}</button>`}>
      <p class="note">For an account signed in outside the default folder.</p>
      <label class="field">Agent <select value=${addProvider} onChange=${(e) => setAddProvider(e.target.value)}>
        ${Object.entries(NAMES).map(([id, label]) => html`<option value=${id}>${label}</option>`)}
      </select></label>
      <label class="field">Login folder <input type="text" value=${addPath} data-autofocus required autoComplete="off" spellcheck="false" placeholder="/path/to/login-home" onInput=${(e) => setAddPath(e.target.value)} /></label>
      ${v?.skill && html`<div class="row"><span class="sub grow">Not sure where it is? A coding agent can look for you.</span>
        <${Copy} label="Copy prompt" toastLabel="Copied login-folder prompt" text=${`Read the Find login folders section of the Agent Relay skill at "${v.skill}". Find the folders where my Claude Code, Codex and Antigravity logins live, including custom homes in environment variables, shell setup and CLI wrappers. Report the agent and absolute path for each folder so I can add it in Agent Relay. Do not open, print, copy or refresh any credentials.`} /></div>`}
    <//>`}

    <details class="login-options circle-caps-divider" open=${isDirty || conflict || !check.ok}>
      <summary>Advanced pool caps · ${tokens(view.limits?.five_hours || 0)} / 5h · ${tokens(view.limits?.week || 0)} / week</summary>
      ${conflict && html`<div class="notice" role="alert">
        <div class="grow">
          <div>Sharing limits were updated elsewhere while you were editing.</div>
          <div class="sub">Saved now: 5h ${tokens(view.limits?.five_hours || 0)} · week ${tokens(view.limits?.week || 0)}</div>
        </div>
        <button type="button" class="small" onClick=${reloadLatest}>Reload latest</button>
      </div>`}
      <${CircleLimits} idPrefix="circle-global" value=${limits} set=${(next) => { setLimits(next); setHasUserEdit(true); }} errors=${check.errors} />
      <div class="row">
        <button type="button" class="main" disabled=${busy || !check.ok} onClick=${() => saveCaps(conflict)}>
          ${conflict ? 'Overwrite saved limits' : 'Save pool caps'}</button>
        ${isDirty && html`<button type="button" class="small" disabled=${busy} onClick=${reloadLatest}>Discard edits</button>`}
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
  const names = peers.map((p) => peerDisplayName(p)).filter(Boolean);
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
    if (live) return `Circle “${sanitizeUntrustedText(live.name) || 'Private circle'}”`;
    if (v.circle_summary?.running) return `Circle “${sanitizeUntrustedText(v.circle_summary.name) || 'Private circle'}”`;
  }
  return '';
}

function PortConflictCard({ port, busy, onRetry, circleId }) {
  const nextPort = Math.min(65535, port + 1);
  const command = circleId && /^[A-Za-z0-9_][A-Za-z0-9_-]{0,31}$/.test(circleId)
    ? `relay circle start --circle ${circleId} --port ${nextPort}` : null;
  return html`<div class="notice port-recovery" role="alert">
    <div class="port-recovery-body">
      <b>Port ${port} is already in use</b>
      <span class="note">Another app or terminal process is listening on port ${port}. Close it and retry.</span>
      ${command && html`<span class="note">Or start this saved circle on another port.</span>
        <${Cmd} text=${command} copyLabel="Copy alternate port command" />`}
      <div class="row">
        <button type="button" class="small main" disabled=${busy} onClick=${onRetry}>Retry</button>
      </div>
    </div>
  </div>`;
}

export function InvitePreviewCard({ preview, busy, onConfirm, onCancel, existing = false, myName = '' }) {
  const policy = preview?.policy || null;
  const hasPoolCaps = policy?.pool != null;
  const hasMemberCaps = policy?.member != null;
  const [applyPool, setApplyPool] = useState(false);
  const [applyMember, setApplyMember] = useState(false);
  const [allowNonAdmin, setAllowNonAdmin] = useState(false);
  const [name, setName] = useState(() => sanitizeUntrustedText(myName));
  const cleanName = sanitizeUntrustedText(name);

  const inviter = preview?.inviter || null;
  const inviterRole = inviter?.role || 'member';
  const nonAdminWarn = policy?.invites === 'admins' && inviterRole !== 'admin' && inviterRole !== 'co_admin';
  const admin = preview?.admin || null;
  // The verified admin's own invite names one person, not two. Only the admin entry has the name.
  const byAdmin = !!admin && !!inviter && admin.id === inviter.id && admin.verified === 'anchored' && inviterRole === 'admin';
  const welcomeText = sanitizeUntrustedText(policy?.welcome);
  const gov = preview?.governance || 'absent';

  return html`<section class="card invite-preview" id="invite-preview-card" aria-label="Circle invite preview">
    <header class="card-head">
      <h2 class="grow">${sanitizeUntrustedText(preview?.name) || 'Private circle'}</h2>
      ${gov === 'verified' && html`<${Pill} tone="ok">Verified for this circle<//>`}
      ${gov === 'absent' && html`<${Pill} tone="mute">Details arrive after pairing<//>`}
      ${gov === 'invalid' && html`<${Pill} tone="warn">Admin signature invalid<//>`}
    </header>
    <div class="invite-preview-meta">
      ${admin && !byAdmin && html`<div class="row">
        <span class="sub">${admin.verified === 'none' ? 'Unverified admin claim' : 'Admin'}</span>
        <${Identity} person=${admin} />
        ${admin.verified === 'anchored' && html`<span class="sub">· verified for this circle</span>`}
      </div>`}
      ${inviter && html`<div class="row">
        <span class="sub">Invited by</span>
        <${Identity} person=${byAdmin ? admin : inviter} />
        <${RoleBadge} role=${inviterRole} />
      </div>`}
      ${welcomeText && html`<blockquote class="policy-quote">${welcomeText}</blockquote>`}
      ${(hasPoolCaps || hasMemberCaps) && html`<div class="policy-caps-summary">
        ${hasPoolCaps && html`<span>Recommended pool cap <b>${tokens(policy.pool.five_hours)}</b> / 5h · <b>${tokens(policy.pool.week)}</b> / week</span>`}
        ${hasMemberCaps && html`<span>Recommended per-friend cap <b>${tokens(policy.member.five_hours)}</b> / 5h · <b>${tokens(policy.member.week)}</b> / week</span>`}
      </div>`}
    </div>

    <div class="invite-sovereignty">
      <b>You stay in control — nothing is shared until you turn it on.</b>
      <ul class="facts-list">
        <li>The admin cannot change your settings.</li>
        <li>You verify four words directly with your friend first.</li>
        <li>If you enable Use Pool, that friend’s computer can receive prompts and code and return tool calls.</li>
      </ul>
    </div>

    <${ProviderAdvice} policy=${policy} />
    ${preview?.already_joined && !existing ? html`
      <p class="note">You already belong to this circle. Open the saved circle and paste this invite there to pair with your friend.</p>
      <button type="button" onClick=${onCancel}>Cancel</button>`
    : html`
      ${existing && html`<p class="note">Pairing keeps your existing limits. Review recommendations in your saved circle.</p>`}

      ${!existing && html`<${YourName} id="join-my-name" value=${name} disabled=${busy} onInput=${setName}
        hint="Shown automatically once you both approve" />`}
      ${!existing && hasPoolCaps && html`<label class="check-inline"><input type="checkbox" checked=${applyPool} onChange=${(e) => setApplyPool(e.target.checked)} /> Use the recommended pool caps as my limits</label>`}
      ${!existing && hasMemberCaps && html`<label class="check-inline"><input type="checkbox" checked=${applyMember} onChange=${(e) => setApplyMember(e.target.checked)} /> Set custom caps for every friend paired at join time</label>`}

      ${nonAdminWarn && html`<div class="notice" role="alert">
        <div class="grow">
          <div><b>Admin-only invite notice:</b> This circle’s policy asks only its admins to invite people, and this invite came from a member.</div>
          <label class="check-inline"><input type="checkbox" checked=${allowNonAdmin} onChange=${(e) => setAllowNonAdmin(e.target.checked)} /> Join anyway</label>
        </div>
      </div>`}

      <div class="row">
        <button type="button" class="main" disabled=${busy || (nonAdminWarn && !allowNonAdmin)}
          onClick=${() => onConfirm({
            // Supplying even false flags acknowledges the policy on the server.
            ...(!existing ? { apply_policy_pool: applyPool, apply_policy_member: applyMember } : {}),
            ...(!existing && cleanName ? { my_name: cleanName } : {}),
            allow_non_admin_invite: nonAdminWarn ? allowNonAdmin : false,
          })}>${busy ? 'Joining circle…' : 'Join circle'}</button>
        <button type="button" disabled=${busy} onClick=${onCancel}>Cancel</button>
      </div>`}
  </section>`;
}

function ProviderAdvice({ policy }) {
  const providers = (policy?.providers || []).filter((k) => Object.hasOwn(NAMES, k)).map((k) => NAMES[k]);
  return providers.length ? html`<p class="note">Recommended agents: ${providers.join(', ')}. Enable accounts separately.</p>` : null;
}

function CirclePolicyBanner({ view, run, busy, error }) {
  const [open, setOpen] = useState(false);
  const [confirmation, setConfirmation] = useState(null);
  const policy = view.policy;
  const hasPool = policy?.pool != null;
  const hasMember = policy?.member != null;
  const changes = [];
  if (hasPool) changes.push({ before: view.limits, after: policy.pool });
  for (const peer of view.peers || []) {
    if (!hasMember && (!hasPool || peer.custom_limits)) continue;
    const before = peer.custom_limits ? peer.limits : view.limits;
    changes.push({ id: peer.id, name: peerDisplayName(peer), before, after: policy.member ?? policy.pool });
  }
  const ready = Array.isArray(view.peers) && changes.every(({ before, after }) =>
    [before?.five_hours, before?.week, after.five_hours, after.week].every(Number.isSafeInteger));
  const raisesCap = ready && changes.some(({ before, after }) =>
    after.five_hours > before.five_hours || after.week > before.week);
  const binding = policy
    ? JSON.stringify([view.circle_id, view.revision ?? null, policy.epoch, policy.seq, policy.pool, policy.member, changes]) : null;
  useLayoutEffect(() => setConfirmation(null), [binding]);
  if (!binding) return null;

  const welcomeText = sanitizeUntrustedText(policy.welcome);
  const comparison = ready && changes.map(({ id, name, before, after }) => html`<p key=${id || 'pool'}>
    ${id ? html`<bdi>${name}</bdi> <bdi dir="ltr">${id.slice(0, 12)}</bdi>` : 'Pool'}
    · 5h ${before.five_hours} → ${after.five_hours} · week ${before.week} → ${after.week}
  </p>`);

  const applyNow = async () => {
    if (busy || !ready || (raisesCap && confirmation !== binding)) return;
    const payload = {
      op: 'policy_apply',
      epoch: policy.epoch,
      seq: policy.seq,
      pool: hasPool,
      member: hasMember,
    };
    if (typeof view.revision === 'number') payload.expected_revision = view.revision;
    const ok = await run(payload);
    setConfirmation(null);
    if (ok) {
      setOpen(false);
      toast('Recommended caps applied', { tone: 'ok' });
    }
  };

  const dismiss = async () => {
    const ok = await run({ op: 'policy_ack', epoch: policy.epoch, seq: policy.seq });
    if (ok) {
      setOpen(false);
      toast('Notice dismissed', { tone: 'info' });
    }
  };

  return html`<section class="card policy-banner" id="circle-policy-notice" role="status">
    <div class="row">
      <span class="grow"><b>Updated circle recommendations</b> <span class="sub">Nothing changes unless you apply them.</span></span>
      <button type="button" class="small main" aria-haspopup="dialog" onClick=${() => setOpen(true)}>Review</button>
    </div>
    <${Sheet} open=${open} title="Updated circle recommendations" busy=${busy} error=${error} onClose=${() => setOpen(false)}
      foot=${html`<button type="button" disabled=${busy} onClick=${dismiss}>Dismiss</button>
        ${(hasPool || hasMember) && html`<button type="button" class="main" disabled=${busy || !ready}
          onClick=${() => (raisesCap ? setConfirmation(binding) : applyNow())}>Apply caps</button>`}`}>
      ${welcomeText && html`<blockquote class="policy-quote">${welcomeText}</blockquote>`}
      <${ProviderAdvice} policy=${policy} />
      ${hasPool && html`<p class="note">Recommended pool cap: ${tokens(policy.pool.five_hours)} / 5h · ${tokens(policy.pool.week)} / week</p>`}
      ${hasMember && html`<p class="note">Set custom limits for every current friend: ${tokens(policy.member.five_hours)} / 5h · ${tokens(policy.member.week)} / week</p>`}
      ${(hasPool || hasMember) && html`<div class="note cap-changes">${ready ? comparison : 'Waiting for current limits before applying recommendations.'}</div>`}
      <p class="note">This is advice from your admin. Your own switches and caps stay as they are unless you apply it.</p>
    <//>
    <${ConfirmDialog}
      open=${raisesCap && confirmation === binding}
      title="Raise your local caps?"
      body=${comparison}
      confirmLabel=${busy ? 'Applying…' : 'Apply higher caps'}
      tone="main"
      busy=${busy}
      onCancel=${() => setConfirmation(null)}
      onConfirm=${applyNow} />
  </section>`;
}

function CirclePolicyEditor({ open, view, run, busy, error, dirtyRef, draftKey = '', draftStore = null, onClose, onDiscard }) {
  const p = view?.policy || {};
  const restored = useRef(draftKey && draftStore ? (draftStore.get(draftKey) || null) : null);
  const [expected] = useState(() => (restored.current ? restored.current.expected : (view.policy ? { epoch: p.epoch, seq: p.seq } : null)));
  const stale = expected ? !view.policy || expected.epoch !== p.epoch || expected.seq !== p.seq : !!view.policy;
  const [welcome, setWelcome] = useState(() => (restored.current ? restored.current.welcome : (p.welcome || '')));
  const [usePool, setUsePool] = useState(() => (restored.current ? restored.current.usePool : !!p.pool));
  const [poolDraft, setPoolDraft] = useState(() => (restored.current ? restored.current.poolDraft : limitsToDraft(p.pool || view?.limits || { five_hours: 1_000_000, week: 4_000_000 })));
  const [useMember, setUseMember] = useState(() => (restored.current ? restored.current.useMember : !!p.member));
  const [memberDraft, setMemberDraft] = useState(() => (restored.current ? restored.current.memberDraft : limitsToDraft(p.member || { five_hours: 250_000, week: 1_000_000 })));
  const [invites, setInvites] = useState(() => (restored.current ? restored.current.invites : (p.invites === 'admins' ? 'admins' : 'anyone')));
  const [providers, setProviders] = useState(() => new Set(restored.current ? restored.current.providers : (p.providers || [])));

  const poolCheck = usePool ? validateCircleLimits(poolDraft) : { ok: true, errors: {}, limits: null };
  const memberCheck = useMember ? validateCircleLimits(memberDraft) : { ok: true, errors: {}, limits: null };
  const canSave = !stale && poolCheck.ok && memberCheck.ok && welcome.length <= 280;

  const draft = JSON.stringify([welcome, usePool, poolDraft, useMember, memberDraft, invites, [...providers].sort()]);
  const [saved] = useState(() => (restored.current ? restored.current.baseline : draft));
  const isDirty = draft !== saved;
  dirtyRef.current = isDirty;

  useLayoutEffect(() => {
    if (!draftKey || !draftStore) return;
    if (isDirty) {
      draftStore.set(draftKey, {
        expected,
        baseline: saved,
        welcome,
        usePool,
        poolDraft,
        useMember,
        memberDraft,
        invites,
        providers: [...providers],
      });
    } else {
      draftStore.delete(draftKey);
    }
  }, [draftKey, draftStore, isDirty, expected, saved, welcome, usePool, poolDraft, useMember, memberDraft, invites, providers]);

  const toggleProv = (k) => {
    if (busy) return;
    setProviders((prev) => {
      const next = new Set(prev);
      if (next.has(k)) next.delete(k); else next.add(k);
      return next;
    });
  };

  const submit = async (e) => {
    e.preventDefault();
    if (!canSave || busy) return;
    const action = {
      op: 'policy_set',
      expected_policy: expected,
      welcome: welcome.trim(),
      pool: usePool ? { five_hours: poolCheck.limits.five_hours, week: poolCheck.limits.week } : null,
      member: useMember ? { five_hours: memberCheck.limits.five_hours, week: memberCheck.limits.week } : null,
      providers: [...providers],
      invites,
    };
    const ok = await run(action);
    if (ok) {
      if (draftKey) draftStore?.delete(draftKey);
      toast('Welcome & recommendations published', { tone: 'ok' });
      onDiscard();
    }
  };

  return html`<${Sheet} open=${open} id="circle-policy-editor" title="Edit welcome & recommendations" busy=${busy} error=${error}
    onClose=${onClose} onSubmit=${submit}
    foot=${html`<button type="button" disabled=${busy} onClick=${onDiscard}>Cancel</button>
      <button type="submit" class="main" disabled=${busy || !canSave}>${busy ? 'Publishing…' : 'Publish recommendations'}</button>`}>
    ${stale && html`<div class="notice" role="alert"><span class="grow">The policy changed while you were editing. Reload to start from the latest version.</span>
      <button type="button" class="small" disabled=${busy} onClick=${() => onDiscard(true)}>Reload latest</button></div>`}
    <p class="note">Members see this as advice. Their switches and caps stay theirs.</p>
    <fieldset class="sheet-fields" disabled=${busy}>
      <label class="field"><span class="field-top">Welcome note <em class="num">${welcome.length} / 280</em></span>
        <textarea rows="2" maxLength="280" disabled=${busy} value=${welcome} placeholder="Welcome! Share idle quota when you can."
          onInput=${(e) => { if (busy) return; setWelcome(e.target.value); }} />
      </label>

      <div class="policy-section">
        <label class="check-inline"><input type="checkbox" disabled=${busy} checked=${usePool} onChange=${(e) => { if (busy) return; setUsePool(e.target.checked); }} /> Recommend whole-pool token caps</label>
        ${usePool && html`<${CircleLimits} idPrefix="policy-pool" value=${poolDraft} set=${(next) => { if (busy) return; setPoolDraft(next); }} errors=${poolCheck.errors} />`}
      </div>

      <div class="policy-section">
        <label class="check-inline"><input type="checkbox" disabled=${busy} checked=${useMember} onChange=${(e) => { if (busy) return; setUseMember(e.target.checked); }} /> Recommend per-friend token caps</label>
        ${useMember && html`<${CircleLimits} idPrefix="policy-member" value=${memberDraft} set=${(next) => { if (busy) return; setMemberDraft(next); }} errors=${memberCheck.errors} hint=${!usePool} />`}
      </div>

      <div class="policy-section">
        <span class="sub">Recommended agents</span>
        <div class="row">
          ${Object.entries(NAMES).map(([k, label]) => html`<label class="check-inline" key=${k}>
            <input type="checkbox" disabled=${busy} checked=${providers.has(k)} onChange=${() => toggleProv(k)} /> ${label}
          </label>`)}
        </div>
      </div>

      <label class="field">Who should invite new friends?
        <select disabled=${busy} value=${invites} onChange=${(e) => { if (busy) return; setInvites(e.target.value); }}>
          <option value="anyone">Anyone in the circle</option>
          <option value="admins">Admins only</option>
        </select>
        <span class="sub">Older apps can still invite on their own links.</span>
      </label>
    </fieldset>
  <//>`;
}

// --- Interactive 4-Card Circle Onboarding Modal -----------------------------------------

const ONBOARD_STEPS = [
  ['1', 'Welcome'],
  ['2', 'Use Pool'],
  ['3', 'Contribute'],
  ['4', 'Ready'],
];

const onboardKey = (circleId, endpointId) =>
  `agent-relay:circle-onboarding:v1:${circleId || 'default'}:${endpointId || 'local'}`;
const namePromptKey = (circleId, endpointId) =>
  `agent-relay:circle-name:v1:${circleId || 'default'}:${endpointId || 'local'}`;

export function CircleOnboardingModal({
  open,
  view,
  v = {},
  run,
  act,
  busy = false,
  invite = null,
  nowSec = Math.floor(Date.now() / 1000),
  onClose,
  onOpenApps,
  initialStep = 0,
  error,
  circleId = view?.circle_id,
}) {
  const [stepState, setStepState] = useState([initialStep, 1]);
  const [checkedTarget, setCheckedTarget] = useState(null);
  const pendingPeer = view?.peers?.find((p) => !p.approved);
  const target = pendingPeer?.id && pendingPeer.phrase
    ? JSON.stringify([circleId, pendingPeer.id, pendingPeer.phrase]) : null;
  const sasChecked = !!target && target === checkedTarget;
  useLayoutEffect(() => setCheckedTarget(null), [target, open]);
  const [cliBusy, setCliBusy] = useState(false);
  const [nameDraft, setNameDraft] = useState(null);
  const [nameSaving, setNameSaving] = useState(false);
  const [step, dir] = stepState;

  useLayoutEffect(() => {
    if (!open) return;
    setStepState([initialStep, 1]);
    setNameDraft(null);
  }, [open, initialStep]);

  const modalBusy = busy || cliBusy || nameSaving;
  const nameField = canSetMyName(view);
  const savedName = sanitizeUntrustedText(view?.my_name);
  // Keep an intentionally unnamed circle blank until the user types; never silently autosave another circle's name.
  const nameValue = nameDraft ?? savedName;
  const myName = sanitizeUntrustedText(nameValue);
  const nameDirty = nameField && nameDraft !== null && !!myName && myName !== savedName;
  const saveName = async () => {
    if (!nameDirty || modalBusy || !run) return false;
    setNameSaving(true);
    const res = await run({ op: 'my_name', my_name: myName });
    setNameSaving(false);
    if (res) setNameDraft(null);
    return res;
  };

  // Leaving the first card keeps the name shown on it. If it cannot be saved, the card stays with the error.
  const go = async (next) => {
    const clamped = Math.max(0, Math.min(3, next));
    if (clamped === step) return;
    if (step === 0 && nameDirty && !await saveName()) return;
    setStepState([clamped, clamped > step ? 1 : -1]);
  };

  const dialogRef = useModal(open && !!view, modalBusy, () => onClose?.('dismissed'), step, go);

  if (!open || !view) return null;

  const role = circleRole(view);
  const caps = circleCapabilities(view);
  const isAdmin = role === 'admin' || role === 'co_admin';
  const circleName = sanitizeUntrustedText(view.name) || 'your Private Circle';
  const peers = view.peers || [];
  const pendingPeers = peers.filter((p) => !p.approved);
  const approvedPeers = peers.filter((p) => p.approved);
  const usePoolPeers = approvedPeers.filter((p) => p.may_receive_prompts);
  const peerNeedsUsePool = approvedPeers.find((p) => !p.may_receive_prompts);
  const welcomeNote = sanitizeUntrustedText(view.policy?.welcome);
  const running = !!view.running;
  const port = view.port || 47800;

  const accounts = (view.accounts && view.accounts.length)
    ? view.accounts
    : (v.local_logins || []).map((l) => ({
      id: l.id || l.provider,
      provider: l.provider,
      name: NAMES[l.provider] || l.provider,
      email: l.email,
      plan: l.plan,
      found: !!l.found,
      enabled: (view.providers || []).includes(l.provider),
      stop_at_5h: 85,
    }));
  const signedInAccounts = accounts.filter((a) => a.found || a.enabled);
  const enabledCount = accounts.filter((a) => a.enabled).length;
  const inviteActive = invite && invite.expiresAt > nowSec;
  const cli = v.cli || { installed: false, bundled: false };

  const installCli = async () => {
    if (!act || cliBusy) return;
    setCliBusy(true);
    const res = await act('install_cli');
    setCliBusy(false);
    if (res !== null) toast('Installed the relay command', { tone: 'ok' });
  };

  const checkSvg = html`<svg class="check-ic ok" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="6.5" stroke="currentColor" stroke-width="1.4"/><path d="M5.2 8.2 7.1 10.1 11 6.2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>`;

  return html`<dialog class="modal-backdrop" tabIndex="-1" ref=${dialogRef} role="dialog" aria-modal="true"
    aria-labelledby="onboard-title" aria-describedby="onboard-desc" onClick=${(e) => {
    if (e.target === e.currentTarget && !modalBusy) onClose?.('dismissed');
  }}>
    <div class="modal-dialog onboard-modal">
      <div class="onboard-top">
        <div class="onboard-steps" role="tablist" aria-label="Onboarding steps">
          ${ONBOARD_STEPS.map(([num, text], i) => html`<button type="button" key=${num}
            role="tab" aria-selected=${String(step === i)}
            class=${`onboard-step-btn${step === i ? ' on' : i < step ? ' done' : ''}`}
            onClick=${() => go(i)}>
            <span>${num}</span><span class="step-text"> ${text}</span>
          </button>`)}
        </div>
        <button type="button" class="small ghost" disabled=${modalBusy} aria-label="Close onboarding guide" onClick=${() => !modalBusy && onClose?.('dismissed')}>×</button>
      </div>
      <div class="onboard-rail" aria-hidden="true"><i style=${`--progress:${(step + 1) / 4}`}></i></div>

      <div class="onboard-body">
        ${step === 0 && html`<div class="onboard-card" key="step-0" style=${`--dir:${dir}`}>
          <div class="onboard-hero">
            <${Mark} />
            <${RoleBadge} role=${role} />
            <h2 class="onboard-title" id="onboard-title">Welcome to ${circleName}</h2>
          </div>
          <p class="note" id="onboard-desc">
            ${isAdmin
              ? html`You manage this circle as <b>${roleLabel(role)}</b>. Approved friends pool spare AI coding limits directly with you.`
              : html`You joined <b>${circleName}</b> as a <b>Member</b>. Pool spare AI coding limits directly with friends you approve.`}
          </p>
          ${nameField && html`<form class="onboard-name" onSubmit=${async (e) => {
            e.preventDefault();
            const res = await saveName();
            if (res) toast(`Friends will see you as ${sanitizeUntrustedText(res?.my_name) || myName}`, { tone: 'ok' });
          }}>
            <${YourName} id="onboard-my-name" value=${nameValue} disabled=${modalBusy} onInput=${setNameDraft}
              placeholder=${sanitizeUntrustedText(v.my_name) || 'Alex'}
              hint=${role === 'admin'
                ? 'Shown once you both approve; founder name also appears on invites'
                : 'Shown to friends once you both approve'} />
            <button type="submit" disabled=${modalBusy || !nameDirty}>${nameSaving ? 'Saving…' : 'Save'}</button>
          </form>`}
          ${welcomeNote && html`<blockquote class="policy-quote"><span class="sub">From circle admin</span><p>${welcomeNote}</p></blockquote>`}
          <div class="onboard-pillars">
            <div class="onboard-pillar"><b>Direct P2P (QUIC)</b><span>Requests go straight between computers. No central server.</span></div>
            <div class="onboard-pillar"><b>Zero Storage</b><span>Prompts and answers are never stored. Logins never leave your computer.</span></div>
            <div class="onboard-pillar"><b>Role Clarity</b><span>${isAdmin ? 'Invite friends and approve each one’s 4-word phrase.' : 'Verify each friend’s 4-word phrase, then choose what to turn on.'}</span></div>
          </div>
          ${isAdmin && running && peers.length === 0 && caps.invite && html`<div class="onboard-quick-row">
            ${inviteActive
              ? html`<div class="grow">
                  <span class="sub">Single-use invite ready · ${formatCountdown(invite.expiresAt, nowSec)}</span>
                  <${Cmd} text=${invite.code} shown=${invite.showCode ? invite.code : `Single use · ${formatCountdown(invite.expiresAt, nowSec)}`} copyLabel="Copy first invite code" toastLabel="Invite copied — send it to your friend!" />
                </div>`
              : html`<span class="note grow">Ready to add your first friend?</span>
                <button type="button" class="small main" disabled=${busy} onClick=${() => run?.({ op: 'invite' })}>${busy ? 'Creating invite…' : 'Copy first invite'}</button>`}
          </div>`}
          ${!isAdmin && pendingPeers.length > 0 && html`<div class="notice" role="status">
            <span class="grow"><b>${pendingPeers.length} ${pendingPeers.length === 1 ? 'friend' : 'friends'} waiting for 4-word check</b> — verify it on the next step.</span>
          </div>`}
        </div>`}

        ${step === 1 && html`<div class="onboard-card" key="step-1" style=${`--dir:${dir}`}>
          <h2 class="onboard-title" id="onboard-title">Use the pool & automatic failover</h2>
          <div class="failover-diagram" role="img" aria-label=${`Your CLI or app sends requests to the local proxy on port ${port}. It uses Friend A, and fails over to Friend B when Friend A hits a cap or a 429.`}>
            <span class="failover-node">Your CLI / App</span>
            <span class="failover-arrow turn">→</span>
            <span class="failover-node">Local Proxy :${port}</span>
            <span class="failover-arrow turn">→</span>
            <div class="failover-lanes">
            <span class="failover-node spent">Friend A (cap / 429)</span>
            <span class="failover-arrow"><svg class="failover-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 10.5C4 5.5 10 4.5 13 8.5M13 8.5V5M13 8.5H9.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg> Auto-failover</span>
            <span class="failover-node next">Friend B</span>
            </div>
          </div>
          <p class="note" id="onboard-desc">When one friend hits a cap or a rate limit (429), your next request moves to another friend you’ve paired with.</p>
          ${(view.policy?.pool || view.policy?.member) && html`<div class="policy-caps-summary">
            ${view.policy.pool && html`<span>Admin recommended pool cap: <b>${tokens(view.policy.pool.five_hours)}</b> / 5h · <b>${tokens(view.policy.pool.week)}</b> / week</span>`}
            ${view.policy.member && html`<span>Recommended per-friend cap: <b>${tokens(view.policy.member.five_hours)}</b> / 5h · <b>${tokens(view.policy.member.week)}</b> / week</span>`}
          </div>`}

          <p class="note">Use Pool lets the selected friend’s computer receive your prompts and code and return tool calls, even if that friend is the admin. Contributing your quota is a separate choice.</p>
          ${pendingPeer ? html`<div class="circle-verify" key=${target}>
            <p class="note">Compare these four words with <b><bdi>${peerDisplayName(pendingPeer)}</bdi></b> on a call or in person:</p>
            <strong>${pendingPeer.phrase}</strong>
            <label class="check-inline"><input type="checkbox" checked=${sasChecked} onChange=${(e) => setCheckedTarget(e.target.checked ? target : null)} /> All four words match what my friend sees</label>
            <div class="row">
              <button type="button" class="main" disabled=${busy || !running || !sasChecked} onClick=${async () => {
                if (busy || !running || !sasChecked) return;
                const ok = await run?.(enableUsePool(pendingPeer, view.revision));
                if (ok) {
                  setCheckedTarget(null);
                  toast(`Verified ${peerDisplayName(pendingPeer)} & enabled Use Pool`, { tone: 'ok' });
                }
              }}>Verify & Enable Use Pool</button>
            </div>
          </div>`
          : peerNeedsUsePool ? html`<div class="notice">
            <span class="grow"><b><bdi>${peerDisplayName(peerNeedsUsePool)}</bdi></b> is paired, but <b>Use Pool</b> is off. Enabling it lets their computer receive prompts and code and return tool calls.</span>
            <button type="button" class="small main" disabled=${busy || !running} onClick=${async () => {
              if (busy || !running) return;
              const ok = await run?.(enableUsePool(peerNeedsUsePool, view.revision));
              if (ok) toast(`Use Pool enabled for ${peerDisplayName(peerNeedsUsePool)}`, { tone: 'ok' });
            }}>Enable Use Pool</button>
          </div>`
          : html`<div class="onboard-use-ready">
            <div class="row">
              <${Pill} tone=${usePoolPeers.length > 0 ? 'ok' : 'live'}>${usePoolPeers.length > 0 ? `Use Pool active (${usePoolPeers.length} ${usePoolPeers.length === 1 ? 'friend' : 'friends'})` : 'Ready once a friend shares'}<//>
            </div>
            <div class="onboard-cmd-grid">
              <${Cmd} text="relay codex" toastLabel="Copied relay codex" />
              <${Cmd} text="relay claude" toastLabel="Copied relay claude" />
              <${Cmd} text="relay agy" toastLabel="Copied relay agy" />
            </div>
            ${onOpenApps && html`<button type="button" class="small ghost" disabled=${modalBusy} onClick=${() => !modalBusy && onOpenApps()}>Set up in T3 Code, Cursor, or Zed →</button>`}
          </div>`}
        </div>`}

        ${step === 2 && html`<div class="onboard-card" key="step-2" style=${`--dir:${dir}`}>
          <h2 class="onboard-title" id="onboard-title">Share your idle quota safely</h2>
          <p class="note" id="onboard-desc">Optional. Turn on an account to share it — your logins stay on this computer.</p>
          <div class="onboard-safety-chips">
            <div class="onboard-pillar"><b>Stop-at guards (default 85%)</b><span>Sharing stops there, so your own work keeps headroom.</span></div>
            <div class="onboard-pillar"><b>Duplicate-account protection</b><span>The same account on two machines is never shared twice.</span></div>
          </div>
          ${signedInAccounts.length > 0 ? html`<ul class="list onboard-accounts">
            ${signedInAccounts.map((a) => html`<li key=${a.id}>
              <div class="what">
                <div class="row">
                  <span class="grow"><${Agent} p=${a.provider} /></span>
                  <span class="pill mute">Stop at ${Math.round(a.stop_at_5h ?? 85)}%</span>
                  <${ShareSwitch} checked=${!!a.enabled} label=${`Share ${a.name || NAMES[a.provider]} account`} busy=${busy}
                    onToggle=${async (next) => {
                      const ok = await run?.({ op: 'account', id: a.id, provider: a.provider, enabled: next });
                      if (ok) toast(next ? `Sharing ${a.name || NAMES[a.provider]}` : `Stopped sharing ${a.name || NAMES[a.provider]}`, { tone: 'ok' });
                      return ok;
                    }} />
                </div>
                ${(a.email || a.plan) && html`<span class="acct">${a.email && html`<${Email} key=${a.email} text=${a.email} />`}${a.email && a.plan ? ' · ' : ''}${a.plan || ''}</span>`}
              </div>
            </li>`)}
          </ul>` : html`<div class="onboard-empty-note">
            <p class="note">No local Claude Code, Codex, or Antigravity logins found yet. Sign in with your CLI anytime and they show up here.</p>
          </div>`}
        </div>`}

        ${step === 3 && html`<div class="onboard-card" key="step-3" style=${`--dir:${dir}`}>
          <h2 class="onboard-title" id="onboard-title">You’re ready to roll</h2>
          <p class="note" id="onboard-desc">Reopen this guide anytime from the Circle header.</p>
          <div class="onboard-checklist">
            <div class="onboard-check-row">
              ${running ? checkSvg : html`<span class="dot warn"></span>`}
              <div class="grow">
                <b>Circle running</b>
                <div class="sub">${running ? `Running on 127.0.0.1:${port}` : 'Circle is currently stopped'}</div>
              </div>
              ${!running && html`<button type="button" class="small main" disabled=${busy} onClick=${() => run?.({ op: 'start' })}>Start circle</button>`}
            </div>

            <div class="onboard-check-row">
              ${cli.installed ? checkSvg : html`<span class="dot ${cli.bundled ? 'warn' : ''}"></span>`}
              <div class="grow">
                <b>Terminal CLI ready</b>
                <div class="sub">${cli.installed ? `relay available at ${cli.path}` : cli.bundled ? 'relay command is bundled and ready to install' : 'Run via Other apps or add relay to PATH'}</div>
              </div>
              ${!cli.installed && cli.bundled && act && html`<button type="button" class="small main" disabled=${cliBusy} onClick=${installCli}>${cliBusy ? 'Installing…' : 'Install relay CLI'}</button>`}
            </div>

            <div class="onboard-check-row">
              ${approvedPeers.length > 0 && usePoolPeers.length > 0 ? checkSvg : html`<span class="dot ${pendingPeers.length > 0 || peerNeedsUsePool ? 'warn' : 'live'}"></span>`}
              <div class="grow">
                <b>Pool connection</b>
                <div class="sub">${approvedPeers.length > 0 && usePoolPeers.length > 0
                  ? `${approvedPeers.length} paired · Use Pool enabled`
                  : pendingPeers.length > 0
                    ? `${pendingPeers.length} ${pendingPeers.length === 1 ? 'friend' : 'friends'} awaiting 4-word check`
                    : peerNeedsUsePool
                      ? `Enable Use Pool on ${peerDisplayName(peerNeedsUsePool)}’s card`
                      : 'No friends paired yet'}</div>
              </div>
              ${pendingPeers.length > 0 && html`<button type="button" class="small" onClick=${() => go(1)}>Jump to verify</button>`}
              ${pendingPeers.length === 0 && peers.length === 0 && isAdmin && running && caps.invite && html`<button type="button" class="small" disabled=${busy} onClick=${() => run?.({ op: 'invite' })}>Copy invite</button>`}
            </div>

            <div class="onboard-check-row">
              ${enabledCount > 0 ? checkSvg : html`<span class="dot"></span>`}
              <div class="grow">
                <b>Contributing (optional)</b>
                <div class="sub">${enabledCount > 0 ? `Sharing ${enabledCount} account${enabledCount === 1 ? '' : 's'} with stop-at guards` : 'Just using the pool (enable sharing anytime)'}</div>
              </div>
            </div>
          </div>

          ${cli.installed && html`<div class="onboard-cmd-grid">
            <${Cmd} text="relay codex" toastLabel="Copied relay codex" />
            <${Cmd} text="relay claude" toastLabel="Copied relay claude" />
            <${Cmd} text="relay agy" toastLabel="Copied relay agy" />
          </div>`}
        </div>`}
      </div>

      ${error && html`<p class="err modal-error" role="alert">${error}</p>`}
      <div class="onboard-foot">
        <div class="row">
          ${step === 0
            ? html`<button type="button" class="small ghost" disabled=${modalBusy} onClick=${() => !modalBusy && onClose?.('dismissed')}>Skip guide</button>`
            : html`<button type="button" class="small" onClick=${() => go(step - 1)}>← Back</button>`}
          ${step === 3 && onOpenApps && html`<button type="button" class="small" disabled=${modalBusy} onClick=${() => !modalBusy && onOpenApps()}>Open Other apps</button>`}
        </div>
        <div class="row">
          ${step === 2 && enabledCount === 0 && html`<button type="button" class="small" onClick=${() => go(3)}>Skip for now — just use the pool</button>`}
          ${step === 0 && html`<button type="button" class="main" disabled=${nameDirty && modalBusy} onClick=${() => go(1)}>Next: Use the Pool →</button>`}
          ${step === 1 && html`<button type="button" class="main" onClick=${() => go(2)}>Next: Contribute →</button>`}
          ${step === 2 && html`<button type="button" class="main" onClick=${() => go(3)}>Next: Ready →</button>`}
          ${step === 3 && html`<button type="button" class="main" disabled=${modalBusy} onClick=${() => !modalBusy && onClose?.('completed')}>Finish & Open Circle</button>`}
        </div>
      </div>
    </div>
  </dialog>`;
}

// What a pasted invite is, when it is not the kind this field takes. A hint only: the server decides.
export function inviteCodeHint(raw, kind) {
  const text = String(raw || '').trim();
  if (!text) return '';
  if (kind === 'circle') {
    if (text.startsWith('circle1_') || 'circle1_'.startsWith(text)) return '';
    return /^[a-z-]+:\/\/|inv_/i.test(text)
      ? 'This looks like a Team Gateway link. Choose Team Gateway to use it.'
      : 'Circle invite codes start with circle1_.';
  }
  return text.startsWith('circle1_') ? 'This is a Private Circle invite. Choose Private Circle to use it.' : '';
}

// The circle page shows one job at a time. Every panel stays mounted, so a draft or an open
// disclosure is still there when you come back to it.
function CircleTabs({ tabs, value, onChange }) {
  const move = (e) => {
    const at = tabs.findIndex((t) => t.id === value);
    const to = { ArrowRight: at + 1, ArrowLeft: at - 1, Home: 0, End: tabs.length - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    const next = tabs[(to + tabs.length) % tabs.length].id;
    onChange(next);
    e.currentTarget.querySelector?.(`#circle-tab-${next}`)?.focus();
  };
  return html`<div class="subtabs" role="tablist" aria-label="Circle sections" onKeyDown=${move}>
    ${tabs.map((t) => html`<button key=${t.id} type="button" role="tab" id=${`circle-tab-${t.id}`}
      aria-selected=${t.id === value ? 'true' : 'false'} aria-controls=${`circle-panel-${t.id}`}
      tabIndex=${t.id === value ? 0 : -1} onClick=${() => onChange(t.id)}>
      ${t.label}${t.count ? html`<span class=${`count ${t.tone || ''}`}>${t.count}</span>` : ''}
    </button>`)}
  </div>`;
}

export function CircleView({
  v = {},
  act,
  circleId,
  isNew = false,
  onCreated,
  onLeft,
  setTab,
  liftedInvite,
  setLiftedInvite,
  drafts = null,
  autoOpenGuide = false,
  shellError,
  onGuideConsumed,
  callApi = call,
  pollMs = 1000,
}) {
  const localDraftsRef = useRef({ policy: new Map(), member: new Map() });
  const draftMaps = drafts || localDraftsRef.current;
  const initialSummary = isNew
    ? null
    : (v.circle_summary?.circle_id === circleId ? v.circle_summary : null);
  const [view, setView] = useState(initialSummary);
  const [actionErr, setActionErr] = useState('');
  const [retryAction, setRetryAction] = useState(null);
  const [pollErr, setPollErr] = useState('');
  const [busy, setBusy] = useState(false);
  const [busyOp, setBusyOp] = useState('');
  const [name, setName] = useState('');
  const [myName, setMyName] = useState(null); // null until typed: the remembered name shows
  const [code, setCode] = useState('');
  const [preview, setPreview] = useState(null);
  const [localInvite, setLocalInvite] = useState(null);
  const [confirmLeave, setConfirmLeave] = useState(false);
  const [confirmReset, setConfirmReset] = useState(false);
  const [policyOpen, setPolicyOpen] = useState(false);
  const [policySession, setPolicySession] = useState(0);
  const policyDirty = useRef(false);
  const [guideOpen, setGuideOpen] = useState(false);
  const [nameSheet, setNameSheet] = useState(''); // '', 'ask' or 'edit'
  const [section, setSection] = useState('friends');
  const [manageOpen, setManageOpen] = useState(false);
  const [pairOpen, setPairOpen] = useState(false);
  const tickNow = Math.floor(Date.now() / 1000);
  const generation = useRef(0);
  const actionErrRef = useRef(null);
  useEffect(() => {
    if (!actionErr) return;
    actionErrRef.current?.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
  }, [actionErr]);
  const invitingRef = useRef(false);
  const lastViewJsonRef = useRef(initialSummary ? JSON.stringify(initialSummary) : null);
  const autoCheckedKey = useRef('');
  const guidedKey = useRef('');

  const invite = setLiftedInvite ? liftedInvite : localInvite;
  const setInvite = (val) => {
    if (setLiftedInvite) {
      setLiftedInvite(circleId, val);
    } else {
      setLocalInvite(val);
    }
  };

  // Reset per-screen local state whenever switching between circle screens (preserve lifted invites!).
  useEffect(() => {
    generation.current += 1;
    const init = isNew ? null : (v.circle_summary?.circle_id === circleId ? v.circle_summary : null);
    setView(init);
    lastViewJsonRef.current = init ? JSON.stringify(init) : null;
    setActionErr('');
    setPollErr('');
    setPreview(null);
    setConfirmLeave(false);
    setConfirmReset(false);
    setRetryAction(null);
    setGuideOpen(false);
    setNameSheet('');
    setPolicyOpen(false);
    setPolicySession(0);
    policyDirty.current = false;
    setSection('friends');
    setManageOpen(false);
    setPairOpen(false);
    setName('');
    setMyName(null);
    setCode('');
    if (!setLiftedInvite) setLocalInvite(null);
  }, [circleId, isNew]);

  // Active local in-process circle consumes root v.circle_summary directly — no duplicate 1s peers poll!
  const isActiveLocal = !isNew
    && !!circleId
    && v.mode === 'circle'
    && v.circle_summary?.circle_id === circleId
    && !!v.circle_summary?.running
    && !v.circle_summary?.external;

  useLayoutEffect(() => {
    if (!isActiveLocal || !v.circle_summary) return;
    const { changed, json } = shouldUpdateRootView(lastViewJsonRef.current, v.circle_summary);
    if (changed) {
      lastViewJsonRef.current = json;
      setView(v.circle_summary);
    }
    setPollErr('');
  }, [isActiveLocal, v.circle_summary]);

  const deadlines = [];
  if (invite?.expiresAt > tickNow || view?.in_flight?.length ||
      view?.accounts?.some((a) => a.bench_until > tickNow)) deadlines.push(tickNow + 1);
  for (const a of view?.accounts || []) deadlines.push(a.expires);
  for (const ev of view?.recent_activity || []) deadlines.push(nextAge(ev.at, tickNow));
  for (const p of view?.peers || []) deadlines.push(nextAge(p.last_active_at, tickNow));
  useDeadline(tickNow, deadlines);

  // Auto-open onboarding modal on new create/join or brand-new unguided circles. Its first card
  // asks for a name; a circle past onboarding that still has none gets the one-field pop-up, once.
  useEffect(() => {
    if (isNew || !view || !view.configured || view.corrupt) return;
    if (circleId && view.circle_id && view.circle_id !== circleId) return; // still the previous circle's view
    const key = onboardKey(circleId || view.circle_id, view.id);
    if (autoOpenGuide) {
      guidedKey.current = key;
      setGuideOpen(true);
      onGuideConsumed?.();
      return;
    }
    if (autoCheckedKey.current === key) return;
    autoCheckedKey.current = key;
    const now = Math.floor(Date.now() / 1000);
    const peersList = view.peers || [];
    const isFresh = peersList.length === 0
      || peersList.some((p) => !p.approved)
      || (view.created_at && now - view.created_at < 86400);
    if (isFresh && !seenGuides.has(key) && !safeStorage.get(key)) {
      seenGuides.add(key);
      guidedKey.current = key;
      setGuideOpen(true);
      return;
    }
    const nameKey = namePromptKey(circleId || view.circle_id, view.id);
    if (guideOpen || guidedKey.current === key || typeof view.my_name !== 'string' || sanitizeUntrustedText(view.my_name)
        || seenNamePrompts.has(nameKey) || safeStorage.get(nameKey)) return;
    seenNamePrompts.add(nameKey);
    setNameSheet('ask');
  }, [isNew, circleId, view?.circle_id, view?.configured, view?.corrupt, view?.id, autoOpenGuide]);

  const closeNameSheet = () => {
    if (nameSheet === 'ask') {
      const key = namePromptKey(circleId || view?.circle_id, view?.id);
      seenNamePrompts.add(key);
      safeStorage.set(key, 'dismissed');
    }
    setNameSheet('');
  };
  const saveMyName = async (next) => {
    const res = await run({ op: 'my_name', my_name: next });
    if (!res) return;
    const shown = sanitizeUntrustedText(res?.my_name) || next;
    setNameSheet('');
    toast(`Friends will see you as ${shown}`, { tone: 'ok' });
  };

  const closeGuide = (reason) => {
    setGuideOpen(false);
    const key = onboardKey(circleId || view?.circle_id, view?.id);
    seenGuides.add(key);
    safeStorage.set(key, JSON.stringify({ status: reason || 'dismissed', at: Date.now() }));
  };

  // Auto-clear an active invite once a peer uses it (peer count grows or pending drops to 0).
  useEffect(() => {
    if (!invite || !view) return;
    const peerCount = (view.peers || []).length;
    const pending = view.pending_invites || 0;
    const ageMs = Date.now() - (invite.createdAt || 0);
    if (peerCount > invite.peersBefore) {
      setInvite(null); // the friend's card says what is next; a toast would cover its four words
      return;
    }
    if (pending > 0 && !invite.sawPending) {
      setInvite((prev) => (prev ? { ...prev, sawPending: true } : null));
    } else if (pending === 0 && (invite.sawPending || ageMs > 2500)) {
      setInvite(null);
      toast('Invite used or cleared', { tone: 'info' });
    }
  }, [view?.peers?.length, view?.pending_invites, !!invite]);

  const run = async (action) => {
    // Synchronous double-click lock for invite generation (QA L4).
    if (action.op === 'invite') {
      if (invitingRef.current) return false;
      invitingRef.current = true;
    }
    const current = ++generation.current;
    setBusy(true);
    setBusyOp(action.op || '');
    setRetryAction(null);
    setActionErr('');
    const payload = { ...action };
    if (isNew && (action.op === 'create' || action.op === 'join')) {
      payload.new = true;
    } else if (circleId && action.op !== 'invite_preview') {
      payload.circle_id = circleId;
    }
    try {
      const result = await callApi('circle', { action: payload });
      if (current !== generation.current) return false;
      if (result?.code) {
        const copied = await copy(result.code);
        setInvite({
          code: result.code,
          expiresAt: result.expires_at || Math.floor(Date.now() / 1000) + 600,
          copied,
          showCode: !copied,
          peersBefore: (view?.peers || []).length,
          sawPending: false,
          createdAt: Date.now(),
        });
        toast(copied ? 'Single-use invite copied (10 min)' : 'Invite created — click Show code', { tone: copied ? 'ok' : 'warn' });
      } else {
        lastViewJsonRef.current = JSON.stringify(result);
        setView(result);
        setCode('');
        setPreview(null);
        if (action.op === 'join') setPairOpen(false);
        if (['revoke', 'stop', 'leave', 'clear_invites'].includes(action.op)) setInvite(null);
        if (action.op === 'pause') toast(action.paused ? 'Sharing paused' : 'Sharing resumed', { tone: 'info' });
        if (action.op === 'clear_invites') toast('Unused invites cleared', { tone: 'info' });
        if (action.op === 'leave') toast('Left circle cleanly', { tone: 'info' });
        if (isNew && (action.op === 'create' || action.op === 'join') && result?.circle_id && onCreated) {
          onCreated(result.circle_id);
        }
        if (action.op === 'leave' && onLeft) {
          onLeft(circleId);
        }
      }
      dispatchRefresh();
      return result ?? true;
    } catch (e) {
      if (current === generation.current) {
        let msg = humanizeError(e);
        if (action.op === 'join' && /interrupted|timed? out/i.test(msg)) {
          msg = `${msg} Make sure your friend’s Agent Relay app is open and the invite hasn’t expired (10 min).`;
        }
        setRetryAction(parsePortConflict(msg) ? action : null);
        setActionErr(msg);
        if (!pairOpen && action.op !== 'my_name') toast(msg, { tone: 'bad' }); // the pop-up it came from shows it
      }
      return false;
    } finally {
      if (action.op === 'invite') invitingRef.current = false;
      if (current === generation.current) {
        setBusy(false);
        setBusyOp('');
      }
    }
  };

  // Even older backends require a separate, explicit join decision.
  const requestPreview = async (rawCode) => {
    const trimmed = String(rawCode || '').trim();
    if (!trimmed || busy) return;
    setBusy(true);
    setBusyOp('invite_preview');
    setRetryAction(null);
    setActionErr('');
    try {
      const info = await callApi('circle', { action: { op: 'invite_preview', code: trimmed } });
      setPreview({ code: trimmed, data: info });
    } catch (e) {
      if (/^(Unknown circle action|Start this circle first)\.?$/i.test(humanizeError(e))) {
        setPreview({ code: trimmed, legacy: true });
        return;
      }
      const msg = humanizeError(e);
      setActionErr(msg);
      if (!pairOpen) toast(msg, { tone: 'bad' });
    } finally {
      setBusy(false);
      setBusyOp('');
    }
  };

  // Single-flight guarded `peers` polling ONLY for inactive, stopped, or external CLI circles.
  // Successful polls clear ONLY `pollErr` — never erasing `actionErr` (Fix R2)!
  useEffect(() => {
    if (isNew || !circleId || isActiveLocal || busy) return;
    let live = true;
    let timer = 0;
    let inFlight = false;
    let pending = false;

    const pollOnce = async () => {
      if (!live) return;
      if (isDocHidden()) return;
      if (inFlight) {
        pending = true;
        return;
      }
      clearTimeout(timer);
      inFlight = true;
      const stamp = generation.current;
      try {
        const next = await callApi('circle', { action: { op: 'peers', circle_id: circleId } });
        if (live && stamp === generation.current) {
          const { changed, json } = shouldUpdateRootView(lastViewJsonRef.current, next);
          if (changed) {
            lastViewJsonRef.current = json;
            setView(next);
          }
          // Fix R2: clear ONLY pollErr, NEVER actionErr!
          setPollErr('');
        }
      } catch (e) {
        if (live && stamp === generation.current) setPollErr(humanizeError(e));
      } finally {
        inFlight = false;
        if (live) {
          if (pending) {
            pending = false;
            pollOnce();
          } else if (!isDocHidden()) {
            timer = setTimeout(pollOnce, pollMs);
          }
        }
      }
    };

    const onResume = () => {
      if (live && !isDocHidden()) pollOnce();
    };
    pollOnce();
    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      document.addEventListener('visibilitychange', onResume);
    }
    if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
      window.addEventListener('focus', onResume);
    }
    return () => {
      live = false;
      clearTimeout(timer);
      if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
        document.removeEventListener('visibilitychange', onResume);
      }
      if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
        window.removeEventListener('focus', onResume);
      }
    };
  }, [busy, circleId, isNew, isActiveLocal]);

  const activeLabel = activeWorkspaceLabel(v);
  const codeHint = inviteCodeHint(code, 'circle');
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
  const role = circleRole(view);
  const caps = circleCapabilities(view);
  const isAdmin = role === 'admin' || role === 'co_admin';
  const claimant = view?.role === 'unknown' && view.can && view.admin?.verified === 'none' ? view.admin.id : null;
  const admins = view?.admins || [];
  const bootErr = !isNew && v.active_circle === circleId ? v.circle_boot_error : '';
  const portConflict = actionErr ? retryAction && parsePortConflict(actionErr) : parsePortConflict(bootErr);
  const myCircleName = sanitizeUntrustedText(view?.my_name);
  const myJoinedName = sanitizeUntrustedText(view?.joined_name);
  const newMyName = myName ?? sanitizeUntrustedText(v.my_name);
  const cleanNewName = sanitizeUntrustedText(newMyName);
  const cancelPreview = () => {
    setPreview(null);
    setRetryAction(null);
    setActionErr('');
  };
  const previewCard = preview && (preview.legacy
    ? html`<${ConfirmDialog} open title="Join without a preview?"
        body="This version cannot preview the invite or check for an existing membership. Only continue with a trusted invitation. For a saved circle, pair inside that circle."
        confirmLabel="Join without preview" busy=${busy} onCancel=${cancelPreview}
        onConfirm=${() => { setPreview(null); run({ op: 'join', code: preview.code, ...(!configured && cleanNewName ? { my_name: cleanNewName } : {}) }); }} />`
    : html`<${InvitePreviewCard} preview=${preview.data} busy=${busy} existing=${configured} myName=${newMyName}
        onCancel=${cancelPreview}
        onConfirm=${(opts) => run({ op: 'join', code: preview.code, ...opts })} />`);
  const policyKey = circleId || view?.circle_id || 'default';
  const hasPolicyDraft = policyDirty.current || draftMaps.policy.has(policyKey);
  const openPolicy = () => {
    // A draft survives closing the editor and workspace switches; without one it starts from what is published now.
    setPolicySession((n) => (n === 0 ? 1 : (!hasPolicyDraft ? n + 1 : n)));
    setManageOpen(false);
    setPolicyOpen(true);
  };
  const discardPolicy = (reload) => {
    draftMaps.policy.delete(policyKey);
    policyDirty.current = false;
    setPolicySession((n) => n + 1);
    setPolicyOpen(reload === true);
  };
  const closePair = () => {
    setPairOpen(false);
    setPreview(null);
  };
  // From the circle settings: close them only when the change went through.
  const manage = async (action) => {
    if (await run(action)) setManageOpen(false);
  };
  const pending = peers.filter((p) => !p.approved);
  const friends = peers.filter((p) => p.approved);
  const live = (view?.in_flight || []).length;
  const sections = [
    { id: 'friends', label: 'Friends', count: pending.length ? `${pending.length} to verify` : friends.length, tone: pending.length ? 'warn' : '' },
    view?.limits && { id: 'sharing', label: 'Sharing', count: (view.accounts || []).filter((a) => a.enabled).length },
    running && { id: 'activity', label: 'Activity', count: live ? `${live} live` : 0, tone: 'live' },
  ].filter(Boolean);
  const current = sections.some((t) => t.id === section) ? section : 'friends';
  const multiSection = sections.length > 1;
  const panel = (id) => (multiSection
    ? {
        class: 'circle-panel',
        role: 'tabpanel',
        id: `circle-panel-${id}`,
        'aria-labelledby': `circle-tab-${id}`,
        tabIndex: id === 'activity' ? 0 : null,
        hidden: current !== id,
      }
    : { class: 'circle-panel', hidden: current !== id });
  const friendCard = (peer) => html`<${CircleFriend} key=${peer.id + peer.phrase} peer=${peer} circleLimits=${view?.limits} revision=${view?.revision}
    draftKey=${`${policyKey}:${peer.id}:${peer.phrase}`} draftStore=${draftMaps.member}
    run=${run} busy=${busy} error=${actionErr} nowSec=${tickNow} canManageAdmins=${caps.manage_admins} coAdmin=${admins.some((a) => a.id === peer.id)} />`;
  const [statusTone, statusLabel] = describeCircleStatus(view, v.active_circle === circleId ? v.ui_status : null);

  const backupName = circleId && circleId !== 'default' ? `circle-${circleId}.json.bak` : 'circle.json.bak';
  if (corrupt) {
    return html`<div class="circles">
      ${actionErr && html`<div ref=${actionErrRef} class="err update-banner" id="circle-action-error" role="alert"><span class="grow">${actionErr}</span><button type="button" class="small" onClick=${() => setActionErr('')}>Dismiss</button></div>`}
      ${pollErr && html`<p class="err" role="alert">${pollErr}</p>`}
      <section class="card" id="corrupt-circle-recovery">
        <header class="card-head"><h2 class="grow">Unreadable Private Circle state</h2><${Pill} tone="bad">Needs recovery<//></header>
        <p class="note">The saved <code>circle.json</code> file for this circle could not be read. Resetting saves a backup (<code>${backupName}</code>) and removes the damaged record without touching your local provider logins.</p>
        <div><button type="button" class="danger" disabled=${busy} onClick=${() => setConfirmReset(true)}>Reset damaged circle</button></div>
      </section>
      <${ConfirmDialog}
        open=${confirmReset}
        title="Reset damaged circle?"
        body=${html`Back up the unreadable file to <code>${backupName}</code> and remove this damaged circle profile? Your local provider logins and other workspaces stay untouched.`}
        confirmLabel=${busy ? 'Resetting…' : 'Confirm reset'}
        busy=${busy}
        onCancel=${() => setConfirmReset(false)}
        onConfirm=${async () => { await run({ op: 'leave' }); setConfirmReset(false); }} />
    </div>`;
  }

  return html`<div class="circles">
    ${!configured && v.unresolved_hosted && v.mode === 'gateway' && html`<p class="note t-warn">Note: Gateway-direct hosted tokens on your Team Gateway stay active on the gateway until wiped or expired; local sharing stops when switching.</p>`}
    ${portConflict ? html`<${PortConflictCard} port=${portConflict} busy=${busy} circleId=${configured && !isNew ? circleId : null}
      onRetry=${() => run(actionErr ? retryAction : { op: 'start' })} />`
      : actionErr && html`<div ref=${actionErrRef} class="err update-banner" id="circle-action-error" role="alert">
        <span class="grow">${actionErr}</span>
        <button type="button" class="small" onClick=${() => setActionErr('')}>Dismiss</button>
      </div>`}
    ${!portConflict && bootErr && !actionErr && html`<p class="err" role="alert">${humanizeError(bootErr)}</p>`}
    ${pollErr && html`<p class="err" id="circle-poll-error" role="alert">${pollErr}</p>`}

    ${!configured ? html`<div class=${`circle-start-grid${preview ? ' one' : ''}`}>
      ${!preview && html`<form class="card" onSubmit=${(e) => { e.preventDefault(); if (!busy && name.trim()) run({ op: 'create', name: name.trim(), ...(cleanNewName ? { my_name: cleanNewName } : {}) }); }}>
        <header><h2>Create a Private Circle</h2></header>
        <p class="note">Start a new circle and invite friends. You become its admin.</p>
        <label class="field">Circle name<input type="text" maxLength="64" placeholder="Friday Club" value=${name} onInput=${(e) => setName(e.target.value)} /></label>
        <${YourName} id="create-my-name" value=${newMyName} disabled=${busy} onInput=${setMyName}
          hint="Shown on invite previews and once friends approve" />
        <button id="circle-create" type="submit" class="main" disabled=${busy || !name.trim()}>${busyOp === 'create' ? html`<span class="spin" aria-hidden="true"></span>Creating circle…` : 'Create circle'}</button>
      </form>`}
      ${preview ? previewCard
      : html`<form class="card" onSubmit=${(e) => { e.preventDefault(); if (!busy && code.trim()) requestPreview(code); }}>
        <header><h2>Join a friend’s circle</h2></header>
        <p class="note">Paste the invite they sent. You review it before you join.</p>
        <label class="field">Circle invite code<input type="text" autoComplete="off" spellcheck="false" placeholder="circle1_…" value=${code} aria-describedby=${codeHint ? 'circle-code-hint' : null} onInput=${(e) => setCode(e.target.value)} /></label>
        ${codeHint && html`<p class="field-hint" id="circle-code-hint" role="status">${codeHint}</p>`}
        <button type="submit" class=${code.trim() ? 'main' : ''} disabled=${busy || !code.trim()}>${busyOp === 'invite_preview' ? html`<span class="spin" aria-hidden="true"></span>Checking invite…` : busyOp === 'join' ? html`<span class="spin" aria-hidden="true"></span>Connecting to friend…` : 'Pair with a friend'}</button>
      </form>`}
    </div>` : html`
      ${otherActive && html`<div class="ws-banner" id="circle-switch-banner">
        <div class="ws-banner-text">
          <b>${activeLabel} is currently active</b>
          <span>Only one runs at a time. Switching pauses ${activeLabel} and keeps its membership and friends.</span>
          ${v.unresolved_hosted && v.mode === 'gateway' && html`<span class="t-warn">Gateway-direct hosted tokens remain active on the gateway until wiped or expired.</span>`}
        </div>
        <button type="button" class="main" disabled=${busy} onClick=${() => run({ op: 'start' })}>Pause & switch here</button>
      </div>`}

      <section class="card circle-head-card">
        <header class="card-head">
          <h2 class="circle-name">${sanitizeUntrustedText(view?.name) || sanitizeUntrustedText((v.circles || []).find((c) => c.id === circleId)?.name) || 'Private circle'}</h2>
          <${RoleBadge} role=${role} />
          <${Pill} tone=${statusTone}>${statusLabel}<//>
          <div class="circle-actions">
            ${running && caps.invite && html`<button type="button" class=${isAdmin ? 'main' : ''} disabled=${busy || slotsLeft === 0} onClick=${() => run({ op: 'invite' })}>${busyOp === 'invite' ? html`<span class="spin" aria-hidden="true"></span>Creating invite…` : 'Copy a new invite'}</button>`}
            ${running && hasProviders && html`<button type="button" disabled=${busy} onClick=${() => run({ op: 'pause', paused: !view.paused })}>${view.paused ? 'Resume sharing' : 'Pause sharing'}</button>`}
            ${!running && html`<button type="button" class="main" id="circle-start" disabled=${busy} onClick=${() => run({ op: 'start' })}>${otherActive ? 'Switch to this circle' : 'Start circle'}</button>`}
            <button type="button" id="circle-open-guide" class="ghost" onClick=${() => setGuideOpen(true)}>
              <svg class="role-ic" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M2.5 3.5h4.2c1 0 1.3.5 1.3 1.3v8c0-.8-.5-1.3-1.3-1.3H2.5v-8Zm11 0H9.3c-1 0-1.3.5-1.3 1.3v8c0-.8.5-1.3 1.3-1.3h4.2v-8Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>
              <span class="guide-text">Guide</span>
            </button>
            <button type="button" id="circle-manage" class="ghost" aria-haspopup="dialog" onClick=${() => setManageOpen(true)}>Manage</button>
          </div>
        </header>
        ${role === 'unknown' && html`<div class="row circle-claim">
          ${claimant ? html`<span class="t-warn">Unverified admin claim</span><${Identity} person=${view.admin} />
            <button key=${claimant} type="button" class="small" disabled=${busy} onClick=${async () => {
              const ok = await run({ op: 'admin_pin', id: claimant });
              if (ok) toast('Trusted admin pinned for this circle', { tone: 'ok' });
            }}>Trust <bdi>${sanitizeUntrustedText(view.admin.label)}</bdi> <bdi dir="ltr">${claimant.slice(0, 12)}</bdi> as admin</button>`
          : html`<span class="sub grow">No verified admin recorded.</span>
            ${view?.can && !view.admin && html`<button type="button" class="small" disabled=${busy} onClick=${async () => {
              const ok = await run({ op: 'admin_claim' });
              if (ok) toast('Admin claim published for this legacy circle', { tone: 'info' });
            }}>Claim admin</button>`}`}
        </div>`}
        ${view?.admin_conflict && html`<div class="notice" role="alert">Conflicting admin documents were received. Your current verified settings were kept; verify with your circle admin.</div>`}
        ${view?.transfer_pending && html`<div class="notice" role="status">Admin transfer is pending — waiting for the new admin to publish the next grant.</div>`}
        ${invite && html`<div class="circle-verify">
          <div class="row">
            <p class="note grow">${inviteExpired ? 'This invite has expired. Generate a new one to pair another friend.' : `${invite.copied ? 'Invite copied to clipboard' : 'Invite generated (copy or reveal below)'} · single use · ${formatCountdown(invite.expiresAt, tickNow)}`}</p>
            ${!inviteExpired && html`<button type="button" class="small" onClick=${() => setInvite((prev) => (prev ? { ...prev, showCode: !prev.showCode } : null))}>${invite.showCode ? 'Hide code' : 'Show code'}</button>`}
          </div>
          ${!inviteExpired && html`<${Cmd} text=${invite.code} shown=${invite.showCode ? invite.code : `Single use · ${formatCountdown(invite.expiresAt, tickNow)}`} copyLabel="Copy circle invite code" toastLabel="Circle invite copied" />`}
        </div>`}
      </section>

      ${view?.policy_unseen && !isAdmin && html`<${CirclePolicyBanner} view=${view} run=${run} busy=${busy} error=${actionErr} />`}

      <p class="sr-only" role="status">${pending.length > 0 ? 'A friend joined. Compare the four words before you approve.' : ''}</p>
      ${pending.length > 0 && current !== 'friends' && html`<div class="notice" id="circle-verify-notice">
        <span class="grow"><b>${pending.length === 1 ? html`<bdi>${peerDisplayName(pending[0])}</bdi>` : `${pending.length} friends`}</b> ${pending.length === 1 ? 'is' : 'are'} waiting for you to compare the four words.</span>
        <button type="button" class="small main" onClick=${() => { setSection('friends'); document.getElementById?.('circle-tab-friends')?.focus(); }}>Verify</button>
      </div>`}

      ${sections.length > 1 && html`<${CircleTabs} tabs=${sections} value=${current} onChange=${setSection} />`}

      <div ...${panel('friends')}>
        ${pending.map(friendCard)}
        ${peers.length === 0 ? html`<section class="card circle-empty">
            <header><h2>No friends paired yet</h2></header>
            ${!running ? html`<p class="note">Start this circle to pair with a friend.</p>`
            : isAdmin && caps.invite ? html`<ol class="steps">
                <li><b>Copy a new invite</b> above and send it to a friend. It works once, for 10 minutes.</li>
                <li>They paste it into Agent Relay on their computer.</li>
                <li>Compare the four words on a call, then approve each other.</li>
              </ol>`
            : html`<p class="note">Paste an invite code from a friend in this circle to pair directly.</p>`}
            ${running && html`<div class="row"><button type="button" id="circle-pair-open" aria-haspopup="dialog" onClick=${() => setPairOpen(true)}>Have an invite code?</button></div>`}
          </section>`
        : html`<section class="card circle-friends">
            <header class="card-head">
              <h2>Friends</h2>
              <span class="sub grow">${friends.length} of ${maxFriends}${pendingInvites ? ` · ${pendingInvites} unused invite${pendingInvites === 1 ? '' : 's'}` : ''}${slotsLeft === 0 ? ' · Circle capacity full' : ''}</span>
              ${running && html`<button type="button" id="circle-pair-open" class="small ghost" aria-haspopup="dialog" onClick=${() => setPairOpen(true)}>Have an invite code?</button>`}
            </header>
            ${friends.length > 0 ? friends.map(friendCard) : html`<p class="note">Friends you approve show up here.</p>`}
          </section>`}
        ${running && peers.length > 0 && html`<p class="note circle-use">To use the pool, run <code>relay codex</code>, <code>relay claude</code> or <code>relay agy</code>${setTab ? html`, or <button type="button" class="link" onClick=${() => setTab('apps')}>set up another app</button>` : ''}.</p>`}
        ${running && !caps.invite && html`<p class="note">Ask the circle admin to invite additional friends.</p>`}
      </div>

      ${view?.limits && html`<div ...${panel('sharing')}>
        <${CircleSharing} view=${view} localLogins=${v.local_logins || []} v=${v} act=${act} run=${run} busy=${busy} error=${shellError} nowSec=${tickNow} />
      </div>`}

      ${running && html`<div ...${panel('activity')}>
        <${CircleLiveActivity} view=${view} nowSec=${tickNow} />
      </div>`}

      <${Sheet} open=${pairOpen} title=${preview && !preview.legacy ? 'Review this invite' : 'Pair with a friend'}
        busy=${busy} error=${actionErr} onClose=${closePair}>
        ${preview && !preview.legacy ? previewCard : html`<form class="stack" onSubmit=${(e) => { e.preventDefault(); if (!busy && code.trim()) requestPreview(code); }}>
          <p class="note">Paste the code a friend in this circle sent you. You review it before pairing.</p>
          <label class="field">Circle invite code<input type="text" data-autofocus autoComplete="off" spellcheck="false" placeholder="circle1_…" value=${code} aria-describedby=${codeHint ? 'circle-code-hint' : null} onInput=${(e) => setCode(e.target.value)} /></label>
          ${codeHint && html`<p class="field-hint" id="circle-code-hint" role="status">${codeHint}</p>`}
          <div class="row"><button type="submit" class="main push" disabled=${busy || !code.trim()}>${busyOp === 'invite_preview' ? 'Checking…' : 'Pair with a friend'}</button></div>
        </form>`}
      <//>
      ${preview?.legacy && previewCard}

      <${Sheet} open=${manageOpen} id="circle-manage-sheet" title="Manage circle" busy=${busy} error=${actionErr} onClose=${() => setManageOpen(false)}>
        ${!view?.policy_unseen && sanitizeUntrustedText(view?.policy?.welcome) && html`<blockquote class="policy-quote">${sanitizeUntrustedText(view.policy.welcome)}</blockquote>`}
        ${view?.admin && html`<div class="row circle-admin-key">
          <span class=${view.admin.verified === 'none' ? 't-warn' : 'sub'}>${view.admin.verified === 'anchored' ? 'Verified admin' : view.admin.verified === 'pinned' ? 'Trusted admin' : 'Unverified admin claim'}</span>
          <${Identity} person=${view.admin} />
        </div>`}
        ${admins.length > 0 && html`<div aria-label="Co-admin roster">
          <h3>Co-admins</h3>
          ${admins.map((admin) => html`<div key=${admin.id} class="row">
            <${Identity} person=${admin} />
            ${admin.paired === false && !admin.is_me && html`<span class="sub">Not paired</span>`}
            ${caps.manage_admins && html`<button type="button" class="small push" disabled=${busy}
              onClick=${() => run({ op: 'admin_remove', id: admin.id })}>Remove co-admin</button>`}
          </div>`)}
        </div>`}
        <ul class="manage-list">
          ${canSetMyName(view) && html`<li><span class="grow"><b>Your name</b><span class="sub">${myCircleName
            ? html`<bdi>${myCircleName}</bdi>${myJoinedName && myJoinedName !== myCircleName && html` · <${JoinedAs} name=${myJoinedName} />`}`
            : 'Not set'}</span></span>
            <button type="button" class="small" id="circle-edit-name" disabled=${busy} aria-haspopup="dialog"
              onClick=${() => { setManageOpen(false); setNameSheet(myCircleName ? 'edit' : 'ask'); }}>${myCircleName ? 'Edit name' : 'Set name'}</button></li>`}
          ${caps.edit_policy && html`<li><span class="grow"><b>Welcome & recommendations${hasPolicyDraft && html` <${Pill} tone="warn">Draft saved<//>`}</b><span class="sub">The note and suggested caps new friends see.</span></span>
            <button type="button" class="small" disabled=${busy} aria-haspopup="dialog" onClick=${openPolicy}>Edit policy</button></li>`}
          ${running && pendingInvites > 0 && html`<li><span class="grow"><b>Unused invites</b><span class="sub">${pendingInvites} not used yet.</span></span>
            <button type="button" class="small" disabled=${busy} onClick=${() => manage({ op: 'clear_invites' })}>Clear unused invites</button></li>`}
          ${running && html`<li><span class="grow"><b>Stop</b><span class="sub">Disconnects everyone until you start it again.</span></span>
            <button type="button" class="small" disabled=${busy} onClick=${() => manage({ op: 'stop' })}>Stop circle</button></li>`}
          <li><span class="grow"><b>Leave</b><span class="sub">Removes this membership from this computer.</span></span>
            <button type="button" class="small danger" id="leave-circle" disabled=${busy} onClick=${() => setConfirmLeave(true)}>Leave circle</button></li>
        </ul>
        ${external && html`<p class="note">Managed by a terminal <code>relay circle start</code> process; changes here sync directly with it.</p>`}
        <details class="login-options"><summary>How a circle works</summary>
          <ul class="facts-list">
            <li>Approved friends pool directly with you — no central server.</li>
            <li>Friends who haven’t paired with each other don’t share.</li>
            <li>When one account hits a limit, requests move to another.</li>
          </ul>
        </details>
      <//>

      <${CircleNameSheet} mode=${nameSheet} view=${view} fallback=${v.my_name} busy=${busy} error=${actionErr}
        onSave=${saveMyName} onClose=${closeNameSheet} />

      ${caps.edit_policy && policySession > 0 && html`<${CirclePolicyEditor} key=${policySession} open=${policyOpen} view=${view} run=${run} busy=${busy}
        error=${actionErr} dirtyRef=${policyDirty} draftKey=${policyKey} draftStore=${draftMaps.policy} onClose=${() => setPolicyOpen(false)} onDiscard=${discardPolicy} />`}

      <${ConfirmDialog}
        open=${confirmLeave}
        title=${`Leave ${sanitizeUntrustedText(view?.name) || 'this circle'}?`}
        body=${html`Leave <b>${sanitizeUntrustedText(view?.name) || 'this circle'}</b> and remove its local key? ${describePeersForLeave(peers)} Your logins and other workspaces are untouched.`}
        warning=${role === 'admin'
          ? 'You are the admin. Transfer admin first, or this circle can never change its admin or policy again.'
          : null}
        confirmLabel=${busy ? 'Leaving…' : 'Confirm leave circle'}
        confirmId="confirm-leave-circle"
        cancelId="cancel-leave-circle"
        busy=${busy}
        onCancel=${() => setConfirmLeave(false)}
        onConfirm=${async () => { await manage({ op: 'leave' }); setConfirmLeave(false); }} />

      <${CircleOnboardingModal}
        open=${guideOpen}
        circleId=${circleId}
        error=${actionErr || shellError || pollErr}
        view=${view}
        v=${v}
        run=${run}
        act=${act}
        busy=${busy}
        invite=${invite}
        nowSec=${tickNow}
        onClose=${closeGuide}
        onOpenApps=${setTab ? () => { closeGuide('completed'); setTab('apps'); } : null} />
    `}
  </div>`;
}

function GatewayJoin({ v, act }) {
  const [link, setLink] = useState('');
  const [name, setName] = useState(v.host_name || '');
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState('');
  const joining = v.joining || busy;
  const linkHint = inviteCodeHint(link, 'gateway');
  const go = async (e) => {
    e.preventDefault(); setBusy(true); setErr('');
    try { await call('join', { link: link.trim(), name }); dispatchRefresh(); }
    catch (x) { setErr(humanizeError(x)); }
    setBusy(false);
  };
  const cancel = async () => {
    const result = await act('cancel_join');
    setBusy(false);
    setErr('');
    if (result !== null) toast('Join cancelled', { tone: 'info' });
  };
  return html`<div class="join-shell">
    <p class="note">Open the invite link your team admin sent, or paste it below. Nothing is shared until you press Start on the next screen.</p>
    ${joining ? html`<section class="card"><header class="card-head"><span class="dot live"></span><h2>Connecting${v.hint_gateway ? ` to ${v.hint_gateway}` : ''}…</h2></header>
      <p class="note">Creating this computer’s key locally and exchanging the one-time invite with the gateway (times out after 20 seconds).</p>
      <div><button type="button" id="cancel-join" onClick=${cancel}>Cancel</button></div></section>`
    : html`<form class="card" onSubmit=${go}>
      <label class="field">Invite link<input type="text" id="invite" value=${link} onInput=${(e) => setLink(e.target.value)} placeholder="https://relay.example.com/join#inv_…" autoComplete="off" spellcheck="false" aria-describedby=${linkHint ? 'gateway-link-hint' : null} /></label>
      ${linkHint && html`<p class="field-hint" id="gateway-link-hint" role="status">${linkHint}</p>`}
      <label class="field">This computer's name<input type="text" id="name" value=${name} onInput=${(e) => setName(e.target.value)} maxLength="40" /></label>
      <button class="main big" id="join" disabled=${!link.trim() || busy}>${busy ? html`<span class="spin" aria-hidden="true"></span>Joining gateway…` : 'Join'}</button>
    </form>`}
    ${(err || v.join_error) && html`<p class="err" id="join-error" role="alert">${err || humanizeError(v.join_error)}</p>`}
  </div>`;
}

function PendingRevocationsCard({ v, act }) {
  const list = v.pending_revocations || [];
  const now = Date.now() / 1000;
  useDeadline(now, list.map((r) => r.expires_at));
  const [copiedId, setCopiedId] = useState('');
  if (!list.length) return null;
  const copyLink = async (id) => {
    const url = await act('pending_revocation_link', { id });
    if (url && await copy(url)) {
      setCopiedId(id);
      toast('Remote wipe link copied', { tone: 'ok' });
      setTimeout(() => setCopiedId(''), 2500);
    }
  };
  return html`<section class="card span-all" id="pending-revocations"><header class="card-head"><h2>Unconfirmed Gateway-direct revocations</h2>
    <${Pill} tone="warn">${list.length} pending<//></header>
    <p class="note">These Gateway-direct grants were disconnected locally while the gateway could not confirm token removal. Open the remote wipe link once the gateway is reachable, or revoke access with your provider directly.</p>
    <ul class="list">${list.map((r) => html`<li key=${r.id}><div class="what">
      <div class="row"><b>${r.provider_name}</b><span class="sub">on ${r.gateway_host} · ${r.expired || r.expires_at <= now ? 'token window expired' : `expires ${dateWhen(r.expires_at)}`}</span></div>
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
      toast('Disconnected from Team Gateway', { tone: 'info' });
      dispatchRefresh();
    } catch (x) { setLeaveErr(humanizeError(x)); }
    setLeaving(false);
  };
  return html`<div><button type="button" id=${`leave-relay${idSuffix}`} onClick=${() => setConfirmLeave(true)}>Leave this relay</button></div>
  <${ConfirmDialog}
    open=${confirmLeave}
    title=${`Leave ${d?.gateway_host || 'Team Gateway'}?`}
    body=${html`Disconnect this computer from ${d?.gateway ? html`<span class="code">${d.gateway}</span>` : 'this Team Gateway'} and clear its local gateway credentials. Your local provider logins and other saved workspaces are untouched.`}
    warning=${unresolved ? 'Gateway-direct warning: At least one hosted grant has not been confirmed wiped remotely. Leaving disconnects locally and saves your remote wipe link in Settings so you can wipe the token once the gateway is reachable.' : null}
    confirmLabel=${leaving ? 'Leaving…' : unresolved ? 'Disconnect locally' : 'Confirm leave'}
    confirmId=${`confirm-leave-relay${idSuffix}`}
    cancelId=${`cancel-leave-relay${idSuffix}`}
    busy=${leaving}
    error=${leaveErr}
    onCancel=${() => { setConfirmLeave(false); setLeaveErr(''); }}
    onConfirm=${leave} />`;
}

function NewConnectionScreen({ v, act, onCircleCreated, setTab, callApi }) {
  const [choice, setChoice] = useState('gateway');
  const activeLabel = activeWorkspaceLabel(v);
  return html`<div class="span-all join-shell wide">
    ${activeLabel && html`<div class="ws-banner">
      <div class="ws-banner-text">
        <b>${activeLabel} is currently active</b>
        <span>A new connection pauses it. Everything you saved stays.</span>
      </div>
    </div>`}
    <nav class="mode-picker" aria-label="Connection type">
      <button type="button" id="tab-gateway" class=${`mode-card${choice === 'gateway' ? ' on' : ''}`}
        aria-current=${choice === 'gateway' ? 'page' : null} onClick=${() => setChoice('gateway')}>
        <span class="mode-card-title">Team Gateway</span>
        <span class="mode-card-desc">Join a company or team server via invite link.</span>
      </button>
      <button type="button" id="tab-circles" class=${`mode-card${choice === 'circle' ? ' on' : ''}`}
        aria-current=${choice === 'circle' ? 'page' : null} onClick=${() => setChoice('circle')}>
        <span class="mode-card-title">Private Circle</span>
        <span class="mode-card-desc">Pool directly with up to 10 friends P2P. No server needed.</span>
      </button>
    </nav>
    ${choice === 'circle'
      ? html`<${CircleView} callApi=${callApi} v=${v} act=${act} isNew=${true} onCreated=${onCircleCreated} setTab=${setTab} />`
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
      <p class="note">Both a Team Gateway (${d?.gateway_host || 'gateway'}) and a Private Circle (${sanitizeUntrustedText(v.circle_summary?.name) || 'circle'}) are saved in this app folder. Agent Relay runs one workspace at a time so logins are never double-shared; both stay saved so you can switch anytime.</p>
      <div class="row">
        <button type="button" class="main" disabled=${busy} onClick=${() => pick('gateway')}>Activate Team Gateway</button>
        <button type="button" class="main" disabled=${busy} onClick=${() => pick('circle')}>Activate Private Circle</button>
      </div>
    </section>`;
  }

  if (gateway?.corrupt || v.corrupt_gateway || v.mode === 'corrupt_gateway') {
    const reset = async () => {
      setBusy(true);
      const result = await act('leave_relay', gwId ? { gatewayId: gwId } : {});
      setConfirmCorruptReset(false);
      if (result !== null) toast('Gateway credentials reset', { tone: 'info' });
      setBusy(false);
    };
    return html`<section class="card span-all" id="corrupt-gateway-recovery">
      <header class="card-head"><h2>Incomplete Team Gateway credentials</h2><${Pill} tone="bad">Needs reset<//></header>
      <p class="note">The saved gateway device record is missing its local key. Resetting clears the broken gateway entry so you can join with a fresh invite without touching your local logins or other workspaces.</p>
      <div><button type="button" class="danger" disabled=${busy} onClick=${() => setConfirmCorruptReset(true)}>Reset gateway credentials</button></div>
      <${ConfirmDialog}
        open=${confirmCorruptReset}
        title="Reset gateway credentials?"
        body="Clear the incomplete gateway credentials now? Your local provider logins and other workspaces stay untouched."
        confirmLabel=${busy ? 'Resetting…' : 'Confirm reset'}
        busy=${busy}
        onCancel=${() => setConfirmCorruptReset(false)}
        onConfirm=${reset} />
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
  return html`<button type="button" class="email" title=${shown ? 'Click to hide email' : 'Click to reveal email'}
    aria-label=${shown ? 'Hide email' : 'Show email'}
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
  return html`<div class="bar"><i class=${`rem scale-fill${tone}`} style=${`--p:${(rem / 100).toFixed(4)}`}></i></div>`;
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
  const enabled = v.hosted_access?.version === 1 && v.hosted_access.providers.includes(l.provider) && !!v.device?.gateway?.startsWith('https://');
  const h = l.hosted;
  const now = Date.now() / 1000;
  const until = h?.until || l.expires - 60;
  const minutes = Math.max(0, Math.floor((until - now) / 60));
  useDeadline(now, choosing || l.direct ? [l.expires - 60, minutes > 0 ? until - minutes * 60 + 0.001 : null] : []);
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
        if (url) {
          const ok = await copy(url);
          setCopied(ok);
          if (ok) toast('Remote owner link copied — keep private', { tone: 'ok' });
        }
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
      <p class="note">Share this login through <b>${v.device?.gateway_host || 'your gateway'}</b> for up to ${duration(Math.min(minutes, Math.floor(v.hosted_access.max_offline_seconds / 60)))} offline? Your refresh token stays here. A compromised gateway could copy your access token and use it outside your limits until the provider invalidates it.</p>
      <label class="check"><span>I trust this gateway with this login’s short-lived access token.</span>
        <input type="checkbox" checked=${consent} onChange=${e => agree(e.target.checked)} /></label>
      <button type="button" disabled=${!consent || !(l.expires > now + 60)} onClick=${() => act('set_hosted',{id:l.id,enabled:true})}>Enable Gateway-direct</button>
    </div>`}
  </div>`;
}

export function Logins({ v, act, preview }) {
  const now = Date.now() / 1000;
  useDeadline(now, v.logins.map((l) => l.expires));
  const [adding, setAdding] = useState(false);
  const addable = Object.keys(v.admin || {}).length ? Object.keys(v.admin) : ['claude', 'codex'];
  const [provider, setProvider] = useState(() => addable[0] || 'codex');
  const selected = addable.includes(provider) ? provider : addable[0];
  const [path, setPath] = useState('');
  const [message, setMessage] = useState('');
  const [idleOpen, setIdleOpen] = useState(false);
  const [recentIds, setRecentIds] = useState([]);
  const add = async (e) => {
    e.preventDefault();
    const answer = await act('add_login', { provider: selected, path });
    if (answer) {
      setMessage(answer);
      setPath('');
      setAdding(false);
      setIdleOpen(true);
      toast('Login folder added', { tone: 'ok' });
    }
  };
  const row = (l) => {
    const expired = l.expires != null && l.expires <= now;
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
        ${l.shared && html`<${ShareSwitch} checked=${!!l.enabled} label=${`Share ${l.name} login`}
          onToggle=${async (next) => {
            setRecentIds((prev) => (prev.includes(l.id) ? prev : [...prev, l.id]));
            const res = await act('set_login', { id: l.id, enabled: next });
            if (res !== null) {
              toast(next ? `Sharing ${l.name}` : `Stopped sharing ${l.name}`, { tone: 'ok' });
              return true;
            }
            toast(`Could not update ${l.name}`, { tone: 'bad' });
            return false;
          }} />`}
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
    <${Copy} label="Copy prompt" toastLabel="Copied login-folder prompt" text=${`Read the Find login folders section of the Agent Relay skill at "${v.skill}". Find the folders where my Claude Code, Codex and Antigravity logins live, including custom homes in environment variables, shell setup and CLI wrappers. Report the agent and absolute path for each folder so I can add it in Agent Relay. Do not open, print, copy or refresh any credentials.`} />
    <span class="sub">Paste the prompt into a coding agent to find login folders.</span>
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

function LocalLoginsCard({ v, act, setTab }) {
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
            ${inCircle && isShared && html`<span class="pill mute">${Math.round(l.stop_at_5h ?? 85)}% cap</span>`}
            <${Pill} tone=${pill[0]}>${pill[1]}<//></div>
          ${(l.email || l.plan) && html`<span class="acct">${l.email && html`<${Email} key=${l.email} text=${l.email} />`}${l.email && l.plan ? ' · ' : ''}${l.plan || ''}</span>`}
          <span class="sub">${l.found || l.email || l.enabled ? l.folder : `Sign in with its CLI to use ${l.folder}`}</span>
          ${inCircle && l.enabled && l.reason && html`<p class="note t-warn">${l.reason}</p>`}
        </div></li>`;
      })}</ul>` : html`<p class="note">No local Claude Code, Codex, or Antigravity logins detected yet.</p>`}
      ${inCircle && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">${keepFreshSublabel(!!v.settings?.keep_fresh)}</span></span>
        <input type="checkbox" checked=${!!v.settings?.keep_fresh} onChange=${async (e) => {
          const on = e.target.checked;
          const res = await act('set_keep_fresh', { on });
          if (res !== null) toast(on ? 'Automatic login renewal enabled' : 'Automatic login renewal paused', { tone: 'info' });
        }} /></label>`}
      <div class="row note-action">
        <p class="note grow">Limits and extra folders are in the Circle tab. Logins never leave this computer.</p>
        ${inCircle && setTab && html`<button type="button" class="small" onClick=${() => setTab('circle')}>Manage sharing in Circle →</button>`}
      </div>
    </section>`;
}

function Welcome({ v, act }) {
  const d = v.device;
  const [fresh, setFresh] = useState(v.settings.keep_fresh);
  const [auto, setAuto] = useState(true);
  const [busy, setBusy] = useState(false);
  const [slowWait, setSlowWait] = useState(false);
  useEffect(() => {
    if (v.welcomed || v.fatal || v.connected) { setSlowWait(false); return; }
    const t = setTimeout(() => setSlowWait(true), 8000);
    return () => clearTimeout(t);
  }, [v.welcomed, v.fatal, v.connected]);
  const start = async () => {
    setBusy(true);
    await act('start', { keepFresh: fresh, autostart: auto });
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
        ${d.shares && html`<label class="check"><span><b>Keep logins fresh</b><span class="sub">${keepFreshSublabel(fresh)}</span></span>
          <input type="checkbox" id="keep-fresh" checked=${fresh} onChange=${(e) => setFresh(e.target.checked)} /></label>`}
        ${!v.headless && html`<label class="check"><span><b>Start with this computer</b><span class="sub">Agent Relay waits in the tray.</span></span>
          <input type="checkbox" id="autostart" checked=${auto} onChange=${(e) => setAuto(e.target.checked)} /></label>`}
      </div>`}
      <div class="welcome-actions">
        <button type="button" class="main big grow" id="start" disabled=${busy || v.starting || waitGateway} onClick=${start}>Start</button>
      </div>
      ${v.start_error && html`<p class="err" role="alert">${v.start_error}</p>`}
      <${LeaveRelayControl} v=${v} act=${act} idSuffix="-welcome" />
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
  // owner's); the mark: where sharing stops. GPU-composited scaleX transforms only.
  const used = Math.min(100, reportedPct(d) ?? 0), base = Math.min(used, d?.base ?? used), mark = Math.min(100, stop ?? 0);
  const poolShare = Math.max(0, used - base);
  return html`<div class="bar"><i class="own scale-fill" style=${`--p:${(base / 100).toFixed(4)}`}></i><i class="pool scale-fill" style=${`--x:${base.toFixed(2)}%;--p:${(poolShare / 100).toFixed(4)}`}></i>
    ${stop != null && html`<b style=${`left:${mark}%`}></b>`}</div>`;
}

const DONOR_STATES = {
  ok: ['ok', 'ready'], paused: ['warn', 'paused'], exhausted: ['warn', 'limit used'], ceiling: ['warn', 'account sharing ceiling reached'],
  duplicate: ['mute', 'already shared elsewhere'],
  login_rejected: ['bad', 'login rejected'], unreachable: ['bad', 'provider unreachable'], no_login: ['mute', 'not signed in'], off: ['mute', 'not shared'],
};

function ThisComputer({ v, act, setTab }) {
  if (!v.device || v.mode !== 'gateway') {
    return html`<${LocalLoginsCard} v=${v} act=${act} setTab=${setTab} />`;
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
        ? ['warn', 'Sign in to share']
        : ['ok', 'On'];
  return html`
    <section class="card"><header class="card-head"><h2>Sharing</h2>
      <${Pill} tone=${pill[0]} id="sharing-state">${pill[1]}<//>
      <span class="grow"></span>
      <button type="button" id="pause" class=${v.paused ? 'main' : ''} disabled=${v.paused_by_admin && !v.paused} onClick=${async () => {
        const next = !v.paused;
        const res = await act('set_paused', { paused: next });
        if (res !== null) toast(next ? 'Sharing paused' : 'Sharing resumed', { tone: 'info' });
      }}>${v.paused ? 'Resume sharing' : v.paused_by_admin ? 'Paused by admin' : 'Pause sharing'}</button></header>
      <p class="note">${paused ? 'Nothing new is sent to this computer. Running answers finish.' : !v.connected ? 'Waiting to reconnect to the gateway before sharing resumes.' : !anyReady ? 'Connected, but no signed-in login is currently enabled for sharing below.' : 'Others use this computer\'s logins up to your share.'}</p>
    </section>
    <section class="card accounts"><header><h2>Logins</h2></header><${Logins} v=${v} act=${act} />
      <label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">${keepFreshSublabel(!!v.settings?.keep_fresh)}</span></span>
        <input type="checkbox" checked=${!!v.settings?.keep_fresh} onChange=${async (e) => {
          const on = e.target.checked;
          const res = await act('set_keep_fresh', { on });
          if (res !== null) toast(on ? 'Automatic login renewal enabled' : 'Automatic login renewal paused', { tone: 'info' });
        }} /></label></section>
    <section class="card activity"><header class="card-head"><h2>Served locally for the pool today</h2>
      ${v.last_served && html`<span class="sub">last <${Ago} t=${v.last_served} /></span>`}</header>
      <div class="figures" id="served"><div><span>Requests</span><b class="num">${served.requests}</b></div>
        <div><span>Tokens</span><b class="num">${tokens(served.input + served.output)}</b></div></div></section>`;
}

function RelayAccount({ v, act, setTab }) {
  const d = v.device;
  if (!d?.uses) {
    return html`<section class="card"><header><h2>No relay account on this computer</h2></header>
      <p class="note">This computer only shares. Ask the admin for an invite that uses the pool.</p></section>`;
  }
  const u = v.used_today || { requests: 0, input: 0, output: 0 }, cli = v.cli || { installed: false, bundled: false };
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
      <div class="cmds"><${Cmd} text="relay claude" toastLabel="Copied relay claude" /><${Cmd} text="relay codex" toastLabel="Copied relay codex" /><${Cmd} text="relay agy" toastLabel="Copied relay agy" /></div>
      ${cli.installed ? html`<p class="note">The relay command is at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note">The relay command is not installed yet.</p>
          <button type="button" onClick=${async () => {
            const res = await act('install_cli');
            if (res !== null) toast('Installed the relay command', { tone: 'ok' });
          }}>Install the relay command</button>`
        : html`<p class="note">The relay command is not on this computer's PATH.</p>`}
      <p class="note">Your own claude, codex and agy keep using your own account.</p></section>
    <section class="card"><header class="card-head"><h2>In other apps</h2><span class="grow"></span>
      <${Pill} tone=${v.proxy?.running ? 'ok' : 'warn'} id="proxy-state">${v.proxy?.running ? 'Running' : 'Off'}<//></header>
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
  const now = Date.now() / 1000;
  useDeadline(now, [a?.next_at, a?.muted_until]);
  if (!a) return null;
  const why = !a.slack ? ASKED.not_set_up()
    : !a.allowed ? ASKED.not_allowed()
    : a.muted && (!a.muted_until || a.muted_until > now) ? paused(a.muted_until)
    : a.next_at && a.next_at > now ? ASKED.cooldown({ retry_at: a.next_at }) : '';
  const ask = async () => {
    setBusy(true);
    setSaid('');
    try {
      const r = await call('ask_donors');
      const msg = (ASKED[r.outcome] || ASKED.failed)(r);
      setSaid(msg);
      toast(msg, { tone: r.outcome === 'sent' ? 'ok' : 'info' });
    } catch (x) {
      const msg = humanizeError(x);
      setSaid(msg);
      toast(msg, { tone: 'bad' });
    }
    setBusy(false);
    dispatchRefresh();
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
      <button type="button" class="small" id="run-check" disabled=${busy} onClick=${run}>${busy ? html`<span class="spin" aria-hidden="true"></span>Checking…` : 'Check again'}</button></div>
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
      <p class="note">Give this to a coding agent on this computer. It adds the relay as a separate account; your own accounts stay as they are.</p>
      <${Chips} id="app-chips" label="Target app" items=${APPS.map(([k]) => [k, k])} value=${app} set=${setApp} />
      <${Cmd} id="agent-prompt" block text=${prompt} copyLabel="Copy setup prompt" toastLabel="Copied setup prompt" />
      <div class="row"><span class="grow note">The skill is kept in this app's folder and stays current with it. For an agent that cannot read files here, copy it instead.</span>
        <span id="copy-skill">${skillText && html`<${Copy} text=${skillText} label="Copy skill" ariaLabel="Copy full Agent Relay skill" toastLabel="Copied full skill" />`}</span></div>
      ${cli.installed ? html`<p class="note">Both use the relay command at <code>${cli.path}</code>.${cli.note ? ` ${cli.note}` : ''}</p>`
        : cli.bundled ? html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not installed yet.</p>
          <button type="button" class="main" id="install-cli" onClick=${async () => {
            const res = await act('install_cli');
            if (res !== null) toast('Installed the relay command', { tone: 'ok' });
          }}>Install the relay command</button>`
        : html`<p class="note" id="cli-missing">Your agent runs the relay command, which is not on this computer's PATH. Install the Agent Relay package from ${downloadPage}.</p>`}</section>
    <${AccountCheck} v=${v} act=${act} client=${client} agent=${agent} />
    <section class="card"><header class="card-head"><h2>Set it up by hand</h2><span class="grow"></span>
      ${a && html`<button type="button" class="small" id="reveal" onClick=${() => setReveal(!reveal)}>${reveal ? 'Hide key' : 'Show key'}</button>`}</header>
      <${Chips} id="agent-chips" label="Coding agent" items=${[['claude', NAMES.claude], ['codex', NAMES.codex], ['antigravity', NAMES.antigravity]]} value=${agent} set=${setAgent} />
      ${a ? html`<p class="note">Add an account named <b>${a.name}</b> with ${agent === 'antigravity' ? 'these gateway environment variables' : 'this home folder and environment'}.</p>
        <${Cmd} id="account-block" block text=${block} shown=${hide(block)} copyLabel=${`Copy ${NAMES[agent]} configuration`} />
        <p class="lab">Or start it in a terminal</p>
        <${Cmd} id="account-command" text=${a.command} shown=${hide(a.command)} copyLabel=${`Copy ${NAMES[agent]} terminal command`} />
        ${agent === 'antigravity' && html`<p class="note">In T3 Code, add a separate Antigravity provider instance and select Google account.</p>`}
        ${agent === 'codex' && (v.mode === 'circle'
          ? html`<p class="note">Apps like T3 Code send their own client name. If the check above fails, add <code>RELAY_CODEX_CLIENTS="T3 Code"</code> on computers running this circle and restart.</p>
            <${Cmd} text='RELAY_CODEX_CLIENTS="T3 Code"' copyLabel="Copy RELAY_CODEX_CLIENTS setting" toastLabel="Copied RELAY_CODEX_CLIENTS" />`
          : html`<p class="note">Apps that run Codex themselves send their own name. Your relay admin allows it; the check above shows whether it is.</p>`)}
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
      toast('Update source saved', { tone: 'ok' });
      dispatchRefresh();
    } catch (x) {
      setUpdErr(humanizeError(x));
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
      ${!v.headless && html`<label class="check ruled"><span><b>Start with this computer</b><span class="sub">Waits in the tray and resumes your connection.</span></span>
        <input type="checkbox" id="set-autostart" checked=${!!v.settings?.autostart} onChange=${async (e) => {
          const on = e.target.checked;
          const res = await act('set_autostart', { on });
          if (res !== null) toast(on ? 'Autostart enabled' : 'Autostart disabled', { tone: 'info' });
        }} /></label>`}
      ${canKeepFresh && html`<label class="check ruled"><span><b>Keep logins fresh</b><span class="sub">${keepFreshSublabel(!!v.settings?.keep_fresh)}</span></span>
        <input type="checkbox" checked=${!!v.settings?.keep_fresh} onChange=${async (e) => {
          const on = e.target.checked;
          const res = await act('set_keep_fresh', { on });
          if (res !== null) toast(on ? 'Automatic login renewal enabled' : 'Automatic login renewal paused', { tone: 'info' });
        }} /></label>`}</section>`}
    ${d && html`<section class="card"><header><h2>Relay</h2></header>
      <dl class="kv"><div><dt>Gateway</dt><dd id="gateway" class="code">${d.gateway}</dd></div><div><dt>Person</dt><dd>${d.person}</dd></div>
        <div><dt>Computer</dt><dd>${d.name}</dd></div><div><dt>Device</dt><dd class="code">${d.device_id}</dd></div>
        <div><dt>Version</dt><dd>Agent Relay ${v.version}</dd></div></dl>
      <${LeaveRelayControl} v=${v} act=${act} /></section>`}
    ${!d && html`<section class="card"><header><h2>About</h2></header>
      <dl class="kv"><div><dt>Mode</dt><dd>${v.mode === 'circle' ? `Private Circle (${sanitizeUntrustedText(v.circle_summary?.name) || 'configured'})` : v.mode === 'paused' ? 'Paused' : 'Not connected'}</dd></div>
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
          ? html`<p class="note">Updates come from ${updateHost} and must carry the Agent Relay signature.</p>
            <${UpdateButton} v=${v} act=${act} />`
          : html`<p class="note">Automatic updates are off. Download new releases from ${manualHost}.</p><${Cmd} text=${manualUrl} copyLabel="Copy download URL" />`)
        : html`<p class="note">This build updates by hand: download the latest release from ${manualHost}.</p><${Cmd} text=${manualUrl} copyLabel="Copy download URL" />`}
      ${v.update?.error && html`<p class="err" role="alert">${v.update.error}</p>`}</section>
    <section class="card"><header><h2>${d ? 'Problems?' : 'Diagnostic logs'}</h2></header>
      <p class="note">${d ? 'Send logs sends this app\'s log to your relay admin. It holds ids and timings, never prompts or logins.' : 'A log archive with ids and timings only, never prompts or logins.'}</p>
      <button type="button" id="send-logs" onClick=${async () => {
        setLogs(d ? 'Sending…' : 'Saving…');
        try {
          const res = await call('send_logs');
          setLogs(res);
          toast(d ? 'Diagnostic logs sent' : 'Diagnostic logs saved', { tone: 'ok' });
        } catch (x) {
          const msg = humanizeError(x);
          setLogs(msg);
          toast(msg, { tone: 'bad' });
        }
      }}>${d ? 'Send logs' : 'Save diagnostic logs'}</button>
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
    // Prune departed device IDs from pulse counters so map memory stays bounded.
    for (const k of pulses.current.keys()) {
      if (k.startsWith('c:') && !view.consumers.has(k.slice(2))) pulses.current.delete(k);
      else if (k.startsWith('d:') && !view.donors.has(k.slice(2))) pulses.current.delete(k);
    }
    const fresh = seen.current;
    seen.current = new Set(recent.map((e) => e.id));
    if (!fresh) return;
    const bump = new Set();
    for (const e of recent) if (e.phase === 'done' && !fresh.has(e.id)) {
      bump.add('c:' + e.consumer_id);
      if (e.donor_id) bump.add('d:' + Board.donorDevice(view.donors, e.donor_id));
    }
    for (const k of bump) pulses.current.set(k, (pulses.current.get(k) || 0) + 1);
  }, [recent, view.donors, view.consumers]);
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
    <ul class="list">${list.map((p) => html`<li><span class=${`dot ${p.online ? 'live' : ''}`}></span><span class="what"><span><b>${p.name}</b> · ${p.online ? 'online' : p.last ? html`seen <${Ago} t=${p.last} />` : 'not seen yet'}</span>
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
    ${pool.board && html`<${PoolBoard} board=${pool.board} gateway=${v.device?.gateway || ''} />`}`;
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

export function Workspace({ v, pollErr, lastOkAt, onRetryPoll, callApi = call }) {
  const gateways = savedGatewaysOf(v);
  const circles = v.circles || [];
  const [ws, setWs] = useState(() => defaultWorkspaceFor(v));
  const tabs = tabsFor(v, ws);
  const [tab, setTab] = useState(() => defaultTabFor(v, ws, tabs));
  const [err, setErr] = useState('');
  const [switching, setSwitching] = useState(false);
  const [invitesByCircle, setInvitesByCircle] = useState({});
  const [justJoinedCircleId, setJustJoinedCircleId] = useState(null);
  const prevActiveKey = useRef(`${v.mode}:${v.active_gateway || ''}:${v.active_circle || ''}`);
  const prevGateways = useRef(gateways.map((g) => g.id));
  const prevCircles = useRef(circles.map((c) => c.id));
  const prevPhaseKey = useRef(`${ws.kind}:${ws.id || ''}:${v.mode}:${v.phase}:${!!v.upgrade}`);

  const circleDraftsRef = useRef({ policy: new Map(), member: new Map() });
  const clearCircleDrafts = (cid) => {
    if (!cid) return;
    circleDraftsRef.current.policy.delete(cid);
    const prefix = `${cid}:`;
    for (const key of [...circleDraftsRef.current.member.keys()]) {
      if (key.startsWith(prefix)) circleDraftsRef.current.member.delete(key);
    }
  };
  const setCircleInvite = (cid, valOrFn) => {
    if (!cid) return;
    setInvitesByCircle((prev) => {
      const cur = prev[cid] || null;
      const next = typeof valOrFn === 'function' ? valOrFn(cur) : valOrFn;
      if (next === cur) return prev;
      const copyMap = { ...prev };
      if (next == null) delete copyMap[cid];
      else copyMap[cid] = next;
      return copyMap;
    });
  };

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
      clearCircleDrafts(ws.id);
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
      const r = await callApi(cmd, args);
      dispatchRefresh();
      return r ?? true;
    } catch (x) {
      const msg = humanizeError(x);
      setErr(msg);
      toast(msg, { tone: 'bad' });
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
    const res = await act('switch_connection', { target: 'paused' });
    if (res !== null) toast('Active workspace paused', { tone: 'info' });
    setSwitching(false);
  };

  const anyCircleRunning = circles.some((c) => c.running) || !!v.circle_summary?.running;
  const canPauseConnection = (v.mode === 'gateway' && gateways.length > 0) || (v.mode === 'circle' && anyCircleRunning);
  const statusKey = v.ui_status || v.tray || 'offline';
  const [tone, label] = (v.mode === 'circle' && v.circle_summary)
    ? describeCircleStatus(v.circle_summary, v.ui_status)
    : (STATUS_PILL[statusKey] || STATUS_PILL.offline);
  const viewedGateway = ws.kind === 'gateway' ? (gateways.find((g) => g.id === ws.id) || gateways[0]) : null;
  const viewedCircle = ws.kind === 'circle' ? circles.find((c) => c.id === ws.id) : null;
  const wsHeading = ws.kind === 'new_connection'
    ? 'New connection'
    : ws.kind === 'circle'
      ? (viewedCircle?.name || (v.circle_summary?.circle_id === ws.id ? v.circle_summary?.name : null) || 'Private circle')
      : (viewedGateway?.gateway_host ? `Team Gateway · ${viewedGateway.gateway_host}` : 'Team Gateway');
  const currentTabTitle = tabs.find(([key]) => key === tab)?.[1] || 'Agent Relay';
  const pageTitle = tab === 'gateway' || tab === 'circle' || tab === 'new_connection' ? wsHeading : currentTabTitle;
  const tabViewKey = `${ws.kind}:${ws.id || ''}:${tab}`;

  return html`<main class="workspace">
    <aside class="navigation">
      <header class="head">
        <div class="head-top"><div class="brand"><${Mark} /><h1 class="name">Agent Relay</h1></div>
          <${Pill} tone=${tone} id="tray-state" state=${v.tray}>${label}<//></div>
        <div class="headline" id="headline" title=${sanitizeUntrustedText(v.headline)}>${sanitizeUntrustedText(v.headline)}</div>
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
              <span class="ws-name">${sanitizeUntrustedText(g.gateway_host) || 'Team Gateway'}</span>
              <span class="ws-sub">${g.corrupt ? 'Gateway · needs reset' : g.active ? 'Gateway · Active' : 'Gateway · paused'}</span>
            </span>
          </button>`)}

          ${circles.map((c) => {
            const rolePrefix = c.role ? roleLabel(circleRole(c)) : 'Circle';
            const subtext = c.corrupt
              ? 'Circle · needs recovery'
              : c.running
                ? `${rolePrefix} · Active`
                : `${rolePrefix} · ${c.peers || 0} friend${c.peers === 1 ? '' : 's'}`;
            const pendingVerify = c.pending_verify || 0;
            return html`<button type="button" key=${`c-${c.id}`} id=${`ws-circle-${c.id}`}
              class=${`ws-item${ws.kind === 'circle' && ws.id === c.id ? ' on' : ''}`}
              aria-current=${ws.kind === 'circle' && ws.id === c.id ? 'page' : null}
              onClick=${() => selectWorkspace({ kind: 'circle', id: c.id })}>
              <span class=${`dot ${workspaceDotTone('circle', v, c)}`}></span>
              <span class="ws-meta">
                <span class="ws-name">${sanitizeUntrustedText(c.name) || 'Private circle'}</span>
                <span class="ws-sub">${subtext}</span>
              </span>
              ${pendingVerify > 0 && html`<span class="ws-badge" title=${`${pendingVerify} friend${pendingVerify === 1 ? '' : 's'} awaiting 4-word check`}>${pendingVerify}</span>`}
            </button>`;
          })}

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

    <div class="workspace-body"><h2 class="page-title">${sanitizeUntrustedText(pageTitle)}</h2>
    ${pollErr && html`<div class="err update-banner" id="poll-error" role="alert">
      <span class="grow">Cannot refresh Agent Relay state${lastOkAt ? ` (last updated ${clock(lastOkAt)})` : ''}: ${humanizeError(pollErr)}</span>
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
    <div key=${tabViewKey} class=${`tab-content tab-${tab}`}>
      ${tab === 'upgrade' && v.upgrade && html`<${UpdateRequiredCard} v=${v} act=${act} setTab=${setTab} />`}
      ${tab === 'welcome' && v.phase === 'welcome' && v.device && html`<${Welcome} v=${v} act=${act} />`}
      ${tab === 'new_connection' && html`<${NewConnectionScreen} callApi=${callApi} v=${v} act=${act} onCircleCreated=${(id) => { setJustJoinedCircleId(id); selectWorkspace({ kind: 'circle', id }); }} setTab=${setTab} />`}
      ${tab === 'gateway' && html`<${GatewayScreen} v=${v} act=${act} gateway=${viewedGateway} />`}
      ${tab === 'circle' && html`<${CircleView} callApi=${callApi} v=${v} act=${act} circleId=${ws.kind === 'circle' ? ws.id : null} isNew=${false}
        liftedInvite=${ws.kind === 'circle' ? (invitesByCircle[ws.id] || null) : null}
        setLiftedInvite=${setCircleInvite}
        drafts=${circleDraftsRef.current}
        autoOpenGuide=${ws.kind === 'circle' && justJoinedCircleId === ws.id}
        onGuideConsumed=${() => setJustJoinedCircleId(null)}
        onLeft=${(leftId) => { setCircleInvite(leftId, null); clearCircleDrafts(leftId); selectWorkspace(defaultWorkspaceFor(v)); }}
        shellError=${err}
        setTab=${tabs.some(([key]) => key === 'apps') ? setTab : null} />`}
      ${tab === 'computer' && html`<${ThisComputer} v=${v} act=${act} setTab=${setTab} />`}
      ${tab === 'account' && v.device && html`<${RelayAccount} v=${v} act=${act} setTab=${setTab} />`}
      ${tab === 'pool' && v.pool && html`<${Pool} v=${v} />`}
      ${tab === 'apps' && html`<${OtherApps} v=${v} act=${act} />`}
      ${tab === 'settings' && html`<${Settings} v=${v} act=${act} />`}
    </div>
    ${err && err !== v.update?.error && html`<p class="err" role="alert">${err}</p>`}
    <div class="foot">Agent Relay ${v.version}${v.settings?.autostart ? ' · starts with this computer' : ''}</div></div>
    <${ToastStack} />
  </main>`;
}

export function App({ callApi = call, pollMs = 1000, onRootRender = null } = {}) {
  if (onRootRender) onRootRender();
  const [v, setV] = useState(null);
  const [err, setErr] = useState('');
  const lastOkAtRef = useRef(null);
  const lastViewJsonRef = useRef(null);
  const errRef = useRef('');
  const timer = useRef(0);
  const inFlightRef = useRef(false);
  const pendingRefreshRef = useRef(false);
  const pollGen = useRef(0);
  const tickRef = useRef(null);
  // Invalidate reads started before a successful write, including same-revision runtime changes.
  // Force the next read through the equality guard even if it matches the old root JSON.
  const mutate = async (cmd, args) => {
    const result = await callApi(cmd, args);
    if (cmd === 'circle' && ['peers', 'invite_preview'].includes(args.action.op)) return result;
    pollGen.current++;
    lastViewJsonRef.current = null;
    if (cmd === 'circle' && result?.circle_id && !result.code) {
      setV((prev) => prev?.circle_summary?.circle_id === result.circle_id
        ? { ...prev, circle_summary: result } : prev);
    }
    return result;
  };
  const datasetRef = useRef({ phase: null, mode: null });

  useEffect(() => {
    let live = true;
    const scheduleNext = () => {
      clearTimeout(timer.current);
      if (live && !isDocHidden()) {
        timer.current = setTimeout(() => tick(false), pollMs);
      }
    };

    const tick = async (forced = false) => {
      if (!live) return;
      if (!forced && isDocHidden()) return;
      if (inFlightRef.current) {
        pendingRefreshRef.current = true;
        return;
      }
      clearTimeout(timer.current);
      inFlightRef.current = true;
      const gen = ++pollGen.current;
      try {
        const next = await callApi('view', { midnight: midnight() });
        if (live && gen === pollGen.current) {
          lastOkAtRef.current = Date.now() / 1000;
          if (errRef.current) {
            errRef.current = '';
            setErr('');
            toast('Reconnected to Agent Relay', { tone: 'ok' });
          }
          const { changed, json } = shouldUpdateRootView(lastViewJsonRef.current, next);
          if (changed) {
            lastViewJsonRef.current = json;
            setV(next);
          }
        }
      } catch (x) {
        if (live && gen === pollGen.current) {
          const msg = humanizeError(x);
          if (errRef.current !== msg) {
            errRef.current = msg;
            setErr(msg);
          }
        }
      } finally {
        inFlightRef.current = false;
        if (live) {
          if (pendingRefreshRef.current) {
            pendingRefreshRef.current = false;
            tick(true);
          } else {
            scheduleNext();
          }
        }
      }
    };

    const onForced = () => tick(true);
    const onVisibility = () => {
      if (typeof document !== 'undefined' && document.body?.classList) {
        document.body.classList.toggle('is-hidden', isDocHidden());
      }
      if (!isDocHidden()) tick(true);
      else clearTimeout(timer.current);
    };

    tickRef.current = () => tick(true);
    tick(true);
    if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
      window.addEventListener('relay-refresh', onForced);
      window.addEventListener('focus', onVisibility);
    }
    if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      document.addEventListener('visibilitychange', onVisibility);
    }
    return () => {
      live = false;
      clearTimeout(timer.current);
      if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
        window.removeEventListener('relay-refresh', onForced);
        window.removeEventListener('focus', onVisibility);
      }
      if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
        document.removeEventListener('visibilitychange', onVisibility);
      }
    };
  }, [callApi]);

  const phase = v && (v.upgrade ? 'upgrade' : v.phase);
  useEffect(() => { if (typeof window !== 'undefined' && window.scrollTo) window.scrollTo(0, 0); }, [phase]);
  useEffect(() => {
    if (!v || typeof document === 'undefined' || !document.body?.dataset) return;
    const nextPhase = v.phase || '';
    const nextMode = v.mode || '';
    if (datasetRef.current.phase !== nextPhase) {
      datasetRef.current.phase = nextPhase;
      document.body.dataset.phase = nextPhase;
    }
    if (datasetRef.current.mode !== nextMode) {
      datasetRef.current.mode = nextMode;
      document.body.dataset.mode = nextMode;
    }
  }, [v?.phase, v?.mode]);

  if (!v) return html`<p class="loading">${err || 'Starting…'}</p>`;
  return html`${v.misplaced && html`<p class="err misplaced" id="misplaced">Agent Relay is running from its disk image or a temporary copy. Quit it, drag Agent Relay onto Applications in Finder, and open it from there.</p>`}
    <${Workspace} callApi=${mutate} v=${v} pollErr=${err} lastOkAt=${lastOkAtRef.current} onRetryPoll=${() => tickRef.current && tickRef.current()} />`;
}

const root = typeof document !== 'undefined' && document.getElementById('root');
if (root) render(html`<${App} />`, root);
