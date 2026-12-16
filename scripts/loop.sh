#!/bin/bash
# Repeat single tests next to whole api suites. Every failure is printed. Throwaway.
set -u; W=$1; MIN=24; uname -r; nproc; free -m | sed -n 2p
cargo test --locked --no-run > $W/build.log 2>&1 || { tail -20 $W/build.log; exit 1; }
API=$(sed -n 's/.*Executable tests\/api.rs (\(.*\))/\1/p' $W/build.log); [ -x "$API" ] || { echo "SETUP: missing $API"; exit 1; }; L=$W/logs; mkdir -p $L
for t in $TESTS; do t=${t#*=}; $API --include-ignored --exact $t > $L/first 2>&1; grep -aq "test result: ok. 1 passed" $L/first || { echo "SETUP: $t does not run"; tail -60 $L/first; exit 1; }; done
END=$(( $(date +%s) + MIN*60 )); : > $W/count
loop(){ n=0; while [ $(date +%s) -lt $END ]; do n=$((n+1)); o=$L/$1-$n; a=$(date +%s%N)
  if $API --include-ignored "${@:2}" > $o 2>&1; then echo "$1 ok $(( ($(date +%s%N)-a)/1000000 ))" >> $W/count; rm -f $o
  else echo "$1 failed" >> $W/count; echo "#### $1 run $n failed"; { grep -a "\.\.\. FAILED" $o; sed -n '/^failures:/,$p' $o; echo "-- server messages"; grep -a "^bolt: " $o | tail -15; ss -Hltnp 2>/dev/null | tail -30; } | tr -d '\000-\010' | cut -c1-900 | head -120; fi; done; }
pids=; for s in 1 2; do loop suite$s & pids="$pids $!"; done
for t in $TESTS; do loop ${t%%=*} --exact ${t#*=} & pids="$pids $!"; done
wait $pids; echo "LOOP $(uname -m): $(awk '{c[$1" "$2]++} $2=="ok"{t[$1]+=$3} END{for(k in c) printf "%s %d; ",k,c[k]; for(k in t) printf "mean %s %d ms; ",k,t[k]/c[k" ok"]}' $W/count)"
! grep -q failed $W/count
