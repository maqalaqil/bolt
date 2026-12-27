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
| `load IMAGE...` | [Copy images](#use-images-from-bolt) from Bolt's store into the cluster. |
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

## Use images from Bolt

Build or pull an image with Bolt, copy it into the running cluster and start it.

```sh
bolt build -t shop:v1 .
bolt k8s load shop:v1
bolt k8s kubectl create deployment shop --image=shop:v1
```

The image goes straight into the node, without an archive on disk. The cluster keeps its own copy, so load the image again after each build. Running pods keep the old copy until you restart them, for example with `bolt k8s kubectl rollout restart deployment shop`. The node gets the image as one layer with its owners and modes. File capabilities, such as those of `ping` in some images, are not copied.

Kubernetes always asks the registry for images without a tag or with the tag `latest`. Use another tag, or set `imagePullPolicy: IfNotPresent` in the pod.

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
- Traefik, the metrics server and the Gateway API definitions are not installed.

## If the node does not start

`start` prints the reason or the last output of the node. While the node runs, read its output with `bolt logs --tail 50 bolt-k8s`.

## Docker API nodes

**Available since dev.29.** When a Docker API client starts a privileged `/bin/k3s server` or `/bin/k3s agent` as container root on a private network, Bolt moves the node into a child cgroup before enabling controllers for pods. The host must delegate cgroup v2 controllers. The managed Mac VM does this automatically.

Bolt supplies the [Kubernetes user namespace setting](https://kubernetes.io/docs/tasks/administer-cluster/kubelet-in-userns/) `--kubelet-arg=feature-gates=KubeletInUserNamespace=true`. This lets the kubelet run without access to the host kernel log. Explicit feature gates, config arguments, `K3S_CONFIG_FILE`, `K3S_KUBELET_ARG`, rootless mode and agent-disabled launches suppress that default. If you provide your own configuration, enable the gate there. The node still runs in Bolt’s user namespace.

[Mac dev.30 lab results](../results/0.3-dev.30/) show why a cluster check alone is insufficient. All 14 local nodes reported Ready, yet eight of 13 first product requests returned HTTP 502. Check the application route and response body through its normal ingress before sending traffic. Keep the first result when retrying.

On Apple Silicon, inspect the architecture of Java images built with Maven Jib. A ready pod can still be starting an x86-64 JVM under translation. With Bolt dev.31 or later, try [building native ARM64 images](macos.md#build-native-java-images-with-jib) and repeat the same first request with the same node limits. In the [dev.33 test](../results/0.3-dev.33/), all 42 sampled JVMs were native and one first request still timed out. Compare the [dev.31 results](../results/0.3-dev.31/) and [architecture comparison](../results/fd7704e/).

Controllers such as Floci also need [socket access](api.md#let-a-container-control-the-engine). Use it only with trusted workloads. Wait for the Kubernetes node to become Ready and check pod readiness separately from the controller’s cluster status. Remove test workloads and their volumes before stopping a disposable VM.

### Diagnose a slow first request

Use the [local HTTP probe](operations.md#local-services) immediately after launch, with the same ingress, expected response and deadline that clients use. Record control routes alongside the application route. Compare the following signals before changing a limit.

| Observation | What to check |
| --- | --- |
| Timeout in `connect` | Check the published address, listener and port mapping. |
| TCP connects quickly but the attempt times out in `headers` | Check ingress access logs and upstream request durations at the same time. A fast local connection only verifies that the listener accepted the TCP handshake. |
| HTTP 200 followed by a `body` timeout | Check whether the application finished writing the response and whether the proxy forwarded the complete body. |
| HTTP 502 with healthy controls | Compare the failing route's upstream timeouts with cache and database timings, JVM pauses and container restarts. |

Record host swap activity as well as the node's CPU quota and memory events. Compare counters over the request window. A cumulative throttling count can include unrelated startup work. The [dev.33 lab 9 repeat](../results/0.3-dev.33/#isolated-repeat) passed despite earlier throttling. A successful retry cannot establish why the first request failed.
