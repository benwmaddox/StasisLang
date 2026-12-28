# Native guest transport

Manifest v3 projects explicitly select `stasis.network` with the `client` feature while retaining
`capabilities.network_client` as its permission grant. The legacy v1/v2 declaration below remains
compatible and mutually exclusive with legacy host selection. See
[Target-aware included libraries](included_libraries.md) for migration and dual-role configuration.

For iOS clients and Android or iOS dual-role games, use the [v3 local play configuration](local_multiplayer.md).

Legacy Windows and Android guest packages use this grant.

```json
{
  "capabilities": { "network_client": true }
}
```

The normal package entry is the guest application. Import the existing
`network_client.stasis` standard library and use its mailbox operations. A
client-only package links `stasis_network` without starting a listener or
requiring `web.entry` or a browser bundle. In v1/v2, host `capabilities.network` and
`network_client` are mutually exclusive. Web guests continue to use the browser
adapter.

The native shell receives the host's existing private join link. On Windows,
set `STASIS_NETWORK_JOIN_URL` in the launching process environment. Android's
client-only build accepts the private string Intent extra `stasis.network_join_url` only
through the explicit `<applicationId>.NetworkJoin` activity alias. Android
requires `<applicationId>.permission.PROVISION_NETWORK_CLIENT`, a signature
permission: a companion launcher must request it and use the same signing
certificate as the game. The exported `MainActivity` ignores and removes join
extras sent directly to it, including later intents. The alias uses Android's
[component permission enforcement](https://developer.android.com/guide/topics/manifest/activity-alias-element#prmsn).
The activity removes accepted extras after provisioning. Do not include private links in
logs, screenshots, package manifests, source, or deterministic game state.
The initial native client supports the host's `http://IPv4:port/#secret=...`
LAN links. It does not add DNS resolution, TLS, or a new browser protocol.

## Transport and application ownership

The opaque native client owns the socket, pairing secret, random resume
credential, reconnect timing, and queues. It joins `/session` using the same
three WebSocket subprotocols as the browser: `stasis-v1`, the pairing secret,
and `stasis-resume-v1.<credential>`. It sends the host's expected Origin and
validates the selected response protocol. No transport error includes a
request, private URL, pairing secret, or resume credential.

The existing `stasis_web_network_*` import names also resolve in native AOT
packages. They expose bounded payload bytes, status, seat, and last sequence.
Messages are limited to 64 KiB; queues are limited to 1 MiB and 256 records.
An undersized receive buffer leaves its message queued. The C client ABI is
additive and has its own version query; the host ABI remains unchanged.

Application envelopes, join ACKs, per-seat snapshots, command ACKs, and
version checks within application messages remain application responsibilities.
The transport forwards their bytes without inventing state or replaying an
already-sent command. After reconnect, the application requests or applies a
fresh seat snapshot and uses its existing sequence/ACK rules. Checkpoints
contain only seat and last sequence; they do not contain credentials.

## Lifecycle

Connection status uses the existing mailbox convention: `0` disconnected,
`1` connected, and `2` connecting or waiting for a retry. Negative results
report bounded argument, transport, capacity, or configuration failures.
The adapter retries transient connection failures with bounded backoff.
TCP establishment uses one nonblocking socket with lifecycle checks every
25 ms, so shutdown does not wait for a dropped SYN's full connection timeout.
An idle connected socket waits up to 25 ms on the command receiver; commands
wake it immediately instead of waiting for the next socket poll.
Explicit disconnect and background suspension close the socket. Foreground
resumes a connection that was desired before suspension. Shutdown destroys
the adapter before runtime teardown.

Resume identity and the semantic checkpoint survive reconnect and background
within the same adapter lifetime. Replacing the private link or terminating
the process creates a new identity; this milestone does not persist native
credentials to disk. Late work from an old connection must not enter the new
mailbox. An application remains responsible for reconciling uncertain command
delivery from its authoritative snapshot and ACK sequence.

## Validation

Run all Cargo commands through `tools/cargo_cache.py`. In a restricted worktree,
set `CARGO_TARGET_DIR` to a path inside that worktree.

```text
python tools/cargo_cache.py run -- cargo test -p stasis_network --test native_client
python tools/ci/test_android_network_join_policy.py
node --test runtime/web/tests/network_mailbox_contract.test.mjs
powershell -NoProfile -ExecutionPolicy Bypass -File tools/ci/test_desktop_network_link.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File tools/ci/test_windows_desktop_network_client_package.ps1
python tools/ci/test_android_network_client.py --serial emulator-5554 --ndk C:/Android/Sdk/ndk/27.0.12077973
```

The Windows and Android probes build a fresh shared library, link the same C
client ABI fixture, and assert join, guest command, isolated seat snapshots,
checkpoint retention, and background/resume identity against a real host.
The Android probe runs on-device and records a credential-free result under
`target/android-network-client/result.txt`. It also builds and runs the native
AOT mailbox bridge contract on-device. It is a transport integration
probe, not graphical application or multi-device LAN acceptance.

The network acceptance workflow runs the native client tests alongside the
existing browser acceptance gate. The protocol is shared; neither native
transport nor native packaging replaces the browser path.

A post-fix Windows nightly qualifies this contract after the extracted toolchain
passes `test_windows_desktop_network_client_package.ps1` with the checkout's
`crates/stasis_network` source hidden. Nightly Windows artifacts are currently
published unsigned while the production certificate trust issue is deferred. The
probe packages a fresh vendored-stdlib client, consumes `STASIS_NETWORK_JOIN_URL`,
exercises all eight
mailbox imports against a real host, observes graceful disconnect, and rejects
logs containing the private URL.
