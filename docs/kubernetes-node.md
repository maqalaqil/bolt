# Use Bolt as a Kubernetes node's runtime

Use `bolt node serve` to inspect status and manage images through a private Kubernetes CRI v1 socket on Linux. This experimental endpoint cannot run pods. Use [bolt k8s](kubernetes.md) for a local cluster that can run workloads.

```sh
bolt node serve                      # listens on ~/.local/share/bolt/run/cri.sock
bolt node serve --socket /path/cri.sock
crictl --runtime-endpoint unix://$HOME/.local/share/bolt/run/cri.sock version
```

Keep the server running while using the socket. Stop it with Ctrl+C. Images stay in the Bolt store after shutdown.

## What works so far

The following calls are available.

- `Version` and `Status`. Status reports the runtime as ready and the network as not ready, because pods are not served yet.
- The image service on Bolt's own store: `ListImages` (with a name or ID filter), `ImageStatus` by name, full name (`docker.io/library/nginx:1.29`), digest or image ID, `PullImage` with the credentials the kubelet sends, and `ImageFsInfo`. Images that `bolt pull`, `docker pull` or `bolt build` stored are visible to the kubelet without a copy, and the reverse.

Every other call, including pod sandboxes and containers, answers `UNIMPLEMENTED` for now. `RemoveImage` waits for image removal in the store.

## Notes

- Only the owner may connect to the socket and access the image store. The socket gets mode 0600, and its folder must belong to you and be closed to others (mode 0700); Bolt refuses to start otherwise. Run the kubelet as the same user.
- A second `bolt node serve` never takes over a socket that another server still answers on, nor a socket of another user. A socket that you left behind with a stopped server is replaced.
- Credentials that the kubelet sends with a pull are used for that pull only and are never logged or kept.
- Image sizes are the disk use of the image's layers. Layers shared by several images count for each of them.
