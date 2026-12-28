# Local multiplayer on Android and iOS

One phone runs the game authority and listens on the local network. The other
phone connects directly. Neither phone needs internet access, cloud signaling
or a separate server. Use trusted Wi-Fi with peer traffic enabled. The current
invite parser requires a private IPv4 address. Guest networks with client
isolation can prevent play even if discovery works.

## Package one game for either role

Merge these fields into the project manifest. Supply a real browser guest
entry because the hosting path serves that bundle, even for a native pair.

```json
{
  "manifest_version": 3,
  "capabilities": { "network": true, "network_client": true },
  "web": { "entry": "src/web_guest.stasis" },
  "libraries": {
    "selections": { "stasis.network": { "features": ["host", "client"] } }
  }
}
```

Keep the client feature selected when the Web entry imports network_client.stasis.
The browser uses the phone-served guest and its WebSocket mailbox. Only the
native shells implement nearby discovery and listening. Keep host calls out of
the Web entry. Use a fresh Android runtime kit containing the dual archive.
Build iOS from the source checkout on macOS with Xcode.

## Pair privately

1. Choose Host on one device. If several private IPv4 addresses appear, select the one on the shared Wi-Fi network. Grant local network access when prompted.
2. On the second device choose Join. Compare the displayed address and port
   with the host. Bonjour and Android NSD advertise the endpoint under
   `_stasis._tcp`. Discovery does not authenticate the host.
3. Transfer the private invite once, or enter its 64 hexadecimal characters
   in person after selecting the host. If discovery fails, enter the entire
   invite directly. A selected endpoint must match the pasted invite.
4. Use the [Android controls](../mobile/shells/android/README.md) or
   [iOS controls](../mobile/shells/ios/README.md) to stop or change roles.

The secret grants access. Keep it out of game messages, save files, logs and
screenshots. Copying exposes it to the system clipboard. Gameplay and the
WebSocket handshake use unencrypted local transport. End hosting to invalidate
the invite. A newly started host creates a new session.

## Game integration

The dual-role shell starts offline. Check the active role each tick because
the user can choose it after startup. Project library flags report compiled
capabilities only. The native host binding `stasis_jit_network_supported`
reports an active host in chooser builds. The guest's `network_client_supported()`
reports a selected client. Use `network_client_status()` to check connectivity.
The shell starts the selected transport on the game thread.

Use the [host polling and sending signatures](../tests/fixtures/network_supervision/authority/src/main.stasis)
and the [guest mailbox](../src/stdlib/network_client.stasis). Host payloads
use one byte per i32 element. Guest payloads use u8. Limit each message to
65,536 bytes. The game owns the message version, player identities, authority,
save policy and resynchronization. Send guest inputs to the host and return
authoritative updates. On reconnect, send a fresh snapshot before accepting
new input. A replacement client handle needs a fresh handshake.

## Physical acceptance

Disconnect the router's WAN and disable cellular data. Test Android hosting
iOS, then reverse the roles. Verify discovery, manual entry with discovery
blocked, rejection of a wrong invite, two-way messages, background and resume,
state recovery, stopping, and rejection of a previous session's invite.
Also open the host invite in a browser on the same LAN and verify the guest
can exchange messages. Record device and OS versions without recording secrets.

See [Synchronizing game state](network_sync.md) for snapshots, actions and reconnects.
