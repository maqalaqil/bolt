#!/bin/bash
# upgrade.sh OLD NEW: a store and a running container of OLD survive NEW
set -u; old=$1 new=$2; w=$(mktemp -d ~/up.XXXX); export BOLT_HOME=$w/store; r=0
t(){ if "${@:2}" >$w/out 2>&1; then echo "ok   $1"; else echo "FAIL $1"; head -5 $w/out; r=1; fi; }
not(){ ! "$@"; }
root=${BOLT_TEST_ROOTFS:-$HOME/alpine.tar.gz}
$old --version; $new --version
t "old import" $old import app "$root"
t "old tag" $old tag app second
$old run app /bin/sh -c 'for i in $(seq 600); do sleep 0.1; [ -e /tmp/stop ] && exit 0; done' & bg=$!
sleep 1
t "new run of old image" $new run app /bin/cat /etc/alpine-release
t "new second name" $new run second /bin/true
t "new list" $new images; cat $w/out
t "new full name" $new tag app registry.example:5000/team/app:v1
t "new run full name" $new run registry.example:5000/team/app:v1 /bin/true
t "new prune" $new image prune; cat $w/out
t "old container lives" kill -0 $bg
t "refuse rmi all in use" $new rmi second; t "rm full" $new rmi registry.example:5000/team/app:v1
t "last name in use is refused" not $new rmi app; cat $w/out
t "prune --all keeps used" $new image prune --all; cat $w/out
t "tree still there" $new run app /bin/cat /etc/alpine-release
t "forced rmi keeps files for the container" $new rmi -f app; cat $w/out; ls $w/store/images
t "old container still lives" kill -0 $bg
kill $bg; wait $bg 2>/dev/null; sleep 0.5
t "prune after exit" $new image prune; cat $w/out; ls $w/store/images
# old reads what new did not touch
t "old import again" $old import app2 "$root"; t "new pulls nothing, runs" $new run app2 /bin/true; t "old still runs" $old run app2 /bin/true
$new unshare rm -rf $w/store; rm -rf $w; echo "result $r"
