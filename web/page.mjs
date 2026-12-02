// The page: unkernel's display and console for psboot and what it boots.
import { checkSupport, domCodeToLinux, openDistroDisk, openHttpDisk } from "unkernel";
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

// The sample disks (samples.json, from build.sh) first, the first one picked.
let samples = [];
fetch("samples.json")
  .then((r) => r.json())
  .then((list) => {
    samples = list;
    $("disk").prepend(...list.map((x, i) => new Option(x.title, i)));
    $("disk").value = "0";
    picked();
  })
  .catch((e) => status(`No sample disks: ${e.message}`));
const picked = () => ($("files").hidden = $("disk").value !== "files");
$("disk").addEventListener("change", picked);
picked();

async function disks() {
  if ($("disk").value === "files") {
    const files = [...$("files").files];
    if (!files.length) throw new Error("pick one or more disk images");
    return files.map(fileDisk);
  }
  // unkernel's distro images (.erofs) are disks of their own.
  const urls = samples[$("disk").value].disks;
  return Promise.all(urls.map((u) => (u.endsWith(".erofs") ? openDistroDisk(u) : openHttpDisk(u, { persist: false }))));
}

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
      opts: {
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
