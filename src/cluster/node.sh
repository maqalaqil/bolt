# First process of the Kubernetes node. It prepares what k3s expects from a
# machine and that a container does not have, then becomes k3s.
set -eu
fail() {
  echo "bolt k8s: $1" >&2
  exit 1
}

group=/sys/fs/cgroup
[ -w "$group/cgroup.procs" ] || fail "the container has no writable cgroup"
for name in cpu cpuset memory pids; do
  grep -qw "$name" "$group/cgroup.controllers" ||
    fail "the host does not delegate the cgroup controller $name"
done
# A cgroup with processes of its own cannot pass controllers to its children.
mkdir -p "$group/node"
while read -r pid; do
  echo "$pid" >"$group/node/cgroup.procs" 2>/dev/null || true
done <"$group/cgroup.procs"
for name in $(cat "$group/cgroup.controllers"); do
  echo "+$name" >"$group/cgroup.subtree_control" || true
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
  --disable traefik,servicelb,metrics-server \
  --write-kubeconfig-mode 600 \
  --kubelet-arg feature-gates=KubeletInUserNamespace=true \
  --kube-proxy-arg conntrack-max-per-core=0 \
  --kube-proxy-arg conntrack-tcp-timeout-established=0s \
  --kube-proxy-arg conntrack-tcp-timeout-close-wait=0s \
  --kube-proxy-arg masquerade-all=true
