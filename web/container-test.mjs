// A container image booted the way the page does it, under Node: a registry
// on localhost serves a two-layer arm64 image (gzip and zstd, with
// whiteouts), pull unpacks it onto an empty disk, and psboot boots the
// entry it wrote. What is not what its digest names is refused. Needs tar,
// cargo.
// Usage: node container-test.mjs <psboot for aarch64, static>
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { gzipSync, zstdCompressSync } from "node:zlib";
import { bundledBoot, createImageFromKwsparse, openDisk } from "unkernel/node";
import { pull, relabel } from "./container.mjs";
import { boot } from "./host.mjs";

const here = fileURLToPath(new URL(".", import.meta.url));
const w = mkdtempSync(join(tmpdir(), "psboot-container-"));
const cpio = (lines) =>
  execFileSync("cargo", ["run", "-q", "--locked", "--manifest-path", join(here, "../Cargo.toml"), "-p", "psboot-test", "--", "cpio"], {
    input: lines.join("\n"),
    maxBuffer: 1 << 26,
  });
const kernel = await WebAssembly.compile(readFileSync(fileURLToPath(import.meta.resolve("unkernel/unkernel.wasm"))));
const stage1 = cpio([`file psboot-init ${join(here, "psboot-init")} 755`, `file bin/psboot ${process.argv[2]} 755`]);
const stage = cpio([`file pull ${join(here, "pull")} 755`, `file pull-dhcp ${join(here, "pull-dhcp")} 755`]);

// The image's initramfs says what its root holds.
writeFileSync(join(w, "init"), `#!/bin/busybox sh
export PATH=/bin
mount -t proc proc /proc
mount -t devtmpfs devtmpfs /dev
mkdir /r
for a in $(cat /proc/cmdline); do case $a in root=*) r=\${a#root=} ;; esac; done
mount -o ro "$r" /r
echo "etc: $(ls /r/etc | tr '\\n' ' ')keep=$(cat /r/etc/keep) x: $(ls /r/opt/x | tr '\\n' ' ')$(grep ^root: /r/etc/shadow) autologin: $(grep -l 'autologin root' /r/etc/systemd/system/*/psboot.conf | wc -l) $(grep -c '^GSK_RENDERER=gl$' /r/etc/environment) env"
echo "big: $(sha256sum /r/opt/big | cut -c1-16) $(cat $(find /r/opt/long -name name))"
echo "booted: $(cat /proc/cmdline)"
poweroff -f
`);
const put = (dir, path, data) => (mkdirSync(dirname(join(w, dir, path)), { recursive: true }), writeFileSync(join(w, dir, path), data));
const image = Buffer.alloc(64);
image.write("ARM\x64", 0x38, "latin1");
put("lower", "usr/lib/modules/1.0/vmlinuz", gzipSync(image));
put("lower", "usr/lib/modules/1.0/initramfs.img", zstdCompressSync(Buffer.concat([bundledBoot(kernel).initrd, cpio([`file init ${join(w, "init")} 755`])])));
put("lower", "etc/shadow", "root:!locked:20000::::::\n");
put("lower", "etc/old", "gone\n");
put("lower", "etc/keep", "lower\n");
put("lower", "opt/x/a", "gone\n");
put("upper", "etc/.wh.old", "");
put("upper", "etc/keep", "upper\n");
put("upper", "etc/new", "new\n");
put("upper", "opt/x/.wh..wh..opq", "");
put("upper", "opt/x/b", "b\n");
// Many zstd blocks, which reach the stream in many chunks.
const big = Buffer.concat(Array.from({ length: 12288 }, (_, i) => createHash("sha256").update(String(i)).digest()).flatMap((d) => [d, Buffer.from(d.toString("hex"))]));
put("upper", "opt/big", big);
put("upper", `opt/${"long/".repeat(30)}name`, "long\n");
const tar = (dir, ...opts) => execFileSync("tar", [...opts, "--numeric-owner", "--owner=0", "--group=0", "-C", join(w, dir), "-cf", "-", "."], { maxBuffer: 1 << 28 });
// pax headers with no name, as ostree writes them.
const unnamed = (t) => {
  for (let o = 0; o + 512 <= t.length; o += 512 + Math.ceil(parseInt(t.toString("latin1", o + 124, o + 136), 8) / 512) * 512 || 512) {
    if (t[o + 156] !== 0x78) continue;
    t.fill(0, o, o + 100).fill(0x20, o + 148, o + 156);
    t.write(`${t.subarray(o, o + 512).reduce((a, x) => a + x, 0).toString(8).padStart(6, "0")}\0`, o + 148, "latin1");
  }
  return t;
};

// The registry: an index with an amd64 and an arm64 image.
const blobs = new Map();
const add = (type, data) => {
  const digest = `sha256:${createHash("sha256").update(data).digest("hex")}`;
  blobs.set(digest, data);
  return { mediaType: type, digest, size: data.length };
};
const layers = [
  add("application/vnd.oci.image.layer.v1.tar+gzip", gzipSync(tar("lower"))),
  add("application/vnd.oci.image.layer.v1.tar+zstd", zstdCompressSync(unnamed(tar("upper", "--format=pax")))),
];
const config = add("application/vnd.oci.image.config.v1+json", Buffer.from("{}"));
const arm64 = add("application/vnd.oci.image.manifest.v1+json",
  Buffer.from(JSON.stringify({ schemaVersion: 2, mediaType: "application/vnd.oci.image.manifest.v1+json", config, layers })));
const index = Buffer.from(JSON.stringify({ schemaVersion: 2, mediaType: "application/vnd.oci.image.index.v1+json", manifests: [
  { ...arm64, digest: `sha256:${"0".repeat(64)}`, platform: { os: "linux", architecture: "amd64" } },
  { ...arm64, platform: { os: "linux", architecture: "arm64" } },
] }));
// And an image with no index, for amd64 only.
const amd64 = Buffer.from(JSON.stringify({ schemaVersion: 2, mediaType: "application/vnd.oci.image.manifest.v1+json",
  config: add("application/vnd.oci.image.config.v1+json", Buffer.from('{"architecture":"amd64","os":"linux"}')), layers }));
// And one of the first layer only, for badlayer.
const one = Buffer.from(JSON.stringify({ schemaVersion: 2, mediaType: "application/vnd.oci.image.manifest.v1+json", config, layers: [layers[0]] }));
const server = createServer((req, res) => {
  const m = /^\/docker\.io\/v2\/library\/(testos|amd64os|badmanifest|badlayer)\/(manifests|blobs)\/(.+)$/.exec(req.url);
  const body = m?.[3] === "latest" ? { amd64os: amd64, badlayer: one }[m[1]] ?? index : m && blobs.get(m[3]);
  // badmanifest's arm64 manifest and badlayer's layer are of the right size, and not what their digests name.
  if (body && [`badmanifest ${arm64.digest}`, `badlayer ${layers[0].digest}`].includes(`${m[1]} ${m[3]}`))
    return res.writeHead(200).end(Buffer.concat([body.subarray(1), body.subarray(0, 1)]));
  const from = Number(/^bytes=(\d+)-$/.exec(req.headers.range ?? "")?.[1] ?? 0);
  // The first download of the biggest layer is cut halfway.
  if (body && m[3] === layers[1].digest && !cut++)
    return res.writeHead(200, { "content-length": body.length }).write(body.subarray(0, body.length >> 1), () => res.destroy());
  if (from) return res.writeHead(206).end(body.subarray(from));
  res.writeHead(body ? 200 : 404).end(body ?? "");
});
let cut = 0;
await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
const proxy = `http://127.0.0.1:${server.address().port}`;

const fails = [];
const check = (ok, what) => (ok ? console.log(`\nok: ${what}`) : fails.push(what));
let out = "";
const show = (vm) => vm.onOutput((b) => ((out += new TextDecoder().decode(b)), process.stdout.write(b)));

console.log("\n=== pull");
await createImageFromKwsparse(join(w, "disk.img"), bundledBoot(kernel).datadisk);
const disk = await openDisk(join(w, "disk.img"));
await relabel(disk, "psb-test");
// The browser's disk stores only what a flush saves: count the writes after it.
let flushes = 0;
let unsaved = 0;
const watched = new Proxy(disk, {
  get(d, k) {
    if (["write", "discard", "writeZeroes"].includes(k) && d[k]) return (...a) => (unsaved++, d[k](...a));
    if (k === "flush") return () => ((flushes++, (unsaved = 0)), d.flush?.());
    const v = d[k];
    return typeof v === "function" ? v.bind(d) : v;
  },
});
let pulled = null;
try {
  pulled = await pull({ kernel, stage, disk: watched, ref: "testos", proxy, label: "psb-test", title: "Test OS", attach: show, log: console.log });
} catch (e) {
  console.log(e.message);
}
const other = await pull({ kernel, stage, disk, ref: "amd64os", proxy, label: "psb-test" }).catch((e) => e.message);
const badManifest = await pull({ kernel, stage, disk, ref: "badmanifest", proxy, label: "psb-test" }).catch((e) => e.message);
const badLayer = await pull({ kernel, stage, disk, ref: "badlayer", proxy, label: "psb-test", attach: show }).catch((e) => e.message);
server.close();
check(other === "amd64os is for amd64 only, not arm64", "an image for another architecture is refused before it is pulled");
check(badManifest === `${arm64.digest}: the registry sent something else`, "a manifest that is not what its digest names is refused");
check(badLayer === `badlayer was not unpacked: ${layers[0].digest}: the registry sent something else`,
  "a layer that is not what its digest names is not unpacked, and the pull fails");
check(pulled === arm64.digest, "pull unpacks the arm64 image of an index onto the disk");
check(cut === 2, "a download cut halfway goes on where it stopped");
check(flushes > 1 && !unsaved, "the disk is saved between layers and after the last write");
if (!pulled) (console.log(`\nFAILED: ${fails.join("; ")}`), process.exit(1));

console.log("\n=== boot");
out = "";
await boot({ kernel, stage1, cmdline: "psboot.root=LABEL=psb-test psboot.entry=container", opts: { memoryMiB: 256, disks: [disk] }, attach: (vm) => show(vm) });
check(/booted: .*root=\/dev\/wda rw enforcing=0 fsck.mode=skip/.test(out), "psboot boots the entry pull wrote, root= by its node");
check(/etc: environment keep new shadow systemd keep=upper /.test(out), "upper layers win, and .wh. files remove what is below");
check(/autologin: 2 1 env/.test(out), "the consoles log in as root; GNOME draws right on the page's GPU");
check(/x: b root::20000:/.test(out), "an opaque directory hides what is below; root has no password");
check(out.includes(`big: ${createHash("sha256").update(big).digest("hex").slice(0, 16)}`), "a zstd layer of many blocks unpacks intact");
check(/big: \S+ long/.test(out), "a pax header with no name gives a long path");

rmSync(w, { recursive: true, force: true });
if (fails.length) {
  console.log(`\nFAILED: ${fails.join("; ")}`);
  process.exit(1);
}
