"""Types keys on a QEMU serial console once psboot's menu shows there, then
reads it until QEMU is gone.
Usage: serial-keys.py <socket> <keys, with \\x escapes>"""
import socket, sys, time

s = socket.socket(socket.AF_UNIX)
for _ in range(100):
    try:
        s.connect(sys.argv[1])
        break
    except OSError:
        time.sleep(0.1)
keys = sys.argv[2].encode().decode("unicode_escape").encode("latin-1")
seen, sent = b"", False
s.settimeout(1)
while True:
    try:
        d = s.recv(4096)
    except socket.timeout:
        continue
    if not d:
        break
    seen = (seen + d)[-8192:]
    if not sent and b"Booting the highlighted entry" in seen:
        time.sleep(1)
        s.sendall(keys)
        sent = True
sys.exit(0 if sent else "no menu on the serial console")
