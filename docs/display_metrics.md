# Display metrics contract

For game-facing coordinate spaces, transform ownership, and layout rules, see
[Display and coordinate spaces](knowledge/display-and-coordinate-spaces.md).

Stasis games author rendering and input in one logical top-left coordinate
space. `init_window(360, 720, ...)` therefore selects a `360 x 720` logical
canvas even when the platform owns a `1080 x 2400` native window and drawable.
Native resize, orientation, density, and surface changes never silently replace
the requested logical dimensions.

The runtime tracks these values separately:

- logical size: stable game coordinates requested by `init_window` or
  `set_window_size`
- native size: platform window or surface coordinates used by pointer events
- drawable size: actual render-target pixels
- content viewport: the centered aspect-fit rectangle in the native/drawable
  surface; unused pixels are letterbox or pillarbox space
- safe viewport: the platform-usable area intersected with the content viewport
  and reported in logical coordinates
- available presentation extent: the platform's safe-area-adjusted space in
  which a guest may choose a presentation size; it is independent of the
  current logical canvas, native window/canvas, and drawable backing
- content scale: drawable content pixels per logical pixel, including values
  below `1.0` when the canvas is downscaled
- raster scale: the effective SVG/font cache density, clamped to `1.0..8.0` so
  low-resolution surfaces do not destroy source detail and extreme surfaces do
  not create unbounded rasters

Pointer positions are transformed from native coordinates through the content
viewport, then clamped to the logical canvas. Normalized pointer coordinates
are relative to the safe logical viewport. The forward and inverse transform
use the same aspect-fit values, including letterbox offsets.

The content viewport uses the largest centered rectangle that fits the current
usable surface without changing the logical aspect. A `1600 x 720` game on a
`1280 x 720` surface occupies `1280 x 576` with 72-pixel top and bottom bars;
on a `2560 x 1080` surface it occupies `2400 x 1080` with 80-pixel side bars.
On Android and iOS, the SDL window safe rectangle is the usable surface. When
it has insets, the host draws into a safe-sized target and composites it at the
safe drawable origin, so cutouts do not crop the game. The mobile safe logical
viewport then spans the whole logical canvas. Desktop work-area insets retain
the intersected safe logical viewport. Native and drawable extents apply the
fit separately; fractional rounding may differ by one physical pixel while
pointer mapping remains in logical units.

## HostFrame API

`graphics.stasis` transitively imports the public `HostFrame` snapshot. A game
owns one global instance and refreshes it once at the start of each tick (or
frame for a frame-driven host):

```stasis
global host_frame: HostFrame;

function tick(): i32 {
    host_frame.refresh();
    if (host_frame.quit_requested) { return 1; }
    return 0;
}
```

`refresh(self: HostFrame): void` is the sole operation on the snapshot. Reads
then use the public fields directly. Frame metadata includes `time_ms`,
`time_us`, `tick_index`, `version`, `flags`, and `tick_hz`; lifecycle state
includes `window_focused`, `window_minimized`, and `quit_requested`. Input is
available through `pointer_count`, `dropped_pointer_count`, the bounded
`pointers[8]` records, and `keys[512]`.

Display state is grouped under `host_frame.display`:

| Fields | Meaning |
| --- | --- |
| `screen_width_px`, `screen_height_px` | compatibility slots populated with available presentation extents, not guaranteed physical monitor dimensions; prefer `available_width` and `available_height` |
| `native_width_px`, `native_height_px` | native window or surface extent |
| `drawable_width_px`, `drawable_height_px` | render-target pixel extent |
| `logical_width`, `logical_height` | stable game coordinate extent |
| `safe_x`, `safe_y`, `safe_width`, `safe_height` | safe logical viewport |
| `available_width`, `available_height` | available presentation extent |
| `content_scale`, `raster_scale` | presentation and resource density scales |
| `resized`, `generation`, `density_generation` | change notifications |

Available presentation values are scalar platform units:
CSS pixels after safe-area accounting on Web, desktop usable-area units on
the native window's current display (with the primary display only as a
fallback), and safe SDL window units on Android and iOS. They are populated
into the private raw frame before guest `main()` and every `tick()`; the public
snapshot reflects them after `refresh()`. Native hosts can call
`stasis_get_display_metrics` for the pre-existing display geometry.

`host_frame.display.generation` advances once when any logical, native, drawable, or
available-presentation extent changes. This includes safe visible viewport
changes on Web even when the fitted CSS canvas remains pinned at the same size.
`host_frame.display.density_generation` advances only when the effective raster scale changes.
Callers can therefore rebuild responsive layout or surface state on display
generation while invalidating density-dependent resources exactly once per
cache-key change.

For SDL renderer hosts, drawable size comes from `SDL_GetRenderOutputSize` and
always names the complete physical render target. It is not the current fitted
logical-presentation output. The latter can retain the previous canvas's
letterboxed dimensions during a portrait/landscape transition. Stasis first
samples the full backing, derives the fitted drawable viewport separately, and
then applies the requested logical presentation. Consequently a logical canvas
change can alter content scale and density without ever replacing the backing
receipt with a stale fitted-content size.

## Web display boundary

The browser host keeps four extents separate: the available safe visible
viewport, the guest logical canvas, the CSS rectangle selected by the shell
fitter, and the physical canvas backing. The shell publishes the available
extent before its viewport-change event. The HostFrame never derives slots
`56/57` from the fitted CSS rectangle, logical size, or backing allocation.
`data-logical-width` and `data-logical-height` on the canvas are the shell's
layout metadata; the shell never derives its aspect ratio from the physical
`canvas.width` or `canvas.height`. The host allocates the physical backing as
the CSS extent times the effective `devicePixelRatio`, rounded to whole pixels
and reduced as one scale when the 8192-axis or 64 MiB backing cap would be
exceeded. `data-*` receipts expose logical, CSS, backing, DPR, scale, cap, and
generation values for inspection.

The visible canvas is WebGL2. Its viewport uses backing pixels while shader
uniforms retain logical dimensions; logical clips are converted once to GL
scissors. Rectangles, lines, prepared text textures, and sprites all use the
same textured-quad path, with no Canvas frame replay or intermediate
composite. Offscreen Canvas2D is limited to image and text resource raster
preparation before texture upload. Pointer coordinates use the
CSS bounding rectangle and map back to the logical canvas, including after a
resize, orientation change, or DPR change.

Web sprite preparation uses bounded density tiers (`1`, `1.25`, `1.5`, `2`,
`3`, `4`, `6`, and `8`). A cache key includes canonical source identity,
logical target extent, the selected physical output dimensions and tier, and
fixed raster options; raw DPR and intermediate scale values are not key
components. PNG sources are never enlarged into a derived tier; an
under-provisioned source is retained with an explicit `data-asset-fallback`
receipt. The runtime publishes source, prepared, decoded, atlas, and cache
pixel/byte receipts (`data-asset-source-*`, `data-asset-prepared-*`,
`data-asset-decoded-*`, `data-asset-atlas-*`, and `data-asset-cache-*`) where
the browser can know them. Density generation invalidates each live atlas
entry once, and stale async preparations are rejected by resource generation
and tier key before becoming drawable.

Native SDL sprite preparation and the Android Workshop preview use the larger
rounded fitted-viewport axis without the public 8x display-density cap. A
sprite-sheet crop contributes the displayed-pixels-per-logical-source-pixel
ratio, including nonuniform or negative instance scale; rotation does not
change that sampling magnitude. Requirements for every use of a shared handle
are combined before preparation. Logical destination geometry, crop
coordinates, pivot, tint, alpha and order remain unchanged.

In the native SDL runtime a requirement above 1x is rounded up to a
quarter-octave step (1, 1.19, 1.41, 1.68, 2, 2.38 and so on; within 1/512 of a
step counts as that step), so a moving camera zoom rebuilds a sheet a few times
rather than on every frame. A sheet grows at once and by default stays that
large, so art drawn at its largest during loading is not rebuilt in play.
A project that sets `graphics.shrink_unused_sprites` gives growth back: when no
draw has needed its current step for 300 accepted frames it is prepared again at the largest step
drawn in the later half of that time, or at 1x, one sheet per frame. A sheet
that is not drawn at all returns to 1x the same way. A raster that falls to half
its slot's area or less moves to a fitting slot, and only one empty shared page
of a group is kept. Published pixels are never re-prepared. Web and the Android
Workshop keep their own sizing.

With `graphics.async_sprite_growth` the native runtime does not rebuild a sprite in the draw
that asks for more. The sprite keeps its raster, one worker makes the larger one (at most two
jobs at a time, behind the guest's own loads), and the drawing thread uploads it in bands to a slot
reserved beside the old one, so the old raster is drawn until the last band is in. A job ends
unused if the sprite is released or reloaded, the density or the renderer changes, or something
else already made the raster as large. Pages made for these rasters are not cleared first.

The asset manifest currently selects one canonical raster source by path and
content hash; it does not define density-family variants. When that source is
smaller than the required physical raster, native SDL and Workshop keep the
logical draw intact but report `source-underprovisioned` with source, required
and prepared dimensions plus decoded and prepared byte counts. The displayed
fallback may therefore be interpolated, which is explicitly not a claim that
new source detail was recovered. SVG sources remain resolution-independent.
Cache identity includes the exact prepared size and resource generations;
resize, async publication and renderer restoration replace resources
transactionally while stable requirements reuse the existing preparation.

### Web text sampling

Web text uses a separate `textRasterScale` receipt. It covers the larger of the
actual backing-width/logical-width and backing-height/logical-height ratios,
with a minimum of 1. It rounds upward to an available density tier through 8x;
above 8x it uses the actual ratio. This includes CSS fitting, DPR and the final
backing allocation caps, and covers both axes of nonuniform transforms.

Canvas dimensions are `ceil(logical extent * textRasterScale)`. Canvas drawing
uses each rounded dimension divided by its logical extent, matching the atlas
quad mapping exactly so fractional rounding does not shift the logical baseline.
Texture extent failures are explicit; text never falls back to a smaller bitmap.
Prepared-cache and atlas accounting use physical dimensions. Font readiness,
release and calibration invalidation remain unchanged. Sampling-scale changes
invalidate prepared text including fallback handle zero; unchanged text sampling
reuses it even when the separate sprite density tier changes.

See [the #639 platform audit](validation/text_physical_raster_639.md) for the
remaining native/mobile qualification work and browser evidence.

## Resource cache policy

SVG entries are keyed by canonical source identity, logical target extent, the
current raster scale, and the fixed raster options used by the shared runtime.
Native font and cached-text entries use logical font size plus a bounded backing scale.
Desktop fonts use at least 2x backing resolution for small fitted text, or the
higher current raster scale up to 8x, and use linear filtering when drawn down.
Raster dimensions use checked, bounded `ceil(logical_extent * font_scale)`;
measurement, layout, and draw geometry divide by that exact scale, so the
logical size remains unchanged.

Desktop sprite extent calculation uses the exact integer logical/full-backing
ratio rather than applying `ceil` to a rounded floating-point scale. Font
backing uses the bounded font scale described above. With
`STASIS_GFX_LOG_SPRITES=1`, each
successful initial or replacement preparation emits a current-resource receipt
containing its handle, source bytes, logical and raster extents, and density
generation; font receipts also include the live atlas extent.
Window presentation receipts name both the display generation and density
generation so acceptance evidence can reject resource receipts from an older
backing.

Desktop and packaged mobile builds perform this policy in
`runtime/stasis_graphics.c`. Workshop and generated release apps receive
the same logical/native/drawable metadata in reserved current gfx_cmd header slots,
use the same aspect-fit viewport, and replace SVG/font/text textures when the
density generation changes. Those metadata slots are host-populated and are
not part of the command trace, so JIT/AOT command parity is unchanged.

Desktop presentation is explicit and independent from the logical canvas:

- `init_window(width, height, title)` and `set_window_size(width, height)` select
  a restored, resizable window whose client size uses the requested logical
  dimensions.
- `set_maximized(1)` fills the window-manager usable work area while preserving
  taskbars, docks, panels, and normal window chrome. It does not change the
  logical size last requested by `init_window` or `set_window_size`.
- `set_maximized_canvas(width, height)` changes the logical canvas and keeps the
  native presentation maximized. SDL aspect-fits that canvas with letterbox or
  pillarbox buffers when its aspect ratio differs from the native surface.
- `set_maximized(0)` restores a windowed presentation using the retained logical
  dimensions.
- `set_fullscreen(1)` remains borderless desktop fullscreen and is not an alias
  for maximized presentation. `set_fullscreen(0)` returns to the retained
  windowed dimensions.
- Android and iOS continue to own a fullscreen native surface; maximized
  requests preserve logical dimensions but do not alter that platform policy.

Requests published during `main()` are applied immediately after startup, and
requests published during `tick()` are applied at the next between-tick host
boundary in both JIT and packaged AOT runners. A common portrait setup is:

```stasis
init_window(360, 720, "Portrait Game");
set_maximized(1);
```

A responsive game can switch between purpose-built logical canvases without
restoring or resizing the desktop window:

```stasis
set_maximized_canvas(720, 360);
```

On Android and iOS the native surface remains platform-owned fullscreen while
the requested logical canvas changes through the same between-tick mailbox.

The title argument remains a compatibility parameter for guest source. The
native title is owned by the project/CLI launch configuration because the
bounded window mailbox intentionally carries only presentation mode and logical
dimensions; changing presentation does not replace that configured title.

On Windows, `stasis_runner.exe` declares per-monitor-v2 DPI awareness and the
graphics runtime enables SDL's DPI-scaled point coordinate mode before video
initialization. A requested `800 x 600` logical window on a 150% display is
therefore an `800 x 600` SDL window with a `1200 x 900` drawable. Windows does
not bitmap-stretch a lower-resolution frame, and the resulting `1.5` raster
scale rebuilds SVG and font resources at the drawable density.

Regular SDL framebuffer captures use the actual fitted-content readback surface
returned by SDL. That surface can be smaller than the complete drawable backing;
framebuffer accounting and density preparation continue to use the complete
backing. Recording targets retain their explicitly requested physical extent and
reject a readback with different dimensions.

On Linux, X11 tests may set `SDL_VIDEO_X11_SCALING_FACTOR` before SDL video
initialization to exercise deterministic 1x, fractional, and 2x backing tiers.
This is an SDL/X11 acceptance control, not a game-owned scale. Wayland remains
compositor-owned. Both backends feed the same full-backing metrics, fitted
content, pointer transform, density generation, and bounded preparation path.
When that X11 control is explicitly present and valid, Stasis launches in a
scale-controlled window instead of requesting the window-manager work area;
maximize requests retain the latest logical canvas but keep that deterministic
scaled backing. Without the control, desktop launch and maximize behavior are
unchanged.
X11 itself uses pixel window coordinates, so Stasis queries SDL's window/display
content scale and applies it when creating or resizing a windowed presentation.
`SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED` reapplies that physical extent without
changing the logical canvas. Maximized/fullscreen backing remains the actual
bounded screen surface rather than multiplying beyond the display.
An explicit window-size request remains authoritative while the X11 window
manager completes an asynchronous restore: Stasis applies the requested scaled
backing even if SDL briefly continues to report the prior maximized state.

On macOS, local toolchain builds produce `stasis_runner.app`, and generated
desktop packages preserve the same app-bundle contract with a game-specific
`Info.plist`. Both enable `NSHighResolutionCapable`. Together with SDL's
`SDL_WINDOW_ALLOW_HIGHDPI` window flag, an `800 x 600` logical window on a
2x Retina display receives a `1600 x 1200` drawable instead of a
resolution-doubled low-density surface. The runtime applies the same drawable
scale and density-sensitive resource rebuild policy used on Windows.

## Android physical raster preparation

The Android Workshop keeps game layout, safe-area calculations, input, and replay state in
logical coordinates. Before resolving frame resources it aggregates every draw of each sprite
handle. The physical raster is the smallest aspect-preserving size whose horizontal and vertical
sampling rates cover the largest full-image or cropped draw after absolute per-axis scale and the
fitted drawable density are applied. Fractional results round outward with `ceil`.

The cache identity contains the canonical source hash, exact output dimensions, density bits,
surface generation, and renderer generation. A tier change replaces the handle's cache identity;
stale or oversized storage is not reused. SVG and bitmap sources are prepared directly at the
planned output size, font rasterization uses the same fitted density, and acceptance receipts expose
source, decoded, uploaded, cache, and atlas-capacity bytes. Atlas capacity is capped at 64 MiB;
requirements beyond dimension, pixel, or GLES limits fail visibly instead of silently blurring.
`texture_bytes` counts unpadded prepared texels, while `upload_bytes` counts the actual GL payload,
including each sprite raster's one-pixel extruded border. Raster plans independently reserve two
horizontal pixels for extrusion and six vertical pixels for extrusion plus the four-row private
header, so a supported plan is uploadable through either atlas path without rejecting usable width.

IT-019 uses an odd 1441x2561 portrait surface and 2561x1441 landscape surface so rotation,
recreation, safe-area, touch mapping, generation ordering, and real >=2560x1440-class framebuffer
captures remain independently inspectable without even-size rounding hiding coordinate errors.

Theory gained: the required sprite tier is a property of the complete frame, not the asset handle;
cropped and nonuniform draws prove that source dimensions and density alone cannot predict it. The
adjacent prediction is that any future camera zoom must enter the same aggregation step or its
captures will expose undersampling.

Good: one pure plan now drives PNG/SVG preparation, cache identity, bounds, and deterministic tests.

Bad: the previous handle-first lookup hid the maximum frame footprint and retained source-sized PNGs.

Adjustment: collect all handle uses first, replace stale exact identities, and enforce a fixed atlas
capacity while generation-owned regions remain immutable.
