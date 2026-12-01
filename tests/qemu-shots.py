"""Screenshots of a QEMU screen until the guest's kboot says it is booting:
keeps the last one before, checks it shows the menu's background colour.
TYPE=<text> types it, then Enter, when kboot asks for a passphrase.
Usage: qemu-shots.py <qmp socket> <serial log> <out, without extension>"""
import json, os, socket, struct, sys, time, zlib

qmp, serial, out = sys.argv[1:4]
for _ in range(100):
    if os.path.exists(qmp):
        break
    time.sleep(0.1)
s = socket.socket(socket.AF_UNIX)
s.connect(qmp)
f = s.makefile("rw")


def cmd(c, **a):
    f.write(json.dumps({"execute": c, "arguments": a}) + "\n")
    f.flush()
    while "return" not in (r := json.loads(f.readline())) and "error" not in r:
        pass
    return r


def ppm(path):
    d = open(path, "rb").read()
    parts = d.split(maxsplit=4)
    w, h = int(parts[1]), int(parts[2])
    return w, h, parts[4][-w * h * 3 :]


BG = bytes.fromhex("0f1216")
json.loads(f.readline())
cmd("qmp_capabilities")
end = time.time() + 600
shots = menus = 0
typing = os.environ.get("TYPE", "")
while time.time() < end:
    log = open(serial, errors="replace").read() if os.path.exists(serial) else ""
    if "kboot: booting" in log or "Kernel panic" in log:
        break
    if typing and "kboot: Passphrase for" in log:
        # Once the prompt reads the keyboard.
        time.sleep(2)
        for c in typing:
            cmd("send-key", keys=[{"type": "qcode", "data": {" ": "spc"}.get(c, c)}])
            time.sleep(0.05)
        cmd("send-key", keys=[{"type": "qcode", "data": "ret"}])
        typing = ""
    n = out + ".next.ppm"
    if "error" not in cmd("screendump", filename=n):
        shots += 1
        w, h, px = ppm(n)
        if px[:3] == BG:
            menus += 1
            os.replace(n, out + ".ppm")
    time.sleep(0.5)
else:
    sys.exit("no 'kboot: booting' in time")
if os.path.exists(out + ".next.ppm"):
    # Without a menu, the last screen shows what was there instead.
    (os.remove if menus else lambda n: os.replace(n, out + ".ppm"))(out + ".next.ppm")
print(f"{out}: {menus} of {shots} screenshots show the menu")


def png(path, w, h, rgb):
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    rows = b"".join(b"\0" + rgb[y * w * 3 : (y + 1) * w * 3] for y in range(h))
    head = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    open(path, "wb").write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


if os.path.exists(out + ".ppm"):
    w, h, px = ppm(out + ".ppm")
    png(out + ".png", w, h, px)
    os.remove(out + ".ppm")
if not menus:
    sys.exit(f"{out}: no menu on the screen ({out}.png is the last screen)")
