# Run a local Kubernetes cluster

`bolt k8s` runs a cluster with one node for development. The node is [k3s](https://docs.k3s.io/) in one Bolt container. It needs no root access and no Docker.

```sh
bolt k8s start
bolt k8s kubectl create deployment web --image=nginx:alpine
bolt k8s kubectl expose deployment web --port 80
bolt k8s kubectl get pods
```

The first start downloads about 85 MB, and the cluster then downloads its own images. `start` returns when the node is ready. Cluster DNS can need some more seconds after that.

## Requirements

- Linux with cgroup v2 and a systemd user session that passes on the `cpu`, `cpuset`, `memory` and `pids` controllers. Many distributions leave out `cpuset`. [Delegate it](limits.md) and log in again if `start` names a missing controller.
- [Subordinate user and group IDs](registry.md#run-as-a-non-root-user) and the kernel modules for [outbound networks](networking.md#enable-outbound-access).

The node runs with [`--privileged`](registry.md#change-capabilities) inside your account's user namespace. It has no root access on the host. Only run workloads that you trust.

## Commands

| Command | Behavior |
| --- | --- |
| `start` | Create the cluster, or start it again with its data. |
| `stop` | Stop the node. Deployments and volumes stay. |
| `status` | Print the address. Exit with 0 only if the node is ready. `--json` suits scripts. |
| `kubectl ARGS...` | Run the node's own `kubectl`. |
| `kubeconfig` | Print the access file for the cluster. |
| `delete --force` | Delete the cluster with all its data. |

`start` takes these options and keeps them for later starts. Stop the cluster before you change one.

| Option | Behavior |
| --- | --- |
| `--port PORT` | Serve the Kubernetes API on this port of `127.0.0.1`. The default is 6443. |
| `--version VERSION` | Use another [k3s release](https://github.com/k3s-io/k3s/releases), such as `v1.36.1+k3s1`. |
| `--image IMAGE` | Use a k3s image from another registry or your own. |
| `--tls-san NAME` | Add a name to the certificate of the API. Repeat the option for more names. |
| `--k3s-arg ARG` | Pass an option to `k3s server`, such as `--k3s-arg=--disable=coredns`. Repeat it for more. |
| `--defaults` | Forget all options that earlier starts kept. |

`--timeout SECONDS` limits the wait for this start. The default is 180.

## Use your own kubectl

`start` adds a context named `bolt` to the first file in `KUBECONFIG`, or to `~/.kube/config`. Use it with `kubectl --context bolt`. Only `bolt k8s start --use` makes it the current context. Everything else in the file stays, except comments. If the file already has a `bolt` entry of your own, Bolt warns and changes nothing.

`delete` removes only what Bolt added. If `bolt` was the current context, kubectl then has none until you choose another.

`bolt k8s kubectl` runs inside the node and cannot read files of the host. Pass them through standard input.

```sh
bolt k8s kubectl apply -f - < app.yaml
```

## Reach services from the host

A service of type `LoadBalancer` gets its ports on `localhost` of the host, as with Docker Desktop. Its external address is `localhost`.

```sh
bolt k8s kubectl expose deployment web --type LoadBalancer --port 8080 --target-port 80
curl http://localhost:8080
```

The ports listen on `127.0.0.1` and, if the host has IPv6, on `::1`, so other machines cannot reach them. TCP and UDP work. Bolt opens them while the cluster runs and closes them when the service goes or the cluster stops. A port that another program uses, or a port below 1024 that your account may not open, stays closed: the service shows no address for it, `bolt k8s status` names the port and the reason, and Bolt tries again every five seconds. Services with a `loadBalancerClass` are left to their own controller.

## Limits

- The cluster has one node.
- Ports of `LoadBalancer` services listen only on the host's loopback addresses. Other machines can reach a service through a [published port](networking.md) of your own proxy.
- The cluster cannot use images from Bolt's local store. Push them to a registry that the node can reach.
- Traefik, the metrics server and the Gateway API definitions are not installed.

## If the node does not start

`start` prints the reason or the last output of the node. While the node runs, read its output with `bolt logs --tail 50 bolt-k8s`.
