# Security options of a container

Every container starts with the protections below. They apply to `bolt run`, Compose, `exec`, pools and the Docker API. They reduce what a compromised program can do. They do not make Bolt a sandbox for hostile code. Read the [security policy](../SECURITY.md) first.

| Protection | Default | Change it |
| --- | --- | --- |
| User namespace | Container root is your own account, never the host's root | [ID mapping](registry.md#how-identities-map-to-the-host) |
| Capabilities | Docker's default set, inside the container's namespaces | [`--cap-add`, `--cap-drop`](registry.md#change-capabilities) |
| System call filter | Docker's default profile | [`--security-opt seccomp=…`](#system-call-filter) |
| Kernel keys | An empty session keyring | |
| Terminal | A foreground container has its own, like an [interactive exec](services.md#run-a-command-inside-a-service) | |
| Setuid programs | Work inside the container | `--security-opt no-new-privileges` |
| Kernel files | Host details in `/proc` and `/sys` are hidden, and settings are read-only | [`--security-opt systempaths=unconfined`](#kernel-files) |
| AppArmor and SELinux | No profile or label of its own | [`--security-opt apparmor=PROFILE`](#apparmor-and-selinux) |
| Root filesystem | Writable scratch layer | `--read-only` |

## Kernel files

Bolt uses Docker's lists. These paths are empty for a container: `/proc/acpi`, `asound`, `interrupts`, `kcore`, `keys`, `latency_stats`, `sched_debug`, `scsi`, `timer_list` and `timer_stats`, and `/sys/firmware`, `/sys/devices/virtual/powercap` and the `thermal_throttle` directory of each processor. These stay readable but not writable: `/proc/bus`, `fs`, `irq`, `sys` and `sysrq-trigger`, and all of `/sys`. A program can write to its own entries, such as `/proc/self/oom_score_adj`.

`--security-opt systempaths=unconfined` shows every path of `/proc` and `/sys` and makes `/proc` writable. `--privileged` does the same and makes `/sys` writable too. Use either only for images you trust. In the API, leave `MaskedPaths` and `ReadonlyPaths` out for these lists or send both empty. Bolt refuses other lists.

## AppArmor and SELinux

`--security-opt apparmor=PROFILE` runs the program and every `exec` under a profile that an administrator has loaded, for example with `sudo apparmor_parser -r FILE`. The container does not start if the profile is not loaded or the host has no AppArmor. Bolt runs without root and cannot load a profile, so unlike Docker Engine it uses none by default. `apparmor=unconfined` states that default.

Bolt does not set SELinux labels. It accepts `label=disable` and refuses other labels. On a host with SELinux, the policy for your own account still applies.

## System call filter

A container can use the system calls that ordinary programs need. The kernel refuses the others with `Operation not permitted`. Among them are calls that create namespaces, mount filesystems, load kernel code or use io_uring. The rules match the default profile of Docker Engine, including the calls that `--cap-add` makes available. For example, `--cap-add SYS_ADMIN` permits `mount`, and `--cap-add SYS_TIME` permits `clock_settime`. The filter covers 64-bit programs and 32-bit programs of the same machine.

| Option | Effect |
| --- | --- |
| `--security-opt seccomp=builtin` | The default |
| `--security-opt seccomp=FILE` | Use a profile in [Docker's JSON format](https://docs.docker.com/engine/security/seccomp/) |
| `--security-opt seccomp=unconfined` | Turn the default profile off |
| `--privileged` | Turns the default profile off. A custom profile still applies. |

Compose uses `security_opt: [seccomp:FILE]` with a path relative to the Compose file. The Docker CLI sends the contents of the file. Bolt's API accepts only contents and never opens a path for a client.

Start from a copy of the Docker profile and remove or add names. This complete example allows everything except changes of file times:

```json
{
  "defaultAction": "SCMP_ACT_ALLOW",
  "archMap": [
    {"architecture": "SCMP_ARCH_X86_64", "subArchitectures": ["SCMP_ARCH_X86"]},
    {"architecture": "SCMP_ARCH_AARCH64", "subArchitectures": ["SCMP_ARCH_ARM"]}
  ],
  "syscalls": [{"names": ["utimensat", "utimes"], "action": "SCMP_ACT_ERRNO"}]
}
```

Bolt checks a profile before it creates the container. It reports an unknown action, flag, operator or capability, and a deny rule for a system call it does not know. These details decide what a profile does:

- If several rules match one call, the strictest action applies: kill, trap, error, trace, log, allow.
- Without an `archMap` or `architectures`, programs of any architecture other than the machine's own are killed.
- Calls that are newer than every rule report `ENOSYS`, unless the default action allows them. Programs then use their fallback for older kernels.
- A profile must allow the calls that start the program, such as `execve`, `setresuid` and `capset`. A container that cannot start exits with code 125 or 126 and names the failed step.
- `SCMP_ACT_NOTIFY` is not supported.

Some calls stay refused with every profile, with `unconfined` and with `--privileged`:

- Kernel key management: `keyctl`, `add_key` and `request_key`. Programs see a kernel without it.
- Sockets of the `AF_VSOCK` family, and the i386 `socketcall` form of opening a socket. Very old 32-bit x86 programs need that form to use the network.
- The x32 interface on x86-64.

io_uring also stays refused without a profile. To use it, pass a custom profile that names `io_uring_setup`, `io_uring_enter` and `io_uring_register`.

`exec` uses the container's filter. Like Docker, `exec --privileged` adds capabilities but does not lift the filter. Start the container with another profile instead.

The kernel must support seccomp filters, as every common distribution does. Bolt does not start a container without one.
