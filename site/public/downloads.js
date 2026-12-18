// The same os / arch / kind triples as app/release.sh, plus the macOS
// updater archive and standalone Windows CLI when the publisher supplies them.
export const platforms = [
  {
    os: 'macos', arch: 'universal', name: 'macOS', cpu: 'Apple Silicon & Intel',
    note: 'If Gatekeeper blocks the unnotarized app, verify the download, then use Privacy & Security → Open Anyway.',
    files: [
      ['dmg', 'Universal .dmg', 'agent-relay_universal.dmg'],
      ['app', 'Updater .app.tar.gz', 'agent-relay_universal.app.tar.gz'],
    ],
  },
  {
    os: 'windows', arch: 'x86_64', name: 'Windows', cpu: 'x64',
    note: 'The per-user NSIS installer needs no admin rights. SmartScreen may flag unsigned builds. Verify the file first.',
    files: [
      ['nsis', 'Installer .exe', 'agent-relay_x64-setup.exe'],
      ['cli', 'CLI relay.exe', 'relay.exe'],
    ],
  },
  ...['x86_64', 'aarch64'].map(arch => ({
    os: 'linux', arch, name: 'Linux', cpu: arch === 'aarch64' ? 'ARM64' : 'x86_64',
    note: 'Install the Debian package, run the AppImage, or use the standalone relay CLI on a headless machine.',
    files: [
      ['deb', 'Debian .deb', `agent-relay_${arch === 'aarch64' ? 'arm64' : 'amd64'}.deb`],
      ['appimage', 'Portable .AppImage', `agent-relay_${arch}.AppImage`],
      ['cli', 'CLI relay', `relay_linux_${arch}`],
    ],
  })),
];

export async function currentPlatform(nav) {
  const hints = nav.userAgentData;
  const ua = nav.userAgent;
  if (hints?.mobile || /Android|iPhone|iPad|iPod|CrOS/i.test(ua)) return;
  const os = hints?.platform || ua;
  if (/mac/i.test(os)) return nav.maxTouchPoints > 1 ? undefined : platforms[0];
  if (/windows/i.test(os)) return /Win32; x86|i686/i.test(ua) ? undefined : platforms[1];
  if (!/linux/i.test(os)) return;
  let arch = /arm64|aarch64|armv8/i.test(ua) ? 'aarch64' : /x86_64|amd64|x64/i.test(ua) ? 'x86_64' : '';
  try {
    const cpu = await hints?.getHighEntropyValues?.(['architecture', 'bitness']);
    if (cpu?.architecture) {
      if (cpu.bitness === '32') return;
      arch = { arm: 'aarch64', x86: 'x86_64' }[cpu.architecture];
    }
  } catch { /* Client hints may be disabled. Keep the user agent result. */ }
  return platforms.find(p => p.os === 'linux' && p.arch === arch);
}

export function resolveFile(platform, [kind, label, fallback], manifest) {
  const entry = manifest?.downloads?.find(d =>
    d?.os === platform.os && d.arch === platform.arch && d.kind === kind);
  if (entry && typeof entry.file === 'string' && /^[\w-][\w.+-]*$/.test(entry.file) &&
      Number.isSafeInteger(entry.size) && entry.size > 0 && typeof entry.sha256 === 'string' &&
      /^[a-f0-9]{64}$/i.test(entry.sha256)) {
    return { label, href: '/downloads/' + entry.file, size: entry.size, sha256: entry.sha256 };
  }
  // A published, partial manifest is authoritative. Missing builds aren't links.
  return { label, href: manifest ? null : '/downloads/' + fallback };
}
