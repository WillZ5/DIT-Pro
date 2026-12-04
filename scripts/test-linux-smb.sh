#!/usr/bin/env bash
# Optional local SMB integration check. Run as root on a Linux test workstation.
set -euo pipefail
if [[ $EUID -ne 0 || $# -ne 1 || ! -x $1 ]]; then
  echo "Usage: sudo scripts/test-linux-smb.sh /path/to/dit-nas" >&2
  exit 2
fi
worker=$(realpath -- "$1")
exec unshare --net --mount --ipc --pid --fork --kill-child --mount-proc --propagation private bash -s -- "$worker" <<'SMB_TEST'
set -euo pipefail
worker="$1"
ip link set lo up
root=$(mktemp -d /tmp/dit-smb.XXXXXXXX)
# The directory on the host stays empty. Only this mount namespace sees the test data.
mount -t tmpfs -o size=64M,nodev,nosuid tmpfs "$root"
cleanup() {
  if mountpoint -q "$root/mounted"; then umount "$root/mounted"; fi
  if [[ -n ${server:-} ]]; then
    kill "$server" 2>/dev/null || true
    wait "$server" 2>/dev/null || true
  fi
  # Samba helper processes exit with this PID namespace.
  umount -l "$root"
  rmdir "$root"
}
trap cleanup EXIT

mkdir -p "$root"/{source,share,mounted,state} "$root"/samba/{private,lock,state,cache,pid,ncalrpc}
chmod 0755 "$root"
chmod 0777 "$root/share"
cat > "$root/smb.conf" <<CONF
[global]
  workgroup = WORKGROUP
  security = user
  map to guest = Bad User
  interfaces = lo
  bind interfaces only = yes
  smb ports = 1445
  server min protocol = SMB3_11
  disable netbios = yes
  logging = file
  log file = $root/samba/smb.log
  private dir = $root/samba/private
  lock directory = $root/samba/lock
  state directory = $root/samba/state
  cache directory = $root/samba/cache
  pid directory = $root/samba/pid
  ncalrpc dir = $root/samba/ncalrpc
[footage]
  path = $root/share
  guest only = yes
  guest ok = yes
  read only = no
CONF
setsid smbd --foreground --no-process-group --configfile="$root/smb.conf" &
server=$!
for _ in $(seq 1 50); do
  kill -0 "$server"
  if ss -ltn | grep -q ':1445 '; then break; fi
  sleep .2
done

mount -t cifs //127.0.0.1/footage "$root/mounted" -o guest,vers=3.1.1,port=1445,nosuid,nodev,noexec
findmnt -n -o FSTYPE,SOURCE "$root/mounted"
dd if=/dev/urandom of="$root/source/clip.bin" bs=64K count=64 status=none
"$worker" offload "$root/source" "$root/mounted/A001" "$root/state/test.db"
"$worker" verify "$root/mounted/A001"
cmp "$root/source/clip.bin" "$root/share/A001/clip.bin"
sha256sum "$root/source/clip.bin" "$root/share/A001/clip.bin"
SMB_TEST
