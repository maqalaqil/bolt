#!/bin/bash
# Two known races of tests, provoked: old tests against new ones (throwaway).
set -u; W=$1; uname -rm; nproc; bad=0
build(){ cargo test --locked --test api --no-run 2>&1 | sed -n 's/.*Executable tests\/api.rs (\(.*\))/\1/p'; }
cp "$(build)" $W/api-new; git fetch -q --depth 1 origin master; git checkout -q FETCH_HEAD -- tests/api/ports.rs tests/api/restart.rs tests/api/terminal.rs; touch tests/api.rs tests/api/*.rs; cp "$(build)" $W/api-old; cmp -s $W/api-new $W/api-old && { echo "SETUP: same tests"; exit 1; }
cat > $W/churn.py <<'P'
import socket,random
s=[]
for i in range(800): x=socket.socket(); x.bind(("127.0.0.1",0)); s.append(x)
while True: i=random.randrange(800); s[i].close(); x=socket.socket(); x.bind(("127.0.0.1",0)); s[i]=x
P
python3 $W/churn.py & C=$!; mkdir $W/bad
for t in ports::busy_port_can_be_retried_and_natural_exit_releases_it restart::port_collision_keeps_old_status_and_log_for_retry terminal::docker_exec_tty_forwards_output_input_and_resize; do for v in old new; do
 for k in $(seq 8); do (mkdir -p $W/t$k; export TMPDIR=$W/t$k; for i in $(seq 40); do $W/api-$v --include-ignored --nocapture --exact $t > $W/out$k 2>&1 || cp $W/out$k $W/bad/$v-$i-$k; done) & p[$k]=$!; done; wait ${p[@]}
 grep -q "1 passed" $W/out1 || echo "NOTE: last run of $v did not pass"; n=$(ls $W/bad | wc -l); echo "RACE $v $t: $n of 320 failed"; cat $W/bad/* 2>/dev/null | grep -aE "^bolt: starting|waiting for" | sed -E 's/[0-9a-f]{20,}/ID/; s/:[0-9]{4,5}/:PORT/' | cut -c1-200 | sort | uniq -c | sort -rn | head -4; [ $v = new ] && [ $n -gt 0 ] && { bad=1; tail -30 $(ls $W/bad/* | head -1); }; rm -f $W/bad/*
done; done; kill $C; echo "RACES done bad=$bad"; exit $bad
