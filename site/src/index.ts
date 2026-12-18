const types: Record<string, string> = {
  mp4: "video/mp4",
  png: "image/png",
  json: "application/json",
  dmg: "application/x-apple-diskimage",
  deb: "application/vnd.debian.binary-package",
  exe: "application/vnd.microsoft.portable-executable",
  gz: "application/gzip",
  appimage: "application/octet-stream",
};

// Resolve a single byte range before reading the object. Ignore unsupported
// units and multipart requests, and distinguish unsatisfiable ranges (416).
function byteRange(value: string, size: number) {
  const match = /^bytes=(\d*)-(\d*)$/i.exec(value.trim());
  if (!match || (!match[1] && !match[2])) return undefined;
  const [, first, last] = match;
  const offset = first ? Number(first) : Math.max(0, size - Number(last));
  const end = first && last ? Math.min(Number(last), size - 1) : size - 1;
  return offset > end ? null : { offset, length: end - offset + 1 };
}

function error(status: number, message: string, headers?: HeadersInit) {
  const response = new Response(message, { status, headers });
  response.headers.set("Cache-Control", "no-store");
  return response;
}

async function release(request: Request, bucket: R2Bucket, key: string) {
  // Only these three public prefixes are exposed. Never reflect arbitrary
  // filename characters in Content-Disposition.
  if (!/^(downloads|media|shots)\/(?:[\w-][\w.+-]*\/)*[\w-][\w.+-]*$/.test(key)) {
    return error(404, "File not found");
  }
  const file = key.slice(key.lastIndexOf("/") + 1);
  const ext = file.split(".").pop()!.toLowerCase();
  const inline = ["mp4", "json", "png"].includes(ext);
  const meta = await bucket.head(key);
  if (!meta) return error(404, "File not found");

  const headers = new Headers({
    "Accept-Ranges": "bytes",
    "ETag": meta.httpEtag,
    "Content-Type": Object.hasOwn(types, ext) ? types[ext] : "application/octet-stream",
    "Content-Disposition": `${inline ? "inline" : "attachment"}; filename="${file}"`,
    "Cache-Control": ext === "json" ? "no-cache" : "public, max-age=300, no-transform",
  });
  const tags = request.headers.get("If-None-Match")?.split(",") ?? [];
  if (tags.some(t => t.trim() === "*" || t.trim().replace(/^W\//, "") === meta.httpEtag)) {
    return new Response(null, { status: 304, headers });
  }

  const validator = request.headers.get("If-Range");
  const range = request.method === "GET" && (!validator || validator === meta.httpEtag)
    ? byteRange(request.headers.get("Range") ?? "", meta.size)
    : undefined;
  if (range === null) {
    headers.set("Content-Range", `bytes */${meta.size}`);
    headers.set("Content-Length", "0");
    headers.set("Cache-Control", "no-store");
    return new Response(null, { status: 416, headers });
  }
  headers.set("Content-Length", String(range?.length ?? meta.size));
  if (request.method === "HEAD") return new Response(null, { headers });

  // Guard against replacements between HEAD and GET, especially while seeking.
  const object = await bucket.get(key, { range, onlyIf: { etagMatches: meta.etag } });
  if (!object) return error(404, "File not found");
  if (!("body" in object)) return error(503, "File changed. Please retry.", { "Retry-After": "1" });
  if (range) {
    const { offset, length } = range;
    headers.set("Content-Range", `bytes ${offset}-${offset + length - 1}/${meta.size}`);
  }
  return new Response(object.body, { status: range ? 206 : 200, headers });
}

async function route(request: Request, env: Env) {
  if (!["GET", "HEAD"].includes(request.method)) {
    return error(405, "Method not allowed", { Allow: "GET, HEAD" });
  }
  const path = new URL(request.url).pathname;
  if (path.startsWith("/downloads/") || path.startsWith("/media/")) {
    return release(request, env.RELEASES, path.slice(1));
  }
  const asset = await env.ASSETS.fetch(request);
  if (asset.status === 404 && /^\/shots\/[\w-]+\.png$/.test(path)) {
    return release(request, env.RELEASES, path.slice(1));
  }
  return asset;
}

export default {
  async fetch(request, env) {
    let response: Response;
    try {
      response = await route(request, env);
    } catch {
      console.error("Asset or release storage unavailable");
      response = error(503, "Temporarily unavailable", { "Retry-After": "30" });
    }
    const result = new Response(response.body, response);
    result.headers.set("X-Content-Type-Options", "nosniff");
    result.headers.set("Referrer-Policy", "no-referrer");
    result.headers.set("X-Frame-Options", "DENY");
    result.headers.set("Content-Security-Policy",
      "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'");
    return result;
  },
} satisfies ExportedHandler<Env>;
