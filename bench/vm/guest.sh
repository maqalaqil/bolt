#!/bin/sh
# Invoked by the guest only.
set -eu
[ "$$" -gt 1 ] && [ -f /fixtures/alpine.tar ] && [ -f /share/settings ] || exit 1
read -r runs warmups </share/settings
export BOLT_HOME=/tmp/bolt-images BOLT_CMD=/usr/bin/bolt
export DOCKER_CMD='docker -H unix:///run/docker.sock'
export KIRI_CMD='docker -H unix:///run/kiri/docker.sock'
mkdir -p /run/kiri /var/lib/kiri-daemon /var/lib/kiri
dockerd --storage-driver=overlay2 --iptables=false --ip6tables=false --ip-forward=false \
    --ip-masq=false --bridge=none --userland-proxy=false </dev/null >/tmp/docker.log 2>&1 &
docker_pid=$!
HOME=/var/lib/kiri-daemon KIRI_SOCKET=/run/kiri/docker.sock \
    kiri daemon </dev/null >/tmp/kiri.log 2>&1 &
kiri_pid=$!
for socket in /run/docker.sock /run/kiri/docker.sock; do
    i=0
    while ! timeout 20 docker -H "unix://$socket" version --format '{{.Server.Version}}' 2>/dev/null; do
        kill -0 "$docker_pid" "$kiri_pid" || exit 1
        i=$((i+1))
        [ "$i" -lt 30 ] || exit 1
        sleep 1
    done
    docker -H "unix://$socket" load -i /fixtures/alpine.tar
    docker -H "unix://$socket" run --rm --network none --pull=never bolt-local:bench /bin/true
done
uname -a
kiri --version
docker --version
bolt --version
sha256sum /usr/bin/bolt /fixtures/alpine.tgz /fixtures/alpine.tar
gzip -dc /fixtures/alpine.tgz >/tmp/layer.tar
bolt import bolt-local:bench /tmp/layer.tar
bolt run --rm --network none bolt-local:bench /bin/true
/usr/bin/bolt serve --socket /run/bolt.sock </dev/null >/tmp/bolt.log 2>&1 &
bolt_pid=$!
i=0
while [ ! -S /run/bolt.sock ]; do
    kill -0 "$bolt_pid" || exit 1
    i=$((i+1))
    [ "$i" -lt 30 ] || exit 1
    sleep 1
done
python3 /share/api_control.py --runs "$runs" --warmups "$warmups" --output /share/api.json
python3 /share/api_control.py --workload shell --runs "$runs" --warmups "$warmups" --output /share/api-shell.json
python3 /share/compare.py --runs "$runs" --warmups "$warmups" --output /share/cli.json
