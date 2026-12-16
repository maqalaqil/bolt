# Manage remote environments

**Available in [dev.20](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.20) for macOS, Linux and Windows.** A remote environment is a dedicated Linux account, Bolt store and private API server. Desktop connects outward over OpenSSH. There is no Bolt TCP listener, cloud relay or screen sharing. Installing Bolt grants nobody remote access.

## Connect from Desktop

Open **Remote setup and permissions** in the disconnected Environments window to read this guide offline.

1. Ask the host administrator for the environment ID, host, SSH port, account, verified host key and a restricted identity for your role. Check the host key fingerprint through an independent channel before installing the trusted entry in `~/.ssh/known_hosts`. Use `[host]:port` for a nonstandard port. A missing or changed key blocks the connection.
2. Use macOS or Linux `/usr/bin/ssh` or Windows' **OpenSSH Client** in `System32\OpenSSH`. Windows uses the Windows user profile, independently of WSL. The client needs a dedicated key file in `~/.ssh`. Unlock an encrypted key in your local SSH agent first. Bolt never requests a password, copies private keys or forwards your agent.
3. Open **Environments → Add**. Choose a unique local name like `work-east`. Enter the exact environment ID, DNS hostname or IPv4 address, port, Linux user and key filename, for example `bolt_alice`. Use letters, numbers, hyphens and underscores for profile names and environment IDs. Save, select the profile and choose **Connect**.
4. Check the host, environment, principal and role before acting. Production is marked **PRODUCTION**. Switch profiles to clear the current view and stop log polling. Select **Connect** again to load the next host. Reconnect after a permission change.

Bolt stores profile metadata in `~/.bolt/remote/NAME.json`. **Forget** removes that profile from this computer. It leaves keys, host records and workloads intact. The system SSH client runs in batch mode, ignores SSH configuration aliases, disables forwarding and connection sharing, and requires public-key authentication. Configure direct access through a trusted network or VPN. A jump host, password prompt or SSH configuration alias cannot be used here.

## Inspect and manage workloads

| Section | Actions and limits |
| --- | --- |
| Containers | View API records and native services. **Refresh** samples status, reported health and the main process's RSS, thread count and cumulative CPU ticks when Linux exposes them. These figures exclude child processes. Missing health means no result is available. |
| Logs | With an explicit log grant, select a container and choose **Logs**. The recent snapshot refreshes every five seconds until stopped. API requests ask for the last 200 lines. Desktop shows at most the final 60,000 characters. Log output can contain credentials. |
| API lifecycle | **Run offline** starts a named container from a local image using `/bin/sh -ec`, a read-only root and no network. Start, stop, restart and remove use the full API ID. Stop preserves the record. Remove discards its scratch data and logs. |
| Native services | **Stop & discard** checks both the name and service ID. It ends the service and drops its logs and scratch layer. Start it again from its original definition. |
| Images, volumes and networks | List and tag local images, create and remove empty unused volumes and manage private internal bridge networks. There is no registry login, host directory picker or bulk prune here. |
| Projects | Read the status of a host-approved Compose project, deploy it detached or bring it down. Only the administrator's configured files are accepted. Review their mounts, networking and environment on the host before deployment. |
| Terminal | With an explicit grant on a nonproduction host, confirm a running API container and enter commands in its interactive `/bin/sh`. The line-based view supports Interrupt and Disconnect. It uses a fixed 24 × 100 PTY, displays plain text and closes after 15 minutes. Full-screen terminal programs and resizing are unsupported. |

Closing Desktop leaves remote services running. API containers depend on the [private server](api.md). Stopping that server ends its running jobs. Native services and detached [Compose](compose.md) projects have their own supervisors. Images, named volumes, profiles, review files and audit history persist separately. Closing a window or losing SSH can leave a submitted action running. **Refresh and check the audit before retrying.**

## Provision the Linux host

Use a dedicated, unprivileged account per trust boundary, such as `boltteam`. Require a supported Linux kernel, rootless namespaces, an OpenSSH server and the matching Linux Bolt CLI archive. Install the trusted `bolt` and `bolt-mcp` executables side by side, for example under `/opt/bolt`, with only the host administrator able to replace them. The gateway rejects UID 0. Use a separate administrative login to maintain the host.

As the runtime account, prepare the store, import a trusted local image and run the server in the foreground. Replace the archive path. For persistent use supervise the last command under this same account and store, with standard input closed.

```sh
umask 077
export BOLT_HOME="$HOME/.local/share/bolt"
mkdir -p "$BOLT_HOME/run" "$HOME/.bolt-access" "$HOME/.ssh"
chmod 700 "$BOLT_HOME" "$BOLT_HOME/run" "$HOME/.bolt-access" "$HOME/.ssh"
/opt/bolt/bolt import alpine:demo /path/to/trusted-alpine.tar.gz
/opt/bolt/bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

Create `/home/boltteam/.bolt-access/policy.json` as the runtime account with mode `0600` in the private `0700` directory. Set `home` to the exact absolute `BOLT_HOME` above. The gateway uses `run/bolt.sock` there. Start with one viewer and add only the identities you need. This example shows a shared production setup. Remove `projects` if you have no trusted project.

```json
{
  "version": 1,
  "environment": "east",
  "production": true,
  "home": "/home/boltteam/.local/share/bolt",
  "projects": { "web": "/srv/bolt/web/compose.yaml" },
  "members": {
    "reader": {},
    "alice": { "role": "operator", "logs": true },
    "bob": { "role": "admin" },
    "carol": { "role": "admin" },
    "ci": { "role": "agent", "jobImages": ["alpine:demo"] }
  }
}
```

Give each person and agent a distinct SSH key and principal. The principal comes from the **forced command on the host**. In `~/.ssh/authorized_keys` use one line per key. Replace the placeholder with the actual public key material and repeat with the appropriate principal and unique key. Keep this file owner-only. Never add an unrestricted copy of the key.

```text
restrict,command="/opt/bolt/bolt-mcp --remote-gateway /home/boltteam/.bolt-access/policy.json reader" ssh-ed25519 PUBLIC_KEY_DATA reader
```

Require public keys for this account. Disable password and keyboard-interactive authentication, port and agent forwarding, PTYs, user-controlled environment variables and user startup scripts for it. Check all other SSH access paths, including certificate authorities and key providers. Anyone with an ordinary shell as the runtime user can bypass this gateway. Keep the store, private socket, policy, SSH files and audit directory outside every workload mount. Never forward the socket or publish MCP over a network. Restrict SSH reachability and set appropriate host quotas and connection limits.

Verify access with a viewer first. **Containers** should list records without change controls. Test a harmless change such as creating an empty volume in a separate test environment before authorizing production work.

## Roles and approvals

| Role | Server permissions |
| --- | --- |
| `viewer` (default) | Read workload summaries, image tags, volumes, networks and configured project status. |
| `operator` | Viewer access plus confirmed lifecycle, offline run, image tag, volume, network and Compose actions. |
| `admin` | Operator access plus team audit and approval decisions. SSH membership and grants stay under host administration. |
| `agent` | Remote Code Mode metadata only. An explicit `jobImages` list permits requests to run those images after human approval. No human Desktop access, log access, terminal or approval permission. |

`logs` defaults to false for every human role. `terminal` requires a separate true grant for an operator or admin **and** `production: false`. Treat terminal access as arbitrary code execution with all the container's existing data and permissions. Production defaults to true. Members share the entire environment. Use separate accounts and stores for unrelated teams.

Every production change and every agent job creates a pending request. In **Approvals**, a different admin reviews the requester, exact arguments, expiry and any image or project fingerprint. **Approve & execute** runs the change immediately. **Reject** consumes the request without running it. A requesting admin needs a second admin. Use distinct people behind the two identities.

Requests expire in ten minutes. The gateway checks policy and permissions again, compares the local image digest for run/tag or top-level Compose file checksum for deploy/down, then claims the request once. A changed input requires a fresh review. The gateway runs Compose in the project directory with a minimal environment. It strips SSH variables and caller-provided Compose overrides. Review the project’s `.env` and `env_file` inputs on the host. Keep project dependencies and tags stable during review and execution. The checks do not freeze referenced files, external resources or the interval between checking and executing. Volumes and networks are addressed by name. Avoid reusing a pending target name.

Pending arguments, including scripts, are stored privately in `requests/` beside the policy. Keep secrets out of scripts. The queue accepts up to 32 active requests, eight from each member. Expired files are cleaned during queue activity. Investigate leftover `.claimed` files after an interruption. Never replay them automatically.

**Audit** shows up to 100 recent events from the last 64 KiB of the host's `audit.jsonl`. The gateway records identities, actions, targets, request IDs and decisions. It omits scripts, terminal contents, environment values and log bodies. The log belongs to the host account. Arrange rotation and protected external retention for compliance. It cannot prove what someone did through a separate shell or a raw socket. Remove both the SSH key and policy entry to revoke access, terminate any active SSH sessions and review outstanding work. Policy changes invalidate old sessions and pending approvals.

## Remote Code Mode

Save a separate profile such as `east-ci` with the agent's key. Selecting it as a human Desktop session will fail by design. Configure a separate [MCP stdio client](mcp.md) entry with the absolute path to the bundled `bolt-mcp` executable and arguments `["--remote", "east-ci"]`. The standard **Connect agent** button continues to register the local engine. Remote mode has no local engine fallback and cannot be combined with local socket, project, write or sensitive grants.

Use `search` with `() => catalog.filter(x => x.enabled)`. Use `execute` with `async () => bolt.remote.containers()`. Add `--allow-run` only if the agent may submit reviewed jobs. This example returns a pending request ID. An administrator approves it in Desktop, then a human with log access can inspect its result.

```js
async () => bolt.remote.run({
  name: "ci-check",
  image: "alpine:demo",
  script: "cat /etc/alpine-release"
})
```

## Troubleshooting

- **SSH failed** — Check the system client, exact host and port, verified key, local key filename, agent unlock state and forced command. Do not disable host key checking.
- **Request refused** — Check the environment ID, principal, profile type, grants, policy ownership and permissions. Verify both binaries, the running Bolt server and the store path. Reconnect after a policy change.
- **Missing terminal or logs** — Check the separate grants and role. Production always disables terminals. The image must contain `/bin/sh`.
- **Timeout or incomplete result** — The client bounds a normal reply to 1 MiB and waits up to 24 seconds, with a shorter Code Mode deadline. Large fleets and slow deployments may exceed these limits. Inspect state on the host before retrying.
