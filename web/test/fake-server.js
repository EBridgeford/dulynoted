/**
 * Serves web/ on 127.0.0.1 with the contract's headers and an in-memory /api, for looking at the
 * page by hand. Not part of the gate.
 *
 *   bun web/test/fake-server.js [port]
 *
 * Prints the pairing URL (with the fixed code in the fragment) and the code itself.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { createServer } from "./server-model.js";

const WEB = new URL("..", import.meta.url).pathname;
const PORT = Number(process.argv[2] ?? 8788);
const PAIRING_CODE = "AAAAA-BBBBB";
const DEVICE = "phone";

const CSP =
  "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".webmanifest": "application/manifest+json",
};

const STATIC = new Map([
  ["/", "index.html"],
  ["/index.html", "index.html"],
  ["/app.js", "app.js"],
  ["/core.js", "core.js"],
  ["/style.css", "style.css"],
  ["/sw.js", "sw.js"],
  ["/manifest.webmanifest", "manifest.webmanifest"],
  ["/icon.svg", "icon.svg"],
  ["/icon-180.png", "icon-180.png"],
]);

const server = createServer({ device: DEVICE, store: "fake-store" });
let credential = null;

const headers = (extra = {}) => ({
  "Content-Security-Policy": CSP,
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "X-Frame-Options": "DENY",
  "Cross-Origin-Opener-Policy": "same-origin",
  "Cross-Origin-Resource-Policy": "same-origin",
  "X-Robots-Tag": "noindex, nofollow",
  ...extra,
});

const json = (status, body, extra = {}) =>
  new Response(JSON.stringify(body), {
    status,
    headers: headers({ "Content-Type": "application/json", "Cache-Control": "no-store", ...extra }),
  });

const normalize = (code) => String(code ?? "").toUpperCase().replace(/[-\s]/g, "");

function credentialOf(request) {
  const cookie = request.headers.get("cookie") ?? "";
  const match = cookie.match(/(?:^|;\s*)dulynoted=([0-9a-f]{64})/);
  return match ? match[1] : null;
}

async function api(request, path) {
  if (path === "/api/pair") {
    if (request.method !== "POST") return json(405, { error: "method not allowed" }, { Allow: "POST" });
    if (!request.headers.get("content-type")?.startsWith("application/json")) {
      return json(415, { error: "expected application/json" });
    }
    let body;
    try {
      body = await request.json();
    } catch {
      return json(400, { error: "bad json" });
    }
    if (normalize(body?.code) !== normalize(PAIRING_CODE)) return json(403, { error: "invalid or expired code" });
    credential = [...crypto.getRandomValues(new Uint8Array(32))].map((b) => b.toString(16).padStart(2, "0")).join("");
    // No Secure here: plain http on loopback, only for poking by hand.
    return json(200, { device: DEVICE }, { "Set-Cookie": `dulynoted=${credential}; Path=/; HttpOnly; SameSite=Strict; Max-Age=34560000` });
  }

  if (path === "/api/sync" || path === "/api/logout") {
    if (request.method !== "POST") return json(405, { error: "method not allowed" }, { Allow: "POST" });
    if (request.headers.get("content-type") && !request.headers.get("content-type").startsWith("application/json")) {
      return json(415, { error: "expected application/json" });
    }
    if (credential === null || credentialOf(request) !== credential) return json(401, { error: "unauthorized" });
    if (path === "/api/logout") {
      credential = null;
      return json(200, { ok: true }, { "Set-Cookie": "dulynoted=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0" });
    }
    let body;
    try {
      body = await request.json();
    } catch {
      return json(400, { error: "bad json" });
    }
    const result = server.sync(body);
    if (result.status !== 200) return json(result.status, { error: "invalid ops" });
    return json(200, result.body);
  }

  return json(404, { error: "not found" });
}

const listener = Bun.serve({
  hostname: "127.0.0.1",
  port: PORT,
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/healthz") return new Response("ok", { headers: headers({ "Content-Type": "text/plain" }) });
    if (url.pathname === "/robots.txt") return new Response("User-agent: *\nDisallow: /\n", { headers: headers({ "Content-Type": "text/plain" }) });
    if (url.pathname.startsWith("/api/")) return api(request, url.pathname);
    if (request.method !== "GET" && request.method !== "HEAD") return new Response("method not allowed", { status: 405, headers: headers() });
    const file = STATIC.get(url.pathname);
    if (!file) return new Response("not found", { status: 404, headers: headers() });
    const type = TYPES[file.slice(file.lastIndexOf("."))] ?? "application/octet-stream";
    if (file === "sw.js") {
      const source = readFileSync(join(WEB, file), "utf8").replaceAll("__BUILD__", "fake");
      return new Response(source, { headers: headers({ "Content-Type": type, "Cache-Control": "no-cache" }) });
    }
    return new Response(readFileSync(join(WEB, file)), { headers: headers({ "Content-Type": type, "Cache-Control": "no-cache" }) });
  },
});

const origin = `http://127.0.0.1:${listener.port}`;
console.log(`dulynoted fake server on ${origin}`);
console.log(`pairing code: ${PAIRING_CODE}`);
console.log(`open: ${origin}/#pair=${PAIRING_CODE}`);
