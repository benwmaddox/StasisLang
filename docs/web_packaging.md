# Web packaging

For a packaged native application serving this bundle to nearby browsers, see
[Desktop LAN host packages](desktop_network_packaging.md).

Stasis packages a browser game with the same `package` command used for desktop and mobile:

```text
stasis package --target web --development-build
```

Release toolchains omit `--development-build`. The default output is
`dist/<project-name>-web/` and contains:

- `index.html`, `game.js`, and `game.wasm`: an inspectable static-hosting bundle;
- `assets/`: the same reachable, prepared release assets selected for Android/desktop packaging;
- network-enabled packages additionally contain `network_guest.bundle`, a bounded archive of the
  three core web files plus every reachable prepared asset (including nested font/audio/image
  paths) used by the native LAN host;
- `stasis_provenance.json`: the normal package provenance receipt.

Release packages keep the WebGL renderer and frame telemetry, and omit the
browser playground and performance HUD implementation. Release replay execution
code is included only when the project opts in with `web.replay`. Release
packaging shortens local JavaScript names and minifies the inline viewport
script as well as `game.js`. Development packages retain the tooling and
readable source.

For the current renderer mapping, measured Web baseline, and staged design for
larger rectangle and sprite workloads, see
[GPU instancing for large Stasis scenes](gpu_instancing_report.md).

## Portal ad profiles

Web packages default to the `none` profile and load no portal SDK. A project may set one default in
`stasis.json`:

```json
{
  "web": {
    "portal": {
      "provider": "gamedistribution",
      "game_id": "your-public-game-id"
    }
  }
}
```

The supported providers are `none`, `crazygames`, `gamemonetize`, `gamedistribution`, and `poki`.
GameMonetize and GameDistribution require a public `game_id`; the other providers reject one. A
package command can override the manifest profile. These commands omit `--development-build` and
therefore make the release web package:

```text
stasis package --target web --portal-profile crazygames --out dist/web-crazygames
stasis package --target web --portal-profile gamemonetize --portal-game-id "your-public-game-id" --out dist/web-gamemonetize
stasis package --target web --portal-profile gamedistribution --portal-game-id "your-public-game-id" --out dist/web-gamedistribution
stasis package --target web --portal-profile poki --out dist/web-poki
stasis package --target web --portal-profile none --out dist/web-none
```

If a required ID is already present for the same provider in the manifest, the command may omit
`--portal-game-id`. An explicit `--portal-profile none` clears a manifest selection. With no
`--out`, the `none` package goes to `dist/<project-name>-web/`, and each portal profile gets its
own `dist/<project-name>-web-<provider>/` directory. When scripting several builds, keep those
directories distinct; a supplied `--out` is used as that exact package directory. `--out` must be a
non-empty path relative to the project root; absolute paths are rejected.

A portal output contains the normal web package and a deterministic `<provider>-upload.zip` next
to it. Its entries are sorted, have normalized timestamps, and begin at the package root (`index.html`,
`game.js`, `game.wasm`, and retained assets); the ZIP does not contain itself. The `none` profile
does not emit an upload ZIP. The package config selects just one SDK. It includes the shared
`ad_lifecycle.js` module and injects the selected public configuration; the module loads only that
provider's SDK. This SDK wiring is not portal approval, live ad fill, or permission to use an
intrusive placement. Follow the [request, reward, and placement contract](web_ads.md) for host
behavior, provider capabilities, and placement guidance.

The guest reports `Requesting` while ad state is unknown, then `Loading` only after documented
GameDistribution per-ad progress. Unknown state gets 5 seconds from request acceptance; confirmed
GameDistribution loading gets one 30-second cap from its first progress event. Actual playback has
no load deadline and remains blocked until provider terminal evidence. Other providers stay in the
unknown state until start or terminal evidence because the adapter has no documented per-ad loading
signal for them.

For local browser acceptance, build a development package and use the CDP runner. Its SDK
interception supplies a deterministic test fake at script evaluation; it does not contact the
selected vendor. Node 24, Chrome, and `ffmpeg` must be available:

```text
stasis package --target web --development-build --portal-profile gamedistribution --portal-game-id "your-public-game-id" --out target/web-gamedistribution-test
node tools/run_web_ad_browser_acceptance.mjs target/web-gamedistribution-test target/web-ad-browser-acceptance gamedistribution
node tools/run_web_ad_browser_acceptance.mjs target/web-gamedistribution-test target/web-ad-browser-acceptance gamedistribution --pointer=touch
```

The runner also accepts `--sdk-failure` and `--module-failure` to exercise SDK-script and dynamic
`ad_lifecycle.js` import failures in Chrome. These flags are validation modes, not package profiles.

Desktop and mobile packages may stage `network_guest.bundle` so their LAN browser can play the
game. That embedded LAN guest is deliberately packaged with the `none` profile and does not load
a portal SDK. A `web.portal` manifest entry does not enable third-party SDKs inside the native LAN
guest. To select a portal, package the direct Web target with `--target web` and its profile.

Release packaging runs Binaryen's `wasm-opt -Oz` when `wasm-opt` is on `PATH` and also accepts the
unhyphenated `wasmopt` executable name used by some Windows tool layouts. Set
`STASIS_WASM_OPT` to an explicit executable path for pinned toolchains or CI. A configured
optimizer that fails aborts packaging; when no optimizer is discoverable, packaging succeeds with
the original module and reports `wasm_optimized: false` in JSON output. Development packages skip
optimization so their full diagnostic names remain available. The optimized bytes are written to
`game.wasm`.

## State storage

The Wasm backend keeps persistent fields flattened from named structs in one
linear-memory allocation. Fixed collections retain their structure-of-arrays
field planes in that allocation, and scalar struct fields plus collection
metadata receive compiler-reported offsets alongside them. True top-level
scalar globals may remain Wasm globals; function parameters and temporary
values remain Wasm locals.

Primitive collection views cross calls and host imports as one opaque `i32`
handle. The handle is distinct from the physical byte offset and remains unique
even when two zero-capacity collections occupy no bytes at the same offset. The
generated memory-layout table publishes both `handle` and `offset`; browser host
operations resolve the handle before touching linear memory. Package config and
the immutable module export identify collection-view ABI version 2, and startup
rejects mixed versions before invoking the guest.

The host never looks a global up by name hash. Release modules export only the
window-request globals the host reads each frame (`WEB_HOST_GLOBALS`) as Wasm
globals under their paths; development modules export every Wasm global. A
global stored in linear memory is read at its `memory` layout offset. The
package config carries no `globals` table.

The package must be served over HTTP. From the package root, for example, run
`python -m http.server 8000` and open `http://localhost:8000/`.
Self-contained single-file HTML output is intentionally deferred; web packages keep Wasm and
assets external so hosted output remains compact and follows the same asset preparation path as
Android and desktop packages.

The browser shell owns page fitting and the guest owns its logical canvas. Projects may seed the
authored size with `web.viewport`; for example, a Sheep Herder build authored at 1600 by 720 uses:

```json
{
  "web": {
    "viewport": { "width": 1600, "height": 720 }
  }
}
```

Both dimensions must be integers from 1 through 8192, and omitted settings default to 640 by 360.
The generated canvas publishes this logical size before guest startup while retaining a safe
640-by-360 initial physical backing; the runtime allocates its fitted, capped backing afterward.
The shared `index.html`
shell opts into `viewport-fit=cover`, reserves the CSS safe-area insets, and uses `svh`/`dvh`
fallbacks. Its inline fitter uses `visualViewport.width`/`height` when available (with the layout
viewport as a fallback), refitting on window resize, orientation changes, and visual-viewport
resize/scroll. The shell keeps the canvas aspect ratio centered inside the currently visible safe
area; the body clip box moves with a nonzero visual-viewport origin so its overflow clip and canvas
remain together. It changes CSS dimensions only and never rewrites the canvas `width`/`height`
backing resolution. The runtime publishes `data-logical-width` and `data-logical-height` metadata;
the fitter observes only those attributes and uses them for aspect fitting, so physical backing
changes cannot alter layout or create a MutationObserver loop. The runtime then allocates the
physical backing from the fitted CSS rectangle and effective DPR under explicit axis and 64 MiB
caps. Pointer coordinates remain guest-logical through `getBoundingClientRect()` in the runtime,
including after a toolbar or orientation change. The runtime's private synchronous refit hook runs
before an intentional logical resize is reported in HostFrame; extent events are coalesced into one
generation, while origin-only scroll remains quiet. Consumers should not add post-processing resize
or fullscreen controls. Browser resize and orientation changes never rewrite logical dimensions;
guest code may still intentionally request a new logical canvas size later through the existing
host request contract.

## Atlas memory budget

Web packages may set an optional byte budget for live WebGL sprite and text atlas pages:

```json
{
  "web": {
    "atlas_budget_bytes": 67108864
  }
}
```

The value must be a positive JavaScript safe integer. An omitted field applies no game budget;
browser and GPU allocation limits still apply. Packaging projects the field to
`STASIS_GAME.atlasBudgetBytes` in both development and
release bundles. The runtime checks the requested page size and currently allocated page bytes
before creating a GPU texture, and reports the configured budget, current allocation, requested
page bytes, and live page count when the budget would be exceeded. Releasing a sprite or text
resource returns an empty page's bytes to the live budget; context restoration rebuilds the live
accounting for the new WebGL context.

Manifest-v2 projects default `graphics.sprite_atlas_page_size` to 2048 (16 MiB per RGBA8 page).
If set, `web.atlas_budget_bytes` must fit one configured page; packaging rejects smaller budgets
instead of silently shrinking the page. Device limits still deterministically clamp a supported
page down to the greatest allowed power of two.

Atlas pages use the browser's `MAX_TEXTURE_SIZE`. Texture creation, upload, context loss, and
budget failures remain visible WebGL errors. The runtime does not downscale or switch to a
Canvas2D fallback when a page cannot be allocated.

Web packages do not render an audio-enable control. The runtime requests audio immediately and
automatically retries on the first pointer or keyboard gesture when browser autoplay policy starts
the audio context suspended.

The public `AudioStream` API uses the same eight `stasis_jit_audio_*` imports as
native builds. The Web adapters copy interleaved stereo f32 PCM before returning
the accepted frame count; callers may immediately reuse their sample buffer.
The running queue is bounded by `max(8192, target_latency_frames * 4)` frames.
While suspended it is additionally capped at 100 ms and 32 pending pushes, so
callers must honor partial acceptance. Queued frames count remaining PCM, excluding
the scheduling lead-in. Mute and volume are authored PCM values, as on native.
Web underruns count refills that arrive after the previous scheduled PCM drained.
Closing drops queued PCM and stops its sources; reopening creates a new stream.
Device initialization or scheduling failure reports failure rather than accepting
inaudible work. Browser autoplay suspension is an available but paused device;
pointer/keyboard gestures resume it, and page lifecycle events suspend/resume it.
Public `AudioVoice` play, stop, playing, pause, and volume/pan bindings also use
their `stasis_jit_audio_*` names and share the existing effect voice implementation.
The PCM fixture retains all thirteen stream/voice imports to catch the missing
bindings reported by both Marble Run and Gambit Guard during real Wasm startup.

`samples/audio_stream_pcm` and `tools/run_audio_stream_browser_acceptance.mjs`
provide deterministic package and rendered-audio conformance evidence. The runtime
JavaScript is embedded in the compiler, so its official release checksum covers
these adapters. Ship the compiler, native runtime and stdlib together using the
release provenance workflow, then regenerate consumer vendor/package output from
that release. Local source proofs do not authorize a consumer release repin.

## Loading shell font

The optional `web.loading_font` manifest field selects a project font for the static loading title:

```json
{
  "web": { "loading_font": "/assets/fonts/display.ttf" }
}
```

The value may be rooted (`/assets/...`) or project-relative (`assets/...`), but must name an
existing `.ttf`, `.otf`, `.woff`, or `.woff2` file under `assets/`. `stasis check` and packaging
validate the path before producing output. Web packages retain the configured font even when the
game does not load it through Stasis code, preload it in the HTML shell, and use it for the loading
title. Projects without this field keep the Georgia fallback and the same loading DOM contract.

When the loading font is also opted into manifest-v2 `release.font_subsetting`, release packaging
adds every Unicode scalar from both the authored loading title and its CSS-rendered uppercase form
to the compiler's finite coverage before invoking the pinned subsetter. The transform runs after loading-font staging, so the static-shell copy cannot
overwrite the final bytes. Development Web packages keep the complete source font. See
[`text-coverage-proof.md`](text-coverage-proof.md) for the conservative proof and legal metadata
contract.

## Runtime contract

The browser owns `requestAnimationFrame`, input collection, Canvas 2D command execution, WebAudio,
and the performance HUD. The compiled Wasm guest owns `main`, `tick`, `render`, and game state.
The browser populates the canonical HostFrame arrays and consumes the existing graphics command
buffers, matching Android/Windows. Browser policy (fullscreen gestures, Clipboard API, local
storage, and WebAudio unlocking) remains in JavaScript.

Before the Wasm module and game assets are ready, `index.html` displays a static, title-aware
loading shell. The package generator substitutes the manifest game name into
`#stasis-loading-title`; the separate `#stasis-loading-status` line is the live status target
updated by both browser runtimes. The shell uses only inline HTML/CSS so it remains available on
slow or offline starts. `setLoading` keeps the title and decorative structure intact while it
updates that status, hides the shell after readiness, and leaves it visible with a readable error
status when startup fails. The `stasis-loading` element retains `role="status"` and
`aria-live="polite"` for assistive technology.

The shell also shows a determinate `#stasis-loading-progress` bar by default; games need no code
for it. The first 30% follows the streamed Wasm download against the size the packager records.
The rest advances as each tracked asset settles: sprites and fonts loaded by `main()`, plus sprite
and audio requests made from `tick()` while the shell is still up. The packaged asset count is
the expected total, so the bar moves evenly when requests arrive one at a time. After startup the game runs
behind the shell, which hides once no tracked request has been outstanding for 200 ms, so a game
that requests assets from early ticks keeps the shell until they succeed, fail, or are cancelled.
Pointer input passes through to the canvas during that hold. Requests made after the shell hides
never bring it back, and audio loaded with the synchronous `main()` API does not delay startup.
`document.body.dataset.ready` turns true when startup succeeds, before the page hides; tools that
screenshot the game must also wait for `#stasis-loading` to have `data-hidden="true"`.

Development packages include a performance HUD that is hidden by default. Press F3 to toggle it,
or use `?stasis-hud=1` to start it visible for automation and mobile-browser testing. The HUD shows
current and warmup-excluded worst observed `tick`, `wasm render`, `browser replay`, and total `frame
work` time. Tick is guest simulation, wasm render is guest command-buffer generation, browser replay
is host execution/compositing, and frame work is their sum. The 16 ms verdict uses worst total frame
work. Body datasets expose each phase and `worst*Ms`; `renderMs` and `worstRenderMs` remain
combined-render compatibility aliases even while the HUD is hidden. Release packages omit the
performance HUD. Browser audio is requested
immediately and retried on the first pointer or keyboard gesture when autoplay policy initially
suspends it; subsequent `web_play_tone` calls originate in Stasis game logic.

## Current compiler and host lane

The web backend emits a real WebAssembly module from the same reachable HIR used by JIT and AOT. It
supports integer, boolean, `f32`, and `f64` values; scalar and structured-global fields; fixed
primitive/SoA collection storage; native-shape three-word struct views; internal collection views;
strings as stable compiler handles; conversions; calls; arithmetic; short-circuit conditions;
`if`; `for`; and `foreach`. Every indexed access receives a bounded Wasm trap check.

The browser reads the existing `gfx_cmd_i32`, `gfx_cmd_f32`, and `gfx_cmd_u8` command buffers. This
keeps clear, line, rectangle, ordered sprite, and cached/dynamic text rendering on the same guest ABI
as desktop/mobile. Release asset validation and preparation retain only reachable manifest assets;
PNG, SVG, TTF, WAV, and MP3 files are placed under `assets/` and loaded as external package files.
WebAudio playback requested during `main()` is queued until the audio context starts or a user
gesture unlocks it.

When a staged asset manifest is present, a release `game.js` carries only the
browser-consumed `asset_metadata` fields: encoding, prepared width and height,
and logical width and height. Package-relative paths are already the table keys;
byte lengths, hashes, the repeated per-item path, and the asset-package identity
are audit data rather than browser runtime state. The complete prepared manifest
remains in `assets/manifest.json`, its digest-bound identity remains in
`stasis_asset_package.json`, and the complete derived metadata map is copied into
`stasis_provenance.json`. Development packages retain the complete metadata and
asset-package identity in readable `game.js` for inspection. `game.assets`
remains the explicit source-to-package override table.

After feature and import linking, release JavaScript is parsed, compressed, and
printed deterministically by the pinned in-process Oxc minifier. Development
JavaScript is left unminified and source-friendly. The provenance manifest and
JSON command receipt report raw UTF-8 and deterministic gzip byte counts before
and after JavaScript minification and metadata projection. Gzip measurements use
level 9 with an mtime of zero. Network guest bundles embed the exact final
`game.js` bytes written beside the bundle.

Release packages with portal profile `none` omit the portal adapter code from
`game.js` and the ad controls and styles from `index.html`. Reachable guest ad
imports still return the unavailable result.
When replay is disabled, release `game.js` keeps the host frame schema and
observed input fields used during live play. Development and replay-enabled
packages retain the full replay compatibility descriptor.
Release packages missing either of the required shared graphics buffers omit
the command decoder and retain the direct WebGL drawing path.

The visible canvas is WebGL2-only. Sprites, host-private solid texels, lines,
and prepared text textures use one instanced textured-quad path; logical clips
map to GL scissors and compatible adjacent sprite/solid commands retain exact
source-over order in one submission. Canvas2D is used only to rasterize image
and text resources before atlas upload. Missing assets use a deterministic
atlas placeholder, oversize resources use the same backend in a dedicated
domain, and unavailable WebGL2 produces a visible unsupported error.

Release Wasm exports lifecycle/host-access functions and memory, but keeps Stasis globals private.
Development packages additionally export globals and full reachable function names for diagnostics;
release export names remain in the Wasm export section while `wasm-opt` may discard the optional
custom name section. Called overload families that cannot be selected from HIR identity still fail
with deterministic diagnostics.

Web packaging carries the reachable Wasm import set into host linking and retains the bridge
functions required by the game. It omits audio declarations, helpers, imports, and the sound-unlock
UI unless a reachable function imports audio. JIT and AOT both compute function reachability
before backend emission, so unreachable Stasis functions are excluded consistently across targets.

`samples/web_export_smoke` is the end-to-end acceptance project. It verifies compiled movement,
keyboard and pointer input, Canvas rendering, a Stasis-triggered WebAudio tone, the performance HUD,
and the static package layout.

`samples/pong_web_minimal` is the dependency-linking acceptance project. It is an autonomous Pong
game drawn only with canvas rectangles and text. It intentionally declares unreachable audio and
keyboard helpers; package tests require those helpers and host functions to be absent from both
`game.wasm` and `game.js`, and require the sound UI to be absent from `index.html`.

`samples/pong_web_standard` is an idiomatic, plain HTML and JavaScript implementation of the same
gameplay and presentation. It provides a direct size and behavior comparison for the Stasis web
package without adding audio, input, image, font, or framework dependencies.

The existing `samples/windows_launch_smoke` and `samples/audio_asset_playback` fixtures are also web
package gates. Together they cover the shared graphics command buffers, PNG/SVG/font assets, and
decoded WAV/MP3 WebAudio playback.

## Slice reflection (2026-08-13)

- Good: compiling the unchanged Windows rendering and audio fixtures exposed the exact storage,
  qualified-call, asset, and browser-policy seams needed for a credible export target.
- Bad: the first scalar slice treated parser assignment labels as semantic storage and emitted all
  indexed functions, which hid global resolution and overload/reachability constraints.
- Adjustment: every web lowering addition is now gated through reachable compiler HIR, semantic
  global/collection tables, bounded memory accesses, and at least one existing-game package.

Theory gained: the durable cross-platform boundary is a reachable Wasm guest that owns state and
writes the existing command buffers; JavaScript owns only browser policy and host resources. The
same mapping predicts that another bounded renderer command can be added in the browser without
changing gameplay code or introducing a second compiler path.

Release optimization reflection:

- Good: optimizing the already-linked Wasm module preserves a single compiler/runtime path while
  reducing the hosted payload.
- Bad: relying only on process `PATH` makes long-running build agents miss newly installed tools.
- Adjustment: release packaging accepts an explicit `STASIS_WASM_OPT` path and reports whether
  optimization was actually applied, including before/after byte counts.

Theory gained: Wasm size optimization belongs after semantic lowering and linking but before the
static package is assembled. A browser acceptance pass validates the preserved host ABI.

Emitter cleanup reflection:

- Good: replacing paired signed bounds traps with one unsigned comparison preserved negative and
  upper-bound rejection while materially shrinking a large unchanged game module.
- Bad: the initial encoder represented every local as a separate declaration group and appended a
  fallback result even when every terminal branch already returned.
- Adjustment: keep local Wasm cleanup limited to directly provable encodings; leave inlining,
  stackification, and cross-function optimization to Binaryen.

Theory gained: for a nonnegative collection length, `index >=u length` is exactly the union of
`index < 0` and `index >=s length`. Together with grouped local declarations and proven terminal
returns, this reduces the guest before Binaryen without creating a second semantic pipeline.

Function-level host-linking reflection (2026-08-15):

- Good: reusing the Wasm emitter's reachable import set made browser host selection a direct linker
  decision instead of a second source scanner.
- Bad: the original static browser host mixed optional audio policy with mandatory frame/render
  policy, so dead guest functions were removed while their JavaScript support remained.
- Adjustment: optional browser capability blocks must be keyed from reachable imports, with an
  end-to-end sample that contains deliberately unreachable feature calls.

Theory gained: a target package is only as dependency-aware as both sides of its ABI. Reachable HIR
selects guest functions and imports; carrying that same import set into host linking removes unused
browser policy without inventing target-specific reachability. An adjacent prediction is that
storage, clipboard, and sprite/font support can move behind the same import-keyed host blocks.
