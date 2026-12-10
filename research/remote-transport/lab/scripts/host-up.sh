#!/bin/sh
# Starts a private lab host: three terminals, a raw baseline and both gateways.
# usage: host-up.sh BIN_DIR NATIVE_HOST NEW_ROOT QUIC_BIND "GRANT LINES" [gateway options...]
# NEW_ROOT must not exist. Starts only its own processes; their PIDs go to NEW_ROOT/pids.
set -eu
bin=$1 native=$2 root=$3 bind=$4 grants=$5
shift 5
mkdir -m 700 "$root" "$root/ids"
printf '%s\n' "$grants" > "$root/grants"
chmod 600 "$root/grants"
: > "$root/pids"
for t in t1 t2 t3; do
  mkdir -m 700 "$root/$t"
  setsid nohup "$native" serve "$root/$t" > "$root/$t.log" 2>&1 < /dev/null &
  echo $! >> "$root/pids"
done
mkdir -m 700 "$root/raw1"
setsid nohup "$bin/raw-host" "$root/raw1" > "$root/raw1.log" 2>&1 < /dev/null &
echo $! >> "$root/pids"
setsid nohup "$bin/kt-gateway" quic "$root" "$bind" "$root/ids" "$@" > "$root/quic.log" 2>&1 < /dev/null &
echo $! >> "$root/pids"
setsid nohup "$bin/kt-gateway" iroh "$root" "$root/ids" "$@" > "$root/iroh.log" 2>&1 < /dev/null &
echo $! >> "$root/pids"
sleep 3
sed 's/incarnation=[0-9a-f]*/incarnation=(hidden)/' "$root/t1.log"
cat "$root/quic.log" "$root/iroh.log"
