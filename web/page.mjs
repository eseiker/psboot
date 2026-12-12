// The page: unkernel's display and console for psboot and what it boots.
import { bundledBoot, checkSupport, domCodeToLinux, fetchRoutes, openDataDisk, openDistroDisk, openHttpDisk, resetDataDisk } from "unkernel";
import { pull, relabel } from "./container.mjs";
import { boot, within } from "./host.mjs";

const $ = (id) => document.getElementById(id);
// build.sh's: the registry proxy and the source's URL.
const config = await fetch("config.json").then((r) => r.json());
$("source").href = config.source;
const screen = $("screen");
const ctx = screen.getContext("2d");
const term = new globalThis.Terminal({ cols: 120, rows: 30, convertEol: false, fontSize: 13 });
term.open($("term"));
const status = (s) => ($("status").textContent = s);
let vm = null;

term.onData((d) => vm?.write(d));

// Keys go to the guest's keyboard while a program has it open (psboot's menu)
// and its screen is shown, unless the console has the focus; else to the
// console.
for (const type of ["keydown", "keyup"]) {
  addEventListener(type, (e) => {
    const code = domCodeToLinux(e.code);
    if (vm?.evdev?.keyboardOpen && code && !screen.hidden && !$("term").contains(document.activeElement)) {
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
  // A GL client's frames (GNOME's) are on the GPU's scanout; else the display's pixels.
  const gpu = vm?.gl?.gpu;
  const s = gpu?.scanout;
  const resized = s && (screen.width !== s.width || screen.height !== s.height);
  if (resized) [screen.width, screen.height] = [s.width, s.height];
  if (s) screen.hidden = false;
  const f = s && gpu.drawFrame(ctx, resized) !== null ? null : vm?.frame?.();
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
// to attach when it boots. All are read over HTTP as they are used. A guest
// names the path: one that leads to another host or out of the directory
// (/https://host/, //host/) is not fetched.
const net = fetchRoutes(undefined, {
  "psboot.web": async (req) => {
    const u = within(new URL(req.url).pathname, location.href);
    if (!u) return new Response("", { status: 404 });
    const r = await fetch(u);
    const b = await r.arrayBuffer();
    return new Response(b, { status: r.status, headers: { "content-length": String(b.byteLength) } });
  },
});
async function disks() {
  const urls = $("samples").checked ? await fetch("samples.json").then((r) => r.json()) : [];
  const d = [...urls.map((u) => openHttpDisk(u, { persist: false })), ...[...$("files").files].map(fileDisk)];
  return Promise.all(d);
}
const disksFor = async (cmdline) =>
  Promise.all(cmdline.split(" ").flatMap((a) => (a.startsWith("web.image=") ? [openDistroDisk(a.slice(10))] : [])));

// Container images pulled before (their disks are kept in IndexedDB), and
// the registry proxy (registry-proxy/; ?proxy= for one on this machine: a
// link must not send pulls through any server).
const asked = URL.parse(new URLSearchParams(location.search).get("proxy") ?? "");
const local = asked?.protocol === "http:" && ["localhost", "127.0.0.1"].includes(asked.hostname);
const PROXY = local ? asked.href : config.proxy;
const KEY = "psboot.images";
const saved = () => {
  try {
    return JSON.parse(localStorage.getItem(KEY)) ?? [];
  } catch {
    return [];
  }
};
const save = (list) => {
  try {
    localStorage.setItem(KEY, JSON.stringify(list));
  } catch {}
};
const shown = () => ($("forget").hidden = !saved().length);
shown();
$("forget").addEventListener("click", async () => {
  for (const i of saved()) await resetDataDisk({ name: i.label }).catch(() => {});
  save([]);
  shown();
  status("Pulled images forgotten.");
});

// The disks of the pulled images, pulling the one typed in first.
async function images(kernel) {
  const template = bundledBoot(kernel).datadisk;
  const list = saved();
  const open = new Map();
  const ref = $("image").value.trim();
  if (ref && !list.some((i) => i.ref === ref)) {
    const sum = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(ref)));
    const label = `psb-${[...sum.slice(0, 6)].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
    await resetDataDisk({ name: label }).catch(() => {});
    const disk = await openDataDisk({ name: label, template, size: 32 * 2 ** 30 });
    await relabel(disk, label);
    const stage = new Uint8Array(await (await fetch("pull.cpio")).arrayBuffer());
    // Kept storage has more room in some browsers (Firefox), and is not evicted.
    await navigator.storage?.persist?.().catch(() => {});
    await pull({
      kernel, stage, disk, ref, label, proxy: PROXY,
      setup: [...$("setup").querySelectorAll("input:checked")].map((i) => i.value),
      attach(v) {
        vm = v;
        term.reset();
        v.onOutput((b) => term.write(b));
      },
      log: (m) => status(`Pulling ${ref}: ${m}`),
    }).catch(async (e) => {
      // The disk is in the browser's storage, IndexedDB or OPFS alike: its quota is the limit.
      const q = await navigator.storage?.estimate?.().catch(() => null);
      const gb = (n) => (n / 2 ** 30).toFixed(1);
      throw q?.quota ? new Error(`${e.message} (this site may keep ${gb(q.quota)} GB here, ${gb(q.usage)} GB used)`) : e;
    });
    vm = null;
    list.push({ ref, label });
    save(list);
    shown();
    $("image").value = "";
    open.set(label, disk);
  }
  return Promise.all(list.map((i) => open.get(i.label) ?? openDataDisk({ name: i.label, template })));
}

$("form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const support = await checkSupport();
  if (!support.ok) return status(`This browser cannot run unkernel: ${support.problems.join("; ")}`);
  $("boot").disabled = true;
  try {
    status("Loading the kernel…");
    const kernel = await WebAssembly.compileStreaming(fetch("unkernel/unkernel.wasm"));
    const pulled = await images(kernel);
    status("Loading psboot…");
    const [stage1, d] = await Promise.all([
      fetch("stage1.cpio").then((r) => r.arrayBuffer()).then((b) => new Uint8Array(b)),
      disks(),
    ]);
    if (!d.length && !pulled.length && !$("samples").checked) throw new Error("nothing to boot: pick the samples, disk images or a container image");
    const end = await boot({
      kernel,
      stage1,
      disksFor,
      // A pulled image's disk has no partition type to be found by: the newest is the default.
      cmdline: [
        "psboot.menu=10",
        $("samples").checked && "psboot.url=http://psboot.web/entries.txt",
        pulled.length && `psboot.root=LABEL=${saved().at(-1).label}`,
      ].filter(Boolean).join(" "),
      opts: {
        net,
        memoryMiB: pulled.length ? 2048 : 512,
        disks: [...d, ...pulled],
        display: { width: 1024, height: 640 },
        onDisplay: (mode) => {
          screen.hidden = !mode;
          if (mode) screen.focus();
        },
      },
      // A virtio-gpu drawing through the browser's WebGL2, for what psboot boots.
      osOpts: { gl: { forwarder: false }, gpu: true },
      attach(v, what) {
        vm = v;
        term.reset();
        screen.hidden = true;
        // The screen had the focus, and keys reach the console only through the terminal's.
        term.focus();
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
