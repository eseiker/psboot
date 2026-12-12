#!/bin/bash
# The page in <out>: web/, unkernel's SDK, psboot's stage 1, the stage that
# unpacks container images (pull.cpio), network entries for unkernel's
# distros (from its release), and the sample disks in samples.json: Alpine
# for arm64 with its own kernel (alpine-arm64.sh). Run `npm ci` in web/ first.
# Usage: web/build.sh <psboot for aarch64, static, with the cargo feature handoff> <out>
#   REGISTRY_PROXY=<proxy URL, default registry-proxy/url>, GITHUB_REPOSITORY=<owner/repo> for the Source link
#   (default Cargo.toml's repository)
#   (needs sfdisk, mkfs.ext4, curl, node, podman with arm64 emulation)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PSBOOT="$(realpath "$1")"
OUT="$(realpath -m "$2")"
REGISTRY_PROXY="${REGISTRY_PROXY:-$(cat "$HERE/registry-proxy/url")}"
if [ -n "${GITHUB_REPOSITORY:-}" ]; then
    SOURCE="${GITHUB_SERVER_URL:-https://github.com}/$GITHUB_REPOSITORY"
else
    SOURCE="$(sed -n 's/^repository = "\(.*\)"$/\1/p' "$HERE/../Cargo.toml")"
fi
UNKERNEL="$HERE/node_modules/unkernel"
VERSION="$(node -p 'require(process.argv[1]).version' "$UNKERNEL/package.json")"
# unkernel's release's distros.json, which names the sample disks' sha256s: bumped with unkernel in package.json.
DISTROS_SHA256=554f32e33ef7ef61e9076c16dc86c3a6911f43fe7097c660376d00852fd9fcb6
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

mkdir -p "$OUT/unkernel" "$OUT/samples" "$OUT/xterm" "$OUT/fzstd"
cp "$HERE"/node_modules/@xterm/xterm/{lib/xterm.js,css/xterm.css} "$OUT/xterm/"
cp "$HERE"/node_modules/fzstd/esm/index.mjs "$OUT/fzstd/"
cp "$HERE"/{index.html,page.mjs,host.mjs,container.mjs} "$OUT/"
node -e 'process.stdout.write(JSON.stringify({ proxy: process.argv[1], source: process.argv[2] }) + "\n")' \
    "$REGISTRY_PROXY" "$SOURCE" > "$OUT/config.json"
cp "$UNKERNEL"/dist/*.mjs "$UNKERNEL"/dist/*.wasm "$OUT/unkernel/"
cp -r "$UNKERNEL/dist/_chunks" "$OUT/unkernel/"
rm -f "$OUT"/unkernel/{,_chunks/}*.d.mts

S="$OUT/samples"
REL="https://github.com/pithings/unkernel/releases/download/v$VERSION"
curl -sSfL -o "$W/distros.json" "$REL/distros.json"
echo "$DISTROS_SHA256  $W/distros.json" | sha256sum -c --quiet
(cd "$HERE" && node --input-type=module -e '
import { bundledBoot } from "unkernel/node";
import { readFileSync, writeFileSync } from "node:fs";
import { pullStage, stage1 } from "./cpio.mjs";
const [out, psboot, w, wasm] = process.argv.slice(1);
writeFileSync(`${out}/stage1.cpio`, stage1(psboot));
writeFileSync(`${out}/pull.cpio`, pullStage());
writeFileSync(`${w}/base.cpio`, bundledBoot(await WebAssembly.compile(readFileSync(wasm))).initrd);
' "$OUT" "$PSBOOT" "$W" "$UNKERNEL/dist/unkernel.wasm")

# ext4 <dir> <label> <out>: <dir> as ext4, with some room.
ext4() { mkfs.ext4 -q -L "$2" -d "$1" "$3" "$(( $(du -sm "$1" | cut -f1) * 5 / 4 + 16 ))M"; }
# gpt <ext4> <out.img> <name> <type>: a GPT disk whose one partition is <ext4>.
gpt() {
    local mib=$(( $(stat -c %s "$1") / 1048576 ))
    truncate -s $(( mib + 2 ))M "$2"
    printf 'label: gpt\nstart=2048, size=%d, type=%s, name=%s\n' $(( mib * 2048 )) "$4" "$3" | sfdisk -q "$2"
    dd if="$1" of="$2" bs=1M seek=1 conv=notrunc status=none
}

# unkernel's distros as network entries (entries.txt, which psboot reads
# from the page over HTTP): one for each (web.image= names the distro image
# the page attaches when it boots) and one for the base shell.
mkdir -p "$OUT/loader/entries"
cp "$W/base.cpio" "$OUT/"
: > "$OUT/entries.txt"
entry() {
    printf 'title %s\nversion %s\nlinux /unkernel/unkernel.wasm\ninitrd /base.cpio\noptions console=hvc0 rdinit=/init%s\n' \
        "$2" "$3" "$4" > "$OUT/loader/entries/$1.conf"
    echo "loader/entries/$1.conf" >> "$OUT/entries.txt"
}
for name in alpine debian; do
    title=$name; [ "$name" = alpine ] && title="Alpine Linux"; [ "$name" = debian ] && title=Debian
    read -r file sum version < <(node -p 'const d = require(process.argv[1]).distros.find((d) => d.name === process.argv[2]);
        [d.file, d.sha256, d.image.split("-")[1]].join(" ")' "$W/distros.json" "$name")
    curl -sSfL -o "$S/$file" "$REL/$file"
    echo "$sum  $S/$file" | sha256sum -c --quiet
    entry "$name" "$title" "$version" " web.image=samples/$file"
done
entry shell "unkernel shell" 0 " kw.root=base"

# Alpine for arm64, with its own kernel and initramfs.
mkdir "$W/arm64"
bash "$HERE/alpine-arm64.sh" "$W/arm64"
gpt "$W/arm64/root.ext4" "$S/alpine-arm64.img" alpine-arm64 B921B045-1DF0-41C3-AF44-4C6F280D3FAE

echo '["samples/alpine-arm64.img"]' > "$OUT/samples.json"
ls -lR "$OUT"
