# Synchronizing game state

Use `network_sync.stasis` after [local pairing](local_multiplayer.md). The module
owns no sockets, clocks or game data. It works on ordered, reliable message
transports. The host holds the authoritative world and sends complete snapshots.
A guest sends one action at a time. This suits cooperative interactions such as
picking up an item or choosing a turn. For continuous movement, coalesce the
latest requested direction while an action is outstanding.

## One stream per guest

Import `/.stasis_cache/toolchain/src/stdlib/network_sync.stasis`. Keep a
`SyncHost` for each seat and a `SyncGuest` on the corresponding client.
Use a positive application protocol number and change it whenever either
payload format becomes incompatible. Treat the fields as read-only.

1. On a new connection, authorize the seat, then call
   `host.begin_session(protocol, connection, epoch)`. Increase the positive
   epoch on every reconnect, even when the transport reuses a connection ID.
   Call `guest.begin_join(protocol)` once when choosing a new authority.
2. Put the complete game state at offset `SYNC_HEADER_BYTES` in a byte buffer.
   Call `host.write_snapshot(packet, payload_bytes)`. Zero means no packet.
   Send exactly the returned size. Call `host.snapshot_sent()` only on success.
3. On the guest, check the game payload length and contents without applying
   them. Only replace local state if `guest.accept_snapshot(packet, size)`
   succeeds. Drop packets from obsolete transports before calling this method.
4. Encode a requested action at the same offset. Use `guest.write_input` and
   `guest.input_sent()` with the same send rules. If the write returns zero,
   wait for a baseline or acknowledgment, or correct the buffer size.
5. On the host, check payload shape and permissions before calling
   `host.accept_input(connection, packet, size)`. Only on success, resolve the
   action against the **current** world and publish the resulting snapshot.
   A valid request can have no effect, for example if another player already
   took the item. Acknowledge it anyway. Disconnect malformed peers.

Keep preparation, send and confirmation together. Regenerate on send failure.
Never confirm a failed send. Sequence counters stop at the signed 32-bit limit.
Start a fresh epoch before exhaustion. When reconnecting to the same host,
retain the guest object and wait for a fresh baseline before sending. The new
epoch clears unconfirmed actions without replaying them. A new authority must
start a separate join. The game handles persistence and deciding who can resume
a seat. There is no guarantee across loss of the host's saved state.

## Encoding fields in Stasis

Import `/.stasis_cache/toolchain/src/stdlib/binary.stasis` and use a
`ByteCursor` with a caller-owned byte array. The cursor is independent of the
network layer. It also works for local binary records. Start a write with
`cursor.open_region(packet, SYNC_HEADER_BYTES, packet.max_length)`. Check
each write, then pass `cursor.position - SYNC_HEADER_BYTES` as the payload
size. On receive use the actual received size as the exclusive end.

```stasis
if (!cursor.open_region(packet, SYNC_HEADER_BYTES, size)) {
    return false;
}
let x: i32 = cursor.read_i32(packet);
let ready: bool = cursor.read_flag(packet);
if (!cursor.complete() || x < -500 || x > 500) {
    return false;
}
return guest.accept_snapshot(packet, size);
```

Stage decoded values until both checks pass. Bytes are unsigned, flags accept
only 0 and 1, and signed i32 fields are little-endian. Write byte blocks with
`write_bytes(packet, source, count)`. They have a two-byte little-endian length.
Use distinct buffers. `read_bytes(packet, destination)` returns the number of
bytes copied or -1. Only use that many bytes. Failed scalar reads return zero
or false. Any failure invalidates the region until it is reopened.
`complete()` rejects both a failed read and trailing data. Application rules,
text validation and versioning remain explicit in the game.

## Wire format and tests

Each message has a 24-byte header and up to 65,512 payload bytes. Bytes 0–3
are ASCII SS, version 1 and kind (1 snapshot, 2 input). The next five
little-endian nonnegative i32 values are application protocol, epoch, snapshot
revision, action sequence and payload length. An input references the last
snapshot seen. A snapshot acknowledges the last processed input. Use
`sync_from_host_words` and `sync_to_host_words` for the native host API's
one-i32-per-byte buffers. Clients use bytes directly.

The [fixture](../tests/fixtures/network_sync) has native host and guest paths
and a Web guest. The host starts at 7. The guest requests +3 and waits for 10.
The screen turns green after confirmation. From the repository root run

```sh
stasis --workspace tests/fixtures/network_sync prepare
stasis --workspace tests/fixtures/network_sync test
stasis --workspace tests/fixtures/network_sync package --target web --development-build --out dist/web
node tests/fixtures/network_sync/verify_guest.mjs
```

The Node check drives the packaged guest through a test mailbox. For a live
test, package the same workspace for two phones, choose Host and Join on the
same Wi-Fi, and reconnect. Both sides should still show green.
