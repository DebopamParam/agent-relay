import { strict as assert } from 'node:assert';
import { readFile } from 'node:fs/promises';
import { after, before, test } from 'node:test';
import { Miniflare, convertV4MiniflareOptions } from 'miniflare';

const source = await readFile(new URL('../.wrangler/test/index.js', import.meta.url), 'utf8');
const worker = new Miniflare(convertV4MiniflareOptions({
  modules: true, script: source,
  compatibilityDate: '2026-12-18',
  r2Buckets: ['RELEASES'],
  serviceBindings: {
    ASSETS: request => new Response('static', { status: new URL(request.url).pathname === '/' ? 200 : 404 }),
  },
}));
const get = (path, headers, method = 'GET') =>
  worker.dispatchFetch('https://site.test' + path, { headers, method });
const video = '/media/agent-relay-demo.mp4';

before(async () => {
  const bucket = await worker.getR2Bucket('RELEASES');
  for (const key of [video.slice(1), 'downloads/relay.exe', 'downloads/manifest.json', 'shots/owner.png', 'private/ignored']) {
    await bucket.put(key, '0123456789');
  }
});
after(() => worker.dispose());

test('security headers on assets, errors, R2, and method refusals', async () => {
  for (const [path, status, method] of [['/', 200], ['/private/ignored', 404], ['/downloads/missing', 404],
    ['/shots/owner.png', 200], [video, 200], [video, 405, 'POST']]) {
    const response = await get(path, {}, method);
    assert.equal(response.status, status);
    assert.equal(response.headers.get('x-content-type-options'), 'nosniff');
    assert.equal(response.headers.get('x-frame-options'), 'DENY');
    assert.equal(response.headers.get('referrer-policy'), 'no-referrer');
    await response.text();
  }
});

test('stream partial content for explicit, suffix, open-ended and clipped ranges', async () => {
  for (const [range, bytes, expected] of [['0-0', '0', '0-0'], ['4-', '456789', '4-9'],
    ['-2', '89', '8-9'], ['2-4', '234', '2-4'], ['8-31', '89', '8-9'], ['-99', '0123456789', '0-9']]) {
    const response = await get(video, { Range: 'bytes=' + range });
    assert.equal(response.status, 206);
    assert.equal(response.headers.get('content-range'), 'bytes ' + expected + '/10');
    assert.equal(response.headers.get('content-length'), String(bytes.length));
    assert.equal(response.headers.get('content-type'), 'video/mp4');
    assert.match(response.headers.get('content-disposition'), /^inline/);
    assert.equal(await response.text(), bytes);
  }
});

test('416 with total size, and full responses to unsupported ranges or stale If-Range', async () => {
  for (const range of ['10-', '5-3', '-0']) {
    const response = await get(video, { Range: 'bytes=' + range });
    assert.equal(response.status, 416);
    assert.equal(response.headers.get('content-range'), 'bytes */10');
  }
  for (const headers of [{ Range: 'bytes=0-1,4-5' }, { Range: 'bytes=0-2', 'If-Range': '"old"' }]) {
    const response = await get(video, headers);
    assert.equal(response.status, 200);
    assert.equal(await response.text(), '0123456789');
  }
});

test('installer HEAD, conditional GET and manifest revalidation', async () => {
  const path = '/downloads/relay.exe';
  const head = await get(path, {}, 'HEAD');
  assert.equal(head.headers.get('content-length'), '10');
  assert.equal(head.headers.get('accept-ranges'), 'bytes');
  assert.equal(head.headers.get('content-disposition'), 'attachment; filename="relay.exe"');
  assert.equal(await head.text(), '');
  const tag = head.headers.get('etag');
  assert.match(tag, /^".+"$/);
  assert.equal((await get(path, { 'If-None-Match': 'W/' + tag })).status, 304);
  const manifest = await get('/downloads/manifest.json');
  assert.equal(manifest.headers.get('cache-control'), 'no-cache');
  assert.equal(manifest.headers.get('content-type'), 'application/json');
  assert.match(manifest.headers.get('content-disposition'), /^inline/);
  await manifest.text();
});
