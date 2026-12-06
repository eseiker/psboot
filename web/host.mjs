// The host of psboot in a browser tab (or Node): psboot runs in unkernel and
// hands the entry it picks over vsock (psboot.handoff=vsock:<port>, see
// kexec::hand_off) instead of kexec; the host boots that with a runtime
// that takes its kernel, and when that kernel restarts, psboot again.
import { decompress as unzstd } from "fzstd";
import { bundledBoot, createKernel } from "unkernel";

export const PORT = 4910;

/**
 * What boots an entry, picked by its kernel's bytes: `take(entry, host)`
 * gives a function of createKernel's options that boots it, or nothing; it
 * throws when it should take the entry but cannot. `host.kernel` is
 * unkernel's kernel.
 */
export const runtimes = [
  {
    name: "unkernel",
    async take({ kernel, initrd, cmdline }) {
      const m = await WebAssembly.compile(kernel).catch(() => null);
      if (m && WebAssembly.Module.imports(m).some((i) => i.module === "unkernel"))
        return (opts) => createKernel({ ...opts, kernel: m, initrd, cmdline });
    },
  },
  {
    // An arm64 Linux kernel: unkernel's kernel boots in its place, with the
    // entry's initramfs and command line, and runs its arm64 user space.
    name: "unkernel, for arm64 Linux",
    async take({ kernel, initrd, cmdline }, host) {
      if (!(await arm64(kernel))) return;
      const flat = flatten(initrd);
      const rd = concat(flat, new Uint8Array(-flat.length & 3), NO_HOOKS);
      return (opts) => createKernel({ ...opts, kernel: host.kernel, initrd: rd, cmdline: `${cmdline} console=hvc0` });
    },
  },
];

const ascii = (b, at, n) => new TextDecoder("latin1").decode(b.subarray(at, at + n));
// The arm64 Image header's magic, plain or gzipped (Image.gz, as Alpine and
// Debian install it), or an EFI zboot image (an Image inside).
const image = (b) => ascii(b, 0x38, 4) === "ARM\x64";
const arm64 = async (b) =>
  image(b) || (ascii(b, 0, 2) === "MZ" && ascii(b, 4, 4) === "zimg") || (b[0] === 0x1f && b[1] === 0x8b && image(await gunzipHead(b, 64)));

async function gunzipHead(b, n) {
  const r = new Blob([b]).stream().pipeThrough(new DecompressionStream("gzip")).getReader();
  const parts = [];
  for (let have = 0; have < n; ) {
    const { value, done } = await r.read().catch(() => ({ done: true }));
    if (done) break;
    parts.push(value);
    have += value.length;
  }
  r.cancel().catch(() => {});
  return concat(...parts);
}

/**
 * Boots psboot from `stage1` (its cpio, laid over unkernel's base initramfs
 * from `kernel`), then each entry it hands over. `opts` go to every
 * createKernel (disks, memoryMiB, display), `osOpts` only to the entries'
 * (a GPU); `disksFor(cmdline)` adds disks for an entry; `attach(vm, what)`
 * sees each kernel. Resolves with how the last one ended, unless it restarted.
 */
export async function boot({ kernel, stage1, cmdline = "", opts = {}, osOpts = {}, disksFor = async () => [], attach = () => {} }) {
  const base = bundledBoot(kernel);
  const initrd = concat(base.initrd, stage1);
  const args = `console=hvc0 quiet rdinit=/psboot-init psboot.handoff=vsock:${PORT} ${cmdline}`.trim();
  for (;;) {
    let next = null;
    const vm = await createKernel({ ...opts, kernel, initrd, cmdline: args });
    attach(vm, "psboot");
    vm.vsock.listen(PORT, (conn) => take(conn, { kernel }).then((e) => (next = e)));
    const end = await vm.exited;
    if (end.code !== 2 || !next) return end;
    const os = await next.boot({ ...opts, ...osOpts, disks: [...(opts.disks ?? []), ...(await disksFor(next.cmdline))] });
    attach(os, next.name);
    const done = await os.exited;
    if (done.code !== 2) return done;
  }
}

/** One handoff: the entry, once the host has said it will boot it. */
async function take(conn, host) {
  const r = reader(conn.readable);
  const w = conn.writable.getWriter();
  const answer = (s) => w.write(new TextEncoder().encode(s + "\n")).then(() => w.close());
  try {
    if (new TextDecoder().decode(await r.exact(9)) !== "psboot 1\n") throw new Error("not psboot 1");
    const entry = { kernel: await r.field(), initrd: await r.field(), cmdline: new TextDecoder().decode(await r.field()) };
    for (const rt of runtimes) {
      const boot = await rt.take(entry, host);
      if (boot) {
        await answer("ok");
        return { name: rt.name, cmdline: entry.cmdline, boot };
      }
    }
    throw new Error("no runtime here boots this kernel");
  } catch (e) {
    await answer(String(e.message ?? e));
    return null;
  }
}

/** The URL of `path`, which a guest names, under the directory of `page`; null if it leads to another host or out of it. */
export function within(path, page) {
  const dir = new URL(".", page);
  const u = new URL(path.slice(1), dir);
  return u.origin === dir.origin && u.pathname.startsWith(dir.pathname) ? u : null;
}

/**
 * The initramfs as unkernel's kernel unpacks it, cpio or gzip: dracut's are
 * zstd, often behind an uncompressed early cpio and before a gzip one.
 */
export function flatten(b) {
  const parts = [];
  let at = 0;
  while (at < b.length) {
    if (b[at] === 0) at++;
    else if (ascii(b, at, 5) === "07070") parts.push(b.subarray(at, (at = cpioEnd(b, at))));
    else if (b.subarray(at, at + 4).join() === "40,181,47,253") parts.push(unzstd(b.subarray(at, (at = zstdEnd(b, at)))));
    else if (b[at] === 0x1f && b[at + 1] === 0x8b) return concat(...parts, b.subarray(at));
    else throw new Error(`an initramfs part this host cannot unpack (${ascii(b, at, 6)})`);
  }
  return concat(...parts);
}

/** A newc cpio of `[name, mode, data]`, `mode` with the file's type (0o100644, 0o40755). */
export function newc(entries) {
  const enc = new TextEncoder();
  const pad = (n) => n + (-n & 3);
  const parts = [...entries, ["TRAILER!!!", 0]].map(([name, mode, data = new Uint8Array(0)], i) => {
    const n = enc.encode(`${name}\0`);
    const head = [i + 1, mode, 0, 0, 1, 0, data.length, 0, 0, 0, 0, n.length, 0];
    const h = enc.encode(`070701${head.map((x) => x.toString(16).padStart(8, "0")).join("")}`);
    const at = pad(h.length + n.length);
    const out = new Uint8Array(pad(at + data.length));
    out.set(h);
    out.set(n, h.length);
    out.set(data, at);
    return out;
  });
  return concat(...parts);
}

// dracut hooks that end the boot on unkernel's kernel, which has no modules
// to load: emptied by files of the same name laid over the initramfs.
// dracut's iscsi hook dies without iscsi_tcp, wanted or not.
const NO_HOOKS = newc(["var/lib/dracut/hooks", "lib/dracut/hooks"].map((d) => [`${d}/cmdline/90-parse-iscsiroot.sh`, 0o100644]));

// An entry's files are anyone's: a part that ends past the initramfs is refused, not walked for ever.
const cut = () => {
  throw new Error("an initramfs part is cut short or corrupt");
};

/** Where the zstd frame at `at` ends: its header, blocks and checksum. */
function zstdEnd(b, at) {
  const fhd = b[at + 4];
  const [single, check, dict, size] = [(fhd >> 5) & 1, (fhd >> 2) & 1, fhd & 3, fhd >> 6];
  at += 5 + (single ? 0 : 1) + [0, 1, 2, 4][dict] + (size ? 1 << size : single);
  for (;;) {
    if (at + 3 > b.length) cut();
    const h = b[at] | (b[at + 1] << 8) | (b[at + 2] << 16);
    at += 3 + (((h >> 1) & 3) === 1 ? 1 : h >> 3);
    if (h & 1) {
      at += check ? 4 : 0;
      return at <= b.length ? at : cut();
    }
  }
}

function cpioEnd(b, at) {
  const pad = (n) => n + (-n & 3);
  for (;;) {
    const hex = (o) => parseInt(ascii(b, at + o, 8), 16);
    const [size, nlen] = [hex(54), hex(94)];
    const name = ascii(b, at + 110, nlen - 1);
    const end = pad(at + 110 + nlen) + size;
    // Not a number, from a header that is not hex, is neither; the last padding may be missing.
    if (!(end > at && end <= pad(b.length))) cut();
    at = Math.min(pad(end), b.length);
    if (name === "TRAILER!!!" || at === b.length) return at;
  }
}

function reader(stream) {
  const rd = stream.getReader();
  let buf = new Uint8Array(0);
  const exact = async (n) => {
    const parts = [buf];
    let have = buf.length;
    while (have < n) {
      const { value, done } = await rd.read();
      if (done) throw new Error("short handoff");
      parts.push(value);
      have += value.length;
    }
    const all = concat(...parts);
    buf = all.slice(n);
    return all.subarray(0, n);
  };
  const field = async () => {
    const len = new DataView((await exact(8)).slice().buffer).getBigUint64(0, true);
    return exact(Number(len));
  };
  return { exact, field };
}

function concat(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) out.set(p, (at += p.length) - p.length);
  return out;
}
