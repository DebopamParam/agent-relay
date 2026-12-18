import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { currentPlatform, resolveFile, platforms } from '../public/downloads.js';

test('desktop OS and architecture, including reduced Linux user agents', async () => {
  for (const [userAgent, index] of [['Macintosh', 0], ['Windows NT 10.0; Win64; x64', 1],
    ['Linux x86_64', 2], ['Linux aarch64', 3], ['Android Linux', -1], ['Linux armv7l', -1], ['iPhone', -1]]) {
    assert.equal(await currentPlatform({ userAgent }), platforms[index]);
  }
  assert.equal(await currentPlatform({ userAgent: 'Macintosh', maxTouchPoints: 5 }), undefined);
  const userAgentData = { platform: 'Linux', getHighEntropyValues: async () => ({ architecture: 'arm', bitness: '64' }) };
  assert.equal(await currentPlatform({ userAgent: 'Linux x86_64', userAgentData }), platforms[3]);
});

test('match release.sh entries, limit downloads to local filenames and avoid invented metadata', () => {
  const linux = platforms[2];
  const resolve = manifest => resolveFile(linux, linux.files[0], manifest);
  const entry = { os: 'linux', arch: 'x86_64', kind: 'deb', file: 'package.deb', size: 42, sha256: 'a'.repeat(64) };
  assert.equal(resolve({ downloads: [entry] }).href, '/downloads/package.deb');
  for (const override of [{ file: '../x' }, { file: 'https://other.test' }, { size: -1 }, { sha256: 'invalid' }, { arch: 'aarch64' }]) {
    assert.equal(resolve({ downloads: [{ ...entry, ...override }] }).href, null);
  }
  assert.equal(resolve().href, '/downloads/agent-relay_amd64.deb');
  assert.equal(resolve().size, undefined);
  assert.equal(resolve().sha256, undefined);
});
