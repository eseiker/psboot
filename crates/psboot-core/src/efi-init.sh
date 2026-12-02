#!/bin/sh
# psboot's init= on a system started by U-Boot: systemd saves U-Boot's EFI
# variables next to this file at shutdown, where psboot reads them on the next
# boot. Then the system's own init (psboot.init=, else /sbin/init) starts.
d=${0%/*}
v=/sys/firmware/efi/efivars/VarToFile-b2ac5fc9-92b7-4acd-aeac-11e818c3130c
if [ "$1" = save ]; then
  [ -e "$v" ] || exit 0
  m= o=
  if ! touch "$d/ubootefi.new" 2>/dev/null; then
    m=$(findmnt -no TARGET -T "$d") || exit 1
    if mount -o remount,rw,bind "$m" 2>/dev/null && touch "$d/ubootefi.new" 2>/dev/null; then
      o=bind
    else
      mount -o remount,rw "$m" || exit 1
    fi
  fi
  cat "$v" | tail -c +5 > "$d/ubootefi.new" && [ -s "$d/ubootefi.new" ] && mv "$d/ubootefi.new" "$d/ubootefi.var"
  r=$?
  [ -z "$m" ] || mount -o "remount,ro${o:+,$o}" "$m"
  exit $r
fi
init=/sbin/init
set -f
for a in $(cat /proc/cmdline); do
  case $a in psboot.init=*) init=${a#*=} ;; esac
done
if [ $$ = 1 ] && mkdir -p /run/systemd/system/multi-user.target.wants 2>/dev/null; then
  cat > /run/systemd/system/psboot-efivars.service <<EOF
[Unit]
Description=Save U-Boot's EFI variables for psboot
ConditionPathExists=$v
RequiresMountsFor=$d /sys/firmware/efi/efivars

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=true
ExecStop=/bin/sh $d/init save
EOF
  ln -sf ../psboot-efivars.service /run/systemd/system/multi-user.target.wants/
fi
exec "$init" "$@"
