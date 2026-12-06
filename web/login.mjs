// psboot in unkernel finds a disk's default entry and hands it over;
// the host boots it on unkernel's kernel, until a login prompt. Given a
// container image instead of a disk, it pulls the image onto a new disk
// first, through the registry proxy (registry-proxy/), as the page does,
// and says where the boot's time went.
// Usage: node login.mjs <psboot for aarch64, static> <disk.img | image> <minutes> [proxy]
//   (the proxy: REGISTRY_PROXY by default)
import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, truncateSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { bundledBoot, createImageFromKwsparse, openDisk } from "unkernel/node";
import { pull, relabel } from "./container.mjs";
import { boot } from "./host.mjs";

const [psboot, what, minutes, proxy = process.env.REGISTRY_PROXY] = process.argv.slice(2);
const here = fileURLToPath(new URL(".", import.meta.url));
const kernel = await WebAssembly.compile(readFileSync(new URL(import.meta.resolve("unkernel/unkernel.wasm"))));
const cpio = (files) =>
  execFileSync(join(here, "../target/debug/psboot-test"), ["cpio"], { input: files.map((f) => `file ${f}\n`).join(""), maxBuffer: 1 << 26 });
const stage1 = cpio([`psboot-init ${join(here, "psboot-init")} 755`, `bin/psboot ${psboot} 755`]);
const t0 = Date.now();
const s = () => ((Date.now() - t0) / 1000).toFixed(0);
let vm, ok = false;
const timer = setTimeout(() => {
  console.error(`\n[login] stopped after ${minutes} min`);
  vm?.stop();
}, minutes * 60000);

let disk;
if (existsSync(what)) disk = await openDisk(what, { readOnly: false });
else {
  if (!proxy) throw new Error("no registry proxy: give one, or REGISTRY_PROXY");
  // The proxy answers pages: a browser would send the Origin.
  const fetch0 = globalThis.fetch;
  globalThis.fetch = (u, o = {}) => fetch0(u, { ...o, headers: { ...o.headers, origin: "http://localhost" } });
  const path = join(mkdtempSync(join(tmpdir(), "psboot-image-")), "disk.img");
  await createImageFromKwsparse(path, bundledBoot(kernel).datadisk);
  truncateSync(path, 32 * 2 ** 30);
  disk = await openDisk(path);
  await relabel(disk, "psb-login");
  const stage = cpio([`pull ${join(here, "pull")} 755`, `pull-dhcp ${join(here, "pull-dhcp")} 755`]);
  const digest = await pull({
    kernel, stage, disk, ref: what, proxy, label: "psb-login",
    attach: (v) => ((vm = v), v.onOutput((x) => process.stdout.write(x))),
    log: (m) => console.error(`[login] ${m} at ${s()} s`),
  });
  console.error(`[login] ${what} (${digest}) unpacked at ${s()} s`);
}
const end = await boot({
  kernel,
  stage1,
  cmdline: existsSync(what) ? "" : "psboot.root=LABEL=psb-login",
  opts: { memoryMiB: 2048, disks: [disk] },
  osOpts: { gpu: true },
  attach(v, what) {
    vm = v;
    console.error(`\n[login] ${what} at ${s()} s`);
    let tail = "";
    let sos = false;
    v.onOutput((x) => {
      process.stdout.write(x);
      tail = (tail + new TextDecoder().decode(x)).slice(-300);
      if (/dropping to a shell/.test(tail)) v.stop();
      if (!sos && /Entering emergency mode/.test(tail)) {
        // What failed, from the emergency shell (root has no password).
        sos = true;
        setTimeout(() => v.write("\n"), 2000);
        setTimeout(() => v.write("systemctl --failed --no-pager; journalctl -b --no-pager -p warning | tail -n 60; echo DONE-\"\"-BLAME\n"), 5000);
        setTimeout(() => v.stop(), 60000);
      }
      if (!ok && /login: $|# $/.test(tail)) {
        console.error(`\n[login] ${tail.endsWith("# ") ? "shell" : "login prompt"} at ${s()} s`);
        ok = true;
        // Where the boot's time went, when root has no password (a pulled image).
        if (tail.endsWith("login: ")) v.write("root\n");
        setTimeout(() => v.write("ls /dev/dri; sleep 30; systemctl status gdm --no-pager -n 30; journalctl -b --no-pager -o cat _COMM=gnome-shell | tail -n 30; loginctl list-sessions --no-pager; systemd-analyze; systemd-analyze blame | head -n 20; echo DONE-\"\"-BLAME\n"), 3000);
        setTimeout(() => v.stop(), 240000);
      }
      if (/DONE--BLAME/.test(tail)) v.stop();
    });
  },
});
clearTimeout(timer);
console.error(`[login] ${JSON.stringify(end)} at ${s()} s`);
process.exitCode = ok ? 0 : 1;
