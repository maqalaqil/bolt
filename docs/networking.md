# Connect Linux jobs and services

The `bolt run` command and [Bolt Compose](compose.md#networking) start jobs offline. Choose the least access your workload needs. The modes in the table apply to them. The built-in Mac guest and worker pools stay offline. A container created through the [Docker API](api.md) joins the [default bridge](#use-the-default-bridge-with-docker) and can reach other machines, as with Docker. It can also use `none`, `bolt-loopback` or a [named network](#share-an-internal-bridge-with-docker). Each API job gets its own network namespace, including when it publishes a localhost port.

| Mode | Service address | Outbound IPv4 | Setup on Linux |
| --- | --- | --- | --- |
| `none` (default) | No active interface | No | Standard Bolt requirements |
| `loopback` | Shared `127.0.0.1` in one project | No | Nested user namespaces |
| `bridge` | Private address and service DNS | No default route | Nested namespaces, bridge and veth support |
| `slirp` | Private address and service DNS | Yes | Bridge requirements plus [nf_tables modules](#enable-outbound-access) |

A port mapping without a network selection enables private loopback. It never enables outbound access. Explicit `none` rejects port mappings. [Publish a port](services.md#publish-a-port) to let the host or other machines connect to one service. Avoid publishing ports used only between services.

Set [`user: "1001:1002"`](registry.md#run-as-a-non-root-user) on a service to run it with mapped IDs. For example, add that setting under `web` in the [native bridge example](../examples/bridge.yaml) and set `user: "1003:1004"` under `client`. The services can share DNS and still have different file permissions. Non-root users need the host mapping helpers. A setup failure stops startup before the first service runs.

Every container user can listen on ports below 1024 in a connected container, so `nginx:alpine` keeps serving on port 80 and needs no configuration change. In an offline container this applies to root and to a user selected with `--user`. A user that an entrypoint switches to while offline still needs a port from 1024 up.

## Use the default bridge with Docker

Start [Bolt’s local API server](api.md#run-a-job). A container that does not select a network joins the network `bridge`.

```sh
export DOCKER_HOST="unix://${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker run --rm local:demo wget -qO- http://example.com/
docker network inspect bridge
```

- Members can open IPv4 TCP and UDP connections and can use `ping`. The host and other machines cannot connect to a member unless it [publishes a port](api.md#publish-a-port).
- **A member can reach what the host can reach**, apart from the host’s own loopback. Read [what outbound access allows](#enable-outbound-access). Select `--network none` for a job that needs no network.
- The bridge starts with the first container that uses it and then serves all of them. Offline containers never start it.
- Members can reach each other by IP address, usually in `172.17.0.0/16`. `docker network inspect bridge` shows the range. As with Docker, the default bridge does not resolve container names and rejects aliases. [Create a network](#share-an-internal-bridge-with-docker) for names.
- The network cannot be removed. If its helper process stops, Bolt stops the running members. The next container starts a new bridge.

### Speed of outbound connections

Bolt runs without root, so it cannot add NAT rules to the host as Docker does. A helper process joins each outside connection of a container to a socket on the host. This costs time on short exchanges:

Medians on GitHub's hosted Ubuntu 22.04 runners (x86-64, 4 CPUs), with Docker Engine and Kiri Lite 0.3.3 on the same machine:

| Container to the host's own address | Bolt | Docker | Kiri Lite |
|---|---|---|---|
| TCP request and reply | 37.7 µs | 23.9 µs | 24.4 µs |
| UDP request and reply | 37.9 µs | 22.6 µs | 22.9 µs |
| New TCP connection | 166 µs | 93 µs | 94 µs |
| One stream | 36.6 Gbit/s | 27.5 Gbit/s | 26.9 Gbit/s |
| Eight streams | 64.4 Gbit/s | 81.3 Gbit/s | 78.5 Gbit/s |

The same exchanges with a machine 1 ms away took 2–4 % longer than with Docker. On ARM64 runners, requests to the host's address took about 1.4 times as long as with Docker. Under a steady stream of small requests, the helper uses up to about 1.6 times as much CPU as Docker, because it polls briefly instead of sleeping between them.

[Published ports](api.md#publish-a-port) use the same helper. Clients on the host's loopback reach a published port faster than with Docker or Kiri Lite: a new connection took 226 µs against 348 µs and 443 µs, a request and reply 46 µs against 84 µs and 68 µs. Clients that use one of the host's other addresses, including other machines, take longer than with Docker, which uses NAT rules for them: 235 µs against 146 µs for a new connection, 47 µs against 34 µs for a TCP request and reply, and 64 µs against 30 µs for a UDP request and reply. Bulk transfers run at about the same speed.

Container starts on the bridge, traffic between containers and outside DNS lookups are not affected. They are faster than with Docker and Kiri Lite in the same measurement. Bulk transfers of one stream are faster too. Over a real network the extra time is small next to the network's own delay. A host service sees connections from the host's own address, not from the container's.

## Inspect networks with Docker

Start [Bolt’s local API server](api.md#run-a-job), then point the Docker CLI at its socket.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" network ls --filter type=builtin
docker -H "unix://$socket" network inspect bolt-loopback
docker -H "unix://$socket" ps --filter network=bolt-loopback
```

The built-in modes `none` and `bolt-loopback` have no shared interfaces. `none` uses the `null` driver and `bolt-loopback` enables private loopback. Containers listed under either mode cannot reach one another through loopback.

`network inspect` accepts a network name, a full ID or at least 12 leading ID characters. The `Containers` map shows active endpoints. Container inspection keeps the configured network ID before start and after exit, with an empty endpoint ID. These two modes assign no peer IP, MAC address or gateway.

`GET /networks` supports filters for `name` (substring with optional `^` and `$` anchors), `id` (prefix), `driver`, `scope`, `type` and `label`. Use `type=custom` to find the networks you created and `type=builtin` for the four built-ins. `GET /networks/{name-or-id}` accepts `scope=local` and `verbose=true`. The API does not expose native Bolt Compose networks or host interfaces.

## Share an internal bridge with Docker

Use an internal bridge when services should reach one another by name without internet access. Without `--internal`, the same network also has [outbound access](#enable-outbound-access). Both kinds require nested user and network namespaces and kernel bridge and veth support. Each bridge has its own Linux network namespace and DNS server. Projects can reuse names, addresses and ports without sharing traffic.

For Docker Compose, set `internal: true` on the project’s default network. The [two-service example](../examples/docker-bridge.yaml) gives `web` the alias `server` and publishes its HTTP port on the Linux host’s loopback. Start the [API server](api.md#run-a-job) with a local Alpine root filesystem tagged `local:demo`, then run these commands from the repository with the Docker Compose plugin installed.

```sh
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  compose() { docker -H "unix://$socket" compose -f examples/docker-bridge.yaml -p lab "$@"; }
  compose up -d --pull never --no-build --wait --wait-timeout 10
  trap 'compose down -t 1' EXIT
  compose exec -T reader wget -qO- http://server:8080 </dev/null
  compose exec -T reader wget -qO- http://web:8080 </dev/null
  compose port web 8080
  docker -H "unix://$socket" network inspect lab_default
)
```

Both requests print `hello Bolt`. The host port can change after restart. For bridge traffic and published ports, listen on `0.0.0.0` or the container’s private address. A listener bound only to `127.0.0.1` remains private to that container.

With the Docker CLI alone, use `docker network create --internal NAME`, or omit `--internal` for outbound access. Then select that name with `docker run --network NAME` on the same Bolt socket. Add up to 32 aliases per container with `--network-alias`. Bolt registers explicit container names and aliases while their jobs run. A container keeps its address until its record is removed. Several containers can share an alias, for example the copies of one Compose service. Lookups then return all running ones in turn. Remove every container on a bridge, including stopped and never-started containers, before `docker network rm NAME`.

- A daemon can own up to 16 networks besides the default bridge. Each gets its own subnet from Docker’s ranges, `172.17.0.0/16` to `172.31.0.0/16` and then `192.168.0.0/20` onwards. Bolt skips ranges that the host has a route for when the network is created. DNS listens on `192.0.0.53` in every network. An internal network has no default route or upstream DNS. Definitions and DNS records disappear when the server stops.
- A network holds up to 1023 containers, the limit of a Linux bridge.
- For [non-root services](registry.md#run-as-a-non-root-user), configure subordinate UID and GID mappings before starting the server. Restart it to pick up a new range.
- `POST /networks/create` accepts the local bridge driver. Docker Compose’s implicit network has outbound access. Declare an internal network, choose [offline services](compatibility.md#run-a-docker-compose-project-offline) or use [private loopback](compatibility.md#publish-a-web-service-with-docker-compose) for services that do not need it.
- [Choose a subnet, fixed addresses, DNS servers and bridge options](#choose-addresses-names-and-dns-servers) as with Docker. Bolt rejects IPv6 and the options that need root on the host. Network pruning is unavailable. If setup fails, check the server logs and the prerequisites above. Bolt never retries on the host network.

### Choose addresses, names and DNS servers

```sh
docker network create --subnet 172.28.0.0/16 --ip-range 172.28.5.0/24 lab
docker run -d --name db --network lab --ip 172.28.0.10 local:demo sleep 600
docker run --rm --network lab --link db:store local:demo nslookup store
```

- A network accepts one IPv4 `--subnet` with a prefix from 8 to 30, an `--ip-range`, a `--gateway` and `--aux-address` entries. It must not overlap another network of the same server. Bolt does not check it against the host’s routes, so containers cannot reach a host network with the same range.
- `--ip` needs a network with a chosen subnet. A container holds its fixed address only while it runs. A start fails with `Address already in use` if another container has it. `--mac-address` sets the hardware address.
- `--link NAME:ALIAS` adds names that only this container resolves. On the default bridge the linked container has to run. Bolt does not set the environment variables of Docker’s old links.
- With several networks, `--gw-priority` selects the one for outside traffic. Internal networks never carry it.
- `--dns` replaces the host’s DNS servers for names outside the network, with up to three addresses. A server can also be a container on the same network. Bolt refuses loopback and link-local addresses, because queries leave from the host. The container’s `/etc/resolv.conf` always names Bolt’s own server, which asks the others. `--dns-search` and `--dns-option` replace the host’s `search` and `options` lines. Use `--dns-search .` for no search domains.
- `--add-host NAME:ADDRESS` adds a line to `/etc/hosts`, also in containers without a network. `host-gateway` as the address means the gateway of a bridge network, which leads to the [host](#reach-a-service-on-the-host). `--domainname` completes the container’s own name there. The file does not change when a running container joins or leaves a network.

| `docker network create -o` | Effect |
| --- | --- |
| `com.docker.network.bridge.enable_icc=false` | Containers on this network cannot reach each other. They keep DNS, outbound access and published ports. |
| `com.docker.network.bridge.host_binding_ipv4=ADDRESS` | Published ports without an address listen here. |
| `com.docker.network.bridge.inhibit_ipv4=true` | The network has no way out, as with `--internal`. |
| `com.docker.network.bridge.gateway_mode_ipv4` | `nat` is the default. `isolated` needs `--internal`. Bolt refuses `routed` and `nat-unprotected`. |
| `com.docker.network.bridge.name=NAME` | Name of the bridge device inside Bolt’s private namespace. The host does not see it. |
| `com.docker.network.driver.mtu=BYTES` | MTU of the bridge and its members. |
| `com.docker.network.container_iface_prefix=NAME` | Containers call the device `NAME0` instead of `eth0`. |

### Reach a service on the host

`host.docker.internal` and `gateway.docker.internal` name the host on the default bridge and on every network with outbound access, without an `--add-host` option. They resolve to the network’s gateway address, and Bolt connects to the host’s own network address from there. A service has to listen on `0.0.0.0` or on that address. **Services that listen only on the host’s loopback stay private.**

Two details differ from Docker on Linux. In Docker the gateway is an address of the host itself, so a service that listens only on the host’s network address does not answer there. In Bolt it does, as it does in both when a container uses that address directly. And the service sees the host’s own address as the client, not the container’s, so do not use it to tell containers apart.

### Share a network with the host or a container

`docker run --network host` starts a container on the host’s own network, without isolation. It reaches every service that the host reaches, **including those on the host’s loopback** and abstract Unix sockets, and its ports are open on the host at once. Use it only for programs you trust. The container cannot change the host’s network settings. `/sys` is a read-only view of the host’s. Docker’s port options have no effect there and print a warning.

`docker run --network container:NAME` joins the network of a running container. Both see the same addresses, loopback and ports, and the second one has the first one’s hostname and DNS settings. Publish ports on the first. Processes and files stay separate. If the first container stops, the second one keeps running with loopback only. It cannot start again until the first one runs.

### Join several networks

A container can be on up to 32 networks. Name them all at creation, or change them later while the container runs.

```sh
docker network create --internal back
docker network create front
docker run -d --name api --network back --network front local:demo sleep 600
docker run -d --name db --network back local:demo sleep 600
docker network connect --alias cache front db
docker network disconnect back db
```

- The container has one device per network, `eth0`, `eth1` and so on. It resolves the names of all its networks. Other members see only the names of their own.
- Outside traffic leaves through the first network that is not internal. Published ports arrive there as well. If a change moves that network, Bolt moves the ports with it. Open connections to them end.
- Networks stay separate. Being on two of them does not let a container’s peers reach each other.
- The resolver file never changes, so programs need no restart after a change.
- `--network none` and `bolt-loopback` containers cannot join other networks, as with Docker’s `none`.
- Containers without any network keep only their loopback device.

If a bridge helper exits unexpectedly, Bolt stops the running containers on that bridge. Other projects keep running. Check the server log, save any needed container logs and remove the affected containers before recreating the network. For the example, use `docker compose down` and `up` with the same socket, project name and file. Removing containers discards their writable layers. Keep persistent data in [volumes](mounts.md#manage-local-volumes).

## Try the private bridge

For the native Bolt CLI, start with a local Alpine minirootfs tagged `alpine:demo`. Run from the repository or an extracted Linux package.

```sh
bolt run --read-only --network bridge alpine:demo ip route
bolt compose -f examples/bridge.yaml config
bolt compose -f examples/bridge.yaml up --exit-code-from client
```

The first job shows a connected route to `10.0.2.0/24` and no default route. In the [Compose example](../examples/bridge.yaml), a client fetches `http://web:8080/` from another container, prints `hello bridge` and exits. Bolt then stops the server. No host port, registry request or external DNS is needed.

For your own stack, declare one bridge and list it on each participating service. This example gives `web` two extra names on the bridge.

```yaml
networks:
  backend:
    driver: bridge
    internal: true
services:
  web:
    image: alpine:demo
    networks:
      backend:
        aliases: [api, web.test]
    command: [sleep, "300"]
  client:
    image: alpine:demo
    networks: [backend]
    command: [sleep, "300"]
```

Save this as `compose.yaml` and check that all three names return the same private address.

```sh
bolt compose up -d
for name in web api web.test; do
  bolt compose exec -T client nslookup -type=A "$name"
done
bolt compose down
```

Names resolve even while a program is starting. Applications should retry until their peer is ready.

- Set `internal: true` for project-only traffic. Set `internal: false` only to grant outbound access to **every member**. Bolt requires an explicit boolean. The only supported driver is `bridge`.
- A bridge named `default` includes services that omit both `networks` and `network_mode`. Without that declaration there is no automatic bridge. An explicit `network_mode: none` keeps a service offline.
- An alias belongs to the declared bridge. It shares the service address and uses no extra address slot. Bolt rejects duplicate names, including aliases that differ from a member name or another alias only in capitalization. The same alias can be used in separate projects. For outbound bridges, a local name takes precedence over an external DNS record.
- With no top-level networks, use `network_mode: bridge` or `network_mode: slirp` on each connected service. Use one mode across connected services. Bolt rejects mixed networks, multiple memberships, static IP settings and external networks. A service cannot set both `networks` and `network_mode`.
- Each bridge member has its own loopback interface and TCP port space. Two services can both listen on port 8080. Listen on `0.0.0.0` or the container address to accept traffic from peers or a published port. Use `ports: [8080]` to assign a different host port to each service and look it up with `bolt compose port SERVICE 8080`.

## Enable outbound access

The native mode keeps its earlier name, `slirp`. It needs no other program. The kernel must provide the modules `nf_tables`, `nft_tproxy`, `nft_queue` and `nfnetlink_queue`. Distribution kernels include them and load them on demand. Some minimal or cloud kernels put them in an extra package. Without them, an outbound network fails to start and names the modules. Offline and internal networks do not use them.

```sh
bolt run --network slirp alpine:demo nslookup example.com
bolt run --network slirp alpine:demo wget -qO- https://example.com/
```

These commands contact a public site. Substitute an approved endpoint when testing on a restricted network. For Compose, `internal: false` selects the same outbound mode.

One Bolt helper process serves each outbound network. It accepts a container’s connections inside the private network and opens matching ones from the host with your account’s permissions. Bolt leaves host interfaces, routes and firewall settings alone.

- A TCP connection opens in the container only after the destination has accepted it. A refused or unreachable destination gives the usual error.
- The destination sees the host’s address and a new source port.
- Only IPv4 TCP, UDP and ICMP echo are carried. `ping` also needs the helper’s group in the host’s `net.ipv4.ping_group_range`, which most distributions set. `traceroute` and other IP protocols do not work.
- Loopback, `0.0.0.0/8`, multicast and broadcast destinations are refused. Services that listen only on the host’s loopback stay private.

**Treat outbound access as permission to reach the host's other networks.** Private LAN addresses, host services on non-loopback interfaces and cloud metadata endpoints may be reachable. DNS requests for names outside the project go to the host's resolvers, including one on the host's loopback. The helper keeps an answer for the time its zone allows, at most five minutes, and forgets all of them when the host's resolver settings change. With systemd-resolved and a single DNS server, queries go to that server directly, as with Docker. They are then not encrypted, even if systemd-resolved uses DNS over TLS. Use external network policy when restrictions are required. Run only trusted workloads.

## Reuse a network for related commands

When trusted steps share a workspace, start an outbound service once and use `exec` for each step. This avoids creating a new network per command. The service stays online until it exits or you stop it.

```sh
(
  set -eu
  bolt run -d --network slirp --name workspace alpine:demo sleep 300
  trap 'bolt stop workspace' EXIT
  bolt exec workspace ip route
  bolt exec workspace cat /etc/resolv.conf
)
```

The commands share scratch files, namespace state and resource limits. Use separate `bolt run` invocations for independent environments.

## Open containers by name in a browser

`bolt domains serve` gives every container of the Bolt server an address:

```console
$ bolt domains serve
http://NAME.bolt.localhost:8080
https://NAME.bolt.localhost:8443
```

Replace `NAME` with the container name. A Compose service also answers to `SERVICE.PROJECT.bolt.localhost`. The label `bolt.domain=shop` adds `shop.bolt.localhost`, and commas separate several names. If two running containers ask for the same name, the router says so instead of choosing one. The router runs until you press Ctrl+C and listens on 127.0.0.1 only. Nothing runs and nothing changes on your system unless you start it.

- The container must publish its web port. With several published ports Bolt uses port 80, or the one in the label `bolt.domain.port`.
- Bolt tries ports 80 and 443 first. Most Linux systems reserve them, so it falls back to 8080 and 8443. `--http PORT` and `--https PORT` choose a port without a fallback. `--no-https` turns HTTPS off.
- `bolt domains set --http PORT --https PORT` saves the ports for later starts, `bolt domains` shows them and `bolt domains reset` removes them. A running router keeps its ports. Options of `serve` win over saved ports.
- Chrome, Firefox and curl resolve names below `localhost` themselves. Other programs need a system resolver that does, such as systemd-resolved.
- The container receives `X-Forwarded-Proto` and `X-Forwarded-Host`. Values that a client sends for these headers are dropped. WebSockets work. HTTP/2 does not.
- Requests for any other host name are refused, so a website cannot reach your containers through its own domain name.

### Trust the HTTPS certificate

HTTPS works at once, but a browser warns until you trust the certificate authority that Bolt made for your account. Bolt never does that for you. Print the certificate and add it yourself:

```sh
bolt domains certificate > bolt-local-names.pem
# Debian and Ubuntu, for curl and most programs. This changes the whole system.
sudo cp bolt-local-names.pem /usr/local/share/ca-certificates/bolt-local-names.crt
sudo update-ca-certificates
```

Chrome and Firefox on Linux keep their own list. Import the file in their certificate settings.

The authority can only vouch for names below `bolt.localhost`. A certificate for another site or an IP address fails even if someone copies the key. The key is in `domains/authority` in the Bolt store and only your account can read it. To replace the authority, stop the router, delete that folder and remove the old certificate from each place where you added it.

### Reuse of network namespaces

Linux removes the network namespace of a finished container later, while it holds a lock that every new network device also needs. Many starts in a row then wait for that cleanup. The API server instead gives the namespace of a finished container to the next container of the same networks, if nothing of the first one is left in it. Each server keeps at most 8 namespaces for one set of networks, and 32 in all.

A helper process checks each namespace after its container has ended, away from starts. It deletes the container's network devices, forgets the connections that the kernel tracked for its addresses, and compares everything else with a namespace that was just made: devices, addresses, routes, rules, neighbours, queueing disciplines, IPsec states and policies, nftables and legacy tables, every readable `net.*` setting, sockets of every kind and any process that joined it. On any difference the namespace is removed as before.

- Only containers with the default privileges, their own process namespace and a fixed set of IPv4 bridge networks take part. A container whose network another container shares, or that joins or leaves a network while it runs, never passes its namespace on.
- The next container gets new devices, with the MAC address of its own IP address and the device numbers of a new namespace.
- A reused namespace keeps its identity: the inode that `/proc/self/ns/net` shows, its cookie and the counters of `/proc/net/snmp` and `/proc/net/netstat`. Containers of the same user, store and networks can tell that they ran in the same namespace one after the other. Nothing else that one container set reaches the next.

## Limits and troubleshooting

- Both bridged modes require Linux 5.12 or newer and rootless OverlayFS. Bolt configures them itself and runs no network tools from the host.
- The project has one private IPv4 subnet, `10.0.2.0/24`. Addresses from `.32` through `.254` allow 223 members. Addresses are assigned at startup. Use service names because assignments can change. The same subnet on an outside network is unreachable from the project.
- Project DNS listens on `10.0.2.1` over UDP and TCP. It answers A queries for declared members and aliases, including services that have yet to start or have finished. Internal mode returns NXDOMAIN for unknown names. Each DNS label must be 1–63 ASCII letters, digits or interior hyphens. Each name must contain a letter. Aliases can contain up to 253 characters including dots. `localhost` and names ending in `.localhost` are reserved.
- Every connected container gets its own `/etc/hosts`, with `localhost` and its own hostname, and `/etc/hostname`. Changes last until it stops. Offline containers see the image's files. A mount over `/etc` or one of these files replaces them.
- On outbound networks, the `search` and `options` lines come from the host’s resolver file.
- Bolt supplies a read-only `/etc/resolv.conf` in a disposable overlay, including for read-only jobs. Use a real `/etc` directory and a regular resolver file or leave them absent. A [file mounted](mounts.md#mount-a-single-file) at that path takes its place. Symlinks, mounts over `/etc` and `--snapshot` are rejected in both bridged modes. The image stays unchanged.
- If a setup step fails, check kernel bridge and veth support, namespace permissions and the kernel modules above. A setup error returns 125. An unexpected helper exit stops the job or project. If internal names work but outside names fail, check the Linux host resolver first.

## MCP Code Mode

Use [MCP Code Mode](mcp.md#connect-the-linux-api-and-compose) with a trusted Bolt socket to list networks or manage them. New MCP jobs start offline.
