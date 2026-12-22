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
  CircleSharing,
  CircleLiveActivity,
  UpdateNotice,
  usedText,
  validateCircleLimits,
  updateStatusLabel,
  Settings,
  Workspace,
  tabsFor,
  RoleBadge,
  CircleOnboardingModal,
  ConfirmDialog,
  InvitePreviewCard,
  CircleView,
  App,
  ToastStack,
  toast,
  humanizeError,
  sanitizeUntrustedText,
  circleRole,
  circleCapabilities,
  describeCircleStatus,
  shouldUpdateRootView,
  inviteCodeHint,
  peerJoinedAs,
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
    custom_limits: false,
    limits: { five_hours: 100000, week: 500000, slots: 1 },
  };
  const pending = renderToDom(html`<${CircleFriend} peer=${peer} />`);
  assert.match(pending.textContent, /harbor mango velvet comet/);
  assert.match(pending.textContent, /Contribute to Pool/);
  assert.match(pending.textContent, /Use Pool/);
  assert.match(pending.textContent, /Revoke/);
  const activePool = renderToDom(html`<${CircleFriend} peer=${{ ...peer, approved: true, may_consume: true, status: 'Ready · Direct' }} circleLimits=${{ five_hours: 2_000_000, week: 8_000_000, slots: 4 }} />`);
  assert.doesNotMatch(activePool.textContent, /harbor mango/);
  assert.match(activePool.textContent, /Ready · Direct/);
  assert.match(activePool.textContent, /5-hour used.*Weekly used/);
  // An approved friend is one quiet row; the switches wait behind Settings.
  assert.equal(activePool.findAll((n) => n.tagName === 'input').length, 0);
  assert.deepEqual(activePool.findAll((n) => n.tagName === 'button').map((b) => b.textContent.trim()), [
    ...activePool.findAll((n) => n.className === 'email').map((b) => b.textContent), 'Settings', 'Revoke']);
  const noPerms = renderToDom(html`<${CircleFriend} peer=${{ ...peer, approved: true, may_consume: false, may_receive_prompts: false, status: 'Offline' }} />`);
  assert.match(noPerms.textContent, /neither direction is enabled yet/);
  const offeringBlocked = renderToDom(html`<${CircleFriend} peer=${{ ...peer, approved: true, may_consume: true, may_receive_prompts: false, offers: ['codex'], status: 'Ready · Direct' }} />`);
  assert.match(offeringBlocked.textContent, /is offering Codex, but Use Pool is off/);
  assert.match(offeringBlocked.textContent, /Enable/);
});

test('validateCircleLimits checks integers, bounds, and 5h <= week inline', () => {
  assert.equal(validateCircleLimits({ five_hours: '500000', week: '2000000' }).ok, true);
  const blank = validateCircleLimits({ five_hours: '', week: '2000000' });
  assert.equal(blank.ok, false);
  assert.match(blank.errors.five_hours, /whole number/);
  const inv = validateCircleLimits({ five_hours: '3000000', week: '2000000' });
  assert.equal(inv.ok, false);
  assert.match(inv.errors.five_hours, /cannot exceed/);
});

test('updateStatusLabel never reports up to date when an update check failed', () => {
  assert.equal(updateStatusLabel({ update: { enabled: false } }), 'manual download');
  assert.equal(updateStatusLabel({ update: { enabled: true, installing: true }, settings: { update_host: 'a.test' } }), 'updating…');
  assert.equal(updateStatusLabel({ update: { enabled: true, checking: true }, settings: { update_host: 'a.test' } }), 'checking…');
  assert.equal(updateStatusLabel({ update: { enabled: true, checked_at: 123, error: 'timeout' }, settings: { update_host: 'a.test' } }), 'check failed');
  assert.equal(updateStatusLabel({ update: { enabled: true, available: '0.2.2' }, settings: { update_host: 'a.test' } }), '0.2.2 available');
  assert.equal(updateStatusLabel({ update: { enabled: true }, settings: { update_host: null } }), 'off');
  assert.equal(updateStatusLabel({ update: { enabled: true, checked_ok_at: 123 }, settings: { update_host: 'a.test' } }), 'up to date');
});

test('Workspace sidebar renders independent workspaces, Pause, and Settings across all modes and recovery states', () => {
  const baseSettings = { keep_fresh: true, autostart: false, update_source: 'official', update_host: 'agent-relay.debopamchowdhury.com', default_update_host: 'agent-relay.debopamchowdhury.com', default_update_url: 'https://agent-relay.debopamchowdhury.com' };
  // Gateway main renders Settings and sidebar Workspaces (Team Gateway, saved circles, + New circle, Pause).
  const mainTabs = tabsFor({ mode: 'gateway', phase: 'main', has_gateway: true, device: { shares: true, uses: true }, settings: baseSettings });
  assert.ok(mainTabs.some(([k]) => k === 'settings'));

  const multiRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'gateway', active_gateway: 'default', phase: 'main', has_gateway: true, tray: 'sharing', ui_status: 'sharing', connected: true,
    headline: 'Sharing · mac',
    device: { id: 'default', gateway: 'https://gw.test', gateway_host: 'gw.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true },
    gateways: [
      { id: 'default', gateway: 'https://gw.test', gateway_host: 'gw.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true, active: true, running: true, connected: true },
      { id: 'g_2', gateway: 'https://work.test', gateway_host: 'work.test', person: 'Deb', name: 'mac', device_id: 'd2', shares: true, uses: true, active: false, running: false, connected: false },
    ],
    circles: [
      { id: 'default', name: 'Friday Club', peers: 2, running: false },
      { id: 'c_2', name: 'Studio Circle', peers: 1, running: false },
    ],
    logins: [], served_today: { requests: 0, input: 0, output: 0 }, settings: baseSettings, update: { enabled: true },
  }} />`);
  assert.match(multiRoot.textContent, /gw\.test/);
  assert.match(multiRoot.textContent, /work\.test/);
  assert.match(multiRoot.textContent, /Friday Club/);
  assert.match(multiRoot.textContent, /Studio Circle/);
  assert.match(multiRoot.textContent, /\+ New connection/);
  assert.match(multiRoot.textContent, /Pause active workspace/);

  // Offline Welcome exposes Start (disabled), Leave this relay, Workspaces switcher, and Settings.
  const welcomeRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'gateway', phase: 'welcome', has_gateway: true, tray: 'attention', ui_status: 'connecting',
    headline: 'Press Start to finish setting up', welcomed: false, connected: false,
    device: { gateway: 'https://gw.test', gateway_host: 'gw.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true },
    logins: [], settings: baseSettings, update: { enabled: true },
  }} />`);
  assert.match(welcomeRoot.textContent, /Leave this relay/);
  assert.match(welcomeRoot.textContent, /Workspaces/);
  assert.match(welcomeRoot.textContent, /Settings/);

  // Corrupt gateway (device.json without device.key) renders recovery card without crashing.
  const corruptGwRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'corrupt_gateway', corrupt_gateway: true, has_gateway: false, phase: 'join', tray: 'attention', ui_status: 'attention',
    headline: 'Saved gateway credentials are incomplete',
    settings: baseSettings, update: { enabled: false },
  }} />`);
  assert.match(corruptGwRoot.textContent, /Incomplete Team Gateway credentials/);
  assert.match(corruptGwRoot.textContent, /Reset gateway credentials/);

  // Paused gateway exposes Resume Team Gateway button cleanly.
  const pausedRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'paused', has_gateway: true, phase: 'main', tray: 'paused', ui_status: 'paused',
    headline: 'Paused · pick a workspace to resume',
    gateway_summary: { gateway: 'https://gw.test', gateway_host: 'gw.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true, running: false, connected: false },
    circles: [{ id: 'default', name: 'Friday Club', peers: 1, running: false }],
    settings: baseSettings, update: { enabled: true },
  }} />`);
  assert.match(pausedRoot.textContent, /Resume Team Gateway/);
  assert.match(pausedRoot.textContent, /Friday Club/);

  // UpdateRequired stays inside the shell with Settings and Leave reachable, without blaming gateway when Official is selected.
  const upgRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'gateway', phase: 'main', has_gateway: true, upgrade: '9.0.0', tray: 'attention', ui_status: 'attention',
    headline: 'Update required', device: { gateway: 'https://gw.test', gateway_host: 'gw.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true },
    settings: baseSettings, update: { enabled: true, checked_ok_at: 100 },
  }} />`);
  assert.match(upgRoot.textContent, /Update required/);
  assert.match(upgRoot.textContent, /Update settings/);
  assert.match(upgRoot.textContent, /Leave this relay/);
  assert.doesNotMatch(upgRoot.textContent, /Ask the admin to upload it/);

  // Active Circle mode exposes Circle, This computer, Other apps, and Settings.
  const circleTabs = tabsFor({ mode: 'circle', active_circle: 'default', phase: 'join', circle_configured: true, settings: baseSettings });
  assert.deepEqual(circleTabs.map(([k]) => k), ['circle', 'computer', 'apps', 'settings']);

  // Poll error banner keeps workspace visible with Retry button; global notice renders cleanly.
  const errRoot = renderToDom(html`<${Workspace} v=${{
    version: '0.2.3', mode: 'none', phase: 'join', tray: 'attention', ui_status: 'setup',
    headline: 'Choose a Gateway or Private Circle', notice: 'Invite ignored; already connected.',
    settings: baseSettings, update: { enabled: false },
  }} pollErr="Connection refused" lastOkAt=${1700000000} onRetryPoll=${() => {}} />`);
  assert.match(errRoot.textContent, /Cannot refresh Agent Relay state/);
  assert.match(errRoot.textContent, /Retry/);
  assert.match(errRoot.textContent, /Invite ignored; already connected/);

  // Settings renders unconfirmed Gateway-direct pending revocations and honors gateway manual download URL when headless.
  const settingsRoot = renderToDom(html`<${Settings} v=${{
    version: '0.2.3', mode: 'gateway', headless: true, host_name: 'mac',
    device: { gateway: 'https://team.test', gateway_host: 'team.test', person: 'Deb', name: 'mac', device_id: 'd1', shares: true, uses: true },
    settings: { ...baseSettings, update_source: 'gateway', update_target: 'https://team.test', update_host: 'team.test' },
    update: { enabled: false },
    pending_revocations: [{ id: 'codex-primary', gateway_host: 'old.test', provider_name: 'Codex', expires_at: 1900000000, expired: false }],
  }} act=${() => {}} />`);
  assert.match(settingsRoot.textContent, /Unconfirmed Gateway-direct revocations/);
  assert.match(settingsRoot.textContent, /Copy remote wipe link/);
  assert.match(settingsRoot.textContent, /https:\/\/team\.test\/get\/app/);
  assert.doesNotMatch(settingsRoot.textContent, /on by default/);
});

test('Circle multi-account sharing, stop-at sliders, diagnostics, and realtime live activity render cleanly', () => {
  const nowSec = 1800000000;
  const view = {
    configured: true,
    running: true,
    name: 'Weekend',
    revision: 4,
    paused: false,
    providers: ['codex'],
    offering_providers: ['codex'],
    limits: { five_hours: 1_000_000, week: 4_000_000, slots: 5 },
    usage: { active_slots: 1, five_hours: 42_000, week: 185_000, requests_5h: 3, requests_week: 12 },
    in_flight: [
      { id: 'r1', peer: 'p1', peer_label: 'om', provider: 'codex', account_id: 'codex-b', account_label: 'backup@example.com', started_at: nowSec - 4 },
    ],
    recent_activity: [
      { id: 'r0', peer: 'p1', peer_label: 'om', provider: 'codex', account_id: 'codex', account_label: 'main@example.com', at: nowSec - 15, duration_ms: 820, input_tokens: 0, output_tokens: 0, tokens: 0, status: '429' },
      { id: 'r2', peer: 'p1', peer_label: 'om', provider: 'codex', account_id: 'codex-b', account_label: 'backup@example.com', at: nowSec - 12, duration_ms: 2150, input_tokens: 1200, output_tokens: 800, tokens: 2000, status: 'ok' },
    ],
    peers: [
      {
        id: '6ff880eb52999b1e76ca3a0882e7fd50',
        label: 'om',
        phrase: 'mango rock white camel',
        approved: true,
        may_consume: true,
        may_receive_prompts: false,
        status: 'Online · No free slots',
        offers: [],
        my_offers: ['codex'],
        my_offer_reason: null,
        active: 1,
        served: 185_000,
        served_5h: 42_000,
        served_week: 185_000,
        served_requests_week: 12,
        limits: { five_hours: 500_000, week: 2_000_000, slots: 2 },
        by_provider: { codex: { five_hours: 42_000, week: 185_000, requests: 12 } },
        last_active_at: nowSec - 12,
      },
    ],
    accounts: [
      {
        id: 'codex', provider: 'codex', name: 'Codex', primary: true, folder: '.codex',
        email: 'main@example.com', plan: 'Pro', found: true, enabled: true, paused: false,
        stop_at_5h: 85, stop_at_week: 85, state: 'benched',
        reason: 'Codex rate-limited (429) — retrying in 45s', bench_until: nowSec + 45,
        active: 0, served_5h: 12_000, served_week: 80_000, requests_week: 5,
        quota: { primary_pct: 64, primary_reset_at: nowSec + 3600, secondary_pct: 88, secondary_reset_at: nowSec + 86400 },
      },
      {
        id: 'codex-b', provider: 'codex', name: 'Codex', primary: false, folder: '.codex-backup',
        email: 'backup@example.com', plan: 'Plus', found: true, enabled: true, paused: false,
        stop_at_5h: 90, stop_at_week: 90, state: 'sharing', reason: null, bench_until: null,
        active: 1, served_5h: 30_000, served_week: 105_000, requests_week: 7,
        quota: { primary_pct: 12, primary_reset_at: nowSec + 3600, secondary_pct: 22, secondary_reset_at: nowSec + 86400 },
      },
      {
        id: 'claude', provider: 'claude', name: 'Claude Code', primary: true, folder: '.claude',
        email: null, plan: null, found: false, enabled: false, paused: false,
        stop_at_5h: 85, stop_at_week: 85, state: 'off', reason: null, bench_until: null,
        active: 0, served_5h: 0, served_week: 0, requests_week: 0, quota: null,
      },
    ],
  };

  const sharingRoot = renderToDom(html`<${CircleSharing} view=${view} v=${{ skill: '/tmp/SKILL.md' }} act=${() => {}} run=${() => {}} busy=${false} nowSec=${nowSec} />`);
  assert.match(sharingRoot.textContent, /Shared accounts & limits/);
  assert.match(sharingRoot.textContent, /429 · 45s/);
  assert.match(sharingRoot.textContent, /Codex rate-limited \(429\) — retrying in 45s/);
  assert.match(sharingRoot.textContent, /stop at 85%/);
  assert.match(sharingRoot.textContent, /stop at 90%/);
  assert.match(sharingRoot.textContent, /Limits · 5-hour 64% used · weekly 88% used · stops at 85%/);
  assert.match(sharingRoot.textContent, /1 account not shared/);
  assert.match(sharingRoot.textContent, /Add a folder…/);

  const activityRoot = renderToDom(html`<${CircleLiveActivity} view=${view} nowSec=${nowSec} />`);
  assert.match(activityRoot.textContent, /Live usage & activity/);
  assert.match(activityRoot.textContent, /1 active/);
  assert.match(activityRoot.textContent, /In progress right now/);
  assert.match(activityRoot.textContent, /Usage by friend/);
  assert.match(activityRoot.textContent, /om/);
  assert.match(activityRoot.textContent, /Recent requests/);
  assert.match(activityRoot.textContent, /429/);

  const blockedFriend = renderToDom(html`<${CircleFriend} peer=${{ ...view.peers[0], my_offers: [], my_offer_reason: 'Codex rate-limited (429) — retrying in 45s' }} revision=${4} run=${() => {}} busy=${false} nowSec=${nowSec} />`);
  assert.match(blockedFriend.textContent, /Not offering yet/);
  assert.match(blockedFriend.textContent, /Codex rate-limited \(429\) — retrying in 45s/);
  assert.match(blockedFriend.textContent, /5-hour used/);
  assert.match(blockedFriend.textContent, /Weekly used/);
  assert.match(blockedFriend.textContent, /1 active/);
});

function fireClick(el) {
  const entries = [...el._listeners.entries()];
  const clickEntry = entries.find(([k]) => k.toLowerCase().includes('click')) || entries[0];
  assert.ok(clickEntry, `expected click listener on <${el.tagName}> "${el.textContent}"`);
  const [type, fn] = clickEntry;
  fn.call(el, { type, target: el, currentTarget: el, preventDefault() {} });
}

test('RoleBadge, role helpers, humanizeError, and untrusted text sanitization work safely', () => {
  assert.match(renderToDom(html`<${RoleBadge} role="admin" />`).textContent, /Admin/);
  assert.match(renderToDom(html`<${RoleBadge} role="co_admin" />`).textContent, /Co-admin/);
  assert.match(renderToDom(html`<${RoleBadge} role="member" />`).textContent, /Member/);
  assert.match(renderToDom(html`<${RoleBadge} role="unknown" />`).textContent, /No admin/);

  // Defensive fallbacks for legacy payloads missing role/can
  assert.equal(circleRole({}), 'unknown');
  assert.equal(circleRole({ is_admin: false }), 'unknown');
  assert.equal(circleRole({ role: 'co_admin', is_admin: true }), 'co_admin');
  assert.deepEqual(circleCapabilities({ role: 'member', is_admin: false }), { invite: false, edit_policy: false, manage_admins: false });
  assert.deepEqual(circleCapabilities({ role: 'co_admin', is_admin: true }), { invite: false, edit_policy: false, manage_admins: false });
  assert.deepEqual(circleCapabilities({ role: 'admin', is_admin: true, can: { invite: false, edit_policy: false, manage_admins: false } }), { invite: false, edit_policy: false, manage_admins: false });

  // humanizeError maps raw network errors cleanly
  assert.match(humanizeError('TypeError: Failed to fetch'), /Can’t reach Agent Relay right now/);
  assert.match(humanizeError('NetworkError when attempting to fetch resource'), /Can’t reach Agent Relay right now/);
  assert.equal(humanizeError('Error: Invite expired'), 'Invite expired');

  // sanitizeUntrustedText strips BiDi override & control chars
  assert.equal(sanitizeUntrustedText('Hello \u202Eevil\u202C \u0007world'), 'Hello evil world');

  // Unified status helper handles awaiting_friends and connected_no_logins
  assert.deepEqual(
    describeCircleStatus({ running: true, providers: ['codex'], offering_providers: [], accounts: [{ enabled: true, found: true }], peers: [] }, 'awaiting_friends'),
    ['warn', 'Waiting for friends'],
  );
  assert.deepEqual(
    describeCircleStatus({ running: true, providers: ['codex'], offering_providers: [], accounts: [{ enabled: true, found: false }], peers: [] }, 'connected_no_logins'),
    ['warn', 'Sign in to share'],
  );
});

test('CircleFriend displays role badges, remote_name fallback, revoked_by_remote clarity, and admin controls', () => {
  const remoteNamedPeer = {
    id: '4e3284fb413800000000000000000000',
    label: '',
    remote_name: 'Alice-Mac',
    role: 'admin',
    is_admin: true,
    phrase: 'cedar lime river fox',
    approved: true,
    may_consume: true,
    may_receive_prompts: true,
    status: 'Ready · Direct',
    offers: ['codex'],
    my_offers: ['codex'],
    served_5h: 10_000,
    served_week: 50_000,
    limits: { five_hours: 1_000_000, week: 4_000_000, slots: 0 },
  };
  const adminPeerRoot = renderToDom(html`<${CircleFriend} peer=${remoteNamedPeer} />`);
  assert.match(adminPeerRoot.textContent, /Alice-Mac/);
  assert.match(adminPeerRoot.textContent, /Admin/);

  const revokedPeer = {
    ...remoteNamedPeer,
    role: 'member',
    is_admin: false,
    revoked_by_remote: true,
    status: 'Offline',
  };
  const revokedRoot = renderToDom(html`<${CircleFriend} peer=${revokedPeer} />`);
  assert.match(revokedRoot.textContent, /Removed by peer/);
  assert.match(revokedRoot.textContent, /removed you from their circle on their side/);
});

test('InvitePreviewCard renders verified admin, welcome note, recommended caps, and gates non-admin invites', () => {
  const preview = {
    name: 'Friday Club',
    governance: 'verified',
    admin: { id: '4e3284fb41389999', label: 'Alice', verified: 'anchored' },
    inviter: { id: '9988776655443322', label: 'Bob', role: 'member' },
    policy: {
      epoch: 1,
      seq: 2,
      welcome: 'Welcome! \u202EKeep sharing evenings.',
      invites: 'admins',
      pool: { five_hours: 1_000_000, week: 4_000_000 },
      member: { five_hours: 250_000, week: 1_000_000 },
    },
  };
  const root = renderToDom(html`<${InvitePreviewCard} preview=${preview} busy=${false} onConfirm=${() => {}} onCancel=${() => {}} />`);
  assert.match(root.textContent, /Friday Club/);
  assert.match(root.textContent, /Alice/);
  assert.match(root.textContent, /4e3284fb4138/);
  assert.match(root.textContent, /Welcome! Keep sharing evenings\./);
  assert.doesNotMatch(root.textContent, /\u202E/);
  assert.match(root.textContent, /You stay in control — nothing is shared until you turn it on/);
  assert.match(root.textContent, /asks only its admins to invite people/);

  const joinBtn = root.findAll((n) => n.tagName === 'button').find((b) => b.textContent === 'Join circle');
  assert.ok(joinBtn, 'Join circle button present');
  assert.equal(joinBtn.getAttribute('disabled') !== null || joinBtn.disabled === true, true, 'Join circle disabled until Join anyway checked');
});

test('ConfirmDialog renders accessible alertdialog with Cancel and Confirm buttons and custom IDs', () => {
  let confirmed = 0;
  let cancelled = 0;
  const root = renderToDom(html`<${ConfirmDialog}
    open=${true}
    title="Leave Friday Club?"
    body="Remove local membership."
    warning="You are the admin."
    confirmLabel="Confirm leave circle"
    confirmId="confirm-leave-circle"
    cancelId="cancel-leave-circle"
    onConfirm=${() => { confirmed += 1; }}
    onCancel=${() => { cancelled += 1; }} />`);

  const dialog = root.findAll((n) => n.getAttribute('role') === 'alertdialog')[0];
  assert.ok(dialog, 'alertdialog rendered');
  assert.match(root.textContent, /Leave Friday Club\?/);
  assert.match(root.textContent, /You are the admin\./);

  const confirmBtn = root.findAll((n) => n.getAttribute('id') === 'confirm-leave-circle')[0];
  const cancelBtn = root.findAll((n) => n.getAttribute('id') === 'cancel-leave-circle')[0];
  assert.ok(confirmBtn && cancelBtn);
  fireClick(cancelBtn);
  fireClick(confirmBtn);
  assert.equal(cancelled, 1);
  assert.equal(confirmed, 1);
});

test('CircleOnboardingModal renders Admin vs Member Card 1, Card 2 Use Pool/SAS, Card 3 toggles & skip, and Card 4 checklist', () => {
  const baseView = {
    configured: true,
    running: true,
    port: 47800,
    name: 'Studio Circle',
    role: 'admin',
    is_admin: true,
    can: { invite: true, edit_policy: true, manage_admins: true },
    policy: { welcome: 'Pool spare limits nicely!', pool: { five_hours: 1_000_000, week: 4_000_000 } },
    peers: [],
    accounts: [
      { id: 'codex', provider: 'codex', name: 'Codex', found: true, enabled: false, stop_at_5h: 85, email: 'a@test.com', plan: 'Plus' },
    ],
  };

  // Card 1 — Admin with 0 peers sees RoleBadge Admin, welcome note, and Copy first invite CTA
  const card1Admin = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${0} view=${baseView} v=${{ cli: { installed: true, path: '/usr/local/bin/relay' } }} />`);
  assert.match(card1Admin.textContent, /Welcome to Studio Circle/);
  assert.match(card1Admin.textContent, /Admin/);
  assert.match(card1Admin.textContent, /Pool spare limits nicely!/);
  assert.match(card1Admin.textContent, /Copy first invite/);

  // Card 1 — Member with unapproved peer sees Member badge and pending check status
  const memberView = {
    ...baseView,
    role: 'member',
    is_admin: false,
    can: { invite: false, edit_policy: false, manage_admins: false },
    peers: [{ id: 'abc123456789', label: 'Alice', phrase: 'mouse glove bubble elm', approved: false, may_consume: false, may_receive_prompts: false }],
  };
  const card1Member = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${0} view=${memberView} v=${{}} />`);
  assert.match(card1Member.textContent, /Member/);
  assert.match(card1Member.textContent, /1 friend waiting for 4-word check/);

  // Card 2 — Unapproved peer renders inline 4-word SAS verification box & failover diagram
  const card2Sas = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${1} view=${memberView} v=${{}} />`);
  assert.match(card2Sas.textContent, /Local Proxy :47800/);
  assert.match(card2Sas.textContent, /Auto-failover/);
  assert.match(card2Sas.textContent, /mouse glove bubble elm/);
  assert.match(card2Sas.textContent, /Verify & Enable Use Pool/);

  // Card 2 — Approved peer with Use Pool off renders 1-click Enable Use Pool
  const card2Enable = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${1} view=${{
    ...memberView,
    peers: [{ ...memberView.peers[0], approved: true, may_receive_prompts: false }],
  }} v=${{}} />`);
  assert.match(card2Enable.textContent, /Enable Use Pool/);

  // Card 3 — Detected account quick toggle & Skip for now button when 0 enabled
  const card3 = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${2} view=${baseView} v=${{}} />`);
  assert.match(card3.textContent, /Share your idle quota safely/);
  assert.match(card3.textContent, /Codex/);
  assert.match(card3.textContent, /Stop at 85%/);
  assert.match(card3.textContent, /Skip for now — just use the pool/);
  assert.equal(card3.findAll((n) => n.getAttribute('role') === 'switch').length, 1);

  // Card 4 — Live checklist with Install CLI & Finish CTA
  const card4 = renderToDom(html`<${CircleOnboardingModal} open=${true} initialStep=${3} view=${{ ...baseView, running: false }} v=${{ cli: { installed: false, bundled: true } }} act=${() => {}} />`);
  assert.match(card4.textContent, /You’re ready to roll/);
  assert.match(card4.textContent, /Start circle/);
  assert.match(card4.textContent, /Install relay CLI/);
  assert.match(card4.textContent, /Finish & Open Circle/);
});

test('Workspace sidebar renders circle role subtext and amber pending_verify badge', () => {
  const baseSettings = { keep_fresh: true, autostart: false, update_source: 'official', update_host: 'agent-relay.debopamchowdhury.com', default_update_host: 'agent-relay.debopamchowdhury.com', default_update_url: 'https://agent-relay.debopamchowdhury.com' };
  const { doc, container } = createMiniDom();
  const prevDoc = globalThis.document;
  globalThis.document = doc;
  try {
    render(html`<${Workspace} v=${{
      version: '0.2.6', mode: 'paused', phase: 'main', tray: 'paused', ui_status: 'awaiting_friends',
      headline: 'Testing the tray',
      circles: [
        { id: 'c1', name: 'Studio', role: 'admin', is_admin: true, peers: 1, running: true, pending_verify: 2 },
        { id: 'c2', name: 'Friends', role: 'member', is_admin: false, peers: 3, running: false, pending_verify: 0 },
      ],
      settings: baseSettings, update: { enabled: false },
    }} />`, container);
    assert.match(container.textContent, /Admin · Active/);
    assert.match(container.textContent, /Member · 3 friends/);
    assert.equal(container.findAll((n) => n.getAttribute('id') === 'tray-state')[0].textContent, 'Waiting for friends');
    const badges = container.findAll((n) => n.className.split(' ').includes('ws-badge'));
    assert.equal(badges.length, 1);
    assert.equal(badges[0].textContent, '2');
  } finally {
    render(null, container);
    globalThis.document = prevDoc;
  }
});

test('R2 regression: CircleView actionErr survives subsequent successful peers polls', async () => {
  const { doc, container } = createMiniDom();
  const prevDoc = globalThis.document;
  globalThis.document = doc;
  const circlePayload = {
    circle_id: 'c1',
    configured: true,
    running: false,
    name: 'Test Circle',
    role: 'admin',
    is_admin: true,
    can: { invite: true, edit_policy: true, manage_admins: true },
    peers: [],
    providers: [],
    limits: { five_hours: 1_000_000, week: 4_000_000, slots: 0 },
  };
  let peersCalls = 0;
  const mockCall = async (_cmd, { action }) => {
    if (action.op === 'peers') {
      peersCalls += 1;
      return { ...circlePayload };
    }
    if (action.op === 'start') {
      throw new Error('Could not bind circle endpoint');
    }
    return { ...circlePayload };
  };

  try {
    render(html`<${CircleView}
      v=${{ mode: 'paused', circles: [{ id: 'c1', name: 'Test Circle', running: false }] }}
      circleId="c1"
      isNew=${false}
      callApi=${mockCall}
      pollMs=${25} />`, container);

    // Wait for Preact afterPaint (100ms without rAF) + initial peers poll
    await new Promise((r) => setTimeout(r, 160));
    assert.ok(peersCalls >= 1, 'initial peers poll ran');

    // Trigger a failing Start action
    const startBtn = container.findAll((n) => n.getAttribute('id') === 'circle-start')[0];
    assert.ok(startBtn, 'Start circle button rendered');
    const peersBeforeAction = peersCalls;
    fireClick(startBtn);

    // Wait for action rejection AND multiple follow-up successful peers polls
    await new Promise((r) => setTimeout(r, 220));
    assert.ok(peersCalls > peersBeforeAction, 'follow-up peers polls ran after action finished');
    const actionErrEl = container.findAll((n) => n.getAttribute('id') === 'circle-action-error')[0];
    assert.ok(actionErrEl, 'actionErr stayed visible after successful poll');
    assert.match(actionErrEl.textContent, /Could not bind circle endpoint/);
    assert.equal(container.findAll((n) => n.getAttribute('id') === 'circle-poll-error').length, 0);
  } finally {
    render(null, container);
    globalThis.document = prevDoc;
  }
});

test('Zero-rerender polling guard skips unchanged root views and recovers cleanly from poll errors', async () => {
  const sample = {
    version: '0.2.6', mode: 'none', phase: 'join', tray: 'attention', ui_status: 'setup',
    headline: 'Choose a Gateway or Private Circle',
    settings: { keep_fresh: true, autostart: false, update_source: 'official' },
    update: { enabled: false },
  };
  const first = shouldUpdateRootView(null, sample);
  assert.equal(first.changed, true);
  const second = shouldUpdateRootView(first.json, JSON.parse(JSON.stringify(sample)));
  assert.equal(second.changed, false);
  const third = shouldUpdateRootView(first.json, { ...sample, headline: 'Updated' });
  assert.equal(third.changed, true);

  // Verify App performs multiple polls on unchanged payloads with ZERO extra root re-renders
  const { doc, container } = createMiniDom();
  const prevDoc = globalThis.document;
  globalThis.document = doc;
  let calls = 0;
  let renders = 0;
  let fail = false;
  const mockCall = async () => {
    calls += 1;
    if (fail) throw Error("offline fixture");
    // Return fresh deep clones of identical data on every poll
    return JSON.parse(JSON.stringify(sample));
  };
  try {
    render(html`<${App} callApi=${mockCall} pollMs=${30} onRootRender=${() => { renders += 1; }} />`, container);
    // Initial mount (1) + first data load (2); subsequent identical polls must NOT re-render!
    await new Promise((r) => setTimeout(r, 260));
    assert.ok(calls >= 3, `expected >= 3 polls, got ${calls}`);
    assert.equal(renders, 2, `expected exactly 2 renders (loading + first view), got ${renders} across ${calls} identical polls`);
    assert.match(container.textContent, /Choose a Gateway or Private Circle/);
    fail = true;
    await settle(100);
    assert.match(container.textContent, /offline fixture/);
    fail = false;
    await settle(100);
    assert.doesNotMatch(container.textContent, /offline fixture/);
    assert.equal(renders, 4);
  } finally {
    render(null, container);
    globalThis.document = prevDoc;
  }
});

const settle = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));

function interactive(t) {
  const { doc, container } = createMiniDom();
  const prev = globalThis.document;
  globalThis.document = doc;
  t.after(() => {
    render(null, container);
    globalThis.document = prev;
  });
  const all = (tag) => container.findAll((n) => n.tagName === tag);
  const button = (text) => all('button').find((b) => b.textContent.trim() === text);
  const fire = async (el, event = 'click', props = {}) => {
    assert.ok(el, 'expected an element for ' + event);
    Object.assign(el, props);
    const [type, fn] = [...el._listeners].find(([key]) => key.toLowerCase() === event) || [];
    assert.ok(fn, 'missing listener for ' + event);
    fn.call(el, { type, target: el, currentTarget: el, preventDefault() {} });
    await settle();
  };
  return { container, mount: (node) => render(node, container), all, button, fire };
}

const caps = (five_hours, week) => ({ five_hours, week });
const alice = { id: 'a'.repeat(64), label: 'Alice', phrase: 'one two three four', approved: true };
const circle = {
  circle_id: 'c1', name: 'Studio', role: 'member', configured: true, running: true, revision: 7,
  limits: caps(1000, 2000), providers: ['codex'], peers: [alice],
};
const rootView = (cs) => ({
  mode: 'circle', phase: 'main', active_circle: cs.circle_id, circle_summary: cs,
  circles: [{ id: cs.circle_id, name: cs.name, running: true }], settings: {}, update: {},
});

test('guide verification binds circle, peer and phrase and never grants contribution implicitly', async (t) => {
  const { mount, fire, all, button, container } = interactive(t);
  const actions = [];
  const a = { ...alice, approved: false };
  const b = { ...a, label: 'Bob', id: 'b'.repeat(64), phrase: 'red green blue gray' };
  const show = (peers, changes) => mount(html`<${CircleOnboardingModal} open view=${{
    ...circle, role: 'admin', peers, accounts: [{ id: 'codex', provider: 'codex', found: true }], ...changes,
  }} run=${async (action) => actions.push(action)} />`);
  show([a, b]);
  await settle(140);
  await fire(button('Next: Use the Pool →'));
  const check = () => fire(all('input')[0], 'change', { checked: true });
  const verify = () => button('Verify & Enable Use Pool');
  for (const [peers, changes] of [[[b, a]], [[a]], [[{ ...a, phrase: b.phrase }]], [[a]], [[a], { circle_id: 'c2' }]]) {
    await check();
    assert.equal(verify().getAttribute('disabled'), null);
    show(peers, changes);
    assert.notEqual(verify().getAttribute('disabled'), null);
    await fire(verify()); // even synthetic dispatch to a disabled control must fail
    assert.equal(actions.length, 0);
  }
  assert.match(container.textContent, /tool calls/);
  await check();
  await fire(verify());
  assert.deepEqual(actions[0], { op: 'approve', id: a.id, phrase: a.phrase, label: 'Alice',
    expected_revision: 7, may_consume: false, may_receive_prompts: true, custom_limits: false });
  show([{ ...alice, may_consume: true }], { revision: 8 });
  await fire(button('Enable Use Pool'));
  assert.equal(actions[1].may_consume, true);
  assert.equal(actions[1].expected_revision, 8);
  await fire(button('Next: Contribute →'));
  await fire(all('button').find((x) => x.getAttribute('role') === 'switch'));
  assert.deepEqual(actions[2], { op: 'account', id: 'codex', provider: 'codex', enabled: true });
});

test('member limits require confirmation for custom and inherited increases and invalidate on policy change', async (t) => {
  const { mount, button, fire, container } = interactive(t);
  const actions = [];
  const show = async (seq, member = caps(5001, 10001)) => {
    const cs = { ...circle, policy_unseen: true, policy: { epoch: 1, seq, member, providers: ['codex'] },
      peers: [{ ...alice, custom_limits: true, limits: caps(100, 500) }, { ...alice, label: 'Bob', id: 'bob' }] };
    mount(html`<${CircleView} v=${rootView(cs)} circleId="c1"
      callApi=${async (_, { action }) => { actions.push(action); return cs; }} />`);
    await settle(150);
  };
  await show(1);
  assert.ok(!button('Apply caps'), 'one line until Review');
  await fire(button('Review'));
  await fire(button('Apply caps'));
  assert.equal(actions.length, 0);
  const dialog = container.findAll((n) => n.getAttribute('role') === 'alertdialog')[0];
  for (const text of ['Alice', 'Bob', '100', '500', '1000', '2000', '5001', '10001']) {
    assert.ok(dialog.textContent.replaceAll(',', '').includes(text), text);
  }
  assert.match(container.textContent, /Recommended.*Codex/);
  await show(2);
  assert.ok(!button('Apply higher caps'));
  await fire(button('Apply caps'));
  await fire(button('Apply higher caps'));
  assert.ok(!button('Apply caps'), 'applying closes the pop-up');
  assert.deepEqual(actions.pop(), { op: 'policy_apply', circle_id: 'c1', epoch: 1, seq: 2, member: true, pool: false, expected_revision: 7 });
  await show(3, caps(0, 0));
  await fire(button('Review'));
  await fire(button('Apply caps'));
  assert.equal(actions.pop().member, true);
});

test('editor rejects drafts opened before a new policy including the first policy', async (t) => {
  const { mount, button, fire, all, container } = interactive(t);
  const actions = [];
  const show = async (seq) => {
    const cs = { ...circle, role: 'admin', can: { edit_policy: true }, policy: seq && { epoch: 1, seq, welcome: 'Note ' + seq } };
    mount(html`<${CircleView} v=${rootView(cs)} circleId="c1"
      callApi=${async (_, { action }) => { actions.push(action); return cs; }} />`);
    await settle(150);
  };
  const edit = async () => {
    await fire(button('Manage'));
    await fire(button('Edit policy'));
    assert.ok(!button('Leave circle'), 'the editor replaces the circle settings');
  };
  await show(null);
  for (const seq of [1, 2]) {
    await edit();
    await show(seq);
    await fire(all('form').find((f) => f.getAttribute('id') === 'circle-policy-editor'), 'submit');
    assert.equal(actions.length, 0);
    assert.match(container.textContent, /reload/i);
    await fire(button('Cancel'));
    assert.equal(all('dialog').length, 0);
  }
  for (const seq of [2, null]) {
    await show(seq);
    await edit();
    await fire(all('form').find((f) => f.getAttribute('id') === 'circle-policy-editor'), 'submit');
    assert.deepEqual(actions.pop().expected_policy, seq ? { epoch: 1, seq } : null);
  }
});

test('new connection defers already joined invites and retries a port failure with the exact confirmed flags', async (t) => {
  const { mount, button, fire, all, container } = interactive(t);
  const actions = [];
  let already = true;
  const callApi = async (_, { action }) => {
    if (action.op === 'invite_preview') return { already_joined: already, policy: { providers: ['codex'], pool: caps(0, 0), member: caps(0, 0) } };
    actions.push(action);
    throw Error('Port 47800 is already in use');
  };
  mount(html`<${CircleView} isNew callApi=${callApi} />`);
  await settle(140);
  await fire(all('input').find((i) => i.getAttribute('placeholder') === 'circle1_…'), 'input', { value: 'circle1_fixture' });
  await fire(all('form')[1], 'submit');
  assert.match(container.textContent, /saved circle/i);
  assert.ok(!button('Join circle'));
  await fire(button('Cancel'));
  already = false;
  await fire(all('form')[1], 'submit');
  assert.match(container.textContent, /Recommended.*Codex/);
  const boxes = all('input').filter((el) => el.getAttribute('type') === 'checkbox');
  assert.equal(boxes.length, 2);
  for (const box of boxes) await fire(box, 'change', { checked: true });
  await fire(button('Join circle'));
  assert.doesNotMatch(container.textContent, /relay circle start/);
  await fire(button('Retry'));
  const expected = { op: 'join', code: 'circle1_fixture', new: true, apply_policy_pool: true, apply_policy_member: true, allow_non_admin_invite: false };
  assert.deepEqual(actions, [expected, expected]);
});

test('roster can remove an unpaired co-admin by key', async (t) => {
  const { mount, fire, button } = interactive(t);
  const actions = [];
  const cs = { ...circle, role: 'admin', can: { manage_admins: true }, admins: [{ id: 'b'.repeat(64), label: 'Alice', paired: false }] };
  mount(html`<${CircleView} v=${rootView(cs)} circleId="c1"
    callApi=${async (_, { action }) => { actions.push(action); return cs; }} />`);
  await settle(140);
  assert.ok(!button('Remove co-admin'));
  await fire(button('Manage'));
  await fire(button('Remove co-admin'));
  assert.deepEqual(actions, [{ op: 'admin_remove', id: cs.admins[0].id, circle_id: 'c1' }]);
});

test('an in-flight root read cannot undo a successful pause, even across a failed refresh', async (t) => {
  const { mount, button, fire, container } = interactive(t);
  const reads = [];
  const callApi = async (cmd, args) => {
    if (cmd === 'view') return new Promise((resolve, reject) => reads.push({ resolve, reject }));
    assert.equal(args.action.op, 'pause');
    await settle(20);
    return { ...circle, paused: true, revision: 8 };
  };
  mount(html`<${App} callApi=${callApi} pollMs=${20} />`);
  await settle(160);
  reads.shift().resolve(rootView(circle));
  await settle(160);
  assert.equal(reads.length, 1);
  await fire(button('Pause sharing'));
  await settle(170);
  assert.ok(button('Resume sharing'));
  reads.shift().resolve(rootView({ ...circle, name: 'Stale snapshot' }));
  await settle(150);
  assert.doesNotMatch(container.textContent, /Stale snapshot/);
  reads.shift().reject(Error('refresh failed'));
  await settle(80);
  assert.match(container.textContent, /refresh failed/);
  assert.ok(button('Resume sharing'));
  reads.shift().resolve(rootView({ ...circle, revision: 8, paused: false }));
  await settle(140);
  assert.ok(button('Pause sharing'));
});

test('a successful void set_login retains the switch state and reports success', async (t) => {
  const { mount, fire, all, container } = interactive(t);
  const calls = [];
  const v = { mode: 'gateway', phase: 'main', settings: {}, device: { shares: true, gateway_host: 'fixture' },
    admin: { codex: {} }, served_today: { requests: 0, input: 0, output: 0 },
    logins: [{ id: 'login', provider: 'codex', name: 'Codex', folder: 'fixture', found: true, shared: true, enabled: true }] };
  mount(html`<${Workspace} v=${v} callApi=${async (...args) => { calls.push(args); return null; }} />`);
  await settle(150);
  const toggle = all('button').find((n) => n.getAttribute('role') === 'switch');
  await fire(toggle);
  assert.deepEqual(calls, [['set_login', { id: 'login', enabled: false }]]);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.match(container.textContent, /Stopped sharing Codex/);
  assert.doesNotMatch(container.textContent, /Could not update/);
});

test('storage denial is safe across remounts and long untrusted names stay isolated from keys', async (t) => {
  const old = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw Error('denied'); } });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, 'localStorage', old);
    else delete globalThis.localStorage;
  });
  const { mount, container, fire, button, all } = interactive(t);
  const controls = '\u061c\u200e\u200f\u202e\u2067\u009f\n\r\t';
  const clean = 'W'.repeat(64);
  const name = controls + clean;
  const admin = { id: 'e'.repeat(64), label: name, verified: 'none' };
  const cs = { ...circle, id: 'storage-fixture', name, role: 'unknown', can: {}, admin, peers: [{ ...alice, approved: false, remote_name: name }] };
  const actions = [];
  const show = () => mount(html`<${Workspace} v=${rootView(cs)} callApi=${async (_, { action }) => { actions.push(action); return cs; }} />`);
  show();
  await settle(180);
  await fire(button('Skip guide'));
  mount(null);
  show();
  await settle(180);
  assert.ok(!button('Skip guide'));
  assert.equal(sanitizeUntrustedText(name), clean);
  assert.ok(container.textContent.includes(clean));
  assert.doesNotMatch(container.textContent, /[\u061c\u200e\u200f\u202e\u2067\u009f]/);
  assert.match(container.textContent, /Unverified admin claim/);
  assert.ok(all('bdi').some((n) => n.textContent === admin.id.slice(0, 12)));
  assert.ok(all('bdi').some((n) => n.textContent === admin.id));
  assert.ok(all('input').some((n) => n.getAttribute('placeholder') === clean));
  await fire(all('button').find((n) => n.textContent.startsWith('Trust ')));
  assert.deepEqual(actions, [{ op: 'admin_pin', id: admin.id, circle_id: 'c1' }]);
});

test('legacy preview failure requires an explicit join decision', async (t) => {
  const { mount, button, fire, all } = interactive(t);
  const actions = [];
  mount(html`<${CircleView} isNew callApi=${async (_, { action }) => {
    actions.push(action);
    if (action.op === 'invite_preview') throw Error('Start this circle first.');
    return circle;
  }} />`);
  await settle(140);
  await fire(all('input').find((i) => i.getAttribute('placeholder') === 'circle1_…'), 'input', { value: 'fixture' });
  await fire(all('form')[1], 'submit');
  assert.equal(actions.length, 1);
  await fire(button('Join without preview'));
  assert.deepEqual(actions[1], { op: 'join', code: 'fixture', new: true });
});

test('member settings bind promotion, removal, transfer and the revoke warning to the selected key', async (t) => {
  const { mount, all, fire, button, container } = interactive(t);
  const actions = [];
  const show = (coAdmin) => mount(html`<${CircleFriend} peer=${alice} canManageAdmins coAdmin=${coAdmin}
    run=${async (action) => actions.push(action)} />`);
  show(false);
  assert.ok(!button('Make co-admin'));
  await fire(button('Settings'));
  await fire(button('Make co-admin'));
  show(true);
  await fire(button('Revoke'));
  assert.match(container.textContent, /leaves their co-admin role intact/i);
  await fire(button('Cancel'));
  await fire(button('Remove co-admin'));
  show(false);
  await fire(button('Transfer admin…'));
  assert.equal(actions.length, 2);
  assert.equal(all('dialog').length, 2, 'the confirmation sits on the settings');
  assert.ok(all('dialog').find((d) => d.getAttribute('role') === 'alertdialog').textContent.includes(alice.id));
  await fire(button('Transfer admin'));
  assert.deepEqual(actions, [
    { op: 'admin_add', id: alice.id },
    { op: 'admin_remove', id: alice.id },
    { op: 'admin_transfer', id: alice.id, confirm: true },
  ]);
});

test('existing memberships can pair without applying or acknowledging a new policy', async (t) => {
  const { mount, all, button, fire } = interactive(t);
  const preview = { already_joined: true, inviter: { role: 'member' },
    policy: { invites: 'admins', member: caps(300, 600), pool: caps(500, 800) } };
  let flags;
  mount(html`<${InvitePreviewCard} existing preview=${preview} onConfirm=${(opts) => { flags = opts; }} />`);
  assert.equal(all('input').length, 1);
  assert.notEqual(button('Join circle').getAttribute('disabled'), null);
  await fire(all('input')[0], 'change', { checked: true });
  await fire(button('Join circle'));
  assert.deepEqual(flags, { allow_non_admin_invite: true });
});

test('mixed cap changes identify the pool and invalidate consent when inherited limits change', async (t) => {
  const { mount, button, all, fire } = interactive(t);
  const show = async (limits) => {
    const cs = { ...circle, limits, policy_unseen: true, policy: { epoch: 1, seq: 1, pool: caps(5000, 8000) } };
    mount(html`<${CircleView} v=${rootView(cs)} circleId="c1" />`);
    await settle(150);
  };
  await show(caps(2000, 9000));
  await fire(button('Review'));
  await fire(button('Apply caps'));
  const confirms = () => all('dialog').filter((d) => d.getAttribute('role') === 'alertdialog');
  const text = confirms()[0].textContent;
  assert.match(text, /Pool.*2000 → 5000.*9000 → 8000/s);
  assert.match(text, /Alice.*2000 → 5000.*9000 → 8000/s);
  await show(caps(2100, 9000));
  assert.equal(confirms().length, 0);
});

test('ToastStack promotes to top layer above open dialogs when Popover API is available', async (t) => {
  const { mount, all } = interactive(t);
  const events = [];
  let popoverOpen = false;
  let dialogOpen = false;
  const doc = globalThis.document;
  const origHTMLElement = globalThis.HTMLElement;
  const origQuery = doc.querySelector;
  const FakeHTMLElement = function () {};
  FakeHTMLElement.prototype = { showPopover() {} };
  globalThis.HTMLElement = FakeHTMLElement;
  doc.querySelector = (sel) => (sel === 'dialog[open]' && dialogOpen ? { open: true } : origQuery?.call(doc, sel));
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = origCreate(tag);
    el.matches = (sel) => sel === ':popover-open' && popoverOpen;
    el.showPopover = () => { popoverOpen = true; events.push('show'); };
    el.hidePopover = () => { popoverOpen = false; events.push('hide'); };
    return el;
  };
  t.after(() => {
    if (origHTMLElement === undefined) delete globalThis.HTMLElement;
    else globalThis.HTMLElement = origHTMLElement;
    doc.querySelector = origQuery;
    doc.createElement = origCreate;
  });

  mount(html`<${ToastStack} />`);
  await settle(140);
  toast('First notice', { tone: 'ok', duration: 0 });
  await settle(20);
  const stack = all('div').find((n) => n.className === 'toast-stack');
  assert.ok(stack);
  assert.equal(stack.getAttribute('popover'), 'manual');
  assert.deepEqual(events, ['show']);

  // Second toast with no open dialog should not hide/re-show.
  toast('Second notice', { tone: 'info', duration: 0 });
  await settle(20);
  assert.deepEqual(events, ['show']);

  // New toast while a modal dialog is open re-promotes the stack above the dialog.
  dialogOpen = true;
  toast('Above dialog', { tone: 'bad', duration: 0 });
  await settle(20);
  assert.deepEqual(events, ['show', 'hide', 'show']);
});

test('Round 2 polish: blurred activity emails, SVG failover arrow, deduplicated Identity, saved label toast, functional CircleLimits', async (t) => {
  const { mount, all, fire, button, container } = interactive(t);

  // 1. Live activity blurs email account labels and keeps non-email labels plain text.
  const activityView = {
    ...circle,
    in_flight: [{ id: 'r1', peer_label: 'Bob', provider: 'codex', account_label: 'alice@example.com', started_at: 100 }],
    recent_activity: [
      { id: 'e1', at: 100, peer_label: 'Bob', provider: 'codex', account_label: 'alice@example.com', tokens: 1200, duration_ms: 420, status: 'ok' },
      { id: 'e2', at: 99, peer_label: 'Bob', provider: 'claude', account_label: '.claude-work', tokens: 800, duration_ms: 310, status: 'ok' },
    ],
  };
  mount(html`<${CircleLiveActivity} view=${activityView} nowSec=${105} />`);
  const emailButtons = all('button').filter((b) => b.className === 'email');
  assert.equal(emailButtons.length, 2);
  assert.ok(emailButtons.every((b) => b.textContent === 'alice@example.com'));
  assert.match(container.textContent, /\.claude-work/);

  // 2. Onboarding Card 2 uses inline SVG failover arrow with no missing-glyph U+21B7.
  mount(html`<${CircleOnboardingModal} open initialStep=${1} view=${{ ...circle, role: 'admin', peers: [] }} />`);
  assert.ok(!container.textContent.includes('\u21b7'), 'must not contain tofu U+21B7 glyph');
  assert.ok(all('svg').some((s) => (s.getAttribute('class') || '').includes('failover-ic')));

  // 3. Identity deduplicates when label equals 12-char key prefix, and approval toast uses newly saved label.
  const prefixId = 'deadbeef1234' + '0'.repeat(52);
  mount(html`<div>
    <${ToastStack} />
    <${CircleView} v=${rootView({ ...circle, admin: { id: prefixId, label: 'deadbeef1234', verified: 'anchored' } })} circleId="c1" />
  </div>`);
  await settle(140);
  await fire(button('Manage'));
  const ident = all('div').find((d) => d.className === 'circle-identity' && d.parentNode.className.includes('circle-admin-key'));
  assert.ok(ident);
  const bdis = ident.findAll((n) => n.tagName === 'bdi');
  assert.equal(bdis.filter((n) => n.textContent === 'deadbeef1234').length, 1, 'prefix should not appear twice');

  const unapproved = { ...alice, approved: false, label: '', remote_name: '', phrase: 'mint lake oak bell' };
  mount(html`<div>
    <${ToastStack} />
    <${CircleFriend} peer=${unapproved} revision=${7} run=${async () => true} />
  </div>`);
  await settle(140);
  await fire(all('input').find((i) => i.getAttribute('type') === 'text'), 'input', { value: 'Nora' });
  const verifyBox = all('input').find((i) => i.getAttribute('type') === 'checkbox' && i.parentNode?.textContent?.includes('All four words'));
  await fire(verifyBox, 'change', { checked: true });
  await fire(button('Approve friend'));
  await settle(20);
  assert.match(container.textContent, /Nora approved/);

  // 4. Functional CircleLimits updates preserve both fields when updated back-to-back, and actionErr scrolls + toasts.
  let scrolled = false;
  const doc = globalThis.document;
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = origCreate(tag);
    el.scrollIntoView = () => { scrolled = true; };
    return el;
  };
  t.after(() => { doc.createElement = origCreate; });

  const calls = [];
  mount(html`<div>
    <${ToastStack} />
    <${CircleView} v=${rootView({ ...circle, role: 'admin', can: { edit_policy: true } })} circleId="c1"
      callApi=${async (_, { action }) => { calls.push(action); throw Error('Cannot save right now'); }} />
  </div>`);
  await settle(140);
  const capInputs = all('input').filter((i) => i.getAttribute('type') === 'number');
  await fire(capInputs[0], 'input', { value: '123456' });
  await fire(capInputs[1], 'input', { value: '654321' });
  await fire(button('Save pool caps'));
  await settle(140);
  assert.equal(calls[0]?.limits?.five_hours, 123456);
  assert.equal(calls[0]?.limits?.week, 654321);
  assert.equal(scrolled, true, '#circle-action-error should scroll into view');
  assert.ok(all('div').some((d) => (d.className || '').includes('toast bad') && d.textContent.includes('Cannot save right now')));
});

test('inviteCodeHint names the wrong kind of invite and stays quiet for the right one', () => {
  // Quiet while empty, while the prefix is being typed, and for any real circle code (even one that contains inv_).
  for (const ok of ['', '   ', null, 'c', 'circle1', 'circle1_', 'circle1_abc', '  circle1_abc  ', 'circle1_xinv_y']) {
    assert.equal(inviteCodeHint(ok, 'circle'), '', `circle: ${ok}`);
  }
  assert.match(inviteCodeHint('https://relay.example.com/join#inv_abc', 'circle'), /Team Gateway/);
  assert.match(inviteCodeHint('agent-relay://join?code=inv_abc', 'circle'), /Team Gateway/);
  assert.match(inviteCodeHint('inv_abc', 'circle'), /Team Gateway/);
  assert.match(inviteCodeHint('hello', 'circle'), /start with circle1_/);
  assert.match(inviteCodeHint(' circle1_abc', 'gateway'), /Private Circle/);
  for (const ok of ['', 'https://relay.example.com/join#inv_abc', 'inv_abc']) assert.equal(inviteCodeHint(ok, 'gateway'), '');
});

test('a wrong-kind circle code hints next to the field without blocking the server check', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  mount(html`<${CircleView} v=${{ mode: 'none', phase: 'join', circles: [], settings: {}, update: {} }} isNew />`);
  await settle(140);
  const input = () => all('input').find((i) => i.getAttribute('placeholder') === 'circle1_…');
  assert.equal(input().getAttribute('aria-describedby'), null);
  await fire(input(), 'input', { value: 'https://relay.example.com/join#inv_abc' });
  const hint = all('p').find((p) => p.getAttribute('id') === 'circle-code-hint');
  assert.match(hint?.textContent || '', /Team Gateway/);
  assert.equal(input().getAttribute('aria-describedby'), 'circle-code-hint');
  assert.equal(button('Pair with a friend').getAttribute('disabled'), null, 'a hint never disables the button');
  await fire(input(), 'input', { value: 'circle1_abc' });
  assert.ok(!all('p').some((p) => p.getAttribute('id') === 'circle-code-hint'));
  assert.match(container.textContent, /Create a Private Circle/);
});

test('invite preview merges the inviter row only for the same cryptographically anchored admin', () => {
  const id = '4e3284fb4138' + '0'.repeat(52);
  const rows = (admin, inviter) => {
    const root = renderToDom(html`<${InvitePreviewCard} busy=${false} onConfirm=${() => {}} onCancel=${() => {}}
      preview=${{ name: 'Friday Club', governance: 'verified', admin, inviter, policy: null }} />`);
    return { text: root.textContent, keys: root.findAll((n) => n.tagName === 'bdi' && n.textContent.includes('4e3284fb4138')).length };
  };
  const anchored = { id, label: 'Alice', verified: 'anchored' };
  const merged = rows(anchored, { id, label: 'Alice', role: 'admin' });
  assert.match(merged.text, /Invited by/);
  const other = rows(anchored, { id: '9'.repeat(64), label: 'Bob', role: 'member' });
  assert.match(other.text, /Alice/);
  assert.match(other.text, /Bob/);
  // Anything short of an anchored admin keeps its own row, so its weaker standing stays visible.
  const pinned = rows({ ...anchored, verified: 'pinned' }, { id, label: 'Alice', role: 'admin' });
  assert.ok(pinned.keys > merged.keys, `unanchored admin must keep a separate row (${pinned.keys} vs ${merged.keys})`);
});

test('each stop-at limit is one labelled slider on one track, with the stop mark at its value', () => {
  const account = {
    id: 'codex', provider: 'codex', name: 'Codex', primary: true, folder: '.codex', email: 'a@example.com', plan: 'Pro',
    found: true, enabled: true, paused: false, stop_at_5h: 70, stop_at_week: 90, state: 'sharing', served_5h: 0, served_week: 0,
    quota: { primary_pct: 40, primary_reset_at: 1800003600, secondary_pct: null, secondary_reset_at: null },
  };
  const root = renderToDom(html`<${CircleSharing} view=${{ ...circle, providers: ['codex'], accounts: [account] }} v=${{ skill: '' }}
    act=${() => {}} run=${() => {}} busy=${false} nowSec=${1800000000} />`);
  const sliders = root.findAll((n) => n.className === 'stop-slider');
  assert.equal(sliders.length, 2);
  assert.deepEqual(sliders.map((s) => s.style.cssText || s.getAttribute('style')), ['--cap:70%', '--cap:90%']);
  const ranges = sliders.flatMap((s) => s.findAll((n) => n.tagName === 'input'));
  assert.equal(ranges.length, 2, 'one range input per limit, no second bar');
  assert.ok(ranges.every((r) => r.getAttribute('aria-label') && r.getAttribute('aria-valuetext')));
  assert.match(ranges[0].getAttribute('aria-valuetext'), /70%/);
  assert.ok(sliders[0].findAll((n) => n.className.includes('meter-fill')).length === 1, 'known usage fills the track');
  assert.ok(sliders[1].findAll((n) => n.className.includes('meter-fill')).length === 0, 'unknown usage draws no invented fill');
});

test('an admin with no friends sees three steps, one primary invite and the explanation behind a disclosure', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  mount(html`<${CircleView} v=${rootView({ ...circle, role: 'admin', can: { invite: true, edit_policy: true }, peers: [] })} circleId="c1" />`);
  await settle(140);
  assert.match(container.textContent, /No friends paired yet/);
  const steps = all('ol').find((o) => o.className.includes('steps'));
  assert.equal(steps?.findAll((n) => n.tagName === 'li').length, 3);
  assert.match(steps.textContent, /four words/);
  const invites = all('button').filter((b) => /invite/i.test(b.textContent) && b.className.includes('main'));
  assert.deepEqual(invites.map((b) => b.textContent.trim()), ['Copy a new invite']);
  await fire(button('Manage'));
  const how = all('details').find((d) => d.textContent.startsWith('How a circle works'));
  assert.equal(how?.className, 'login-options');
  assert.match(how.textContent, /no central server/);
  assert.ok(!how.getAttribute('open'));
});

test('token caps show a readable amount beside the raw number', async (t) => {
  const { mount, all, fire } = interactive(t);
  mount(html`<${CircleView} v=${rootView({ ...circle, role: 'admin', limits: caps(600000, 2500000) })} circleId="c1" />`);
  await settle(140);
  const hint = () => all('em').filter((e) => e.className === 'num').map((e) => e.textContent);
  assert.deepEqual(hint().slice(0, 2), ['600k', '2.5M']);
  await fire(all('input').find((i) => i.getAttribute('type') === 'number'), 'input', { value: '500' });
  assert.ok(!hint().includes('600k'), 'small numbers need no short form');
});

test('friend direction switches expose role=switch and modal exit copy is never hidden by :not([open])', async (t) => {
  const { readFileSync } = await import('node:fs');
  const css = readFileSync(new URL('./ui/app.css', import.meta.url), 'utf8');
  assert.match(css, /dialog\.modal-backdrop:not\(\[open\]\)\s*\{\s*display:\s*none;\s*\}/);
  assert.doesNotMatch(css, /(?:^|\n)\.modal-backdrop:not\(\[open\]\)/);

  const { mount, all, button, fire } = interactive(t);
  const switches = () => all('input').filter((i) => i.getAttribute('role') === 'switch');
  mount(html`<${CircleFriend} peer=${{ ...alice, approved: false }} revision=${7} run=${async () => true} />`);
  assert.equal(switches().length, 2, 'a pending friend shows both directions with the four words');
  mount(html`<${CircleFriend} peer=${alice} revision=${7} run=${async () => true} />`);
  await settle(140);
  await fire(button('Settings'));
  assert.equal(switches().length, 2, 'Contribute to Pool and Use Pool must expose role=switch');
});

const pendingBob = { id: 'b'.repeat(64), label: 'Bob', phrase: 'harbor mango velvet comet', approved: false, status: 'Verify phrase' };
const studio = (extra = {}) => rootView({ ...circle, role: 'admin', can: { invite: true, edit_policy: true, manage_admins: true },
  accounts: [{ id: 'codex', provider: 'codex', name: 'Codex', found: true, enabled: true, primary: true, state: 'sharing' }], ...extra });

test('member settings keep the prompt disclosure, limits and served tokens next to the switches', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const show = (peer) => mount(html`<${CircleFriend} peer=${{ ...alice, may_consume: true, served_week: 5000, limits: caps(1000, 2000), ...peer }}
    circleLimits=${caps(2_000_000, 8_000_000)} revision=${7} run=${async () => true} canManageAdmins />`);
  show();
  await fire(button('Settings'));
  const sheet = () => all('dialog')[0].textContent;
  assert.match(sheet(), /Member settings/);
  assert.match(sheet(), /Your requests run on this friend’s accounts, so their computer sees your prompts and code and returns tool calls/);
  assert.match(sheet(), /tokens served to Alice this week, limited by the circle pool cap/);
  assert.match(sheet(), /Make co-admin.*Transfer admin…/);
  assert.notEqual(button('Save member settings').getAttribute('disabled'), null, 'nothing to save yet');
  show({ custom_limits: true });
  await settle(140);
  assert.match(sheet(), /limited by a custom cap/);
  assert.match(sheet(), /5-hour tokens.*Weekly tokens/);
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  assert.equal(all('dialog').length, 0);
  assert.doesNotMatch(container.textContent, /tool calls/);
});

test('an unsaved member draft survives closing the pop-up and a conflicting save elsewhere', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const actions = [];
  const show = (revision, peer = {}) => mount(html`<${CircleFriend} peer=${{ ...alice, ...peer }} revision=${revision}
    run=${async (action) => { actions.push(action); return true; }} />`);
  const text = () => all('input').find((i) => i.getAttribute('type') === 'text');
  const close = () => fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  show(7);
  await fire(button('Settings'));
  await fire(text(), 'input', { value: 'Ali' });
  await close();
  assert.match(container.textContent, /You have unsaved settings for this friend/);
  show(8, { may_consume: true });
  await settle(140);
  assert.match(container.textContent, /changed while you were editing/);
  await fire(button('Settings'));
  assert.equal(text().getAttribute('value'), 'Ali');
  assert.match(all('dialog')[0].textContent, /changed elsewhere while you were editing.*Contribute on/);
  await fire(button('Overwrite saved permissions'));
  assert.equal(actions[0].label, 'Ali');
  assert.ok(!('expected_revision' in actions[0]), 'overwriting is an explicit choice');
  assert.equal(all('dialog').length, 0, 'saving closes the pop-up');
});

test('circle sub-tabs show one panel, keep the others mounted, move by arrow keys and flag a pending friend', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const show = (extra) => mount(html`<${CircleView} v=${studio(extra)} circleId="c1" />`);
  show();
  await settle(140);
  const tabs = () => all('button').filter((b) => b.getAttribute('role') === 'tab');
  const shown = () => all('div').filter((d) => d.getAttribute('role') === 'tabpanel' && d.getAttribute('hidden') == null).map((d) => d.getAttribute('id'));
  assert.deepEqual(tabs().map((b) => b.textContent.trim()), ['Friends1', 'Sharing1', 'Activity']);
  assert.deepEqual(shown(), ['circle-panel-friends']);
  assert.deepEqual(tabs().map((b) => b.getAttribute('tabIndex')), ['0', '-1', '-1'], 'one tab stop');
  for (const b of tabs()) {
    const panel = all('div').find((d) => d.getAttribute('id') === b.getAttribute('aria-controls'));
    assert.equal(panel.getAttribute('aria-labelledby'), b.getAttribute('id'));
  }
  const list = all('div').find((d) => d.getAttribute('role') === 'tablist' && d.className === 'subtabs');
  const key = async (k) => {
    const [type, fn] = [...list._listeners].find(([name]) => name.toLowerCase() === 'keydown');
    fn.call(list, { type, key: k, target: list, currentTarget: list, preventDefault() {} });
    await settle();
  };
  for (const [k, id] of [['ArrowRight', 'sharing'], ['End', 'activity'], ['ArrowRight', 'friends'], ['ArrowLeft', 'activity'], ['Home', 'friends'], ['ArrowRight', 'sharing']]) {
    await key(k);
    assert.deepEqual(shown(), ['circle-panel-' + id], k);
    assert.equal(tabs().find((b) => b.getAttribute('aria-selected') === 'true').getAttribute('id'), 'circle-tab-' + id);
  }
  // A draft typed in one panel is still there after a look at another.
  const cap = all('input').find((i) => i.getAttribute('type') === 'number');
  await fire(cap, 'input', { value: '777' });
  await fire(tabs()[0]);
  await fire(tabs()[1]);
  assert.equal(all('input').find((i) => i.getAttribute('type') === 'number'), cap);
  assert.equal(cap.value, '777');

  show({ revision: 8, peers: [alice, pendingBob], in_flight: [{ id: 'r', peer_label: 'Alice', provider: 'codex', account_label: 'x', started_at: 1 }] });
  await settle(140);
  assert.deepEqual(tabs().map((b) => b.textContent.trim()), ['Friends1 to verify', 'Sharing1', 'Activity1 live']);
  assert.ok(tabs()[0].findAll((n) => n.className.includes('count warn')).length);
  assert.match(container.textContent, /Bob is waiting for you to compare the four words/);
  await fire(button('Verify'));
  assert.deepEqual(shown(), ['circle-panel-friends']);
  const friends = all('div').find((d) => d.getAttribute('id') === 'circle-panel-friends');
  assert.match(friends.childNodes.find((n) => n.nodeType === 1).textContent, /harbor mango velvet comet.*All four words match/s, 'the pending card comes first');
  assert.ok(!button('Verify'));
});

test('pairing from inside a circle happens in a pop-up and its error outlives it', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const actions = [];
  let fail = true;
  mount(html`<${CircleView} v=${studio()} circleId="c1" callApi=${async (_, { action }) => {
    actions.push(action);
    if (action.op === 'invite_preview' && fail) throw Error('Invite expired');
    return action.op === 'invite_preview' ? { name: 'Studio', already_joined: true } : { ...studio().circle_summary, revision: 9 };
  }} />`);
  await settle(140);
  const send = async () => {
    await fire(button('Have an invite code?'));
    await fire(all('dialog')[0].findAll((n) => n.tagName === 'input')[0], 'input', { value: 'circle1_fixture' });
    await fire(all('dialog')[0].findAll((n) => n.tagName === 'form')[0], 'submit');
  };
  await send();
  assert.match(all('dialog')[0].textContent, /Invite expired/);
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  assert.equal(all('dialog').length, 0);
  assert.match(all('div').find((d) => d.getAttribute('id') === 'circle-action-error').textContent, /Invite expired/);
  await fire(button('Dismiss'));
  fail = false;
  await send();
  assert.match(all('dialog')[0].textContent, /You stay in control — nothing is shared until you turn it on/);
  await fire(button('Join circle'));
  await settle(20);
  assert.equal(actions.at(-1).op, 'join');
  assert.equal(all('dialog').length, 0, container.textContent);
});

test('adding a login folder is a pop-up that stays open until the folder is accepted', async (t) => {
  const { mount, all, button, fire } = interactive(t);
  const sent = [];
  let answer = null;
  mount(html`<${CircleSharing} view=${studio().circle_summary} v=${{ skill: '/tmp/SKILL.md' }} busy=${false} run=${async () => true}
    act=${async (...a) => { sent.push(a); return answer; }} />`);
  assert.ok(!button('Add folder'));
  await fire(button('Add a folder…'));
  assert.ok(button('Copy prompt'));
  await fire(all('input').find((i) => i.getAttribute('type') === 'text'), 'input', { value: '/work/.codex' });
  await fire(all('form').find((f) => f.getAttribute('id') === 'circle-add-folder'), 'submit');
  assert.deepEqual(sent, [['add_login', { provider: 'codex', path: '/work/.codex' }]]);
  assert.equal(all('dialog').length, 1, 'a refused folder keeps the pop-up and the path');
  answer = { ok: true };
  await fire(all('form').find((f) => f.getAttribute('id') === 'circle-add-folder'), 'submit');
  assert.equal(all('dialog').length, 0);
});

test('a policy draft survives Escape and a look elsewhere; Cancel drops it', async (t) => {
  const { mount, all, button, fire } = interactive(t);
  mount(html`<${CircleView} v=${studio({ policy: { epoch: 1, seq: 1, welcome: 'Hello' } })} circleId="c1" />`);
  await settle(140);
  const note = () => all('textarea')[0];
  const edit = async () => { await fire(button('Manage')); await fire(button('Edit policy')); };
  await edit();
  assert.equal(note().getAttribute('value'), 'Hello');
  await fire(note(), 'input', { value: 'Draft' });
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  assert.equal(all('dialog').length, 0);
  await edit();
  assert.equal(note().getAttribute('value'), 'Draft');
  await fire(button('Cancel'));
  await edit();
  assert.equal(note().getAttribute('value'), 'Hello');
});

// The dialog, focus and selector parts of a DOM that useModal needs, on top of the shim.
function withDialogs(container) {
  const doc = globalThis.document;
  const part = (el, sel) => {
    const [, tag, rest] = sel.match(/^([a-z]*)(.*)$/);
    if (tag && el.tagName !== tag) return false;
    return [...rest.matchAll(/\.([\w-]+)|\[([\w-]+)(?:="([^"]*)")?\]|(:not\(:disabled\))|(:disabled)/g)].every(([, cls, attr, val, on, off]) =>
      cls ? el.className.split(' ').includes(cls) : attr ? (val === undefined ? el.getAttribute(attr) != null : el.getAttribute(attr) === val)
        : on ? el.getAttribute('disabled') == null : off ? el.getAttribute('disabled') != null : true);
  };
  const matches = (el, sel) => sel.split(',').some((one) => {
    const parts = one.trim().split(/\s+(?![^[]*\])/);
    if (!part(el, parts.pop())) return false;
    for (let up = el.parentNode; parts.length && up; up = up.parentNode) if (part(up, parts.at(-1))) parts.pop();
    return !parts.length;
  });
  const orig = doc.createElement;
  const keys = [];
  doc.createElement = (tag) => {
    const el = orig(tag);
    const inside = (root) => { for (let n = el; n; n = n.parentNode) if (n === root) return true; return false; };
    Object.defineProperties(el, {
      isConnected: { get: () => inside(container) },
      disabled: { get: () => el.getAttribute('disabled') != null },
      tabIndex: { get: () => Number(el.getAttribute('tabIndex') ?? (['button', 'input', 'select', 'textarea', 'summary'].includes(tag) ? 0 : -1)) },
    });
    Object.assign(el, {
      inside, focus() { if (!el.disabled) doc.activeElement = el; }, matches: (sel) => matches(el, sel),
      contains: (other) => !!other?.inside?.(el), getClientRects: () => (el.isConnected ? [{}] : []),
      querySelectorAll: (sel) => el.findAll((n) => n !== el && matches(n, sel)), querySelector: (sel) => el.querySelectorAll(sel)[0] || null,
    });
    if (tag === 'dialog') Object.assign(el, { open: false, showModal() { el.open = true; }, close() { el.open = false; } });
    return el;
  };
  doc.addEventListener = (type, fn) => { if (type === 'keydown') keys.push(fn); };
  doc.removeEventListener = (type, fn) => { const i = keys.indexOf(fn); if (type === 'keydown' && i >= 0) keys.splice(i, 1); };
  doc.querySelector = (sel) => container.findAll((n) => matches(n, sel))[0] || null;
  return async (key, shiftKey = false) => {
    for (const fn of [...keys]) fn({ key, shiftKey, target: doc.activeElement, preventDefault() {} });
    await settle();
  };
}

test('stacked pop-ups: Escape closes only the top one, Tab stays inside, focus returns to each opener', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const press = withDialogs(container);
  const doc = globalThis.document;
  mount(html`<${CircleView} v=${studio()} circleId="c1" />`);
  await settle(140);
  const open = async (label) => { button(label).focus(); await fire(button(label)); await settle(140); };
  const focus = () => doc.activeElement?.textContent.trim();

  await open('Manage');
  assert.equal(focus(), 'Manage circle', 'reading starts at the title');
  await open('Leave circle');
  assert.equal(all('dialog').length, 2);
  assert.equal(doc.activeElement.getAttribute('id'), 'cancel-leave-circle');
  const top = all('dialog').find((d) => d.getAttribute('role') === 'alertdialog');
  for (const back of [false, false, false, true, true]) {
    await press('Tab', back);
    assert.ok(top.contains(doc.activeElement), 'Tab stays in the top dialog');
  }
  await press('Escape');
  assert.equal(all('dialog').length, 1);
  assert.equal(focus(), 'Leave circle');
  await press('Escape');
  assert.equal(all('dialog').length, 0);
  assert.equal(focus(), 'Manage');

  // One pop-up replacing another still returns to the button on the page.
  await open('Manage');
  await open('Edit policy');
  assert.equal(all('dialog').length, 1);
  assert.equal(focus(), 'Edit welcome & recommendations');
  await press('Escape');
  assert.equal(focus(), 'Manage');

  await open('Settings');
  assert.equal(focus(), 'Member settings');
  await press('Escape');
  assert.equal(focus(), 'Settings');
  await open('Have an invite code?');
  assert.equal(doc.activeElement.tagName, 'input', 'a one-field pop-up starts in its field');
  await press('Escape');
  assert.equal(focus(), 'Have an invite code?');
});

test('Pass 2 review fixes: remote revoke closes dialogs, drafts survive tab switches, busy locks onboarding & fields, tabpanel ARIA & bdi', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);

  // 1. Remote revocation closes Member settings and Transfer admin immediately, while keeping Revoke.
  const showFriend = (peer, canManageAdmins = true) => mount(html`<${CircleFriend}
    peer=${peer} revision=${7} canManageAdmins=${canManageAdmins} run=${async () => true} />`);
  showFriend(alice, true);
  await settle(140);
  await fire(button('Settings'));
  await fire(button('Transfer admin…'));
  assert.equal(all('dialog').length, 2);
  showFriend(alice, false);
  await settle(140);
  assert.equal(all('dialog').length, 1, 'lapsed admin authority closes Transfer confirmation');
  showFriend({ ...alice, revoked_by_remote: true }, true);
  await settle(140);
  assert.equal(all('dialog').length, 0, 'remote revocation closes Member settings');
  assert.ok(!button('Settings'), 'removed peer hides Settings');
  assert.ok(button('Revoke'), 'local Revoke remains available');

  // 2. Dirty policy and member drafts survive workspace tab navigation and show Draft saved in Manage.
  const v = studio({ policy: { epoch: 1, seq: 1, welcome: 'Initial' } });
  mount(html`<${Workspace} v=${v} callApi=${async () => v.circle_summary} />`);
  await settle(160);
  if (button('Skip guide')) await fire(button('Skip guide'));
  await fire(button('Manage'));
  await fire(button('Edit policy'));
  await fire(all('textarea')[0], 'input', { value: 'Unsaved policy note' });
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  const memberBtn = () => all('button').find((b) => b.getAttribute('aria-label') === 'Member settings for Alice');
  await fire(memberBtn());
  await fire(all('input').find((i) => i.getAttribute('type') === 'text'), 'input', { value: 'Alice Renamed' });
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close'));
  // Navigate to Settings tab and back to Circle tab.
  await fire(all('button').find((b) => b.getAttribute('id') === 'tab-settings'));
  await fire(all('button').find((b) => b.getAttribute('id') === 'tab-circle'));
  await settle(140);
  assert.match(container.textContent, /unsaved settings for this friend/i);
  await fire(button('Manage'));
  assert.match(container.textContent, /Draft saved/);
  await fire(button('Edit policy'));
  assert.equal(all('textarea')[0].getAttribute('value'), 'Unsaved policy note');
  await fire(button('Cancel'));
  await fire(memberBtn());
  assert.equal(all('input').find((i) => i.getAttribute('type') === 'text').getAttribute('value'), 'Alice Renamed');

  // 3. Busy onboarding blocks every exit control including Skip, Close, Other apps, and Finish.
  let closed = 0;
  let openedApps = 0;
  mount(html`<${CircleOnboardingModal} open busy=${true} initialStep=${0} view=${v.circle_summary}
    onClose=${() => { closed += 1; }} onOpenApps=${() => { openedApps += 1; }} />`);
  await settle(140);
  await fire(button('Skip guide'));
  await fire(all('button').find((b) => b.getAttribute('aria-label') === 'Close onboarding guide'));
  mount(html`<${CircleOnboardingModal} open busy=${true} initialStep=${3} view=${v.circle_summary}
    onClose=${() => { closed += 1; }} onOpenApps=${() => { openedApps += 1; }} />`);
  await settle(140);
  await fire(button('Open Other apps'));
  await fire(button('Finish & Open Circle'));
  assert.equal(closed, 0, 'busy onboarding must ignore dismiss/finish clicks');
  assert.equal(openedApps, 0, 'busy onboarding must ignore Open Other apps');

  // 4. Async save locks Member settings fields so mid-flight edits cannot vanish.
  let finishSave;
  const sent = [];
  const cs = studio();
  mount(html`<${CircleView} v=${cs} circleId="c1"
    callApi=${async (_, { action }) => { sent.push(action); return new Promise((resolve) => { finishSave = () => resolve(cs.circle_summary); }); }} />`);
  await settle(140);
  await fire(button('Settings'));
  const nameInput = () => all('input').find((i) => i.getAttribute('type') === 'text');
  await fire(nameInput(), 'input', { value: 'Submitted Name' });
  const saving = fire(button('Save member settings'));
  await settle(20);
  assert.notEqual(nameInput().getAttribute('disabled'), null, 'fields lock while save is in flight');
  await fire(nameInput(), 'input', { value: 'Dropped Edit' });
  finishSave();
  await saving;
  await settle(40);
  assert.equal(sent[0].label, 'Submitted Name');
  assert.equal(all('dialog').length, 0);

  // 5. Single-section view omits tabpanel semantics; multi-section Activity panel is keyboard-focusable; pending notice wraps name in <bdi>.
  mount(null);
  const stoppedOnly = rootView({ ...circle, circle_id: 'c-stopped', running: false, limits: null });
  mount(html`<${CircleView} v=${stoppedOnly} circleId="c-stopped" callApi=${async () => stoppedOnly.circle_summary} />`);
  await settle(140);
  assert.equal(container.findAll((n) => n.getAttribute('role') === 'tabpanel').length, 0);

  const pendingBob = { ...alice, id: 'b'.repeat(64), approved: false, label: 'BobRTL', phrase: 'one two three four' };
  mount(html`<${CircleView} v=${studio({ peers: [pendingBob] })} circleId="c1" />`);
  await settle(140);
  const activityPanel = container.findAll((n) => n.getAttribute('id') === 'circle-panel-activity')[0];
  assert.equal(activityPanel?.getAttribute('tabIndex'), '0');
  await fire(all('button').find((b) => b.getAttribute('id') === 'circle-tab-activity'));
  const notice = container.findAll((n) => n.getAttribute('id') === 'circle-verify-notice')[0];
  assert.ok(notice?.findAll((n) => n.tagName === 'bdi' && n.textContent === 'BobRTL').length === 1);
});

// --- Names in a circle --------------------------------------------------------------------

const byId = (container, id) => container.findAll((n) => n.getAttribute('id') === id)[0];
const enabled = (el) => el.getAttribute('disabled') == null;
const withStorage = (t) => {
  const old = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  const kept = new Map();
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v) } });
  t.after(() => { if (old) Object.defineProperty(globalThis, 'localStorage', old); else delete globalThis.localStorage; });
  return kept;
};
// A saved circle whose friends are paired and that is days old: past the onboarding guide.
const settled = (id, extra = {}) => ({ ...circle, circle_id: id, id: `${id}-key`, created_at: 1, ...extra });

test('peerJoinedAs names the first name only when it differs from every name shown', () => {
  const id = 'c'.repeat(64);
  assert.equal(peerJoinedAs({ id, remote_name: 'Bob', joined_name: 'Bob' }), '', 'never renamed');
  assert.equal(peerJoinedAs({ id, remote_name: 'Bobby', joined_name: 'Bob' }), 'Bob', 'renamed');
  assert.equal(peerJoinedAs({ id, label: 'Work Bob', remote_name: 'Bobby', joined_name: 'Bob' }), 'Bob', 'renamed under a nickname');
  assert.equal(peerJoinedAs({ id, label: 'Work Bob', remote_name: 'Bob', joined_name: 'Bob' }), '', 'a nickname is not a rename');
  assert.equal(peerJoinedAs({ id, label: 'Bob', remote_name: 'Bobby', joined_name: 'Bob' }), '', 'the nickname already says it');
  assert.equal(peerJoinedAs({ id, remote_name: 'Bobby', joined_name: '\u202EB\u0007ob\u202C ' }), 'Bob', 'control and direction characters go');
  assert.equal(peerJoinedAs({ id, remote_name: 'Bob', joined_name: '\u2067Bob\u2069' }), '', 'and are not a difference');
  for (const peer of [null, undefined, {}, { id }, { id, remote_name: 'Bob' }, { id, joined_name: null }, { id, joined_name: ' \u200f ' }]) {
    assert.equal(peerJoinedAs(peer), '');
  }
});

test('creating and joining carry the name, filled in from the last one used', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const actions = [];
  const callApi = async (_, { action }) => {
    if (action.op === 'invite_preview') return {
      name: 'Studio',
      inviter: { id: alice.id, role: 'admin' },
      admin: { id: alice.id, label: 'Alice', verified: 'anchored' },
    };
    actions.push(action);
    throw Error('stop here');
  };
  const show = (v) => mount(html`<${CircleView} isNew v=${v} callApi=${callApi} />`);
  const code = () => all('input').find((i) => i.getAttribute('placeholder') === 'circle1_…');
  show({ my_name: 'Ada' });
  await settle(140);
  const mine = () => byId(container, 'create-my-name');
  assert.equal(mine().getAttribute('value'), 'Ada');
  assert.equal(mine().getAttribute('maxLength'), '40');
  assert.match(container.textContent, /Circle name.*Your name.*Shown on invite previews and once friends approve/);
  await fire(all('input')[0], 'input', { value: 'Studio' });
  await fire(all('form')[0], 'submit');
  await fire(mine(), 'input', { value: '  Ada L \u202E' });
  await fire(all('form')[0], 'submit');
  await fire(mine(), 'input', { value: '   ' });
  await fire(all('form')[0], 'submit');
  assert.deepEqual(actions.splice(0), [
    { op: 'create', name: 'Studio', my_name: 'Ada', new: true },
    { op: 'create', name: 'Studio', my_name: 'Ada L', new: true },
    { op: 'create', name: 'Studio', new: true },
  ]);

  await fire(mine(), 'input', { value: 'Bob' });
  await fire(code(), 'input', { value: 'circle1_fixture' });
  await fire(all('form')[1], 'submit');
  const joining = () => byId(container, 'join-my-name');
  assert.equal(joining().getAttribute('value'), 'Bob', 'a name already typed comes along');
  assert.match(container.textContent, /Invited by\s*Alice/, 'the name is on the admin entry only');
  assert.match(container.textContent, /Shown automatically once you both approve/);
  await fire(joining(), 'input', { value: 'Bobby' });
  await fire(button('Join circle'));
  assert.equal(actions[0].my_name, 'Bobby');

  // Pairing inside a saved circle never asks again or changes the name.
  let sent;
  mount(html`<${InvitePreviewCard} existing myName="Ada" preview=${{ already_joined: true }} onConfirm=${(o) => { sent = o; }} />`);
  assert.ok(!joining());
  await fire(button('Join circle'));
  assert.ok(!('my_name' in sent));
});

test('the first guide card edits the name: Save keeps it there, Next saves on the way', async (t) => {
  const { mount, button, fire, container } = interactive(t);
  const actions = [];
  let answer = () => true;
  let closed = 0;
  const show = (my_name, v = {}, extra = {}) => mount(html`<div><${ToastStack} /><${CircleOnboardingModal} open view=${{ ...circle, my_name, ...extra }} v=${v}
    run=${async (action) => { actions.push(action); return answer(action); }} onClose=${() => { closed += 1; }} /></div>`);
  const field = () => byId(container, 'onboard-my-name');
  const form = () => container.findAll((n) => n.className === 'onboard-name')[0];
  show('Ada', { my_name: 'Other' }, { role: 'admin' });
  await settle(140);
  assert.match(container.textContent, /founder name also appears on invites/);
  assert.equal(field().getAttribute('value'), 'Ada', 'this circle wins over the remembered name');
  assert.ok(!enabled(button('Save')), 'nothing changed');
  await fire(field(), 'input', { value: '  ' });
  assert.ok(!enabled(button('Save')), 'a blank name is not a name');
  await fire(field(), 'input', { value: 'Ada   L' });
  answer = () => ({ my_name: 'Ada L' });
  await fire(form(), 'submit');
  assert.deepEqual(actions.splice(0), [{ op: 'my_name', my_name: 'Ada   L' }]);
  assert.match(container.textContent, /Friends will see you as Ada L/, 'toast uses server-normalized name');
  answer = () => true;
  show('Ada L');
  await settle(20);
  assert.match(container.textContent, /Welcome to Studio/);
  assert.ok(!enabled(button('Save')));
  await fire(button('Next: Use the Pool →'));
  assert.deepEqual(actions, [], 'an unchanged name is not sent again');
  assert.match(container.textContent, /automatic failover/);
  await fire(button('← Back'));

  // A refused name keeps the card; while it is being saved nothing closes the guide.
  await fire(field(), 'input', { value: 'Bad' });
  answer = () => false;
  await fire(button('Next: Use the Pool →'));
  assert.match(container.textContent, /Welcome to Studio/);
  assert.equal(field().value, 'Bad');
  let finish;
  answer = () => new Promise((resolve) => { finish = resolve; });
  await fire(button('Next: Use the Pool →'));
  assert.ok(!enabled(button('Skip guide')) && !enabled(field()));
  await fire(button('Skip guide'));
  await fire(container.findAll((n) => n.getAttribute('aria-label') === 'Close onboarding guide')[0]);
  assert.equal(closed, 0);
  finish(true);
  await settle(20);
  assert.match(container.textContent, /automatic failover/);
  assert.deepEqual(actions.map((a) => a.my_name), ['Bad', 'Bad']);

  // An intentionally unnamed circle stays blank in the guide (remembered name is placeholder only)
  // and navigating via Next or step tabs NEVER silently saves another circle's name.
  mount(null);
  actions.length = 0;
  answer = () => true;
  show('', { my_name: 'Ada' });
  await settle(140);
  assert.equal(field().getAttribute('value'), '', 'unnamed circle stays blank');
  assert.equal(field().getAttribute('placeholder'), 'Ada', 'remembered name is a hint only');
  assert.ok(!enabled(button('Save')));
  await fire(button('Next: Use the Pool →'));
  assert.deepEqual(actions, [], 'Next must not silently autosave remembered v.my_name');
  assert.match(container.textContent, /automatic failover/);
  await fire(button('← Back'));
  await fire(container.findAll((n) => n.getAttribute('role') === 'tab')[2]);
  assert.deepEqual(actions, [], 'tab jump must not silently autosave remembered v.my_name');
  await fire(container.findAll((n) => n.getAttribute('role') === 'tab')[0]);
  // Explicitly typing a name DOES autosave on Next.
  await fire(field(), 'input', { value: 'Ada' });
  await fire(button('Next: Use the Pool →'));
  assert.deepEqual(actions, [{ op: 'my_name', my_name: 'Ada' }]);
});

test('a saved circle without a name asks for one once, and never on top of the guide', async (t) => {
  const kept = withStorage(t);
  const { mount, all, button, fire, container } = interactive(t);
  const actions = [];
  const open = async (cs, v = {}) => {
    mount(null);
    mount(html`<${CircleView} v=${{ ...rootView(cs), ...v }} circleId=${cs.circle_id}
      callApi=${async (_, { action }) => { actions.push(action); return { ...cs, my_name: action.my_name, joined_name: action.my_name }; }} />`);
    await settle(140);
  };
  const sheet = () => byId(container, 'circle-name-sheet');

  await open(settled('n-none'));
  assert.equal(all('dialog').length, 0, 'a view that says nothing about names is left alone');
  await open(settled('n-null', { my_name: null }));
  assert.equal(all('dialog').length, 0);
  await open(settled('n-named', { my_name: 'Ada' }));
  assert.equal(all('dialog').length, 0);

  // New circles get the guide, whose first card has the field. Closing it does not chain another pop-up.
  await open(settled('n-new', { my_name: '', peers: [] }));
  assert.equal(all('dialog').length, 1);
  assert.ok(!sheet() && byId(container, 'onboard-my-name'));
  await fire(button('Skip guide'));
  await settle(40);
  assert.equal(all('dialog').length, 0);

  await open(settled('n-old', { my_name: '' }), { my_name: 'Ada' });
  assert.equal(all('dialog').length, 1);
  assert.match(sheet().textContent, /What should friends call you\?.*Shown automatically once you and a friend both approve\./);
  assert.equal(byId(container, 'circle-my-name').getAttribute('value'), 'Ada');
  assert.ok(byId(container, 'circle-my-name').getAttribute('data-autofocus') != null);
  await fire(button('Not now'));
  assert.equal(all('dialog').length, 0);
  assert.ok([...kept.keys()].some((k) => k.includes('circle-name') && k.includes('n-old')));
  await open(settled('n-old', { my_name: '' }));
  assert.equal(all('dialog').length, 0, 'Not now is remembered');

  await open(settled('n-save', { my_name: '' }));
  assert.ok(!enabled(button('Save name')), 'empty');
  await fire(byId(container, 'circle-my-name'), 'input', { value: ' Carol ' });
  await fire(sheet(), 'submit');
  await settle(20);
  assert.deepEqual(actions, [{ op: 'my_name', my_name: 'Carol', circle_id: 'n-save' }]);
  assert.equal(all('dialog').length, 0);
});

test('Manage edits the name, locks it while saving and keeps the first one in sight', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const sent = [];
  let finish;
  const view = (extra) => studio({ my_name: 'Bob', joined_name: 'Bob', ...extra });
  const show = (extra) => mount(html`<div><${ToastStack} /><${CircleView} v=${view(extra)} circleId="c1" callApi=${(_, { action }) => {
    sent.push(action);
    return new Promise((resolve, reject) => { finish = { ok: (r) => resolve(r), no: () => reject(Error('Enter a short name')) }; });
  }} /></div>`);
  const row = () => byId(container, 'circle-manage-sheet').findAll((n) => n.tagName === 'li')[0];
  const field = () => byId(container, 'circle-my-name');
  show();
  await settle(140);
  await fire(button('Manage'));
  assert.equal(row().textContent.trim(), 'Your nameBobEdit name');
  await fire(button('Edit name'));
  assert.equal(all('dialog').length, 1, 'it replaces the circle settings');
  assert.match(all('dialog')[0].textContent, /Edit your name.*Updates automatically for friends you’ve both approved\./);
  assert.doesNotMatch(all('dialog')[0].textContent, /joined as/, 'no joined-as prediction while draft matches original');
  assert.equal(field().getAttribute('value'), 'Bob');
  assert.ok(!enabled(button('Save name')));
  await fire(field(), 'input', { value: 'Bobby' });
  assert.match(all('dialog')[0].textContent, /Friends without a local nickname for you may also see that you joined as “Bob”\./);
  await fire(byId(container, 'circle-name-sheet'), 'submit');
  assert.ok(!enabled(field()) && !enabled(button('Cancel')), 'locked while saving');
  finish.no();
  await settle(20);
  assert.match(byId(container, 'circle-name-sheet').textContent, /Enter a short name/);
  assert.equal(field().value, 'Bobby', 'a refused name can be corrected');
  await fire(byId(container, 'circle-name-sheet'), 'submit');
  finish.ok(view({ my_name: 'Bobby Norm' }).circle_summary);
  await settle(20);
  assert.equal(sent.at(-1).op, 'my_name');
  assert.equal(sent.at(-1).my_name, 'Bobby');
  assert.equal(all('dialog').length, 0);
  assert.match(container.textContent, /Friends will see you as Bobby Norm/, 'toast uses server-normalized name');
  await fire(button('Manage'));
  assert.match(row().textContent, /Your nameBobby Norm · joined as “Bob”Edit name/);
  assert.ok(row().findAll((n) => n.tagName === 'bdi' && n.textContent === 'Bob').length);
  // Reverting back to original name explains that the joined-as note will clear.
  await fire(button('Edit name'));
  await fire(field(), 'input', { value: 'Bob' });
  assert.match(all('dialog')[0].textContent, /Matches your original name “Bob” — the joined-as note will clear\./);
  await fire(button('Cancel'));
  mount(null);
  show({ my_name: '', joined_name: '' });
  await settle(140);
  if (button('Not now')) await fire(button('Not now'));
  await fire(button('Manage'));
  assert.match(row().textContent, /Your nameNot setSet name/);
});

test('friends show the name they chose without a nickname, and what they joined as after a rename', async (t) => {
  const { mount, all, button, fire, container } = interactive(t);
  const sent = [];
  const id = 'b'.repeat(64);
  const show = (peer) => mount(html`<div><${ToastStack} /><${CircleFriend} revision=${7}
    peer=${{ id, label: '', phrase: 'one two three four', approved: true, ...peer }} run=${async (a) => { sent.push(a); return true; }} /></div>`);
  show({ approved: false });
  await settle(140);
  const nickname = all('details').find((d) => d.className === 'login-options');
  assert.equal(nickname.getAttribute('open'), null, 'folded away');
  assert.match(nickname.textContent, /Optional local nicknameTheir chosen name appears automatically once both sides approve\./);
  await fire(all('input').find((i) => i.parentNode.textContent.includes('All four words')), 'change', { checked: true });
  await fire(button('Approve friend'));
  assert.equal(sent[0].label, '', 'approving needs no name');
  assert.match(container.textContent, /Friend approved/);

  show({ remote_name: 'Bobby', joined_name: '\u202EBob' });
  await settle(140);
  const caption = () => all('span').filter((n) => n.className === 'joined-as');
  assert.equal(caption().length, 1);
  assert.equal(caption()[0].textContent, 'joined as “Bob”');
  assert.equal(caption()[0].findAll((n) => n.tagName === 'bdi')[0].textContent, 'Bob');
  await fire(button('Settings'));
  assert.equal(caption().length, 2, 'the row and Member settings');
  assert.match(all('dialog')[0].textContent, /Only you see this\. Leave it empty to show the name they chose, “Bobby”\./);
  show({ remote_name: 'Bob', joined_name: 'Bob' });
  await settle(140);
  assert.equal(caption().length, 0);
});
