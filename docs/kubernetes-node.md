# Use Bolt as a Kubernetes node's runtime

`bolt node serve` answers the Kubernetes Container Runtime Interface (CRI v1) on a Unix socket, so a kubelet on the same machine can use Bolt where it would use containerd or CRI-O.

Pods run as containers of Bolt's API server, so start `bolt serve` for the same store first:

```sh
bolt serve &                         # the API server that runs the pods
bolt node serve                      # listens on ~/.local/share/bolt/run/cri.sock
bolt node serve --socket /path/cri.sock --engine /path/bolt.sock
crictl --runtime-endpoint unix://$HOME/.local/share/bolt/run/cri.sock version
```

For a ready-made local cluster use [`bolt k8s`](kubernetes.md), which runs k3s with its own runtime inside one Bolt container. `bolt node serve` is for the other case: a kubelet on this machine that runs its pods in Bolt containers.

Point the kubelet at the socket with `--container-runtime-endpoint unix://PATH`, for example `k3s agent --container-runtime-endpoint unix://PATH`.

## What works so far

- `Version` and `Status`. Status reports the runtime and the network as ready while Bolt's API server answers, and as not ready (`BoltEngineNotRunning`) when it does not.
- The image service on Bolt's own store: `ListImages` (with a name or ID filter), `ImageStatus` by name, full name (`docker.io/library/nginx:1.29`), digest or image ID, `PullImage` with the credentials the kubelet sends, and `ImageFsInfo`. Images that `bolt pull`, `docker pull` or `bolt build` stored are visible to the kubelet without a copy, and the reverse.
- Pod sandboxes: `RunPodSandbox`, `StopPodSandbox`, `RemovePodSandbox`, `PodSandboxStatus` and `ListPodSandbox` with its filters. A sandbox is a Bolt container of the pause image (`registry.k8s.io/pause:3.10`, pulled once when missing) that holds the pod's network: its address, hostname, DNS settings and host ports. Pods with the host's network use it.
- Containers: `CreateContainer`, `StartContainer`, `StopContainer` with the grace period, `RemoveContainer`, `ContainerStatus` and `ListContainers` with their filters, and `ExecSync`. Each container joins its sandbox's network, as Kubernetes expects. The command, arguments, working folder, environment, mounts, user, capabilities, privileged and read-only settings, CPU and memory limits and stop signal are applied.
- Logs: the output of every container goes to the file that the kubelet named, in the CRI's log format, so `kubectl logs` works. `ReopenContainerLog` starts a new file after the kubelet rotated the old one. After `bolt node serve` restarts, the copy continues after the last line written.
- Stopping and removing what is stopped or gone succeeds, as the CRI asks. The runtime keeps no state of its own: what the kubelet asked for is in the containers' labels, so `bolt ps -a` shows every pod and container.

Not served yet: streaming calls (`Exec`, `Attach`, `PortForward`), statistics (`ContainerStats`, `PodSandboxStats` and their lists), `UpdateContainerResources`, `CheckpointContainer`, events, and `RemoveImage`. They answer `UNIMPLEMENTED`.

## Limits

- Containers of one pod share the network only. Each has its own IPC and process namespaces; `shareProcessNamespace` is not applied.
- Pods use Bolt's own network, without CNI: pod addresses are reachable on this machine, not from other nodes.
- SELinux, AppArmor, seccomp profiles from the pod spec, devices, hugepages and sysctls are not applied.

## Notes

- Whoever can connect to the socket controls every pod, so only its owner may. The socket gets mode 0600, and its folder must belong to you and be closed to others (mode 0700); Bolt refuses to start otherwise. Run the kubelet as the same user.
- A second `bolt node serve` never takes over a socket that another server still answers on, nor a socket of another user. A socket that you left behind with a stopped server is replaced.
- Credentials that the kubelet sends with a pull are used for that pull only and are never logged or kept.
- Image sizes are the disk use of the image's layers. Layers shared by several images count for each of them.
