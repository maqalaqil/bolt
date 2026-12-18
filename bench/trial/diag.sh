#!/bin/bash
# Throwaway: where do short image requests spend their time? 30 samples each, median ms.
set -u
B=$HOME/bin/bolt-BRANCH; D=$(mktemp -d); export BOLT_HOME=$D/store
$B serve --socket $D/api.sock >/dev/null 2>&1 & S=$!
for i in $(seq 100); do [ -S $D/api.sock ] && break; sleep 0.05; done; echo "socket $(ls $D)"
REG=127.0.0.1:21051; "$HOME/bin/crane" registry serve --address $REG --disk $D/reg >/dev/null 2>&1 & C=$!
sleep 0.5
timeout 30 docker -H unix://$D/api.sock load -i "$RUNNER_TEMP/push.tar" >/dev/null
timeout 30 docker -H unix://$KIRI load -i "$RUNNER_TEMP/push.tar" >/dev/null
SRC=127.0.0.1:21050/pushsrc/redis:7-0; N=$REG/diag/redis:1
docker -H unix://$D/api.sock tag $SRC $N; docker -H unix://$KIRI tag $SRC $N
timeout 30 docker -H unix://$D/api.sock push -q $N; echo "bolt push $?"; timeout 30 docker -H unix://$KIRI push -q $N; echo "kiri push $?"
med(){ local a=(); for i in $(seq 30); do s=$(date +%s%N); timeout 20 "$@" >/dev/null 2>&1 || echo "FAILED $*" >&2; a+=($(( ($(date +%s%N)-s)/10000 ))); done; printf '%s\n' "${a[@]}" | sort -n | sed -n 15p | awk '{printf "%.2f ms", $1/100}'; }
for e in bolt kiri; do
  [ $e = bolt ] && H=unix://$D/api.sock || H=unix://$KIRI
  echo "$e version   $(med docker -H $H version)"
  echo "$e inspect   $(med docker -H $H image inspect $N)"
  echo "$e push again $(med docker -H $H push -q $N)"
  echo "$e save      $(med docker -H $H save -o /dev/null $N)"
  echo "$e history   $(med docker -H $H history $N)"
done
echo "bolt native push again $(med $B push $N)"
echo "bolt native save $(med $B save -o /dev/null $N)"
echo "bolt native true $(med $B --version)"
kill $S $C
