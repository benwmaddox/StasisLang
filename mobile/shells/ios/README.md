# iOS arm64 package

On macOS, install Xcode and place device-capable `SDL3.xcframework` and
`SDL3_image.xcframework` in one directory. The validated inputs are the
official SDL3 3.4.10 and SDL3_image 3.4.4 release DMGs; their versions match
the native runtime pins. Build the checked-in thin Xcode project with your
signing team:

```text
xcodebuild -project StasisMobile.xcodeproj -scheme StasisMobile \
  -configuration Debug -sdk iphoneos -arch arm64 \
  STASIS_SDL_FRAMEWORKS=/absolute/path/to/frameworks \
  DEVELOPMENT_TEAM=YOUR_TEAM_ID build
```

The target links the AOT objects from `../aot`, compiles the shared SDL
runtime from `../runtime`, and copies `StasisMobile/stasis_game` into the app
resources. It contains no JIT, hot swap, dynamic game loader, or writable
Stasis source.

Scene3D uses the shared frame decoder and an ARC Objective-C renderer backed
by the system Metal and QuartzCore frameworks. The iOS package CI script
retains the Scene3D entry point for its 2D fixtures and checks the device
and simulator executables for the entry point, renderer and Metal linkage.
CI also compiles the embedded shader source against the iOS 15 Metal language
version. For local CI runs, install the [Xcode Metal toolchain](https://developer.apple.com/documentation/xcode/downloading-and-installing-additional-xcode-components)
if missing. These checks do not validate rendered pixels.

## Local Wi-Fi play

Package a network-enabled game on macOS with Xcode's `iphoneos` SDK and the
`aarch64-apple-ios` Rust target. The package command stages the static
`stasis_network` library under `ios/network/` and sets feature flags in
`StasisMobile.xcconfig`. Hosting also requires the packaged
`StasisMobile/stasis_game/network_guest.bundle`. The generated Info.plist
declares local-network use and, for client-capable packages, the Bonjour
service type `_stasis._tcp`. Offline builds have no local-play UI. Host-only
packages retain the startup Copy/Dismiss prompt.

In a package with both capabilities, play begins offline. On the same trusted
Wi-Fi network, with a private IPv4 address on each device:

1. On one device, press the Wi-Fi button and **Host game**. Allow Local
   Network access when asked. When multiple private addresses are available,
   choose the one shown in Settings → Wi-Fi for your shared network. A single
   private address is selected automatically. Check the displayed name,
   address and port. Reopening **Share invite** keeps the original session.
   To change the listening address, end the session and host again.
2. On the other device, press Wi-Fi and **Find nearby games**. Choose the
   host and verify its address and port directly with your partner. Discovery
   publishes a random service name and TCP port. It cannot prove identity.
3. Share the private invite URL or use **Show private secret** and enter
   its 64 hexadecimal characters on the joining device. Press **Join**.
   When discovery is unavailable, choose **Enter invite URL** and paste
   the full URL. Share privately and keep the invite out of logs. The
   clipboard copy is local to the device and expires after two minutes.
4. Use Wi-Fi to reopen **Share invite** or **End session**. Browsing stops
   on dismissal or backgrounding. Hosting resumes advertising on return
   if the session remains open. Client-only packages omit the host choice.

For device acceptance, disconnect WAN access while leaving Wi-Fi connected.
Test both iPhone-host and Android-host directions, deny Local Network access,
try a mismatched URL after selection, background and resume, then end a
session and host again. Check that advertisements contain no pairing data,
and that local play exchanges game events in both directions. Run
`python tools/ci/test_ios_local_play.py` on macOS with Xcode for all four
shell compile configurations and native invite validation.

Pull requests run `tools/ci/build_ios_package.sh` on macOS. That check verifies
the published DMG hashes, packages `samples/mobile_storage_link`, performs an
unsigned `iphoneos` arm64 Xcode build, and inspects the resulting app's
architecture, embedded SDL frameworks, game assets, provenance, and source
exclusion. Signing and installation remain a developer-owned Xcode handoff.

The optional slow PR seam also makes a CI-only copy of that generated package,
replaces its device-only AOT objects with a simulator qualification fixture,
and builds the same shared SDL/mobile runtime for an arm64 iOS simulator. The
fixture fixes the logical canvas at 1600x720 and records the live safe-area fit,
an injected resize/orientation-safe-area transition, and logical pointer
round-trip receipts. The job uploads both landscape-stage screenshots, exact
Xcode/runtime/device identifiers, logs, and the machine-checked receipt.
The receipt is authoritative for app-window orientation. `simctl io screenshot`
may encode those landscape stages in hardware-native portrait pixel order, so
the verifier accepts only the exact drawable dimensions or their exact
transpose, labels that encoding, and requires distinct stage colors.
The live receipt preserves the simulator's actual safe area, including a
truthful zero-inset result. The injected receipts separately exercise the
production mobile safe target, left/right cutout math, display generation, and
logical pointer mapping; they are seam evidence, not device-observed cutouts.
This does not add a public simulator package target, and it does not qualify
signing, thermal behavior, touch hardware, or cutout behavior on a physical
phone.
