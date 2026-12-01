#!/bin/bash
# The page in <out>: web/, unkernel's SDK, psboot's stage 1, and a demo disk
# whose entries boot unkernel's Alpine (alpine.erofs, from unkernel's
# release) and its base shell. Run `npm ci` in web/ first.
# Usage: web/build.sh <psboot for aarch64, static> <out>   (needs sfdisk, mkfs.ext4, curl, node, cargo)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PSBOOT="$(realpath "$1")"
OUT="$(realpath -m "$2")"
UNKERNEL="$HERE/node_modules/unkernel"
VERSION="$(node -p "require('$UNKERNEL/package.json').version")"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT

mkdir -p "$OUT/unkernel" "$OUT/demo" "$OUT/xterm" "$OUT/fzstd"
cp "$HERE"/node_modules/@xterm/xterm/{lib/xterm.js,css/xterm.css} "$OUT/xterm/"
cp "$HERE"/node_modules/fzstd/esm/index.mjs "$OUT/fzstd/"
cp "$HERE"/{index.html,page.mjs,host.mjs} "$OUT/"
cp "$UNKERNEL"/dist/*.mjs "$UNKERNEL"/dist/*.wasm "$OUT/unkernel/"
cp -r "$UNKERNEL/dist/_chunks" "$OUT/unkernel/"
rm -f "$OUT"/unkernel/{,_chunks/}*.d.mts
printf 'file psboot-init %s 755\nfile bin/psboot %s 755\n' "$HERE/psboot-init" "$PSBOOT" |
    cargo run -q --locked --manifest-path "$HERE/../Cargo.toml" -p psboot-test -- cpio > "$OUT/stage1.cpio"

# The demo disk: one GPT partition (Linux data) with the entries.
R="$W/root"
mkdir -p "$R/loader/entries"
cp "$UNKERNEL/dist/unkernel.wasm" "$R/"
(cd "$HERE" && node --input-type=module -e "
import { bundledBoot } from 'unkernel/node';
import { readFileSync, writeFileSync } from 'node:fs';
writeFileSync('$R/base.cpio', bundledBoot(await WebAssembly.compile(readFileSync('$R/unkernel.wasm'))).initrd);
")
# The newest version first: Alpine is the default.
entry() { printf 'title %s\nversion %s\nlinux /unkernel.wasm\ninitrd /base.cpio\noptions console=hvc0 rdinit=/init%s\n' "$2" "$3" "$4" > "$R/loader/entries/$1.conf"; }
entry alpine "Alpine Linux" 3.24 ""
entry shell "unkernel shell" 0 " kw.root=base"
mkfs.ext4 -q -L psboot-demo -d "$R" "$W/part.img" 24M
truncate -s 26M "$OUT/demo/boot.img"
echo 'label: gpt
start=2048, size=49152, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=psboot-demo' | sfdisk -q "$OUT/demo/boot.img"
dd if="$W/part.img" of="$OUT/demo/boot.img" bs=512 seek=2048 conv=notrunc status=none

REL="https://github.com/pithings/unkernel/releases/download/v$VERSION"
curl -sSfL -o "$W/distros.json" "$REL/distros.json"
curl -sSfL -o "$OUT/demo/alpine.erofs" "$REL/alpine.erofs"
sum="$(node -p "require('$W/distros.json').distros.find((d) => d.name === 'alpine').sha256")"
echo "$sum  $OUT/demo/alpine.erofs" | sha256sum -c --quiet
ls -lR "$OUT"
