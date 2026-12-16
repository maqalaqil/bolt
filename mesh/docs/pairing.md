# Pair Bolt Mesh devices

Use a private network with machines and accounts you control. Mesh sends no discovery broadcasts. Opening a local store creates an identity without opening a port. Start a worker explicitly when it should receive work. Keep the listener off the public internet.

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
