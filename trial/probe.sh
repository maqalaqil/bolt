#!/bin/bash
# probe.sh BOLT: start the reach probe in every way Bolt starts a process; print one line per mode.
set -u; B=$(readlink -f "$1"); W=$(mktemp -d); cd "$W"; export BOLT_HOME=$W/store B
mkdir probe; cp "$REACH" probe/reach
cat > key.py <<'P'
import ctypes,os,sys
l=ctypes.CDLL(None,use_errno=True); x=os.uname().machine=="x86_64"
l.syscall(250 if x else 219,1,0)
k=l.syscall(248 if x else 217,b"user",b"bolt-test",b"secret",6,ctypes.c_long(-3))
os.environ["KEY"]=str(k); os.execvp(sys.argv[1],sys.argv[1:])
P
if [ -z "${KEY:-}" ]; then exec python3 key.py bash "$0" "$@"; fi
"$B" --version; "$B" import demo "$ROOTFS" >/dev/null
bad=0
v(){ if grep -qE '^(key|linked key|vsock)$|HOST-INPUT' <<<"$2"; then echo "FAIL $1: $(tr '\n' ' ' <<<"$2")"; bad=1; else printf 'ok   %-32s %s\n' "$1" "$(tr '\n' ' ' <<<"$2" | cut -c1-80)"; fi; }
M="-v $W/probe:/probe:ro"
echo "host control: $(./probe/reach $KEY 2>/dev/null | tr '\n' ' ')"
for o in "" "--read-only" "--cap-drop ALL" "--security-opt no-new-privileges" "--privileged" "--security-opt seccomp=unconfined" "--privileged --security-opt seccomp=unconfined"; do
  v "run $o" "$("$B" run $M $o demo /probe/reach $KEY 2>&1 </dev/null)"
  "$B" run -d --name app $M $o demo sleep 60 >/dev/null
  v "exec in run $o" "$("$B" exec app /probe/reach $KEY 2>&1 </dev/null)"
  v "exec --privileged in run $o" "$("$B" exec --privileged app /probe/reach $KEY 2>&1 </dev/null)"
  "$B" stop -t 0 app >/dev/null; "$B" rm app >/dev/null 2>&1
done
v snapshot "$("$B" snapshot $M demo snap$$ /probe/reach $KEY 2>&1 </dev/null)"
v pool "$("$B" pool --size 2 --parallel 1 --runs 2 $M demo /probe/reach $KEY 2>&1 </dev/null)"
printf 'services:\n  a: {image: demo, volumes: ["%s/probe:/probe:ro"], command: [/probe/reach, "%s"]}\n  b: {image: demo, privileged: true, volumes: ["%s/probe:/probe:ro"], command: [/probe/reach, "%s"]}\n' "$W" "$KEY" "$W" "$KEY" > compose.yaml
v "compose up" "$("$B" compose -f compose.yaml up 2>&1 </dev/null)"; "$B" compose -f compose.yaml down >/dev/null 2>&1
t(){ printf '%s\n' "$2" 'read -t 1 -n 1 c; [ "$c" = "#" ] && echo HOST-INPUT || true' > t.sh; v "tty: $1" "$(script -qec 'bash t.sh' /dev/null </dev/null | tr -d '\r')"; }
t run "\"$B\" run $M demo /probe/reach $KEY"
t "run -t" "\"$B\" run -t $M demo /probe/reach $KEY"
t "run -it" "\"$B\" run -it $M demo /probe/reach $KEY"
t "run --privileged" "\"$B\" run --privileged $M demo /probe/reach $KEY"
t "run stdout piped" "\"$B\" run $M demo /probe/reach $KEY | cat"
t "compose up" "\"$B\" compose -f compose.yaml up"
mkdir -p store/run; "$B" serve --socket "$W/store/run/bolt.sock" > serve.log 2>&1 & s=$!; sleep 2
D="docker -H unix://$W/store/run/bolt.sock"
for o in "" "--privileged" "--read-only" "--security-opt seccomp=unconfined"; do
  v "docker run $o" "$($D run --rm --pull never --network none $M $o demo /probe/reach $KEY 2>&1 </dev/null)"
done
c=$($D run -d --pull never --network none $M demo sleep 60)
v "docker exec" "$($D exec $c /probe/reach $KEY 2>&1)"; v "docker exec --privileged" "$($D exec --privileged $c /probe/reach $KEY 2>&1)"; $D rm -f $c >/dev/null
t "docker run -t" "$D run -t --rm --pull never --network none $M demo /probe/reach $KEY"
for o in "" "-t" "-it"; do
  t "bolt attach $o" "c=\$($D run -d $o --pull never --network none $M demo sh -c 'sleep 1.5; /probe/reach $KEY; sleep 1'); \"$B\" attach \$c; $D rm -f \$c >/dev/null"
done
kill $s; wait $s 2>/dev/null
echo "kernel $(uname -r) $(uname -m) legacy_tiocsti=$(sysctl -n dev.tty.legacy_tiocsti 2>/dev/null || echo none)"
[ $bad = 0 ] && echo "ALL CLEAN" || { echo "PROBLEMS FOUND"; exit 1; }
