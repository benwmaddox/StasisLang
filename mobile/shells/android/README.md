# Android package

Install JDK 17, Android SDK 35, NDK 27.0.12077973, CMake 3.22.1, Ninja, and
Gradle 8.9. Official `android-arm64` packages contain a verified prebuilt
runtime under `android/runtime`; Gradle/CMake compile only the generated AOT
objects and the small game shell. The manifest binds release/source identity,
ABI, API floor, NDK, runtime ABIs, source hashes, compile contract, and every
runtime file hash. Missing or mismatched artifacts fail deterministically.

Games whose published AOT objects reference `stasis_jit_scene3d` require
OpenGL ES 3.0. Packaging writes that requirement to the Android manifest and
configures the shell to request an ES 3 context before creating the window.
SDL calls its ES 2 and ES 3 driver `opengles2`. The renderer resolves ES 3
functions from the active context, so both source and prebuilt packages
keep the GLESv2 link interface. Other games retain the ES 2.0 minimum and
leave the Scene3D backend out of the final link.

Packages created with `--development-build` retain the source-build fallback.
For those packages, set `ANDROID_HOME`, `STASIS_SDL3_SOURCE`, and
`STASIS_SDL3_IMAGE_SOURCE` to local SDL3 and SDL3_image source checkouts. Then
run:

```text
gradle :app:assembleDebug
gradle :app:installDebug
```

Each generated project builds exactly one ABI: production `android-arm64`
selects `arm64-v8a`, while development-only `android-x86_64` selects `x86_64`
for emulator tests. The app links the AOT objects under `../aot`, the
shared SDL-only Stasis runtime under `../runtime`, and bundled assets under
`app/src/main/assets/stasis_game`. No Stasis compiler, JIT, watcher, dynamic
game loader, or writable source is included.

The Android activity adds one release diagnostic: a three-finger tap toggles a
five-second rolling tick/render timing overlay with average, p50, p95, and
60-fps frame-budget usage. It is hidden when the game starts. The same
safe-inset-aware overlay layer presents startup/runtime resource failures.

Packaged assets are never extracted. The runtime reads them from inside the
installed APK. On the first launch of an install the shell SHA-256 verifies
every asset declared by `assets/manifest.json` where it ships and writes a small
marker; later launches read only the manifest. It also deletes the copy that
earlier releases extracted into app-private storage. Startup logs the mode
(`verified` or `trusted`), elapsed time, file count, and bytes read.

When verification rejects a package, the shell returns a stable
`code=<cause> path=<asset> detail=<reason>` diagnostic. The Java overlay and
native SDL gate preserve that same diagnostic, and `SDL_main` returns before
AOT binding, game initialization, or frame submission. The IT-022 emulator
seam builds missing, tampered, traversal, duplicate, oversized, and malformed-
manifest variants, checks that a rejected install is neither marked verified nor
extracted, then launches the pristine package as a recovery proof. The oversized
case uses a seam-only one-byte bound override while retaining the production
128 MiB default, so CI does not need to carry or package a 128 MiB fixture.

iOS opens its immutable app-bundle assets as ordinary files.

Future candidates are recorded in `docs/android_release_shell_backlog.md`.

## Packaged replay documents

The app icon starts `MainActivity` directly. `ReplayLaunchActivity` remains
available for explicit component launches. It offers `Play` and `Import
replay`; import opens `ACTION_OPEN_DOCUMENT` for JSON or octet-stream
documents. Java copies the selected URI into app-private storage with a
256 MiB bound, flushes it, and publishes it with a same-directory rename
before native startup consumes the path through the bounded `--replay`
loader. `MainActivity` also handles a cold `ACTION_VIEW` URI or the
`stasis.replay_uri` intent extra. A warm `ACTION_VIEW` is bounded and staged,
then Android displays a restart message and keeps the selection queued for the
next launch instead of dropping it. Failed copies leave the previous published
replay intact; failed rollback keeps the prior document in private recovery
storage.

The Java status overlay polls the packaged host's replay receipt and displays
verified completion or divergence; replay load failures remain on the runtime
error surface. Android also opens a result dialog from the terminal receipt
when SDL closes, so completion or divergence stays visible after the game exits.
`requestReplayExport()` writes a copy of the staged imported replay
through `ACTION_CREATE_DOCUMENT`, with the same size bound and a durable
provider close. It does not create a new recording or claim that it does. SAF
providers own the final external-document transaction, so an interrupted
provider write is not reported as a successful export.

`StasisReplaySafTest` covers the exact size boundary, rejection of empty and
oversized input, temporary-file cleanup, and preservation of the previous
published replay when the source fails during copying.

The generated shell also supports an opt-in integration-test launch extra,
`stasis.seam_test_id`. It enables bounded `stasis.seam_test.v1` log markers for
initialization, the first frame, stable frame 30, and fixture-owned probe
sequence changes; ordinary app launches do not compile or enable the marker
hooks. CI runs IT-017 through IT-024 on a hosted API 35 x86_64 emulator. IT-024
packages separate main, tick, and render failures, requires the exact entry and
code in the native log and Java accessibility overlay, verifies zero submitted
or presented frames, and holds the original process alive on the error surface.
The shared mobile runtime ABI is version 2 because shells can now read both the
last entry identity and its exact signed result before shutdown clears runtime state.
The same driver can be
run against an ARM64 device with the default target, or an x86_64 emulator with
`-Target android-x86_64`:

```powershell
mobile/android/test_release_shell.ps1 -Serial <device-serial>
```

The driver builds a fresh generated package, verifies lifecycle/checksum/trace
markers and named capture regions, retains JSON/log/screenshot evidence, then
force-stops the app, removes a test-only install, and restores the device's
prior immersive-confirmation setting.

IT-018 reuses that driver with a portrait logical fixture on the landscape
surface. It injects Android touchscreen gestures in the real pillarbox and
content regions, then verifies ordered SDL/HostFrame pointer edges, logical and
normalized coordinates, one Stasis state transition, and the resulting frame:

```powershell
mobile/android/test_release_shell.ps1 -Serial <device-serial> `
    -ProjectPath samples/android_touch_seam
```

IT-019 drives an odd `1001 x 1601` display override through portrait,
landscape, and restored portrait. Each stage waits for the AOT guest to observe
the new HostFrame display generation during `tick`, injects a logical-coordinate
touch, and verifies the same frame's guest metrics, pointer transform, command
trace, and named pixel regions. Native dimensions must match the configured
surface; native and drawable dimensions must match the complete renderer
backing. The driver independently derives and validates the fitted 360 x 720
SDL letterbox viewport and its content/raster scale:

```powershell
mobile/android/test_release_shell.ps1 -Serial <device-serial> `
    -ProjectPath samples/android_orientation_seam
```

The driver independently restores any prior display-size override, user and
accelerometer rotation settings, immersive confirmation, package installation,
and process state even when an assertion fails.

`mobile/android/test_release_shell_emulator.ps1` is the CI entrypoint. It
requires exactly one ready emulator, rejects physical-device serials, verifies
`x86_64`, and runs IT-017, IT-018, and IT-019 sequentially. The GitHub
workflow owns AVD startup and shutdown. Physical-device runs remain useful
supplemental release evidence but do not gate CI readiness.

The same entrypoint runs `ANDROID-GENERICS` against the full
`samples/generics_collections` project. It checks the frame-one digest receipt
(`507`), verifies the authored teal rectangle in the compositor capture, and
rejects fatal or application error evidence in the bounded successful-launch
log. Two subsequent fresh activity processes inject only the allowlisted
`Entity[2]` indices `-1` and `2`; each must terminate with the x86_64 `SIGILL`
bounds trap before rendering a frame. This is emulator execution coverage; the
arm64 package/link/provenance check remains a separate package-only CI lane.

Run this seam against an already-started x86_64 emulator with:

```powershell
mobile/android/test_release_shell_emulator.ps1 -TestId ANDROID-GENERICS
```

`ANDROID-NUMERIC-TEXT` packages `samples/android_numeric_text_seam` for the
same API 35 x86_64 emulator. After frame one, the test-only native shell reads
`numeric_text_receipt` through the typed `u8` global-array registration,
requires the declared capacity and trailing NUL, and emits the literal bounded
ASCII payload once. The runner compares all ordered IDs, statuses, and actual
strings, including full-range integers, finite-float magnitude classes, tie
neighbors, invalid values, exact capacities, append, and padding:

```powershell
mobile/android/test_release_shell_emulator.ps1 -TestId ANDROID-NUMERIC-TEXT
```

The arm64 PR lane separately packages and links this sample and audits its
native library and link map. That lane is link evidence; the emulator receipt
is the execution evidence.

## Android storage persistence seam

`IT-023` packages `samples/android_storage_seam` and verifies the AOT storage
stdlib across three fresh Android processes. The lane checks the exact scoped
file through `run-as`, corrupts only that file, requires the guest fallback on
the next launch, and proves unrelated scope/key and traversal paths are absent.

## Local play on trusted Wi-Fi

Games packaged with both host and client capabilities start offline. Choose
**Host**, **Join another host**, or cancel at launch. The **Local play**
button reopens these controls, including **Stop local play**. Starting a
different role ends the previous session. Client-only packages retain the
signature-protected provisioning alias.

1. Put both devices on the same private Wi-Fi network. Internet access and
   an external matchmaking service are unnecessary.
2. Host on one device. If several private IPv4 addresses are available,
   choose the one on the Wi-Fi network you share. Each address shows its
   interface name. A single address is used automatically. **Show my invite**
   keeps the current listener and key. To change addresses, stop local play
   and host again. Give the other player the private invite using
   **Copy invite**, or show them the private key in person. Copying puts the
   invite on the Android clipboard. Share it only with the intended player.
3. Join on the other device. Choose the matching Stasis name, verify the
   displayed IPv4 address and port with the host, then enter the key or paste
   the full invite. If discovery is blocked, **Enter invite** accepts the full
   URL directly. The router must allow device-to-device connections.

Android NSD publishes a random service name and port under
`_stasis._tcp` while hosting in the foreground. No key is advertised.
The UI accepts only private RFC 1918 IPv4 endpoints and a 64-hex-character
key. It rejects full invites with a different address or port from the
selected service. The connection is unencrypted. Backgrounding hides private
dialogs and stops discovery and advertising, but does not end a host session.
Stop local play to close the listener.
