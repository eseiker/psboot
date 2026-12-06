// newc archives under Node, from lines `file <path> <source> <mode>` and `dir <path> <mode>`, and the stages
// the page lays over unkernel's initramfs: psboot's (stage1.cpio) and pull's (pull.cpio).
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { newc } from "./host.mjs";

export const cpio = (lines) =>
  newc(lines.map((l) => {
    const [kind, path, a, b] = l.split(" ");
    if (kind === "file") return [path, 0o100000 | parseInt(b, 8), readFileSync(a)];
    if (kind === "dir") return [path, 0o40000 | parseInt(a, 8)];
    throw new Error(`cpio: ${l}`);
  }));

const here = fileURLToPath(new URL(".", import.meta.url));
export const stage1 = (psboot) => cpio([`file psboot-init ${here}psboot-init 755`, `file bin/psboot ${psboot} 755`]);
export const pullStage = () => cpio([`file pull ${here}pull 755`, `file pull-dhcp ${here}pull-dhcp 755`]);
