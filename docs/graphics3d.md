# Mixing 2D and 3D

[2D drawing](public_graphics_api.md) is the most mature graphics path in
Stasis. Use the newer `graphics3d.stasis` module when meshes, camera projection
or depth testing help your game. It includes `graphics.stasis`. For a game
that keeps its existing 2D controls and animation, start with the
[2.5D walkthrough](graphics2_5d.md).

The mesh API draws flat-lit, colored triangles with position, yaw and uniform
scale per instance. Sprites can appear in the scene as camera-facing billboards.
Mesh textures, skeletal animation and general transparent materials are
outside this API. The sample builds its own shadows and detail levels.

## How a scene fits into a frame

A cached scene owns its storage and a `Sprite` named `image`. Draw the image
between the background and HUD in the usual `render()` function. Depth only
applies within that scene. Use separate scenes for independent depth layers.

| Use case | Begin | Finish |
| --- | --- | --- |
| Fullscreen layer at display density | `begin_scene(camera)` | `end_layer()`, then draw `image` |
| Fixed pixel budget or thumbnail | `begin_scene(camera)` | `end_scene(w, h)`, then draw `image` |
| Shared mesh asset, reusable fullscreen image | `begin_view(camera, asset, logical_w, logical_h)` | `end_layer()`, then draw `image` |
| Shared mesh asset, fullscreen draw | `begin_view(camera, asset, w, h)` | `end_view()` queues the draw itself |

In each case, submit meshes before billboards. The first example builds a
cached layer. The second reuses its mesh for a fullscreen view.

## Display resolution

Start with **`end_layer()`** for a fullscreen scene. Keep your camera and
HUD in logical units. A 960 by 540 game at 2x content scale gets a 1920 by
1080 cached image. Draw it at the origin with `scene.image.draw(0.0, 0.0, 255, 0)`.
The sprite keeps its logical size. Read `scene.pixel_width` and
`scene.pixel_height` for the cached target size. If you skip idle updates,
refresh when `scene.layer_changed()` is true as well as when game state changes.

The scale follows the drawable game area, excluding letterbox bars. Cached
targets have a 4,096 pixel limit per axis and a 4,194,304 pixel area limit.
Larger displays use a proportionally smaller cache. For a fixed pixel budget,
call `end_scene(width, height)` instead. For example, `end_scene(960, 540)`
still produces 960 by 540 pixels on a high-density screen.

## A triangle and a sprite

The following declarations and helper fit into a project with a window and a
loaded sprite. Call `make_shape()` once and check its result. Call
`refresh_layer(actor)` when the layer changes. In `render()`, use
`layer.image.draw(0.0, 0.0, 255, 0)` after a successful refresh. Call
`layer.release_scene()` when the layer is no longer needed.

```stasis
import "/.stasis_cache/toolchain/src/stdlib/graphics3d.stasis";

global layer: Scene3D<1, 1, 1>;
global view: Camera3D;
global shape: Mesh3D;

function make_shape(): bool {
    view.pixels_per_unit = 48.0;
    view.elevation = 25.0;
    layer.clear_meshes();
    layer.start_mesh(shape);
    return layer.triangle(shape, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.2, 0.7, 1.0);
}

function refresh_layer(source: Sprite): bool {
    layer.begin_scene(view);
    if (!layer.draw_mesh(shape, 0.0, 0.0, 0.0, 0.0, 1.0)) {
        return false;
    }
    let sheet: SpriteRef = source.reference();
    if (!layer.draw_billboard(sheet, 0.0, 0.0, 0.5, 0.5, 0.8, 0.0, 0.0, 1.0, 1.0)) {
        return false;
    }
    return layer.end_layer();
}
```

## Storage and ordering

- `Scene3D<T, M, B>` reserves space for T triangles, M mesh instances and B
  billboards. The float arrays take `4 * (18*T + 24 + 7*M + 9*B)` bytes.
  The renderer accepts up to 349,525 stored triangles, 4,096 mesh instances and 4,096
  billboards. Each target axis is at most 4,096 pixels with a total limit of
  4,194,304 pixels. Host sprite limits can be lower.
- Build each mesh contiguously. A mesh is a range within its owning scene.
  Rebuild its range after clearing geometry. Supply three XYZ positions and
  RGB values from 0 to 1 per triangle. Winding affects flat lighting.
- Camera XYZ is the focus. Zero distance selects orthographic projection.
  For perspective set `distance` to the eye distance in world units (at least
  0.01). The focus plane keeps the same pixels per unit. Y points up. At zero yaw and
  elevation, positive Z points toward the viewer. Angles are degrees.
  Mesh transforms take XYZ, yaw and positive uniform scale.
- Submit meshes first. Adjacent instances of the same range share a draw.
  Billboards use one sprite sheet and one instanced draw. Positions anchor
  the bottom center. Width and height are in world units. The last four
  arguments are normalized left, top, right and bottom within that sprite.
  Reverse U for mirroring or change the rectangle for animation. Pixels
  below half alpha are discarded. Surviving pixels are opaque and depth tested.
- Check boolean results. Invalid instance submissions prevent publication
  of the partial frame. A new `begin_scene` resets the instance lists.
  Finish updates before queuing the image for 2D drawing.

## Sharing meshes and choosing a pass

This example uses `layer`, `shape` and `view` from above. Call `make_shape()`
once before `draw_world()`. To try perspective, set `view.distance = 8.0`
and rotate the camera with `view.yaw`. Set distance back to zero for an
orthographic view. Changing the camera does not require rebuilding the mesh.

Build ranges once and call `layer.publish_meshes(asset)`.
It fills a caller-owned `MeshAsset` and leaves the old asset intact on failure.
The renderer indexes equal position and color records at upload if the index
saves space. No mesh data crosses the host boundary again for these views.

```stasis
global asset: MeshAsset;
global world: Scene3D<0, 256, 0>;

function draw_world(): bool {
    if (!asset.valid() && !layer.publish_meshes(asset)) {
        return false;
    }
    if (!world.begin_view(view, asset, 960, 540)) {
        return false;
    }
    if (!world.draw_mesh(shape, 0.0, 0.0, 0.0, 0.0, 1.0)) {
        return false;
    }
    return world.end_view();
}
```

Call this during render between background and HUD. Use the logical screen
size. `end_view()` queues one fullscreen draw in order on D3D11 and WebGL2.
Android falls back to a cache at the supplied view dimensions for
`end_view()`. Prefer `end_layer()` for display-density rendering across platforms.
For a static camera, finish with `world.end_layer()` and draw
`world.image` as often as needed. Keep assets and views alive through replay.
Use `world.release_scene()` and `asset.release_meshes()` when finished.

Use ranges built for the same asset. Each view rejects mesh bounding spheres
outside the camera before consuming capacity. Set `cull_backfaces` for closed
meshes with consistent counterclockwise front faces. Leave it off for sheets.
Group repeated ranges together. The sample chooses a range by projected size.
Inspect `culled`, `triangles`, `draw_calls`, `uploaded_bytes`, `unique_vertices`
and `geometry_bytes`. Direct pass counters reflect the previous replay.

## Import a static model

From the repository root, run the [offline importer](../tools/mesh3d_import.py).
Choose a new output filename because the tool overwrites that file.

```sh
python tools/mesh3d_import.py wagon.glb wagon.stasis --name wagon
```

1. Export a static triangle mesh as glTF 2.0 or GLB. Use opaque, single-sided
   materials with a base color. Textures, vertex colors, skinning and morph
   targets are unsupported. The default scene import applies node transforms.
   Use `--mesh 0` for the first mesh in local coordinates without those transforms.
2. Place the generated file beside the game entry and add `import "wagon.stasis";`.
   The command prints the builder signature. For example, a 120-triangle export
   needs `global builder: Scene3D<120, 1, 1>;` and `global wagon: Mesh3D;`.
   Copy the actual capacity from the signature.
3. Call `build_wagon(builder, wagon)` during setup. It clears the builder, so
   use dedicated storage. Publish with `builder.publish_meshes(asset)` and
   pass `wagon` to `world.draw_mesh` in the view example. Check each result.
   Keep the builder or a way to rebuild it for device recovery.

The importer accepts up to 21,845 triangles per export. This is separate from
the larger runtime capacity. Split larger models or generate geometry in Stasis.
No glTF parser ships in the game.

## Power and platform limits

The cached path reuses the target at the same size
and uploads geometry on creation, edits or resource loss. Reuse the image
while idle. Redraw when `published_sprite_generation()` changes, republishing
any procedural source sprites first. The scene has no independent clock.
The ordinary 2D loop can continue to draw the cached image. Smaller targets
reduce color and depth traffic. Android discards depth after the pass.

| Target | Scene support | Fullscreen `end_view()` |
| --- | --- | --- |
| Windows | SDL Direct3D 11, feature level 11 with context-state support | Direct |
| Web | WebGL 2 | Direct |
| Packaged Android | SDL OpenGL ES renderer with a GLES 3 context | Cached target drawn for you |
| Embedded Workshop, software recording and other backends | Scene publication unavailable | Provide a 2D fallback |

There is no CPU rasterizer. Check the result of publication on the target
device. If the scene is required, report the missing renderer to the player.

### Budgeting for mobile

- Keep static scenery cached when only the HUD changes. A change inside a
  depth-tested scene, including a billboard pose, requires a fresh scene pass.
- For a smaller cached target, scale `pixels_per_unit` with the target dimensions
  to preserve framing, then scale the resulting sprite to the display size.
- Choose mesh detail in game code. At orthographic scale, a model four world
  units wide at 10 pixels per unit occupies about 40 pixels before rotation.
  [Rail Works](../samples/hybrid_island/README.md#reference-measurements) uses
  projected width to select one of four prebuilt meshes. The renderer does
  not generate lower-detail geometry.
- Track GPU time, draw calls and uploaded bytes while moving and while idle.
  The sample's desktop measurements are useful for comparing workloads.
  Check sustained frame times, heat and power on the phones you intend to ship.

The 2D command layout is unchanged. Native static packages link scene objects
on demand. Web packaging prunes unreachable scene imports and their JavaScript.
The shared development runtime contains the backend code and initializes
scene resources only on use.

See [Beacon Island](../samples/hybrid_island/main.stasis) for a complete example.


## GPU timing

Set `scene.profile = true` before submission to request asynchronous GPU
timestamps. The default is off. After a successful `end_layer`, `end_scene` or
`end_view`, read the following fields only when `scene.sample_ready` is true.

| Field | Meaning |
| --- | --- |
| `gpu_ms` | Scene pass in milliseconds, including color and depth clears, mesh draws and billboards |
| `billboard_ms` | Billboard portion on Direct3D 11, or -1 when unavailable |
| `sampled_triangles` | Submitted mesh triangles including repetitions, excluding billboard quads |
| `sampled_billboards` | Number of billboard instances in the measured scene |

Samples can arrive several submissions late. Check both counts when switching
workloads. The eight-slot query ring skips measurements when full and returns
the newest completed valid result. Unsupported timers leave `sample_ready`
false. GLES and WebGL require the disjoint timer extension. The meter covers
GPU work inside the scene pass. It excludes host preparation, instance
streaming, subsequent 2D composition, presentation and time waiting for vsync.

The private packet still accepts versions 1 and 2. Version 3 appends 12
floats to the active records. They hold flags (profile 1, cull 2, direct 4),
camera distance, two 16-bit asset handle halves, the four timing values above
and four counters (unique vertices, geometry bytes, uploaded bytes, draws).
A negative scene time means no sample. Version 4 publishes geometry only.
The 2D command layout stays unchanged.
