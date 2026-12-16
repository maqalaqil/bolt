#!/bin/bash
# Repeat the very test whose download stopped, with a new helper each time, next to the whole suite as in the failed run.
set -u; W=$1; MIN=${MINUTES:-24}; T=outbound::the_default_bridge_carries_tcp_udp_and_refusals; uname -r; nproc; free -m | sed -n 2p
if [ -z "${API:-}" ]; then
 cargo test --locked --no-run > $W/build.log 2>&1 || { tail -20 $W/build.log; exit 1; }
 API=$(sed -n 's/.*Executable tests\/api.rs (\(.*\))/\1/p' $W/build.log)
fi
[ -x "$API" ] || { echo "SETUP: missing $API"; exit 1; }; L=$W/logs; mkdir -p $L
$API --include-ignored --exact $T > $L/first 2>&1; grep -aq "test result: ok. 1 passed" $L/first || { echo "SETUP: the test does not run"; tail -20 $L/first; exit 1; }
END=$(( $(date +%s) + MIN*60 )); : > $W/count
loop(){ n=0; while [ $(date +%s) -lt $END ]; do n=$((n+1)); o=$L/$1-$n; a=$(date +%s%N); shift_args=("${@:2}")
  if $API --include-ignored "${shift_args[@]}" > $o 2>&1; then echo "$1 ok $(( ($(date +%s%N)-a)/1000000 ))" >> $W/count; grep -aq STALL $o || rm -f $o
  else echo "$1 failed" >> $W/count; echo "#### $1 run $n failed"; { grep -a "\.\.\. FAILED" $o; sed -n '/^failures:/,$p' $o; echo "-- server messages"; grep -a "^bolt: " $o | tail -15; ss -Hltnp 2>/dev/null | tail -30; } | tr -d '\000-\010' | cut -c1-600 | head -120; fi
  [ $(wc -l < $W/count) -gt 100000 ] && break; done; }
for s in 1 2; do loop suite$s & pids="${pids:-} $!"; done
for s in 1 2 3; do loop test$s --exact $T & pids="$pids $!"; done; loop isolation --exact isolation::containers_reach_neither_host_loopback_nor_helper_sockets & pids="$pids $!"
capture(){ echo "######## capture $(date +%T) helper $1"; uptime; echo "-- sockets of the helper and of the test on the host side"
 sudo ss -tinpm state established | grep -A1 -E "pid=$1,|\"api-" | head -80
 echo "-- inside"; sudo nsenter -t $1 -n ss -tinpm | head -80
 for c in $(pgrep -f 'wget -T 5' ); do [ "$(sudo readlink /proc/$c/ns/net)" = "$(readlink /proc/self/ns/net)" ] || { echo "-- container process $c $(tr '\0' ' ' < /proc/$c/cmdline | cut -c1-60) wchan $(sudo cat /proc/$c/wchan)"; sudo nsenter -t $c -n ss -tinm | head -12; }; done
 for t in /proc/$1/task/*; do echo "task $(basename $t): wchan $(sudo cat $t/wchan) | syscall $(sudo cat $t/syscall) | $(awk '/State|ctxt/{printf "%s ",$0}' $t/status)"; sudo head -4 $t/stack; done
 for f in /proc/$1/fd/*; do [ "$(sudo readlink $f)" = 'anon_inode:[eventpoll]' ] && { echo "epoll fd $(basename $f)"; sudo cat /proc/$1/fdinfo/$(basename $f); }; done
 nstat -az 2>/dev/null | grep -E "Prune|Backlog|ZeroWindow|MemoryPress|RcvQDrop|Timeouts"; cat /proc/net/sockstat /proc/net/softnet_stat; echo "######## end"; }
seen=" "; shots=0
while [ $(date +%s) -lt $END ]; do sleep .1
 for p in $(grep -ahoE "^STALL pid=[0-9]+" $L/* 2>/dev/null | cut -d= -f2); do case "$seen" in *" $p "*) ;; *) seen="$seen$p "; shots=$((shots+1)); [ $shots -le 5 ] && capture $p;; esac; done
done 2>/dev/null
wait $pids; echo "HUNT $(uname -m): $(awk '{c[$1" "$2]++} $2=="ok"{t[$1]+=$3} END{for(k in c) printf "%s %d; ",k,c[k]; for(k in t) printf "mean %s %d ms; ",k,t[k]/c[k" ok"]}' $W/count) stalls reported $(grep -ah ^STALL $L/* | wc -l)"
grep -ahE "^(STALL|  side|MOVING)" $L/* | head -60
! grep -aq "^STALL" $L/* && ! grep -qE "^(test|isolation).*failed" $W/count
