#!/bin/sh
# apt-get that does not hang a job: the runner's mirror, else Ubuntu's own; a stalled download is dropped after
# 30 s, and each step is tried three times, ten minutes each at most.
# Usage: .github/apt.sh install <packages> | download <packages> (into the current directory)
set -eu
try() {
    for n in 1 2 3; do
        timeout 600 "$@" && return
        echo "::warning::try $n of 3 failed: $*"
    done
    return 1
}
if [ ! -e /etc/apt/apt.conf.d/99ci ]; then
    src=/etc/apt/sources.list.d/ubuntu.sources
    uri="$(awk '/^URIs:/ && !/security/ {print $2; exit}' "$src" 2> /dev/null || true)"
    case "$uri" in
    *ports*) own=http://ports.ubuntu.com/ubuntu-ports/ ;;
    *) own=http://archive.ubuntu.com/ubuntu/ ;;
    esac
    if [ -n "$uri" ] && [ "$uri" != "$own" ]; then
        printf '%s\tpriority:1\n%s\tpriority:2\n' "$uri" "$own" | sudo tee /etc/apt/mirrors.txt > /dev/null
        sudo sed -i "s|^URIs: $uri\$|URIs: mirror+file:/etc/apt/mirrors.txt|" "$src"
    fi
    printf '%s\n' 'Acquire::Retries "3";' 'Acquire::http::Timeout "30";' 'Acquire::https::Timeout "30";' |
        sudo tee /etc/apt/apt.conf.d/99ci > /dev/null
    try sudo apt-get update -qq
fi
what="$1"
shift
case "$what" in
install) try sudo apt-get install -y -qq "$@" > /dev/null ;;
download) try apt-get download -qq "$@" ;;
*) exit 2 ;;
esac
