// A Cloudflare Worker that lets the page read public container images:
// registries send no CORS headers. GET and HEAD of /<registry>/v2/<name>/
// (manifests|blobs|tags)/... only, for the registries below; it takes the
// anonymous token itself and follows blob redirects. Nothing the client sends
// but Accept and Range reaches the registry, and only PASSED of its headers
// come back. ORIGINS (plus localhost) only keeps other web pages out: any
// other client can send one of them as its Origin.
const REGISTRIES = { "ghcr.io": "ghcr.io", "quay.io": "quay.io", "docker.io": "registry-1.docker.io" };
const PATH = /^\/v2\/[a-z0-9._\/-]+\/(manifests|blobs|tags)\/[A-Za-z0-9._:+-]+$/;
const LOCAL = /^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/;
const PASSED = ["content-type", "content-length", "content-range", "docker-content-digest", "etag"];
const tokens = new Map();

export default {
  async fetch(req, env) {
    const origin = req.headers.get("origin") ?? "";
    // No Origin is not in the list, even an unset or empty one (which splits to one empty name).
    const allowed = origin && (LOCAL.test(origin) || (env.ORIGINS ?? "").split(",").map((o) => o.trim()).includes(origin));
    if (!allowed) return new Response("origin not allowed\n", { status: 403 });
    const cors = {
      "access-control-allow-origin": origin,
      "access-control-expose-headers": "content-length, content-range, content-type, docker-content-digest",
      vary: "origin",
    };
    if (req.method === "OPTIONS") {
      return new Response(null, {
        status: 204,
        headers: { ...cors, "access-control-allow-methods": "GET, HEAD", "access-control-allow-headers": "accept, range", "access-control-max-age": "86400" },
      });
    }
    if (req.method !== "GET" && req.method !== "HEAD") return new Response("GET or HEAD\n", { status: 405, headers: cors });
    const url = new URL(req.url);
    const [, name, ...rest] = url.pathname.split("/");
    const host = REGISTRIES[name];
    const path = `/${rest.join("/")}`;
    if (!host || !PATH.test(path) || path.includes("..")) return new Response("not a registry path\n", { status: 404, headers: cors });
    let res;
    try {
      res = await registry(req, `https://${host}${path}${url.search}`);
    } catch (e) {
      return new Response(`${e.message}\n`, { status: 502, headers: cors });
    }
    const headers = new Headers(cors);
    for (const h of PASSED) if (res.headers.has(h)) headers.set(h, res.headers.get(h));
    return new Response(req.method === "HEAD" ? null : res.body, { status: res.status, headers });
  },
};

// The registry's answer, with an anonymous token when it asks for one and
// redirects (to blob storage) followed without it.
async function registry(req, target) {
  const headers = {};
  for (const h of ["accept", "range"]) if (req.headers.has(h)) headers[h] = req.headers.get(h);
  const send = (auth) => fetch(target, { method: req.method, headers: { ...headers, ...auth }, redirect: "manual" });
  let res = await send(cached(target));
  if (res.status === 401) {
    const auth = await token(target, res.headers.get("www-authenticate") ?? "");
    if (auth) res = await send(auth);
  }
  for (let i = 0; i < 5 && [301, 302, 303, 307, 308].includes(res.status); i++) {
    const next = new URL(res.headers.get("location"), target);
    if (next.protocol !== "https:") break;
    res = await fetch(next, { method: req.method, headers, redirect: "manual" });
  }
  return res;
}

const repo = (target) => new URL(target).pathname.split(/\/(?:manifests|blobs|tags)\//)[0];
const cached = (target) => {
  const t = tokens.get(new URL(target).host + repo(target));
  return t && t.until > Date.now() ? { authorization: `Bearer ${t.token}` } : {};
};

// Bearer realm="https://...",service="...",scope="..." -> a pull token.
async function token(target, challenge) {
  const p = Object.fromEntries([...challenge.matchAll(/(\w+)="([^"]*)"/g)].map((m) => [m[1], m[2]]));
  if (!/^bearer /i.test(challenge) || !p.realm?.startsWith("https://")) return null;
  const u = new URL(p.realm);
  if (p.service) u.searchParams.set("service", p.service);
  u.searchParams.set("scope", p.scope ?? `repository:${repo(target).slice(4)}:pull`);
  const r = await fetch(u);
  if (!r.ok) return null;
  const j = await r.json();
  const t = j.token ?? j.access_token;
  if (!t) return null;
  tokens.set(new URL(target).host + repo(target), { token: t, until: Date.now() + ((j.expires_in ?? 60) - 10) * 1000 });
  return { authorization: `Bearer ${t}` };
}
