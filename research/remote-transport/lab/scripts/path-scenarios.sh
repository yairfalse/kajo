#!/bin/sh
# Path changes and outages against one terminal, through the userspace shaper.
# usage: path-scenarios.sh BIN_DIR "LINK_SPEC_VIA_SHAPER" SHAPER_LISTEN UPSTREAM TERMINAL WORK_DIR
# The link spec must dial SHAPER_LISTEN. Prints one merged, timestamped transcript.
# What each step shows is in results/README.md.
set -u
bin=$1 link=$2 listen=$3 upstream=$4 term=$5 work=$6
mkdir -p "$work"
rm -f "$work/nl.in" "$work/kt.in"
mkfifo "$work/nl.in" "$work/kt.in"
: > "$work/kt.out"
"$bin/netlab" "$listen" "$upstream" delay=10 < "$work/nl.in" > "$work/nl.out" 2>&1 &
nl=$!
exec 3> "$work/nl.in"
sleep 0.3
"$bin/kt" "$link" repl < "$work/kt.in" >> "$work/kt.out" 2>&1 &
kt=$!
exec 4> "$work/kt.in"
k() { echo "$*" >&4; sleep "${pause:-0.4}"; }
n() { echo "$*" >&3; echo "         [path] $*" >> "$work/kt.out"; sleep 0.2; }
note() { echo "         == $*" >> "$work/kt.out"; }
m="m$$"

note "baseline"
k "inspect $term"; k "watch $term"; k "say $term KTM=$m"; k "ping $term 10"; k "status"

note "the far end sees a new source port (NAT rebinding)"
n rebind; pause=1.5 k "ping $term 10"; k "stat $term"; k "status"

note "the client moves to a new local socket (network switch)"
k "rebind 0.0.0.0:0"; pause=1.5 k "ping $term 10"; k "stat $term"; k "status"

note "3 s blackout, shorter than the idle timeout"
n "drop on"; sleep 3; n "drop off"; pause=2 k "ping $term 5"; k "stat $term"; k "status"

note "45 s blackout, longer than the idle timeout; the shell prints during it"
k "say $term sleep 15; echo woke-\$KTM"
n "drop on"; sleep 45; n "drop off"; sleep 4
k "stat $term"; k "status"; k "has $term woke-$m"; k "inspect $term"

note "client process frozen for 45 s (a stand-in for laptop suspension)"
kill -STOP $kt; sleep 45; kill -CONT $kt; sleep 5
k "stat $term"; k "status"; k "say $term echo again-\$KTM"; pause=1 k "has $term again-$m"; k "inspect $term"

note "early data offered on a resumed connection"
k "early $term"

exec 4>&- 3>&-
sleep 1
kill $kt $nl 2>/dev/null
sed -E 's/[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+:[0-9]+/ADDR/g' "$work/kt.out"
