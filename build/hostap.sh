#!/bin/bash
# Static wpa_supplicant (the Wi-Fi plugin's) and hostapd (its test's access
# point) from hostap's releases: nl80211 through libnl, OpenSSL for WPA2 and
# WPA3 (SAE). Needs a compiler, pkg-config, and static libnl and OpenSSL
# (Debian and Ubuntu: libnl-3-dev libnl-genl-3-dev libssl-dev, and libzstd-dev
# zlib1g-dev where OpenSSL compresses).
# Usage: build/hostap.sh <out> [<source tarball with hostapd/ and wpa_supplicant/>]
set -euo pipefail

V=2.12
declare -A SHA256=(
    [wpa_supplicant]=08e23937e16d0155e55cab2b51f51fbe10d80a1aa91c4e15442645059b737ef6
    [hostapd]=f43502561c28ba47ab77e18e1a973d07361c68cc8b14178e619bd5796b70eabd
)
OUT="$(realpath -m "$1")"
W="$(mktemp -d)"
trap 'rm -rf "$W"' EXIT
mkdir -p "$OUT" "$W/src"
if [ -n "${2:-}" ]; then
    tar -xf "$2" -C "$W/src" --strip-components=1
else
    for p in wpa_supplicant hostapd; do
        curl -sSfL "https://w1.fi/releases/$p-$V.tar.gz" -o "$W/$p.tar.gz"
        sha256sum -c --quiet <<<"${SHA256[$p]}  $W/$p.tar.gz"
        tar -xzf "$W/$p.tar.gz" -C "$W/src" --strip-components=1
    done
fi
common=(CONFIG_DRIVER_NL80211=y CONFIG_LIBNL32=y CONFIG_TLS=openssl CONFIG_SAE=y CONFIG_IEEE80211W=y CONFIG_CTRL_IFACE=y)
printf '%s\n' "${common[@]}" CONFIG_SME=y CONFIG_NO_CONFIG_WRITE=y > "$W/src/wpa_supplicant/.config"
printf '%s\n' "${common[@]}" > "$W/src/hostapd/.config"
# A compiler that links with what OpenSSL itself needs, last.
printf '#!/bin/sh\ncase " $* " in *" -c "*) exec cc "$@" ;; esac\nexec cc "$@" %s -lpthread -lm -ldl\n' \
    "$(pkg-config --static --libs libcrypto)" > "$W/cc"
chmod +x "$W/cc"
for p in wpa_supplicant hostapd; do
    # glibc warns of getaddrinfo and dlopen in a static binary; neither is used.
    LDFLAGS=-static make -s -C "$W/src/$p" -j"$(nproc)" CC="$W/cc" "$p" > "$W/$p.log" 2>&1 ||
        { tail -30 "$W/$p.log"; exit 1; }
    strip -o "$OUT/$p" "$W/src/$p/$p"
done
ls -l "$OUT"
