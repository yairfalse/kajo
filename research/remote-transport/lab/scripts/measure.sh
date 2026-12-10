#!/bin/sh
# One link, the whole measurement set. Prints summaries; raw samples go to OUT.
# usage: measure.sh KT_BINARY OUT_DIR LABEL LINK_SPEC [quick]
# Terminals t1 (quiet), t2 (load) and raw1 must be running behind the link.
set -u
kt=$1 out=$2 label=$3 link=$4 n=${5:-full}
mkdir -p "$out/$label"
export KT_SAMPLES="$out/$label"
N=200; C=20
[ "$n" = quick ] && { N=40; C=5; }
run() { echo "## $label: $*"; "$kt" "$link" "$@" 2>&1 | sed -E 's/[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+:[0-9]+/ADDR/g'; }
{
  run connect-bench $C
  run attach-bench t1 B $N
  run attach-bench t1 A $N
  run raw-bench raw1 $N
  run input-bench t1 $N gap=20
  run input-bench t1 $N gap=20 flood=t2
  run input-bench t1 $N gap=20 flood=t2 floodmode=A
  run input-bench t1 $N gap=20 hist=t2
  case "$link" in unix:*) ;; *) run input-bench t1 $N gap=20 bulk=268435456 ;; esac
} | tee "$out/$label/summary.txt"
