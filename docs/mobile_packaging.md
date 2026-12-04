# Lean mobile packaging

Stasis mobile releases are AOT-only, one game per app, and arm64-only. The one
Stasis-specific command is:

```text
stasis --workspace path/to/game package-mobile --target android-arm64
stasis --workspace path/to/game package-mobile --target ios-arm64
stasis --workspace path/to/game package-mobile --target ios-simulator-arm64 --development-build
```

Official release archives verify their compiler and runtime sources against
`stasis_release_provenance.json` before packaging. When that manifest is absent,
a source-built toolchain automatically emits content-addressed local-release provenance and keeps
optimized release behavior. `--development-build` explicitly selects development output. See
`release_provenance.md` for the manifest and repinning contract.

`stasis.json` supplies the entry source. Its optional Android object supplies
`application_id`, `label`, `orientation`, `version_code`, `version_name`, and
`launcher_resources`; those values become the generated app's package, title,
activity orientation, release version, and launcher artwork. Use `--entry path/to/main.stasis` to
select another project-relative import root and `--out path` to select a new,
nonexistent output directory. Packaging is atomic: compiler or file failures do
not publish a partial app project.

`ios-simulator-arm64` is a development-only arm64 Simulator package. It emits
native `aarch64-apple-ios-sim` AOT objects, selects the SDL simulator slice,
and uses the `iphonesimulator` SDK. It is an execution and CI target, not a
device-signing substitute; production device packages remain `ios-arm64`.

```json
"android": {
  "application_id": "com.example.game",
  "label": "Example Game",
  "orientation": "sensorLandscape",
  "version_code": 1,
  "version_name": "1.0.0",
  "launcher_resources": "branding/android/res"
}
```

`orientation` accepts `unspecified`, `sensorLandscape`, `sensorPortrait`, or
Android's `fullSensor`. Use `fullSensor` when the app owns responsive logical
canvases for all four physical device rotations.

Production Android packaging requires `android.launcher_resources`, a project-relative
Android `res` directory owned by the game. It must contain
`mipmap-{mdpi,hdpi,xhdpi,xxhdpi,xxxhdpi}/ic_launcher.png`,
`mipmap-anydpi-v26/ic_launcher.xml`, and a bundled drawable referenced by
its `<foreground>` element (for example `drawable-xxxhdpi/icon_foreground.png`). The game must supply its own art; the generic Stasis shell has no
fallback launcher icon. Explicit `--development-build` may omit the setting for
smoke builds. The generated manifest uses `@mipmap/ic_launcher` for both
`android:icon` and `android:roundIcon` when resources are supplied, and the
package receipt records the resource path. Packaging rejects incomplete or
escaping resource trees before publishing its output.

The release boundary validates the compiled APK or AAB resource table and
manifest, including all five legacy density variants and the adaptive icon.
For an APK, run `python tools/ci/check_android_launcher_icon.py game.apk`
with Android SDK `aapt` available. For an AAB, pass
`--bundletool path/to/bundletool-all.jar` or set `BUNDLETOOL_PATH` to the
official bundletool JAR. `mobile/android/build_release.ps1` applies this gate to
production AABs, as does `tools/android_release.py` during release finalization
and APK receipt verification.

Each output contains the same pieces:

- `aot/`: target-native game objects, generated entry bindings, ABI metadata
- `runtime/`: the shared SDL-only mobile runtime sources
- `common/`: the fixed `SDL_main` lifecycle adapter
- `stasis_mobile_package.json`: the versioned package receipt
- `stasis_provenance.json`: verified release identity and content hashes
- `android/` or `ios/`: a thin platform-native app project

Mobile packaging follows the selected entry module's import graph and the same
compiler-owned `@asset_path` validation used by `stasis check` and desktop builds. It includes
only validated manifest assets from reachable production calls plus transitive dependencies.
Relative literals use the declaring module directory. Both canonical `assets/...` and rooted
`/assets/...` project paths are accepted; the latter is a virtual root spelling and is staged as
`assets/...` beneath `stasis_game` on every target. Casing is checked identically on Windows and Unix.
URI, drive, UNC, embedded-backslash, and other host-rooted spellings fail compilation before
publishing a package. Bounded dynamic loaders must use
the manifest's `dynamic_assets` declaration; otherwise packaging fails before publishing output.
Android and iOS use the identical result.

The packaged runtime is the same canonical SDL command interpreter used by the
desktop distribution. The versioned guest buffer and deterministic trace
contract are documented in `shared_renderer_process.md`.

Potential Android release-shell additions are tracked in
`android_release_shell_backlog.md`; they must remain generic or opt-in adapters.

The runtime asset root is always the packaged `stasis_game` project root.
Canonical game paths therefore start with `assets/`; source-rooted `/assets/...` paths are
normalized to that same canonical form before runtime lookup. For compatibility with
older source-relative literals such as `../assets/foo.svg`, an explicit
packaged asset root normalizes `.` and leading parent segments without allowing
the resolved path to escape `stasis_game`.

No package contains the Stasis compiler, JIT, watcher, dynamic game loader, or
writable Stasis source.

Android and iOS also embed the provenance manifest below `stasis_game/`. Startup
diagnostics report the release/development label, tag, commit, and renderer ABI.

## Android arm64

Install JDK 17, Android SDK 35, NDK, CMake 3.22.1, Ninja, and Gradle 8.9. Keep
Official arm64 release packages use the authenticated prebuilt Android runtime
shipped in the same Stasis release. The runtime kit contains SDL3 3.4.10,
SDL3_image 3.4.4, ThorVG, and separate offline, network-host, and network-client
Stasis runtime archives. `package-mobile` verifies the release/source identity,
NDK 27.0.12077973, `arm64-v8a` ABI, API 26 floor, runtime/graphics ABI versions,
source hashes, and every staged file before generating a project. CMake hashes
the selected archives again and rejects an ABI, NDK, variant, or file mismatch;
it never silently rebuilds a missing official runtime.

Pass `--development-build` for the explicit source-build fallback. Development
and x86_64 emulator packages require local SDL3 and SDL3_image source checkouts:

```text
STASIS_SDL3_SOURCE=/absolute/path/to/SDL
STASIS_SDL3_IMAGE_SOURCE=/absolute/path/to/SDL_image
```

From the generated `android/` directory run `gradle :app:assembleDebug` or
`gradle :app:installDebug`. Gradle/CMake builds only `arm64-v8a`, compiles the
shared runtime, links the generated AOT objects, and packages
`assets/stasis_game`. No vcpkg installation is used.

Android network packaging stages the versioned `libstasis_network_v1.so` as a normal dependency for
manifest-v1/v2 capabilities and manifest-v3 explicit `stasis.network` selections. This preserves
the pre-v3 package receipt schema and keys while changing only the Android library path. Manifest v3
also records the selected library's provenance metadata. iOS continues to stage and statically link
`libstasis_network.a` for every manifest version.

The SDL shell preserves the logical dimensions requested by the game while
rendering into the device's native drawable surface. Original SVG files remain
in the packaged assets and are rasterized locally for the ratio between the
game's logical resolution and the device drawable. The shared runtime caches
those GPU rasters by source and logical target size, scales TrueType atlases for
the same drawable density, maps touch input back to logical coordinates, and
refreshes density-dependent caches after surface-size changes. Games should
author layout in logical coordinates rather than applying Android density
multipliers themselves.

The exact metric fields, aspect-fit input transform, safe viewport, cache keys,
and generation rules are documented in `display_metrics.md` and are shared with
desktop, Workshop JIT preview, and the generated release shell. On Android, a
three-finger tap toggles a rolling tick/render timing overlay in both Workshop
and the generated release app.

The generated Android release shell shows a loading page by default: the app
label as the title, a status line, and a progress bar, drawn by the Activity
over the SDL surface. Games need no code for it. The bar starts at 30% and
advances as asset loads settle. The runtime counts blocking sprite and font
loads made by `main()` and background sprite and audio requests, and exposes
the counts through `stasis_host_read_loading_progress`. The number of packaged
sprite, font, and audio files is the expected total, so the bar moves evenly
when `main()` loads many assets one after another. The page hides once
`main()` has returned and no load has been outstanding for 200 ms, so a game
that requests assets from early ticks keeps the page until they succeed, fail,
or are cancelled. Touches pass through to the game during that time. A runtime
error hides the page, and seam-test and replay launches do not show it. The
page appears after packaged asset verification, which still runs before the first
view is drawn. Until then the shell theme (`StasisGameTheme`) gives the launch
window and the Android 12 splash the loading page's background color, so the
wait reads as one loading screen. `docs/web_packaging.md` describes the matching Web behavior.

The Android release shell does not extract assets. The runtime's asset root is
`apk:stasis_game`, and sprites, SVGs, fonts, audio, provenance, and the network
guest bundle are read from inside the installed package through SDL. Assets stay
compressed in the APK, and app data holds only saves and a verification marker
of a few hundred bytes. Packaged files are read-only: a relative
`gfx_dump_png`/`gfx_dump_bmp` path fails there.

`package-mobile` scans the packaged assets and sets `STASIS_IMAGE_DECODERS` in the
Android CMake file, so `libmain.so` links the JPEG or libwebp decoder only when the
game ships that format. Prebuilt runtime kits carry both as separate static
libraries. A development source build that needs WebP fetches the SHA-256-pinned
libwebp source; for offline builds set `STASIS_LIBWEBP_SOURCE` to an extracted
libwebp 1.6.0 tree. A game distributed with the WebP decoder must reproduce
`LIBWEBP-LICENSE.txt` in its documentation or other materials.

Before SDL starts, the shell hashes every asset declared by
`assets/manifest.json` once per install, rejecting a bad package, and records
package name, release identity, and manifest SHA-256 in the marker. Later
launches read only the manifest. SDL looks in the app's files directory before
the package, so the shell first deletes the `files/stasis_game` copy (and its
staging and backup folders) that earlier releases extracted, and stops with a
diagnostic if the copy cannot be removed.

## iOS arm64

On macOS install Xcode and obtain device-capable `SDL3.xcframework` and
`SDL3_image.xcframework` bundles in one directory. The supported inputs are
the official SDL3 3.4.10 and SDL3_image 3.4.4 release DMGs, matching the
runtime's pinned source versions. From generated `ios/` run:

```text
xcodebuild -project StasisMobile.xcodeproj -scheme StasisMobile \
  -configuration Debug -sdk iphoneos -arch arm64 \
  STASIS_SDL_FRAMEWORKS=/absolute/path/to/frameworks \
  DEVELOPMENT_TEAM=YOUR_TEAM_ID build
```

The checked-in Xcode shell compiles the same runtime, links the iOS AOT objects,
and copies `StasisMobile/stasis_game` into the app resources. The generated
`Info.plist` deliberately supports landscape left and right only on iPhone and
iPad; the Android `orientation` manifest field does not configure iOS. Portrait
rotation is outside this v1 shell contract. The SDL window supplies a safe area
for notches and system overlays. On Android and iOS, Stasis fits the logical
canvas inside that usable rectangle and composites it at the safe drawable
origin. A full-surface safe area uses the direct window path. If SDL cannot
report a safe area, mobile hosts use the full window. An inset render target is
limited to 64 MiB (width × height × four bytes); a resize can briefly hold both
old and new targets (up to 128 MiB), in addition to the window backing and game
textures. Allocation failure rejects the frame and reports a runtime error.
Validate both supported landscape rotations, safe-area changes, screenshot
bounds, and touch mapping on a signed device before claiming iOS orientation
acceptance.

Device arm64 remains the v1 target; simulator execution is an optional CI
acceptance lane, not a physical-device or signed-device qualification. The
manual `tools/ci/build_ios_package.sh` helper supports
`STASIS_IOS_SIMULATOR_ACCEPTANCE=generics`: it packages
`samples/generics_collections`, builds the arm64 iOS simulator app, launches an
iPhone simulator with `IOS-GENERICS`, and verifies digest 507, rendered evidence,
package provenance, and bounds traps. The dispatch-only
`.github/workflows/ios-generics-simulator.yml` workflow stays outside ordinary PR,
nightly, and release gating. The network acceptance workflow builds both iOS
device and arm64-simulator network archives on macOS, but does not produce a
signed app. Simulator signing is ad hoc and uses no persistent signing identity.
A signed device install still requires a developer `DEVELOPMENT_TEAM` and
provisioning profile.

iOS opens the immutable app-bundle asset tree as ordinary files. The Android
package verification is not part of the shared iOS runtime contract.

When the project declares the optional `network` capability, packaging also
requires a macOS host with Xcode and the `aarch64-apple-ios` Rust target. The
toolchain builds `stasis_network` as a release static library, stages it under
`ios/network/`, links it through the generated `StasisMobile.xcconfig`, and
places the signed/static `network_guest.bundle` in the iOS asset root. The
generated package metadata uses iOS paths and defines `STASIS_NETWORK_ENABLED=1`;
non-network packages contain none of those references.

Official toolchain archives resolve network libraries relative to the installed
executable from `mobile/network/<target>/libstasis_network_v1.so` on Android (iOS keeps its
platform-required static archive) and the shared
`mobile/network/include/stasis_network.h`; they do not depend on the source
checkout used to build the compiler. Source-tree Cargo builds retain a
development fallback. Nightly Linux and Windows release archives publish the
prebuilt Android arm64/x86_64 libraries. They do not include iOS network archives;
source-tree builds on macOS can build the iOS library with Xcode when packaging
a network-enabled iOS app.

Nightly archives receive Android support files from a fail-closed, pinned
mobile-network build job using Android NDK 27.0.12077973/API 26 before archive
provenance is generated. Android packaging from an official toolchain therefore
does not need the Stasis source checkout or Cargo to build the network library.
The Android object has SONAME `libstasis_network_v1.so`. Release APK auditing requires
the object only when host or client networking is enabled, forbids it offline, proves
the ELF machine matches the sole packaged ABI, verifies every `PT_LOAD` segment for
16 KiB alignment, and verifies the stored APK entry begins at a 16 KiB boundary.

The network shell requests `NSLocalNetworkUsageDescription` with a clear nearby
friends explanation. v1 uses direct TCP/unicast and does not request Bonjour,
multicast, or discovery entitlements. After host startup, the native UIKit shell
offers a Copy URL / Dismiss alert. The pairing URL is copied through bounded
native memory only and is never placed in Stasis state, snapshots, logs, or
guest data. See Apple's [Local Network
Privacy](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)
and [`NSLocalNetworkUsageDescription`](https://developer.apple.com/documentation/BundleResources/Information-Property-List/NSLocalNetworkUsageDescription)
guidance. Physical iOS signing, installation, and device pairing remain release
gates.
