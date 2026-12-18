#!/bin/bash
# Throwaway: where do short image requests spend their time? Medians of 40 samples, then one traced request each.
set -u
B=$HOME/bin/bolt-BRANCH; D=$(mktemp -d -p "$HOME"); export BOLT_HOME=$D/store
$B serve --socket $D/api.sock >/dev/null 2>$D/serve.log & S=$!
for i in $(seq 100); do [ -S $D/api.sock ] && break; sleep 0.05; done
REG=127.0.0.1:21051; mkdir $D/reg; "$HOME/bin/crane" registry serve --address $REG --disk $D/reg >/dev/null 2>&1 & C=$!
for i in $(seq 200); do curl -fs http://$REG/v2/ >/dev/null && break; sleep 0.02; done
SRC=127.0.0.1:21050/pushsrc/redis:7-0; N=$REG/diag/redis:1
E=(bolt); H_bolt=unix://$D/api.sock
[ -n "${KIRI:-}" ] && { E+=(kiri); H_kiri=unix://$KIRI; }
for e in "${E[@]}"; do h=H_$e
  timeout 60 docker -H ${!h} load -i "$RUNNER_TEMP/push.tar" >/dev/null; docker -H ${!h} tag $SRC $N
  timeout 60 docker -H ${!h} push -q $N >/dev/null; echo "$e first push $?"
done
med(){ local a=(); for i in $(seq 40); do s=$(date +%s%N); timeout 20 "$@" >/dev/null 2>&1 || echo "FAILED $*" >&2; a+=($(( ($(date +%s%N)-s)/10000 ))); done
  printf '%s\n' "${a[@]}" | sort -n | awk '{v[NR]=$1} END {printf "p25 %.2f  median %.2f  p75 %.2f ms", v[10]/100, v[20]/100, v[30]/100}'; }
for round in 1 2; do for e in "${E[@]}"; do h=H_$e
  echo "$round $e ping+version  $(med docker -H ${!h} version)"
  echo "$round $e inspect       $(med docker -H ${!h} image inspect $N)"
  echo "$round $e push again    $(med docker -H ${!h} push -q $N)"
  echo "$round $e save          $(med docker -H ${!h} save -o /dev/null $N)"
  echo "$round $e save to file  $(med docker -H ${!h} save -o $D/out.tar $N)"
  echo "$round $e history       $(med docker -H ${!h} history $N)"
done; done
echo "bolt native push again $(med $B push $N)"
echo "bolt native save $(med $B save -o /dev/null $N)"
echo "bolt native version $(med $B --version)"
command -v strace >/dev/null || { sudo apt-get install -y -qq strace >/dev/null 2>&1; }
trace(){ local name=$1; shift; sudo strace -f -ttt -T -qq -p $S -o $D/trace-$name 2>/dev/null & local T=$!; sleep 1
  "$@" >/dev/null 2>&1; sleep 0.3; sudo kill -INT $T; wait $T 2>/dev/null
  echo "TRACE $name BEGIN"; python3 bench/trial/gaps.py $D/trace-$name; echo "TRACE $name END"; }
for i in 1 2; do trace push$i docker -H $H_bolt push -q $N; trace save$i docker -H $H_bolt save -o /dev/null $N; done
trace inspect docker -H $H_bolt image inspect $N
kill $S $C
