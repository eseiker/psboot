#!/bin/sh
# U-Boot's EFI variables back to psboot, which puts DIR/ubootefi.var on the
# next boot's ESP. psboot-efivars.service saves them at shutdown.
#   efivars setup DIR  installs that service in /run (psboot runs it in the initrd)
#   efivars save DIR   its ExecStop: VarToFile without its 4 attribute bytes
#   as init= (DIR/init on the root): setup, then psboot.init= or /sbin/init
v=/sys/firmware/efi/efivars/VarToFile-b2ac5fc9-92b7-4acd-aeac-11e818c3130c
setup() {
  mkdir -p /run/psboot /run/systemd/system/multi-user.target.wants || return
  cp "$0" /run/psboot/efivars
  cat > /run/systemd/system/psboot-efivars.service <<EOT
[Unit]
Description=Save U-Boot's EFI variables for psboot
ConditionPathExists=$v
RequiresMountsFor=$1 /sys/firmware/efi/efivars

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=true
ExecStop=/bin/sh /run/psboot/efivars save $1
EOT
  ln -sf ../psboot-efivars.service /run/systemd/system/multi-user.target.wants/
}
case $1 in
setup) setup "$2" ;;
save)
  d=$2
  [ -e "$v" ] || exit 0
  m= o=
  w() { mkdir -p "$d" 2>/dev/null && touch "$d/ubootefi.new" 2>/dev/null; }
  if ! w; then
    m=$(findmnt -no TARGET -T "${d%/*}") || exit 1
    if mount -o remount,rw,bind "$m" 2>/dev/null && w; then
      o=bind
    else
      mount -o remount,rw "$m" && w || exit 1
    fi
  fi
  cat "$v" | tail -c +5 > "$d/ubootefi.new" && [ -s "$d/ubootefi.new" ] && mv "$d/ubootefi.new" "$d/ubootefi.var"
  r=$?
  [ -z "$m" ] || mount -o "remount,ro${o:+,$o}" "$m"
  exit $r
  ;;
*)
  [ $$ != 1 ] || setup "${0%/*}"
  init=/sbin/init
  set -f
  for a in $(cat /proc/cmdline); do
    case $a in psboot.init=*) init=${a#*=} ;; esac
  done
  exec "$init" "$@"
  ;;
esac
