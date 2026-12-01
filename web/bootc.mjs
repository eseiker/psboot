// psboot in unkernel finds a bootc disk's default entry and hands it over;
// the host boots it on unkernel's kernel, until a login prompt.
// Usage: node bootc.mjs <psboot for aarch64, static> <disk.img> <minutes>
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { openDisk } from "unkernel/node";
import { boot } from "./host.mjs";

const [psboot, disk, minutes] = process.argv.slice(2);
const here = fileURLToPath(new URL(".", import.meta.url));
const kernel = await WebAssembly.compile(readFileSync(new URL(import.meta.resolve("unkernel/unkernel.wasm"))));
const stage1 = execFileSync(join(here, "../target/debug/psboot-test"), ["cpio"], {
  input: `file psboot-init ${join(here, "psboot-init")} 755\nfile bin/psboot ${psboot} 755\n`,
  maxBuffer: 1 << 26,
});
const t0 = Date.now();
const s = () => ((Date.now() - t0) / 1000).toFixed(0);
let vm, ok = false;
const timer = setTimeout(() => {
  console.error(`\n[bootc] stopped after ${minutes} min`);
  vm?.stop();
}, minutes * 60000);
const end = await boot({
  kernel,
  stage1,
  opts: { memoryMiB: 2048, disks: [await openDisk(disk, { readOnly: false })] },
  attach(v, what) {
    vm = v;
    console.error(`\n[bootc] ${what} at ${s()} s`);
    let tail = "";
    v.onOutput((x) => {
      process.stdout.write(x);
      tail = (tail + new TextDecoder().decode(x)).slice(-300);
      if (/dropping to a shell|Entering emergency mode/.test(tail)) v.stop();
      if (/login: $/.test(tail)) {
        console.error(`\n[bootc] login prompt at ${s()} s`);
        ok = true;
        v.stop();
      }
    });
  },
});
clearTimeout(timer);
console.error(`[bootc] ${JSON.stringify(end)} at ${s()} s`);
process.exitCode = ok ? 0 : 1;
