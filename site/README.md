# Agent Relay site

Run everything in this directory with Node 22.22+ and npm. The landing page has no browser runtime dependencies or bundling step. Inter and JetBrains Mono are self-hosted Latin variable fonts from Fontsource, with their OFL licenses in `public/fonts/`.

```sh
npm ci
npm run typecheck
npm test
npx wrangler deploy --dry-run
npm run dev
```

The dry run does not deploy. Local development uses local R2. The tests use a separate, ephemeral Miniflare bucket. The production configuration routes only `agent-relay.debopamchowdhury.com` and expects a private bucket named `agent-relay-releases`. Keep unrelated material out of the public prefixes.

## Publish assets

Use these object keys, without a leading slash.

- `media/agent-relay-demo.mp4` for the product video. Use a browser-compatible MP4 with its metadata at the start. Upload the original bytes without HTTP content encoding so byte ranges match.
- `shots/desktop.png`, `shots/circles.png`, `shots/dashboard.png`, `shots/owner.png` for sanitized screenshots. Files in `public/shots/` take precedence over R2. The dashboard image doubles as the poster. Without media, the tour shows workflow instructions.
- `downloads/<file>` for public release artifacts and `downloads/manifest.json` for their metadata. Upload the manifest last. The Worker streams files, accepts single byte ranges, and revalidates the manifest. For versioned releases, leave old objects available through the cache window.

The site reads the `version` and `downloads` fields from the format produced by [app/release.sh](../app/release.sh). Each download has `os`, `arch`, `kind`, `file` (a basename containing letters, digits, underscores, dots, plus or hyphen), `size` (integer bytes) and `sha256` (64 hex digits). Versioned filenames work directly. Add the macOS updater archive and the Windows CLI as separate entries if published. The site never uses the gateway updater signature as a checksum.

For stable names, stage the actual binaries under the filenames below and generate metadata locally. The helper skips missing artifacts and rejects empty files. It never uploads anything.

```sh
node manifest.mjs /path/to/staging "$VERSION" > /path/to/staging/manifest.json
```

| OS | Architecture | Kinds in order | Stable filenames |
| --- | --- | --- | --- |
| macos | universal | dmg, app | `agent-relay_universal.dmg`, `agent-relay_universal.app.tar.gz` |
| windows | x86_64 | nsis, cli | `agent-relay_x64-setup.exe`, `relay.exe` |
| linux | x86_64 | deb, appimage, cli | `agent-relay_amd64.deb`, `agent-relay_x86_64.AppImage`, `relay_linux_x86_64` |
| linux | aarch64 | deb, appimage, cli | `agent-relay_arm64.deb`, `agent-relay_aarch64.AppImage`, `relay_linux_aarch64` |

If the manifest is unavailable, the site uses those stable names and omits sizes and hashes. With a partial manifest, missing builds are marked unpublished. Check the source revision and platform of every artifact before publishing. Keep updater signing keys and private deployment files outside the bucket.

Before launch, confirm the linked hosting guide exists on the public default branch, check the setup prompt against the deployed Compose revision, and test installer hashes and video seeking on the real objects. The checkout's [Compose guide](../deploy/README.md) covers the full stack.
