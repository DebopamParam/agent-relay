// Optional helper for publishers using the site's stable fallback filenames.
// Read only the ten public artifacts, never arbitrary files in the staging dir.
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { join } from 'node:path';
import { platforms } from './public/downloads.js';

const [, , directory, version] = process.argv;
if (!directory || !version) throw new Error('Usage: node manifest.mjs <directory> <version>');
const downloads = [];
for (const { os, arch, files } of platforms) {
  for (const [kind, , file] of files) {
    const hash = createHash('sha256');
    let size = 0;
    try {
      for await (const chunk of createReadStream(join(directory, file))) {
        hash.update(chunk);
        size += chunk.length;
      }
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
      console.error('Skipping absent artifact:', file);
      continue;
    }
    if (!size) throw new Error('Empty file: ' + file);
    downloads.push({ os, arch, kind, file, size, sha256: hash.digest('hex') });
  }
}
if (!downloads.length) throw new Error('No artifacts found');
console.log(JSON.stringify({ version, downloads }, null, 2));
