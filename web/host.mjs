// The host of psboot in a browser tab (or Node): psboot runs in unkernel and
// hands the entry it picks over vsock (psboot.handoff=vsock:<port>, see
// kexec::hand_off) instead of kexec; the host boots that with a runtime
// that takes its kernel, and when that kernel restarts, psboot again.
import { bundledBoot, createKernel } from "unkernel";

export const PORT = 4910;

/** What boots an entry's kernel, picked by its bytes. */
export const runtimes = [
  {
    name: "unkernel",
    accepts: (kernel) => WebAssembly.Module.imports(kernel).some((i) => i.module === "unkernel"),
    boot: (kernel, initrd, cmdline, opts) => createKernel({ ...opts, kernel, initrd, cmdline }),
  },
];

/**
 * Boots psboot from `stage1` (its cpio, laid over unkernel's base initramfs
 * from `kernel`), then each entry it hands over. `opts` go to every
 * createKernel (disks, memoryMiB, display); `attach(vm, what)` sees each
 * kernel. Resolves with how the last one ended, unless it restarted.
 */
export async function boot({ kernel, stage1, cmdline = "", opts = {}, attach = () => {} }) {
  const base = bundledBoot(kernel);
  const initrd = concat(base.initrd, stage1);
  const args = `console=hvc0 quiet rdinit=/psboot-init psboot.handoff=vsock:${PORT} ${cmdline}`.trim();
  for (;;) {
    let next = null;
    const vm = await createKernel({ ...opts, kernel, initrd, cmdline: args });
    attach(vm, "psboot");
    vm.vsock.listen(PORT, (conn) => take(conn).then((e) => (next = e)));
    const end = await vm.exited;
    if (end.code !== 2 || !next) return end;
    const r = next.runtime.boot(next.kernel, next.initrd, next.cmdline, opts);
    const os = await r;
    attach(os, next.runtime.name);
    const done = await os.exited;
    if (done.code !== 2) return done;
  }
}

/** One handoff: the entry, once the host has said it will boot it. */
async function take(conn) {
  const r = reader(conn.readable);
  const w = conn.writable.getWriter();
  const answer = (s) => w.write(new TextEncoder().encode(s + "\n")).then(() => w.close());
  try {
    if (new TextDecoder().decode(await r.exact(9)) !== "psboot 1\n") throw new Error("not psboot 1");
    const kernelBytes = await r.field();
    const initrd = await r.field();
    const cmdline = new TextDecoder().decode(await r.field());
    const kernel = await WebAssembly.compile(kernelBytes).catch(() => null);
    const runtime = kernel && runtimes.find((rt) => rt.accepts(kernel));
    if (!runtime) throw new Error("no runtime here boots this kernel");
    await answer("ok");
    return { runtime, kernel, initrd, cmdline };
  } catch (e) {
    await answer(String(e.message ?? e));
    return null;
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
