# Pair Bolt Mesh devices

Use a private network with machines and accounts you control. Opening Bolt creates a local identity. Discovery and sharing stay off until you choose them. Keep the worker listener off the public internet.

## Connect three computers in Desktop

Choose one controller and two workers. The controller needs to know both workers. Each worker only needs to know the controller.

1. On each computer open **Mesh → Devices → Show LAN addresses**. Choose that computer’s private IPv4 address on your shared network. This step only lists local interfaces. The proposed port defaults to 9443. To use a different port, change the address and port on the sharing tab first, then refresh the address list.
2. Choose **Find nearby** on all three computers within the same 15 seconds. Confirm the selected network. When the search ends, select an entry under **Choose nearby device**. Alternatively, use **Copy pairing code** on one machine and **Paste pairing code** on the other. A code contains the address, port and public certificate fingerprint. It grants no permissions.
3. Enter a short name for the other device. Compare all 64 fingerprint characters shown in the review with the other computer’s own fingerprint. Confirm pairing only on an exact match. Repeat for both directions of each controller–worker connection. No worker starts when you pair.
4. On each worker select the controller in **Devices → Permissions**. Enable capacity checks (`status`) and split model computation (`shard`). Leave the controller’s incoming permissions off. Use **Use for sharing** on each worker to fill in its advertised address, review the model and limits, then confirm **Start sharing**.
5. On the controller select **Check status** for each worker. Try [a three-device split](sharding.md) with the included Stories model. Existing pairings persist. Restart sharing explicitly after quitting a worker.

**Privacy and troubleshooting.** Finding nearby devices announces your selected address, port and public fingerprint once per second on the selected network for at most 15 seconds. Anyone on that network can observe or forge an announcement. Discovery never proves identity. The helper accepts up to 32 distinct suggestions from the local subnet and never probes them, saves peers or grants access. Cancel to close discovery early.

Discovery uses IPv4 multicast on `239.255.94.43`, UDP port 49443. A guest Wi-Fi network, firewall or a denied local-network prompt can block it. Use the pairing code if multicast is unavailable. If the network isolates clients, switch to a trusted network where the controller can reach the workers’ TCP ports. For IPv6 or a DNS name, enter the address, port and full fingerprint manually. Sharing and discovery use different sockets.

### Bundled helper

`bolt-mesh pair-code` lists local private addresses and pairing codes as JSON. Use `bolt-mesh pair-code 192.168.1.20:9443` to select an address assigned to this device. Run `bolt-mesh nearby --ip 192.168.1.20 --port 9443` only on a trusted LAN, using your actual local address. Run the corresponding command on the other devices during the same window. `bolt-mesh pair-code --read CODE` decodes a suggestion offline. Verify its full fingerprint before running [the pairing commands](../README.md#bundled-command-line).

## Verify each direction

1. On each device, obtain its own 64-character SHA-256 certificate fingerprint. Compare the entire value on the device itself or over an independent trusted channel. A hostname alone cannot prove the identity.
2. On the controller, add the worker’s fingerprint and its exact listening address, for example `worker.lan:9443` or `[fd00::5]:9443`. Leave incoming grants empty if the controller only submits requests.
3. On the worker, add the controller’s fingerprint with the minimum incoming grants. Start with `status`. The stored address is the destination for outgoing calls. Incoming authentication uses the pinned certificate regardless of the caller’s IP address.
4. Confirm the worker status. Grant additional operations only after reviewing the workload, model and machine involved. Never pair a machine that should not see the data it processes.

Peer names are local labels of up to 63 ASCII letters, digits, underscores and hyphens, starting with a letter or digit. A fingerprint can have only one label on a device. A store holds up to 256 peers.

| Incoming grant | What that peer may request |
| --- | --- |
| `status` | Read worker status and available capacity. |
| `jobs` | Request locally permitted container jobs. |
| `infer` | Send prompts to an enabled model and receive generated text. |
| `shard` | Ask the worker to process part of a model. Treat intermediate activations as sensitive. |
| `cache` | Download explicitly shared model material. Grant only if the recipient may keep a copy. |

Grants are independent. A device with no incoming grants cannot initiate requests to the granting device. Adding the same label and fingerprint again replaces the address and the **entire** grant list. Requests use mutually authenticated TLS 1.3 with exact certificate pins. Mesh clients connect directly and refuse redirects. Certificates expire after five years. Check both clocks if a handshake fails.

## Remove or replace a device

Revoke the affected fingerprint by removing its local peer label on **every** machine that trusted it. Each new request rechecks the allowlist, including requests on existing connections. To disconnect immediately, also stop the affected worker. Revocation cannot take back previously delivered prompts, model files, results or completed work. Pair a replacement key only after revocation and a fresh independent comparison.

Keep the state directory in a private, local user profile. The `trust-v1` subdirectory contains the Ed25519 private seed, public certificate and peer list. Never share, sync or copy that directory between devices. Its protection relies on local account permissions and the filesystem. Use disk encryption for protection at rest. Other software running as the same account or with administrative privileges can access these secrets.

If the device identity is lost, expired or compromised, stop Mesh, revoke its old fingerprint everywhere, move its private `trust-v1` directory to secure offline storage, and initialize a fresh identity. Pair each user again. Mesh refuses to silently replace a missing identity while an existing peer list remains.
