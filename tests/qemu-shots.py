"""Screenshots of a QEMU screen until the guest's psboot says it is booting:
keeps the last one before, checks it shows the menu's background colour.
TYPE=<text> types it, then Enter, when psboot asks for a passphrase.
POINT=1 points QEMU's tablet at the entry right of the highlighted one, and clicks.
With <key>,... it presses those keys once the menu has shown for a while.
Usage: qemu-shots.py <qmp socket> <serial log> <out, without extension> [<keys>]"""
import json, os, socket, struct, sys, time, zlib

qmp, serial, out = sys.argv[1:4]
keys = sys.argv[4] if len(sys.argv) > 4 else None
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
SEL = bytes.fromhex("2f6fed")


def click_next(w, h, px):
    """Moves to the right of the highlight's box, by its width, and clicks."""
    xs, ys = [], []
    i = px.find(SEL)
    while i >= 0:
        if i % 3 == 0:
            xs.append(i // 3 % w)
            ys.append(i // 3 // w)
        i = px.find(SEL, i + 1)
    if not xs:
        return False
    x, y = max(xs) + (max(xs) - min(xs)) // 2 + 10, (min(ys) + max(ys)) // 2
    abs_ = lambda axis, v, n: {"type": "abs", "data": {"axis": axis, "value": v * 0x7FFF // (n - 1)}}
    cmd("input-send-event", events=[abs_("x", x, w), abs_("y", y, h)])
    time.sleep(0.5)
    for down in (True, False):
        cmd("input-send-event", events=[{"type": "btn", "data": {"down": down, "button": "left"}}])
        time.sleep(0.1)
    print(f"{out}: clicked at {x},{y}")
    return True
json.loads(f.readline())
cmd("qmp_capabilities")
end = time.time() + 600
shots = menus = 0
typing = os.environ.get("TYPE", "")
pointing = os.environ.get("POINT") == "1"
while time.time() < end:
    log = open(serial, errors="replace").read() if os.path.exists(serial) else ""
    if "psboot: booting" in log or "Kernel panic" in log:
        break
    if typing and "psboot: Passphrase for" in log:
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
            if pointing and click_next(w, h, px):
                pointing = False
            # The keyboard's driver comes after the menu's first picture.
            if keys and menus == 4:
                for k in keys.split(","):
                    cmd("send-key", keys=[{"type": "qcode", "data": k}])
                    time.sleep(0.3)
    time.sleep(0.5)
else:
    sys.exit("no 'psboot: booting' in time")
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
