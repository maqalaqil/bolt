#!/bin/bash
# Throwaway: where Bolt's API spends CPU for load, push again, save and rmi on this runner (perf, unstripped build).
set -u
B=$HOME/bin/bolt-PROF; D=$(mktemp -d -p "$HOME"); export BOLT_HOME=$D/store
$B serve --socket $D/api.sock >/dev/null 2>$D/serve.log & S=$!
for i in $(seq 100); do [ -S $D/api.sock ] && break; sleep 0.05; done
REG=127.0.0.1:21051; mkdir $D/reg; "$HOME/bin/crane" registry serve --address $REG --disk $D/reg >/dev/null 2>&1 & C=$!
for i in $(seq 200); do curl -fs http://$REG/v2/ >/dev/null && break; sleep 0.02; done
H="docker -H unix://$D/api.sock"; SRC=127.0.0.1:21050/pushsrc/redis:7-0; N=$REG/perf/redis:1
$H load -i "$RUNNER_TEMP/push.tar" >/dev/null; $H tag $SRC $N; $H push -q $N >/dev/null; echo "first push $?"
prof(){ local name=$1; shift
  sudo perf record -F 4999 -a -g -o $D/$name.data -- bash -c "$*" >/dev/null 2>&1
  echo "PERF $name BEGIN"
  sudo perf report -i $D/$name.data --no-children --comm bolt-PROF --sort dso,sym --stdio -g none --percent-limit 0.7 2>/dev/null | grep -v '^#' | grep -v '^$' | head -40
  sudo perf report -i $D/$name.data --no-children --sort comm,dso --stdio -g none --percent-limit 2 2>/dev/null | grep -v '^#' | grep -v '^$' | head -15
  echo "PERF $name END"; }
prof load "for i in \$(seq 8); do $H rmi -f $SRC $N; $H load -i $RUNNER_TEMP/push.tar; done; $H tag $SRC $N; $H push -q $N"
prof pushagain "for i in \$(seq 40); do $H push -q $N; done"
prof save "for i in \$(seq 40); do $H save -o $D/o.tar $N; done"
prof rmi "for i in \$(seq 40); do $H tag $SRC $REG/perf/x:1; $H rmi $REG/perf/x:1; done"
sudo perf stat -e task-clock,page-faults,context-switches -a -o $D/stat.txt -- bash -c "for i in \$(seq 20); do $H push -q $N; done" >/dev/null 2>&1; echo "STAT pushagain x20"; cat $D/stat.txt
kill $S $C
