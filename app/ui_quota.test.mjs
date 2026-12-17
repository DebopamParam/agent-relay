// Fixture tests for native Antigravity quota rendering in the desktop Logins card (app/ui/app.js).
// Zero external packages: runs directly with `node --test app/ui_quota.test.mjs`.
import test from 'node:test';
import assert from 'node:assert/strict';

import { html, render } from './ui/preact.js';
import {
  formatResetTime,
  normalizeQuotaSummary,
  quotaBucketText,
  QuotaSummary,
  Logins,
  MODES,
  CircleFriend,
  UpdateNotice,
  usedText,
} from './ui/app.js';

// Minimal DOM shim sufficient for Preact's `render()` and DOM assertions.
function createMiniDom() {
  class Node {
    constructor(nodeType, tagName = null, data = '') {
      this.nodeType = nodeType;
      this.tagName = tagName;
      this.localName = tagName;
      this.data = data;
      this.parentNode = null;
      this.childNodes = [];
      this.attributes = [];
      this._attrs = new Map();
      this.style = { cssText: '', setProperty(k, v) { this[k] = v; } };
      this._listeners = new Map();
    }
    get firstChild() { return this.childNodes[0] || null; }
    get nextSibling() {
      if (!this.parentNode) return null;
      const i = this.parentNode.childNodes.indexOf(this);
      return i >= 0 ? this.parentNode.childNodes[i + 1] || null : null;
    }
    appendChild(child) {
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      this.childNodes.push(child);
      return child;
    }
    insertBefore(child, ref) {
      if (!ref) return this.appendChild(child);
      if (child.parentNode) child.parentNode.removeChild(child);
      const i = this.childNodes.indexOf(ref);
      child.parentNode = this;
      if (i < 0) this.childNodes.push(child);
      else this.childNodes.splice(i, 0, child);
      return child;
    }
    removeChild(child) {
      const i = this.childNodes.indexOf(child);
      if (i >= 0) this.childNodes.splice(i, 1);
      child.parentNode = null;
      return child;
    }
    setAttribute(k, v) {
      const val = String(v);
      this._attrs.set(k, val);
      this.attributes = [...this._attrs.entries()].map(([name, value]) => ({ name, value }));
    }
    getAttribute(k) { return this._attrs.has(k) ? this._attrs.get(k) : null; }
    removeAttribute(k) {
      this._attrs.delete(k);
      this.attributes = [...this._attrs.entries()].map(([name, value]) => ({ name, value }));
    }
    addEventListener(type, fn) { this._listeners.set(type, fn); }
    removeEventListener(type) { this._listeners.delete(type); }
    get className() { return this.getAttribute('class') || ''; }
    set className(v) { this.setAttribute('class', v); }
    get textContent() {
      if (this.nodeType === 3) return String(this.data ?? '');
      return this.childNodes.map((c) => c.textContent).join('');
    }
    findAll(pred, out = []) {
      if (this.nodeType === 1 && pred(this)) out.push(this);
      for (const c of this.childNodes) c.findAll(pred, out);
      return out;
    }
  }
  const doc = {
    createElement: (tag) => new Node(1, tag),
    createElementNS: (_ns, tag) => new Node(1, tag),
    createTextNode: (text) => new Node(3, null, String(text)),
    getElementById: () => null,
  };
  return { doc, container: new Node(1, 'div') };
}

function renderToDom(vnode) {
  const { doc, container } = createMiniDom();
  const prevDoc = globalThis.document;
  globalThis.document = doc;
  try {
    render(vnode, container);
  } finally {
    globalThis.document = prevDoc;
  }
  return container;
}

// Sanitized fixture matching the live Google `v1internal:retrieveUserQuotaSummary` response.
const LIVE_GOOGLE_QUOTA_FIXTURE = {
  groups: [
    {
      displayName: 'Gemini Models',
      description: 'Models within this group: Gemini 4 Neon, Gemini 4 Carbon, Gemini 4 Hydrogen',
      buckets: [
        {
          bucketId: 'gemini-weekly',
          displayName: 'Weekly Limit Remaining',
          window: 'weekly',
          resetTime: '2026-12-08T08:33:41Z',
          description: 'You have used some of your weekly limit, it will fully refresh in 6 days, 8 hours.',
          remainingFraction: 0.82942194,
        },
        {
          bucketId: 'gemini-5h',
          displayName: 'Five Hour Limit Remaining',
          window: '5h',
          resetTime: '2026-12-02T03:30:35Z',
          description: 'You have used some of your 5-hour limit, it will fully refresh in 3 hours, 38 minutes.',
          remainingFraction: 0.49699014,
        },
      ],
    },
    {
      displayName: 'Claude and GPT models',
      description: 'Models within this group: Claude Opus 5.5, Claude Sonnet 5.5',
      buckets: [
        {
          bucketId: '3p-weekly',
          displayName: 'Weekly Limit Remaining',
          window: 'weekly',
          remainingFraction: 1,
        },
        {
          bucketId: '3p-5h',
          displayName: 'Five Hour Limit Remaining',
          window: '5h',
          remainingFraction: 1,
        },
      ],
    },
  ],
};

const NOW_SEC = Date.parse('2026-12-01T23:52:00Z') / 1000;

test('normalizes live Google retrieveUserQuotaSummary fixture with native groups, units, and reset times', () => {
  const summary = normalizeQuotaSummary(LIVE_GOOGLE_QUOTA_FIXTURE);
  assert.equal(summary.groups.length, 2);
  assert.equal(summary.groups[0].displayName, 'Gemini Models');
  assert.equal(summary.groups[0].buckets.length, 2);
  assert.equal(summary.groups[1].displayName, 'Claude and GPT models');

  const [weekly, fiveH] = summary.groups[0].buckets;
  assert.equal(weekly.id, 'gemini-weekly');
  assert.equal(weekly.label, 'Weekly Limit Remaining');
  assert.equal(weekly.window, 'weekly');
  assert.equal(weekly.resetAt, Date.parse('2026-12-08T08:33:41Z') / 1000);

  const weeklyText = quotaBucketText(weekly, NOW_SEC);
  assert.match(weeklyText, /^82\.9% left · resets /);
  const fiveHText = quotaBucketText(fiveH, NOW_SEC);
  assert.match(fiveHText, /^49\.7% left · resets /);
  // Untouched 100% bucket with no resetTime omits any fabricated reset label.
  const untouched = summary.groups[1].buckets[0];
  assert.equal(untouched.resetAt, null);
  assert.equal(quotaBucketText(untouched, NOW_SEC), '100% left');
});

test('formats snake_case, remainingAmount, disabled, stale, and missing readings without inventing percentages', () => {
  const summary = normalizeQuotaSummary({
    stale: true,
    buckets: [
      { bucket_id: 'req-cap', display_name: 'Daily Requests', remaining_amount: 42, token_type: 'REQUESTS', reset_at: NOW_SEC + 3600 },
      { bucket_id: 'off', display_name: 'Model Quota', disabled: true, reset_time: '2026-12-02T05:00:00Z' },
      { bucket_id: 'empty', display_name: 'Pending Bucket' },
    ],
  });
  assert.equal(summary.groups.length, 1);
  assert.equal(summary.groups[0].displayName, '');
  const [amt, off, empty] = summary.groups[0].buckets;
  assert.equal(quotaBucketText(amt, NOW_SEC), '42 requests left · reading is out of date');
  assert.match(quotaBucketText(off, NOW_SEC), /^disabled · resets /);
  assert.equal(quotaBucketText(empty, NOW_SEC), 'no reading yet');
  assert.equal(formatResetTime(null, NOW_SEC), null);
});

test('renders native Antigravity quota groups and bars cleanly without fake bars for amount-only or disabled buckets', () => {
  const root = renderToDom(html`<${QuotaSummary} quota=${LIVE_GOOGLE_QUOTA_FIXTURE} nowSec=${NOW_SEC} />`);
  const groups = root.findAll((n) => n.className.split(' ').includes('quota-group'));
  assert.equal(groups.length, 2);
  assert.match(groups[0].textContent, /Gemini Models/);
  assert.match(groups[0].textContent, /Weekly Limit Remaining/);
  assert.match(groups[0].textContent, /82\.9% left/);
  assert.match(groups[0].textContent, /Five Hour Limit Remaining/);
  assert.match(groups[0].textContent, /49\.7% left/);
  assert.match(groups[1].textContent, /Claude and GPT models/);
  assert.match(groups[1].textContent, /100% left/);

  const buckets = root.findAll((n) => n.className.split(' ').includes('quota-bucket'));
  assert.equal(buckets.length, 4);
  assert.equal(buckets[0].getAttribute('data-bucket'), 'gemini-weekly');
  assert.equal(buckets[0].getAttribute('data-window'), 'weekly');
  const bars = root.findAll((n) => n.className.split(' ').includes('bar'));
  assert.equal(bars.length, 4);

  // Amount-only and disabled buckets must not draw a fake percentage bar.
  const noBarRoot = renderToDom(html`<${QuotaSummary} quota=${{
    buckets: [
      { bucketId: 'amt', displayName: 'Requests Remaining', remainingAmount: 15, tokenType: 'REQUESTS' },
      { bucketId: 'off', displayName: 'Paused Bucket', disabled: true },
    ],
  }} nowSec=${NOW_SEC} />`);
  assert.equal(noBarRoot.findAll((n) => n.className.split(' ').includes('bar')).length, 0);
  assert.match(noBarRoot.textContent, /15 requests left/);
  assert.match(noBarRoot.textContent, /disabled/);
});

test('Logins card renders Antigravity native quota alongside untouched Codex/Claude donation bars', () => {
  const viewFixture = {
    skill: '/tmp/skill/SKILL.md',
    admin: {
      codex: { '5h': 50, week: 50 },
      claude: { '5h': 40, week: 40 },
    },
    logins: [
      {
        id: 'codex-primary',
        provider: 'codex',
        name: 'Codex',
        folder: '~/.codex',
        found: true,
        shared: true,
        enabled: true,
        email: 'dev@example.com',
        plan: 'Plus',
        shares: { '5h': 30, week: 30 },
        view: {
          state: 'ok',
          donation: {
            '5h': { reported_pct: 25, base: 10, share: 30 },
            week: { reported_pct: 12, base: 5, share: 30 },
          },
        },
      },
      {
        id: 'antigravity-primary',
        provider: 'antigravity',
        name: 'Antigravity',
        folder: '~/.gemini/antigravity-cli',
        found: true,
        shared: false,
        enabled: true,
        email: 'dev@example.com',
        plan: 'Google AI Pro',
        shares: {},
        quota: LIVE_GOOGLE_QUOTA_FIXTURE,
        view: { state: 'ok' },
      },
    ],
  };

  const root = renderToDom(html`<${Logins} v=${viewFixture} act=${() => {}} preview=${false} />`);
  const items = root.findAll((n) => n.tagName === 'li');
  assert.equal(items.length, 2);

  // Codex row retains existing 5-hour / Weekly usedText bars.
  const codexText = items[0].textContent;
  assert.match(codexText, /Codex/);
  assert.match(codexText, /5-hour/);
  assert.match(codexText, /25% used · stops at 40%/);
  assert.match(codexText, /Weekly/);
  assert.match(codexText, /12% used · stops at 35%/);

  // Antigravity row renders Google-native quota groups without fabricating Codex-style windows.
  const agyText = items[1].textContent;
  assert.match(agyText, /Antigravity/);
  assert.match(agyText, /Google AI Pro/);
  assert.match(agyText, /Gemini Models/);
  assert.match(agyText, /Weekly Limit Remaining/);
  assert.match(agyText, /82\.9% left/);
  assert.match(agyText, /Five Hour Limit Remaining/);
  assert.match(agyText, /49\.7% left/);
  assert.match(agyText, /Claude and GPT models/);
  assert.doesNotMatch(agyText, /% used/);

  // Existing usedText behavior for Codex/Claude remains unchanged.
  assert.equal(usedText({ reported_pct: 0 }, 90, 90), '0% used · stops at 90%');
  assert.match(usedText({ blocked_by: 'week' }, null, 90), /^not used while the weekly sharing limit/);
});

test('Logins card shows expired wording when expires timestamp is in the past', () => {
  const past = Math.floor(Date.now() / 1000) - 1800;
  const future = Math.floor(Date.now() / 1000) + 1800;
  const viewFixture = {
    skill: '/tmp/skill/SKILL.md',
    admin: { antigravity: { '5h': 50, week: 50 } },
    logins: [
      {
        id: 'ag-expired',
        provider: 'antigravity',
        name: 'Antigravity',
        folder: 'antigravity-acp',
        found: true,
        shared: true,
        enabled: true,
        email: 'user@example.com',
        expires: past,
        shares: { '5h': 50, week: 50 },
        view: { state: 'no_login' },
      },
      {
        id: 'ag-fresh',
        provider: 'antigravity',
        name: 'Antigravity',
        folder: 'antigravity-cli',
        found: true,
        shared: true,
        enabled: true,
        email: 'other@example.com',
        expires: future,
        shares: { '5h': 50, week: 50 },
        view: { state: 'ok' },
      },
    ],
  };
  const root = renderToDom(html`<${Logins} v=${viewFixture} act=${() => {}} preview=${false} />`);
  const items = root.findAll((n) => n.tagName === 'li');
  assert.equal(items.length, 2);
  assert.match(items[0].textContent, /expired at /);
  assert.doesNotMatch(items[0].textContent, /fresh until/);
  assert.match(items[1].textContent, /signed in · fresh until /);
});

test('UpdateNotice renders incompatible-version warning with direct Update or Settings action', () => {
  const withUpdater = renderToDom(html`<${UpdateNotice} v=${{
    warning: 'Incompatible version: update to Agent Relay 0.1.9 or newer in Settings to keep using it.',
    update: { enabled: true, available: '0.1.9' },
  }} act=${() => {}} setTab=${() => {}} />`);
  assert.match(withUpdater.textContent, /Incompatible version/);
  assert.match(withUpdater.textContent, /Update to 0\.1\.9/);

  const manualBuild = renderToDom(html`<${UpdateNotice} v=${{
    warning: 'Incompatible version: update to Agent Relay 0.1.9 or newer in Settings to keep using it.',
    update: { enabled: false },
  }} act=${() => {}} setTab=${() => {}} />`);
  assert.match(manualBuild.textContent, /Open Settings/);

  const softUpdate = renderToDom(html`<${UpdateNotice} v=${{
    warning: null,
    update: { enabled: true, available: '0.1.10' },
  }} act=${() => {}} setTab=${() => {}} />`);
  assert.match(softUpdate.textContent, /Agent Relay 0\.1\.10 is available/);
  assert.match(softUpdate.textContent, /Update to 0\.1\.10/);
});

test('Logins offer an honest Local machine vs Gateway-direct choice, then show the offline window and Stop & wipe', () => {
  const now = Date.now() / 1000;
  const base = {
    id: 'codex-primary', provider: 'codex', name: 'Codex', folder: '~/.codex', found: true,
    shared: true, enabled: true, email: 'dev@example.com', expires: now + 7200,
    shares: { '5h': 30, week: 30 }, view: { state: 'ok' },
  };
  const v = {
    skill: '/tmp/skill/SKILL.md', connected: true,
    admin: { codex: { '5h': 50, week: 50 } },
    device: { gateway: 'https://relay.example', gateway_host: 'relay.example' },
    hosted_access: { version: 1, providers: ['codex'], max_offline_seconds: 43200 },
    logins: [base],
  };
  const local = renderToDom(html`<${Logins} v=${v} act=${() => {}} preview=${false} />`).textContent;
  assert.match(local, /Local machine/);
  assert.match(local, /Gateway-direct \(access token only\)/);
  // Both modes, with what each gives up, are on screen before anything is chosen.
  for (const m of MODES) {
    assert.match(local, new RegExp(m.name.replace(/[()]/g, '\\$&')));
    for (const line of [...m.pros, ...m.cons]) assert.ok(local.includes(line), line);
  }
  assert.match(local, /refresh token stays on the donor’s computer/);
  assert.match(local, /compromised gateway or operator could use it/);

  // Not offered when the gateway does not advertise the provider.
  const off = renderToDom(html`<${Logins} v=${{ ...v, hosted_access: null }} act=${() => {}} preview=${false} />`).textContent;
  assert.doesNotMatch(off, /Gateway-direct \(access token only\)/);

  const direct = { ...base, direct: true, hosted: { grant: 'g', state: 'active_offline', until: now + 42 * 60 + 30, revision: 2,
    owner: { paused: false, five_hour: 30, week: 30 } } };
  const acts = [];
  const root = renderToDom(html`<${Logins} v=${{ ...v, logins: [direct] }} act=${(cmd, args) => acts.push([cmd, args])} preview=${false} />`);
  const text = root.textContent;
  assert.match(text, /Gateway-direct · Gateway still sharing/);
  assert.match(text, /Offline window left · 42 min/);
  assert.match(text, /Copy remote owner link/);
  const stop = root.findAll((n) => n.tagName === 'button').find((b) => b.textContent === 'Stop & wipe token');
  assert.ok(stop, 'Stop & wipe button');
  const [[type, listener]] = [...stop._listeners]; // Preact's proxy, under its own event name
  listener.call(stop, { type, target: stop });
  assert.deepEqual(acts, [['set_hosted', { id: 'codex-primary', enabled: false }]]);

  const pending = renderToDom(html`<${Logins} v=${{ ...v, connected: false, logins: [{ ...direct, wipe_pending: true }] }} act=${() => {}} preview=${false} />`).textContent;
  assert.match(pending, /Removal pending/);
});

test('Circles keep approval and prompt access separate from sharing', () => {
  const peer = {
    id: 'abc123456789', phrase: 'harbor mango velvet comet', status: 'Verify phrase',
    may_consume: false, may_receive_prompts: false, approved: false, served: 0,
    limits: { five_hours: 100000, week: 500000, slots: 1 },
  };
  const pending = renderToDom(html`<${CircleFriend} peer=${peer} />`);
  assert.match(pending.textContent, /harbor mango velvet comet/);
  assert.match(pending.textContent, /Can use my quota/);
  assert.match(pending.textContent, /Can receive my prompts/);
  assert.match(pending.textContent, /Revoke/);
  const active = renderToDom(html`<${CircleFriend} peer=${{ ...peer, approved: true, may_consume: true, status: 'Ready · Direct' }} />`);
  assert.doesNotMatch(active.textContent, /harbor mango/);
  assert.match(active.textContent, /Ready · Direct/);
  assert.match(active.textContent, /5-hour tokens/);
  assert.match(active.textContent, /Weekly tokens/);
});
