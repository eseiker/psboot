// The page: unkernel's display and console for psboot and what it boots.
import { checkSupport, domCodeToLinux, fetchRoutes, openDistroDisk, openHttpDisk } from "unkernel";
import { boot } from "./host.mjs";

const $ = (id) => document.getElementById(id);
const screen = $("screen");
const ctx = screen.getContext("2d");
const term = new globalThis.Terminal({ cols: 120, rows: 30, convertEol: false, fontSize: 13 });
term.open($("term"));
const status = (s) => ($("status").textContent = s);
let vm = null;

term.onData((d) => vm?.write(d));

// Keys go to the guest's keyboard while a program has it open (psboot's menu), else to the console.
for (const type of ["keydown", "keyup"]) {
  addEventListener(type, (e) => {
    const code = domCodeToLinux(e.code);
    if (vm?.evdev?.keyboardOpen && code) {
      vm.evdev.key(code, type === "keydown");
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
}
screen.addEventListener("pointermove", (e) => {
  const r = screen.getBoundingClientRect();
  if (vm?.evdev?.tabletOpen) vm.evdev.moveTo((e.clientX - r.left) / r.width, (e.clientY - r.top) / r.height);
  else vm?.evdev?.move(e.movementX, e.movementY);
});
for (const type of ["pointerdown", "pointerup"]) {
  screen.addEventListener(type, (e) => {
    const down = type === "pointerdown";
    const btn = [0x110, 0x112, 0x111][e.button] ?? 0x110; // BTN_LEFT, BTN_MIDDLE, BTN_RIGHT
    if (vm?.evdev?.tabletOpen) vm.evdev.tabletButton(btn, down);
    else vm?.evdev?.button(btn, down);
    if (down) screen.focus();
  });
}
(function draw() {
  const f = vm?.frame?.();
  if (f) {
    if (screen.width !== f.width || screen.height !== f.height) [screen.width, screen.height] = [f.width, f.height];
    ctx.putImageData(new ImageData(f.data, f.width, f.height), 0, 0);
  }
  requestAnimationFrame(draw);
})();

// A local file as a read-only disk.
const fileDisk = (f) => ({
  size: f.size - (f.size % 512),
  readOnly: true,
  async read(off, views) {
    for (const v of views) {
      v.set(new Uint8Array(await f.slice(off, off + v.length).arrayBuffer()));
      off += v.length;
    }
  },
  write() {
    throw new Error("read-only");
  },
});

// With the samples, psboot gets the sample disks (samples.json, from
// build.sh) and network entries (entries.txt) from http://psboot.web/, which
// is this page's directory; an entry's web.image= is unkernel's distro image
// to attach when it boots. All are read over HTTP as they are used.
const net = fetchRoutes(undefined, {
  "psboot.web": async (req) => {
    const r = await fetch(new URL(new URL(req.url).pathname.slice(1), location.href));
    const b = await r.arrayBuffer();
    return new Response(b, { status: r.status, headers: { "content-length": String(b.byteLength) } });
  },
});
async function disks() {
  const urls = $("samples").checked ? await fetch("samples.json").then((r) => r.json()) : [];
  const d = [...urls.map((u) => openHttpDisk(u, { persist: false })), ...[...$("files").files].map(fileDisk)];
  if (!d.length) throw new Error("no disks: pick the samples or disk images");
  return Promise.all(d);
}
const disksFor = async (cmdline) =>
  Promise.all(cmdline.split(" ").flatMap((a) => (a.startsWith("web.image=") ? [openDistroDisk(a.slice(10))] : [])));

$("form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const support = await checkSupport();
  if (!support.ok) return status(`This browser cannot run unkernel: ${support.problems.join("; ")}`);
  $("boot").disabled = true;
  try {
    status("Loading the kernel…");
    const [kernel, stage1, d] = await Promise.all([
      WebAssembly.compileStreaming(fetch("unkernel/unkernel.wasm")),
      fetch("stage1.cpio").then((r) => r.arrayBuffer()).then((b) => new Uint8Array(b)),
      disks(),
    ]);
    const end = await boot({
      kernel,
      stage1,
      disksFor,
      cmdline: $("samples").checked ? "psboot.url=http://psboot.web/entries.txt" : "",
      opts: {
        net,
        memoryMiB: 512,
        disks: d,
        display: { width: 1024, height: 640 },
        onDisplay: (mode) => {
          screen.hidden = !mode;
          if (mode) screen.focus();
        },
      },
      attach(v, what) {
        vm = v;
        term.reset();
        screen.hidden = true;
        status(what === "psboot" ? "psboot: pick an entry" : `Booted with ${what}; rebooting goes back to psboot`);
        v.onOutput((b) => term.write(b));
      },
    });
    status(`Stopped (${end.kind}, ${end.code}). Boot again to start over.`);
  } catch (err) {
    status(String(err.message ?? err));
  } finally {
    vm = null;
    $("boot").disabled = false;
  }
});
