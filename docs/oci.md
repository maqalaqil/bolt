# Run OCI bundles

`bolt oci` has the command line that tools expect from an [OCI runtime](https://github.com/opencontainers/runtime-spec) such as runc. The caller prepares a bundle: a directory with a root filesystem and a `config.json`. Bolt creates the container and leaves no process of its own behind. These containers are separate from `bolt run`, the image store and the Docker API.

## Try it

You need an unprivileged account on a host that [meets Bolt's requirements](linux.md), and a root filesystem. runc can write the configuration:

```sh
mkdir -p demo/rootfs
tar -xf rootfs.tar -C demo/rootfs
cd demo
runc spec --rootless
```

Set `process.terminal` to `false` in `config.json` and change `process.args` to the program. Then:

```sh
bolt oci run demo                 # wait for the program and return its status
bolt oci create demo              # or prepare it and start it later
bolt oci state demo
bolt oci start demo
bolt oci kill demo KILL
bolt oci delete demo
```

## Use it from another tool

Tools take the path of a runtime and add their own arguments. Give them a link named `bolt-oci`:

```sh
ln -s "$(command -v bolt)" ~/.local/bin/bolt-oci
```

## Commands

| Command | Behavior |
| --- | --- |
| `create [-b DIR] [--pid-file FILE] ID` | Create the container. Its process waits with your standard streams. A missing program is an error here. |
| `start ID` | Run the program of a created container. |
| `state ID` | Print the [specified state](https://github.com/opencontainers/runtime-spec/blob/main/runtime.md#state) as JSON. |
| `kill [--all] ID [SIGNAL]` | Send a signal, `TERM` by default. `--all` signals every process of the container's own PID namespace. |
| `delete [--force] ID` | Remove a stopped or created container. `--force` also ends a running one, and accepts an unknown ID. |
| `run [-d] [--keep] ID` | Create, start, forward signals, wait and delete. `-d` returns after the start. |

`create` and `run` also accept `--no-new-keyring`. Put the global options `--root DIR`, `--log FILE` and `--log-format text|json` before the command. State is kept in `$XDG_RUNTIME_DIR/bolt-oci` by default. A failed command prints its reason, adds it to the log file and returns 1. `run` returns the status of the program.

## What the configuration can contain

Bolt applies the root filesystem, mounts, process, user, capabilities, limits (`rlimits`), hostname, namespaces, ID mappings, devices, sysctls, seccomp, AppArmor, masked and read-only paths, root propagation and personality. A setting that Bolt knows but cannot apply is an error. Unknown properties are ignored, as the specification asks.

- **A user namespace is required.** It can be a new one, one that you join by path, or the one in which Bolt already runs. Bolt refuses to run a container with the identity of the host, so it cannot replace the runtime of a Docker Engine or containerd that runs as root.
- Mapping more than your own ID needs [delegated IDs and their helpers](registry.md#run-as-a-non-root-user).
- The host's device nodes are shared with the container. Rules in `linux.resources.devices` have no effect, because nobody can create devices in a user namespace.
- The container stays in the cgroup of its caller. `cgroupsPath` only causes a warning. Other resource limits are refused.
- The default `umask` is `0022`. Without `process.capabilities` the program gets no capabilities, where runc gives it all of them in its user namespace.
- `/sys/fs/cgroup` is empty where the kernel does not let the container mount its own cgroups, as with runc.
- A container without its own PID namespace can leave processes behind when its first process ends.

Not supported yet: terminals, hooks, cgroup limits, `--systemd-cgroup`, `--preserve-fds`, time namespaces, ID-mapped mounts, SELinux labels, and the commands `exec`, `ps`, `pause`, `resume` and `update` that runc adds to the specification. Docker and containerd need some of these.
