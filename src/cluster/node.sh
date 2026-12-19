# First process of the Kubernetes node. It prepares what k3s expects from a
# machine and that a container does not have, then becomes k3s.
set -eu
# `bolt k8s start` shows this text, because the output ends with the node.
fail() {
  echo "$1" | tee /etc/rancher/bolt-failure >&2
  exit 1
}

group=/sys/fs/cgroup
[ -w "$group/cgroup.procs" ] || fail "the container has no writable cgroup"
for name in cpu cpuset memory pids; do
  grep -qw "$name" "$group/cgroup.controllers" ||
    fail "the host does not delegate the cgroup controller $name"
done
# A cgroup with processes of its own cannot pass controllers to its children.
# Another command can enter the container meanwhile, so repeat until it works.
# Ask for all of them at once. If cpu and cpuset went first, the kernel would
# only accept threads in the children.
mkdir -p "$group/node"
wanted=$(sed 's/[^ ]*/+&/g' "$group/cgroup.controllers")
tries=0
until echo "$wanted" 2>/dev/null >"$group/cgroup.subtree_control"; do
  tries=$((tries + 1))
  [ "$tries" -lt 1000 ] || fail "cannot pass on the cgroup controllers $wanted"
  while read -r pid; do
    echo "$pid" 2>/dev/null >"$group/node/cgroup.procs" || true
  done <"$group/cgroup.procs"
done

mount --make-rshared /
echo 1 >/proc/sys/net/ipv4/ip_forward
address=$(ip -4 route get 10.43.0.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p')
[ -n "$address" ] || fail "the node has no network address"

# A user namespace cannot raise the limits for connection tracking.
exec k3s server \
  --node-name bolt \
  --node-ip "$address" \
  --snapshotter overlayfs \
  --flannel-backend host-gw \
  --disable traefik,servicelb,metrics-server,gateway-api-crd \
  --write-kubeconfig-mode 600 \
  --kubelet-arg feature-gates=KubeletInUserNamespace=true \
  --kube-proxy-arg conntrack-max-per-core=0 \
  --kube-proxy-arg conntrack-tcp-timeout-established=0s \
  --kube-proxy-arg conntrack-tcp-timeout-close-wait=0s \
  --kube-proxy-arg masquerade-all=true \
  "$@"
