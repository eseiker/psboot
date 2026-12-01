"""newc cpio from a list of entries, so device nodes need no root.

Lines on stdin: `file <path> <source> <mode>`, `dir <path> <mode>`,
`nod <path> <mode> c <major> <minor>`, `slink <path> <target>`."""
import sys

out = sys.stdout.buffer
ino = 1


def entry(name, mode, data=b"", rdev=(0, 0)):
    global ino
    name = name.lstrip("/").encode() + b"\0"
    fields = [ino, mode, 0, 0, 1, 0, len(data), 0, 0, rdev[0], rdev[1], len(name), 0]
    head = b"070701" + b"".join(b"%08X" % f for f in fields)
    out.write(head + name + b"\0" * (-(len(head) + len(name)) % 4))
    out.write(data + b"\0" * (-len(data) % 4))
    ino += 1


for line in sys.stdin:
    w = line.split()
    if not w:
        continue
    if w[0] == "file":
        entry(w[1], 0o100000 | int(w[3], 8), open(w[2], "rb").read())
    elif w[0] == "dir":
        entry(w[1], 0o040000 | int(w[2], 8))
    elif w[0] == "nod":
        entry(w[1], 0o020000 | int(w[2], 8), rdev=(int(w[4]), int(w[5])))
    elif w[0] == "slink":
        entry(w[1], 0o120777, w[2].encode())
entry("TRAILER!!!", 0)
