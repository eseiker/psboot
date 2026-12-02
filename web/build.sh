#!/bin/bash
# The page in <out>: web/, unkernel's SDK, psboot's stage 1, and the sample
# disks in samples.json: unkernel's distros (from its release), each on a
# boot disk whose entries boot it and unkernel's base shell, and Alpine for
# arm64 with its own kernel (alpine-arm64.sh). Run `npm ci` in web/ first.
# Usage: web/build.sh <psboot for aarch64, static> <out>
#   (needs sfdisk, mkfs.ext4, curl, node, cargo, podman with arm64 emulation)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PSBOOT="$(realpath "$1")"
OUT="$(realpath -m "$2")"
UNKERNEL="$HERE/node_modules/unkernel"
VERSION="$(node -p "require('$UNKERNEL/package.json').version")"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

mkdir -p "$OUT/unkernel" "$OUT/samples" "$OUT/xterm" "$OUT/fzstd"
cp "$HERE"/node_modules/@xterm/xterm/{lib/xterm.js,css/xterm.css} "$OUT/xterm/"
cp "$HERE"/node_modules/fzstd/esm/index.mjs "$OUT/fzstd/"
cp "$HERE"/{index.html,page.mjs,host.mjs} "$OUT/"
cp "$UNKERNEL"/dist/*.mjs "$UNKERNEL"/dist/*.wasm "$OUT/unkernel/"
cp -r "$UNKERNEL/dist/_chunks" "$OUT/unkernel/"
rm -f "$OUT"/unkernel/{,_chunks/}*.d.mts
printf 'file psboot-init %s 755\nfile bin/psboot %s 755\n' "$HERE/psboot-init" "$PSBOOT" |
    cargo run -q --locked --manifest-path "$HERE/../Cargo.toml" -p psboot-test -- cpio > "$OUT/stage1.cpio"

S="$OUT/samples"
REL="https://github.com/pithings/unkernel/releases/download/v$VERSION"
curl -sSfL -o "$W/distros.json" "$REL/distros.json"
(cd "$HERE" && node --input-type=module -e "
import { bundledBoot } from 'unkernel/node';
import { readFileSync, writeFileSync } from 'node:fs';
writeFileSync('$W/base.cpio', bundledBoot(await WebAssembly.compile(readFileSync('$UNKERNEL/dist/unkernel.wasm'))).initrd);
")

# ext4 <dir> <label> <out>: <dir> as ext4, with some room.
ext4() { mkfs.ext4 -q -L "$2" -d "$1" "$3" "$(( $(du -sm "$1" | cut -f1) * 5 / 4 + 16 ))M"; }
# gpt <ext4> <out.img> <name> <type>: a GPT disk whose one partition is <ext4>.
gpt() {
    local mib=$(( $(stat -c %s "$1") / 1048576 ))
    truncate -s $(( mib + 2 ))M "$2"
    printf 'label: gpt\nstart=2048, size=%d, type=%s, name=%s\n' $(( mib * 2048 )) "$4" "$3" | sfdisk -q "$2"
    dd if="$1" of="$2" bs=1M seek=1 conv=notrunc status=none
}

# unkernel's distros: <name>.img, whose entries boot it (the newest version
# first, so it is the default) and the base shell, and <name>.erofs.
samples=()
for name in alpine debian; do
    title=$name; [ "$name" = alpine ] && title="Alpine Linux"; [ "$name" = debian ] && title=Debian
    read -r file sum version < <(node -p "const d = require('$W/distros.json').distros.find((d) => d.name === '$name');
        [d.file, d.sha256, d.image.split('-')[1]].join(' ')")
    curl -sSfL -o "$S/$file" "$REL/$file"
    echo "$sum  $S/$file" | sha256sum -c --quiet
    R="$W/$name"
    mkdir -p "$R/loader/entries"
    cp "$UNKERNEL/dist/unkernel.wasm" "$W/base.cpio" "$R/"
    entry() { printf 'title %s\nversion %s\nlinux /unkernel.wasm\ninitrd /base.cpio\noptions console=hvc0 rdinit=/init%s\n' "$2" "$3" "$4" > "$R/loader/entries/$1.conf"; }
    entry "$name" "$title" "$version" ""
    entry shell "unkernel shell" 0 " kw.root=base"
    ext4 "$R" "psboot-$name" "$W/$name.ext4"
    gpt "$W/$name.ext4" "$S/$name.img" "psboot-$name" 0FC63DAF-8483-4772-8E79-3D69D8477DE4
    samples+=("{\"title\": \"$title $version (unkernel's image)\", \"disks\": [\"samples/$name.img\", \"samples/$file\"]}")
done

# Alpine for arm64, with its own kernel and initramfs.
mkdir "$W/arm64"
bash "$HERE/alpine-arm64.sh" "$W/arm64"
gpt "$W/arm64/root.ext4" "$S/alpine-arm64.img" alpine-arm64 B921B045-1DF0-41C3-AF44-4C6F280D3FAE
samples+=("{\"title\": \"Alpine Linux $(cat "$W/arm64/release") for arm64 (its own initramfs)\", \"disks\": [\"samples/alpine-arm64.img\"]}")

(IFS=,; echo "[${samples[*]}]") | node -e 'process.stdout.write(JSON.stringify(JSON.parse(require("fs").readFileSync(0, "utf8")), null, 1))' > "$OUT/samples.json"
ls -lR "$OUT"
