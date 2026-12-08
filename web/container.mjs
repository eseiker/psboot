// Container images as disks psboot boots: the host reads an image's
// manifest and layers through the registry proxy (registry-proxy/), top
// layer first, drops what upper layers replace or white out, and streams
// each layer's tar to a stage in unkernel (pull, in pull.cpio) that unpacks
// it onto an ext4 disk and writes a BLS entry for the image's kernel and
// initramfs. psboot then finds that entry like any other. What a digest
// names (a manifest, the config, each layer) is checked against it, so a
// proxy can only choose what a tag names.
import { Decompress } from "fzstd";
import { bundledBoot, createKernel, fetchRoutes } from "unkernel";

const ACCEPT = [
  "application/vnd.oci.image.index.v1+json",
  "application/vnd.oci.image.manifest.v1+json",
  "application/vnd.docker.distribution.manifest.list.v2+json",
  "application/vnd.docker.distribution.manifest.v2+json",
].join(",");

const sha256 = async (data) =>
  `sha256:${[...new Uint8Array(await crypto.subtle.digest("SHA-256", data))].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
// Not what its digest names: asking again does not help.
class Wrong extends Error {}
async function verify(digest, data) {
  if ((await sha256(data)) !== digest) throw new Wrong(`${digest}: the registry sent something else`);
}

/** registry/name[:tag][@digest], Docker Hub's way: alpine is docker.io/library/alpine:latest. */
export function parseRef(ref) {
  const [name, digest] = ref.trim().split("@");
  const parts = name.split("/");
  const registry = parts.length > 1 && /[.:]|^localhost$/.test(parts[0]) ? parts.shift() : "docker.io";
  let last = parts.pop();
  let tag = "latest";
  if (last.includes(":")) [last, tag] = last.split(":");
  parts.push(last);
  if (registry === "docker.io" && parts.length === 1) parts.unshift("library");
  return { registry, repo: parts.join("/"), ref: digest ?? tag };
}

/** The linux/arm64 image of `ref`: its digest and layers, and where its blobs are. */
export async function manifest(proxy, ref) {
  const r = parseRef(ref);
  const base = `${proxy.replace(/\/$/, "")}/${r.registry}/v2/${r.repo}`;
  const get = async (what) => {
    const res = await fetch(`${base}/manifests/${what}`, { headers: { accept: ACCEPT } });
    if (!res.ok) throw new Error(`${ref}: the registry answered ${res.status}: ${(await res.text()).slice(0, 300)}`);
    const data = await res.arrayBuffer();
    // A tag's manifest is the registry's word; a digest's is checked.
    if (what.includes(":")) await verify(what, data);
    return { json: JSON.parse(new TextDecoder().decode(data)), digest: await sha256(data) };
  };
  let m = await get(r.ref);
  if (m.json.manifests) {
    const p = m.json.manifests.find((x) => x.platform?.os === "linux" && x.platform?.architecture === "arm64");
    if (!p) throw new Error(`${ref} has no linux/arm64 image`);
    m = await get(p.digest);
  }
  if (!m.json.layers) throw new Error(`${ref}: not an image manifest`);
  // Without an index, only its config says what an image is for.
  const res = await fetch(`${base}/blobs/${m.json.config.digest}`);
  const config = res.ok && (await res.arrayBuffer());
  if (config) await verify(m.json.config.digest, config);
  const arch = config && (await new Response(config).json().catch(() => null))?.architecture;
  if (arch && arch !== "arm64") throw new Error(`${ref} is for ${arch} only, not arm64`);
  return { base, digest: m.digest, layers: m.json.layers };
}

/**
 * Downloads `layer` from `url` from now on, whether or not the returned
 * stream is read. The stream has it once it is all here and is what its
 * digest names: nothing else is unpacked. `got(n)` sees each chunk come in,
 * `taken(n)` the stream hand the layer on, and `end()` the download finish.
 */
function early(url, layer, { signal, got, taken, end }) {
  const whole = (async () => {
    const data = new Uint8Array(layer.size);
    // A connection cut halfway is picked up where it stopped, a few times.
    for (let have = 0, tries = 0; ; tries++) {
      try {
        const res = await fetch(url, { signal, headers: have ? { range: `bytes=${have}-` } : {} });
        if (!res.ok) throw new Error(`the registry answered ${res.status}`);
        let skip = res.status === 206 ? 0 : have;
        for (const r = res.body.getReader(); ; ) {
          const { done, value } = await r.read();
          if (done) {
            if (have < data.length) throw new Error("the download stopped short");
            break;
          }
          const v = value.subarray(Math.min(skip, value.length));
          skip -= value.length - v.length;
          if (v.length > data.length - have) throw new Wrong(`${layer.digest}: more than its ${data.length} bytes`);
          data.set(v, have);
          have += v.length;
          got(v.length);
        }
        await verify(layer.digest, data);
        return data;
      } catch (e) {
        if (signal.aborted || tries === 3 || e instanceof Wrong) throw e;
        await new Promise((r) => setTimeout(r, 1000 * (tries + 1)));
      }
    }
  })().finally(end);
  // Read or not, a failure is the stream's to tell.
  whole.catch(() => {});
  let at = 0;
  return new ReadableStream({
    async pull(c) {
      const data = await whole;
      if (at < data.length) return c.enqueue(data.subarray(at, (at += 1 << 16)));
      taken(data.length);
      c.close();
    },
  });
}

/** A layer's tar, decompressed, from its download. */
function unpacked(layer, body) {
  if (/gzip$/.test(layer.mediaType)) return body.pipeThrough(new DecompressionStream("gzip"));
  if (/zstd$/.test(layer.mediaType)) {
    let d;
    return body.pipeThrough(new TransformStream({
      start: (out) => void (d = new Decompress((chunk) => out.enqueue(chunk.slice()))),
      transform: (c) => d.push(c),
      flush: () => d.push(new Uint8Array(0), true),
    }));
  }
  if (/tar$/.test(layer.mediaType)) return body;
  throw new Error(`${layer.digest}: a ${layer.mediaType} layer`);
}

const ascii = (b, at, n) => new TextDecoder().decode(b.subarray(at, at + n)).replace(/\0.*$/s, "");
const number = (b, at, n) =>
  b[at] & 0x80 ? b.subarray(at + 1, at + n).reduce((v, x) => v * 256 + x, b[at] & 0x7f) : parseInt(ascii(b, at, n).trim() || "0", 8);
// busybox tar takes a header with no name (as ostree's pax headers have)
// for the end of the archive: name it.
const named = (h) => {
  if (h[0]) return h;
  h.set(new TextEncoder().encode("PaxHeader"));
  h.fill(0x20, 148, 156);
  h.set(new TextEncoder().encode(`${h.subarray(0, 512).reduce((a, x) => a + x, 0).toString(8).padStart(6, "0")}\0`), 148);
  return h;
};
const norm = (p) => p.replace(/^(\.?\/)+/, "").replace(/\/+$/, "");

/**
 * Layers are read top first, so an entry is kept only if no upper layer
 * had its path or whited it out (.wh.<name>, or .wh..wh..opq for the rest
 * of a directory). `state` carries that from layer to layer.
 */
export function newState() {
  return { seen: new Set(), gone: new Set(), opaque: new Set() };
}

export function filter(state) {
  const own = { gone: [], opaque: [] };
  const hidden = (p) => {
    const s = p.split("/");
    for (let i = 1; i <= s.length; i++) {
      const a = s.slice(0, i).join("/");
      if (state.gone.has(a) || (i < s.length && state.opaque.has(a))) return true;
    }
    return false;
  };
  const keep = (p) => {
    const slash = p.lastIndexOf("/");
    const dir = p.slice(0, Math.max(slash, 0));
    const base = p.slice(slash + 1);
    if (base === ".wh..wh..opq") return void own.opaque.push(dir), false;
    if (base.startsWith(".wh.")) return void own.gone.push((dir ? `${dir}/` : "") + base.slice(4)), false;
    if (!p || hidden(p) || state.seen.has(p)) return false;
    state.seen.add(p);
    return true;
  };
  let buf = new Uint8Array(0);
  let left = 0;
  let pass = false;
  let pending = [];
  let name = null;
  return new TransformStream({
    transform(chunk, out) {
      const b = new Uint8Array(buf.length + chunk.length);
      b.set(buf);
      b.set(chunk, buf.length);
      let o = 0;
      for (;;) {
        if (left > 0) {
          const n = Math.min(left, b.length - o);
          if (!n) break;
          if (pass) out.enqueue(b.slice(o, o + n));
          (o += n), (left -= n);
          continue;
        }
        if (b.length - o < 512) break;
        const h = b.subarray(o, o + 512);
        if (h.every((x) => !x)) {
          o += 512;
          continue;
        }
        const size = number(h, 124, 12);
        const padded = Math.ceil(size / 512) * 512;
        const type = String.fromCharCode(h[156] || 0x30);
        if ("xLKg".includes(type)) {
          // A pax or GNU long-name header: kept with the entry it is for.
          if (b.length - o < 512 + padded) break;
          const data = b.subarray(o + 512, o + 512 + size);
          if (type === "L") name = ascii(data, 0, size);
          if (type === "x") {
            const path = /(?:^|\n)\d+ path=([^\n]*)\n/.exec(new TextDecoder().decode(data));
            if (path) name = path[1];
          }
          if (type !== "g") pending.push(named(b.slice(o, o + 512 + padded)));
          o += 512 + padded;
          continue;
        }
        const prefix = ascii(h, 257, 6) === "ustar" ? ascii(h, 345, 155) : "";
        const path = norm(name ?? (prefix ? `${prefix}/` : "") + ascii(h, 0, 100));
        pass = keep(path);
        if (pass) for (const x of [...pending, b.slice(o, o + 512)]) out.enqueue(x);
        (pending = []), (name = null);
        (o += 512), (left = padded);
      }
      buf = b.slice(o);
    },
    flush(out) {
      out.enqueue(new Uint8Array(1024));
      own.gone.forEach((p) => state.gone.add(p));
      own.opaque.forEach((p) => state.opaque.add(p));
    },
  });
}

// ext4's crc32c, for the superblock's checksum.
const CRC = Array.from({ length: 256 }, (_, n) => {
  for (let k = 0; k < 8; k++) n = n & 1 ? (n >>> 1) ^ 0x82f63b78 : n >>> 1;
  return n >>> 0;
});
const crc32c = (b) => b.reduce((c, x) => CRC[(c ^ x) & 0xff] ^ (c >>> 8), 0xffffffff) >>> 0;

/** Sets the label of the ext4 file system on `disk` (16 bytes at most). */
export async function relabel(disk, label) {
  const sb = new Uint8Array(1024);
  await disk.read(1024, [sb]);
  if (sb[0x38] !== 0x53 || sb[0x39] !== 0xef) throw new Error("not ext4");
  sb.fill(0, 0x78, 0x88);
  sb.set(new TextEncoder().encode(label).subarray(0, 16), 0x78);
  if (new DataView(sb.buffer).getUint32(0x64, true) & 0x400) new DataView(sb.buffer).setUint32(0x3fc, crc32c(sb.subarray(0, 0x3fc)), true);
  await disk.write(1024, [sb]);
  await disk.flush?.();
}

// Layers download in order, this many at once, while what came in and is
// not unpacked yet (kept in memory) is under ROOM bytes.
const AT_ONCE = 4;
const ROOM = 512 * 2 ** 20;

/** All that pull can change in an image, which it does unless told otherwise. */
export const SETUP = ["nopassword", "autologin", "gnome"];

/**
 * Unpacks `ref` onto `disk` (an empty ext4, labelled `label`) and writes its
 * entry, titled `title`, in unkernel with `stage` (pull.cpio) over its base.
 * `setup` names what pull changes in the image: `nopassword` (root has none),
 * `autologin` (root on the consoles), `gnome` (its fixes for the page's GPU).
 * `attach(vm)` sees the stage; `log` gets progress. Resolves once the entry
 * is written, or rejects with why not.
 */
export async function pull({ kernel, stage, disk, ref, proxy, label, title = ref, setup = SETUP, attach = () => {}, log = () => {} }) {
  const img = await manifest(proxy, ref);
  const layers = [...img.layers].reverse();
  const state = newState();
  const total = Math.round(layers.reduce((a, l) => a + l.size, 0) / 2 ** 20);
  let got = 0;
  const downloads = [];
  const stop = new AbortController();
  let running = 0;
  let held = 0;
  const start = (i) => {
    running++;
    downloads[i] = early(`${img.base}/blobs/${layers[i].digest}`, layers[i], {
      signal: stop.signal,
      got(n) {
        held += n;
        const mib = Math.floor((got += n) / 2 ** 20);
        if (mib > Math.floor((got - n) / 2 ** 20)) log(`${mib} of ${total} MiB downloaded`);
      },
      taken: (n) => ((held -= n), more()),
      end: () => (running--, more()),
    });
  };
  const more = () => {
    while (downloads.length < layers.length && running < AT_ONCE && held < ROOM) start(downloads.length);
  };
  more();
  let failed = null;
  let done = false;
  const text = (s) => new Response(s, { headers: { "content-length": String(new TextEncoder().encode(s).length) } });
  const net = fetchRoutes(undefined, {
    "psboot.web": async (req) => {
      const p = new URL(req.url).pathname;
      if (p === "/count") return text(`${layers.length}\n`);
      if (p === "/title") return text(`${title}\n`);
      if (p === "/setup") return text(`${setup.join(" ")}\n`);
      // The disk has ext4 features (orphan_file) an older e2fsck refuses, and
      // the kernel replays the journal anyway.
      if (p === "/options") return text(`root=LABEL=${label} rw enforcing=0 fsck.mode=skip\n`);
      if (p === "/done") return (done = true), text("ok\n");
      const m = /^\/layer\/(\d+)$/.exec(p);
      if (!m || !layers[+m[1]]) return new Response("", { status: 404 });
      const i = +m[1];
      log(`layer ${i + 1} of ${layers.length}: ${layers[i].mediaType}, ${layers[i].size} bytes`);
      // The guest mounts with nobarrier, so it never flushes: save what it
      // wrote so far here, or all of it stays in memory and is never stored.
      if (i) Promise.resolve(disk.flush?.()).catch(() => {});
      while (downloads.length <= i) start(downloads.length);
      const body = unpacked(layers[i], downloads[i]);
      // An error here cuts the guest's connection, and the pull has failed
      // whatever the guest makes of that: say what it was.
      const out = body.pipeThrough(filter(state)).getReader();
      return new Response(new ReadableStream({
        async pull(c) {
          try {
            const { done, value } = await out.read();
            done ? c.close() : c.enqueue(value);
          } catch (e) {
            failed ??= e;
            log(`layer ${i + 1} of ${layers.length}: ${e.message ?? e}`);
            c.error(e);
          }
        },
      }));
    },
  });
  const base = bundledBoot(kernel).initrd;
  const initrd = new Uint8Array(base.length + stage.length);
  initrd.set(base);
  initrd.set(stage, base.length);
  const vm = await createKernel({ kernel, initrd, cmdline: "console=hvc0 quiet rdinit=/pull", memoryMiB: 512, disks: [disk], net });
  attach(vm);
  await vm.exited;
  stop.abort();
  if (failed) throw new Error(`${ref} was not unpacked: ${failed.message ?? failed}`);
  if (!done) throw new Error(`${ref} was not unpacked: see the console`);
  await disk.flush?.();
  return img.digest;
}
