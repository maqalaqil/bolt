# Use Bolt as a Kubernetes node's runtime

`bolt node serve` answers the Kubernetes Container Runtime Interface (CRI v1) on a Unix socket, so a kubelet on the same machine can use Bolt where it would use containerd or CRI-O.

```sh
bolt node serve                      # listens on ~/.local/share/bolt/run/cri.sock
bolt node serve --socket /path/cri.sock
crictl --runtime-endpoint unix://$HOME/.local/share/bolt/run/cri.sock version
```

For a ready-made local cluster use [`bolt k8s`](kubernetes.md), which runs k3s with its own runtime inside one Bolt container. `bolt node serve` is for the other case: a kubelet on this machine that runs its pods in Bolt containers.

Point the kubelet at the socket with `--container-runtime-endpoint unix://PATH`, for example `k3s agent --container-runtime-endpoint unix://PATH`.

## What works so far

This is the first part of the runtime. It serves:

- `Version` and `Status`. Status reports the runtime as ready and the network as not ready, because pods are not served yet.
- The image service on Bolt's own store: `ListImages` (with a name or ID filter), `ImageStatus` by name, full name (`docker.io/library/nginx:1.29`), digest or image ID, `PullImage` with the credentials the kubelet sends, and `ImageFsInfo`. Images that `bolt pull`, `docker pull` or `bolt build` stored are visible to the kubelet without a copy, and the reverse.

Every other call, including pod sandboxes and containers, answers `UNIMPLEMENTED` for now. `RemoveImage` waits for image removal in the store.

## Notes

- Whoever can connect to the socket controls every pod, so only its owner may. The socket gets mode 0600, and its folder must belong to you and be closed to others (mode 0700); Bolt refuses to start otherwise. Run the kubelet as the same user.
- A second `bolt node serve` never takes over a socket that another server still answers on, nor a socket of another user. A socket that you left behind with a stopped server is replaced.
- Credentials that the kubelet sends with a pull are used for that pull only and are never logged or kept.
- Image sizes are the disk use of the image's layers. Layers shared by several images count for each of them.
