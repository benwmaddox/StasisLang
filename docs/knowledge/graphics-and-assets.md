# Graphics and asset ownership

<!-- tags: graphics, assets, fonts, audio, render, ownership -->

Import `/vendor/stasis/stdlib/graphics.stasis` for drawing and
`/vendor/stasis/stdlib/audio.stasis` for audio. See the compiled
[display](examples/src/display_spaces.stasis) and
[loading](examples/src/loading_screen.stasis) examples.

The most mature option is [2D drawing](../public_graphics_api.md). If an
animated sprite needs to pass behind 3D scenery, see the
[2.5D walkthrough](../graphics2_5d.md). For a movable camera or shared mesh
assets, see [3D scenes and platform limits](../graphics3d.md). Both use the
optional `graphics3d.stasis` module. The embedded Workshop host cannot
publish these scenes.

## Drawing

The host resets, validates, and publishes each `render()` construction. Draw
in painter order; authored code must not call `begin_frame` or `end_frame`.
Every valid presented frame starts with opaque black across the physical target,
including letterbox margins. Use `clear(r, g, b, a)` to choose a different RGBA
background for the logical canvas; margins remain black. A render that does not
publish `PRESENT`, or a rejected render, leaves the prior accepted image alone.
Workshop renders a candidate into its own framebuffer and publishes it only
after the full physical-target composite succeeds. If candidate rendering or
compositing fails, it keeps the prior snapshot and frame identity and attempts
to redraw that image before swapping. If rollback replay fails, Workshop enters
resource restoration and shows its initialized restore screen; a later valid
frame retries that restoration.
After surface recreation or context loss, the host may show an initialized dark
restore screen while renderer resources recover; this is separate from a
same-surface no-present or rejected render.
Coordinates and hit tests use the same logical units; see
[display spaces](display-and-coordinate-spaces.md).

Use `PresentationList` for reusable sprite/rectangle input, `LineBatch` for
lines, or `SpriteRunWriter` for streaming sprites. Finalize or cancel a writer
in the same frame. Its source rectangle uses logical image pixels, while its
explicit pivot is in destination-local units; see [Rig2D attachments](../rig2d.md#solve-then-render-attachments)
for a complete joint-to-pivot example. Keep simulation rules in `tick()`.

In the display example, `button_rect` is resolved during `tick()` and
`button_presentation` is a persistent `PresentationList`. Rebuild its draw
input each frame, then replay it into the host's construction:

```stasis
function render(): i32 {
    button_presentation.reset();
    button_presentation.append_solid_rect(button_rect.x, button_rect.y, button_rect.w, button_rect.h, 0.2, 0.5, 0.9, 1.0);
    button_presentation.replay();
    return 0;
}
```

## Resources

- Request assets after a loading frame, poll ready/failed states, and release
  owned resources on replacement or failure. Follow [loading screens](loading-screens.md).
- Sprites use typed `SpriteRef` values. Use `Sprite.valid()` and `poll_reload()`.
  `AudioVoice` playback state is separate from its `AudioAsset`.
- Each successful `load_font` needs one `release_font`, even when repeated loads
  return the same handle. Reuse owned fonts; acquire a replacement before
  releasing the old one. Final release invalidates cached text runs.
- Check `font_status` before publishing text layout. Web font loading and
  metric calibration can be asynchronous.

## Image formats

Sprites load from SVG, PNG, JPEG, and WebP (still images, including transparency).
PNG and SVG are built in. JPEG and WebP decoders are optional additions to a final
build: packaging links one into a Windows executable or Android app, or copies its
library beside a shared desktop runtime, only when the packaged assets contain that
format. Formats are recognized by content. A game without those files carries no
decoder code. The `stasis play` and `record` runtime loads the decoder libraries
that ship beside it. iOS packages do not add these decoders.

## Sprite flip and tint

`draw_sprite_styled(sprite_ref, x, y, w, h, rotation, flip_x, flip_y, tint)`,
`Sprite.draw_styled`, and `SpriteSheet.draw_frame_styled` mirror a sprite inside
its destination rectangle and multiply every texel by an RGBA tint. Rotation is
in `f32` clockwise degrees around the rectangle center and applies after the
flip. Build a tint with `sprite_tint(r, g, b, a)` (0-255 channels, clamped) or
pass `SPRITE_TINT_NONE`. These write the same canonical sprite command as
`SpriteRunWriter` (negative scale, packed `0xRRGGBBAA` tint), so desktop, Web,
and Android draw them identically.

```stasis
function draw_walker(walker: Sprite, x: f32, y: f32, walking_left: bool): void {
    let tint: i32 = sprite_tint(255, 200, 120, 255);
    walker.draw_styled(x, y, 96.0, 128.0, 0.0, walking_left, false, tint);
}
```

## Sprites from painted pixels

`Sprite.publish_indexed(indices, at, width, height, palette)` turns
`width * height` palette indices from a global `u8` array into a sprite;
`palette` is a global `i32` array of packed `0xRRGGBBAA` colors (build them
with `sprite_tint`; alpha 0 makes an index transparent).
`Sprite.publish_rgba(pixels, at, width, height)` takes packed colors directly.
Both work on desktop (JIT and AOT), Web, packaged Android and the Android
Workshop.

The host keeps the pixels exactly as painted and never rescales them for
display density. Paint at the drawable's real size and draw the sprite at
`width / content_scale` logical units, or set the logical canvas to the
drawable size (`set_canvas_size(drawable_width_px, drawable_height_px)` from
`HostFrame`) and draw at `width`. Publishing again replaces and releases the
previous image. The host keeps no copy of the pixels: when
`published_sprite_generation()` changes (a lost graphics device, an app
returning from the background), paint and publish every such sprite again. A range outside the arrays or an index outside the palette
fails the call and leaves the sprite unchanged.

```stasis
global chunk: u8[16384];
global palette: i32[16];
global tile: Sprite;

function publish_tile(): bool {
    palette[0] = 0;
    palette[1] = sprite_tint(84, 80, 105, 255);
    return tile.publish_indexed(chunk, 0, 128, 128, palette);
}
```

## Audio readiness

`AudioAsset.load(path)` starts an asynchronous load. Poll `ready()` (or
`status()` for the full `AssetState`) and `failed()`; there is no blocking wait.
Loads finish in the background each frame whether or not you check them, so a
clip you never check does not hold up the clips requested after it.
`AudioVoice.play` and `AudioAsset.play_once` return `false` while the asset is
still loading, so a sound started once on scene entry can be silently missed.
For ambient loops, call `play_loop_when_ready` every tick: it starts the loop
as soon as the asset is ready and does nothing while the voice already plays.
Call a helper like this one from `tick`:

```stasis
function update_pond_audio(): void {
    if (in_pond_scene) {
        pond_voice.play_loop_when_ready(pond_ambience, 0.6, 0.0);
    } else {
        pond_voice.stop();
    }
}
```

For one-shot effects, gate the trigger on `ready()` or load sounds during the
loading screen (see [loading screens](loading-screens.md)).
