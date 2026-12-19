#!/bin/bash
# cri.sh BOLT CRICTL: crictl's image and runtime calls against bolt node serve.
set -euo pipefail
bolt=$1 crictl=$2
export BOLT_HOME=$RUNNER_TEMP/bolt-home
socket=$BOLT_HOME/run/cri.sock
"$bolt" node serve & server=$!
trap 'kill $server' EXIT
for _ in $(seq 100); do test -S "$socket" && break; sleep .1; done
c() { "$crictl" --runtime-endpoint "unix://$socket" --image-endpoint "unix://$socket" --timeout 300s "$@"; }
checks=0
ok() { checks=$((checks + 1)); echo "OK $*"; }
c version | tee v.txt; grep -q 'RuntimeName:  bolt' v.txt; ok version
c info | tee i.txt; grep -q '"type": "RuntimeReady"' i.txt; ok info
c images | tee e.txt; [ "$(wc -l < e.txt)" = 1 ]; ok images empty
for image in busybox:1.37 docker.io/library/alpine:3.22 public.ecr.aws/docker/library/nginx:1.29-alpine; do
  start=$(date +%s.%N); c pull "$image"; end=$(date +%s.%N)
  echo "pull $image $(echo "$end - $start" | bc) s"; ok pull "$image"
done
c images | tee l.txt; grep -q 'docker.io/library/busybox *1.37' l.txt; grep -q 'public.ecr.aws/docker/library/nginx *1.29-alpine' l.txt; ok images
id=$(c images -q docker.io/library/alpine:3.22); [ -n "$id" ]; ok images -q "$id"
c inspecti busybox:1.37 | tee s.txt; grep -q '"repoTags"' s.txt; ok inspecti name
c inspecti "$id" > /dev/null; ok inspecti id
if c inspecti missing.test/none:1 2>/dev/null; then echo "missing image found"; exit 1; fi; ok inspecti missing
c imagefsinfo | tee f.txt; grep -q 'mountpoint' f.txt; ok imagefsinfo
"$bolt" images | grep -q busybox; ok shared store
echo "ALL OK $checks checks"
