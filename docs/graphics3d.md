# Mixing 2D and 3D

Import `graphics3d.stasis` in games that need it. It includes `graphics.stasis`.
A scene owns its storage and an ordinary `Sprite` named `image`. Draw the image
between the background and HUD in the usual `render()` function. Depth only
applies within that scene. Use separate scenes for independent depth layers.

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
    return layer.end_scene(320, 180);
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

For changing cameras, build ranges once and call `layer.publish_meshes(asset)`.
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
Android uses a cached target to avoid requiring a depth buffer for 2D games.
For a static camera, finish with `world.end_scene(960, 540)` and draw
`world.image` as often as needed. Keep assets and views alive through replay.
Use `world.release_scene()` and `asset.release_meshes()` when finished.

Use ranges built for the same asset. Each view rejects mesh bounding spheres
outside the camera before consuming capacity. Set `cull_backfaces` for closed
meshes with consistent counterclockwise front faces. Leave it off for sheets.
Group repeated ranges together. The sample chooses a range by projected size.
Inspect `culled`, `triangles`, `draw_calls`, `uploaded_bytes`, `unique_vertices`
and `geometry_bytes`. Direct pass counters reflect the previous replay.

For static glTF 2.0 or GLB geometry, run
`python tools/mesh3d_import.py input.glb model.stasis --name model`.
The offline importer emits a Stasis builder with transformed positions and
flat base colors. It limits each export to 21,845 triangles. Split larger
sources or use the procedural builder. No glTF reader ships in the game.

## Power and platform limits

The cached path reuses the target at the same size
and uploads geometry on creation, edits or resource loss. Reuse the image
while idle. Redraw when `published_sprite_generation()` changes, republishing
any procedural source sprites first. The scene has no independent clock.
The ordinary 2D loop can continue to draw the cached image. Smaller targets
reduce color and depth traffic. Android discards depth after the pass.

Windows uses SDL Direct3D 11 with feature level 11 and context-state support.
Android packaged games require an SDL OpenGL ES renderer with a GLES 3 context.
Web packages require WebGL 2. Unsupported renderers, software recording and
the embedded Workshop host cannot publish a scene. Handle a false result
with a game-specific fallback. There is no CPU rasterizer.

The 2D command layout is unchanged. Native static packages link scene objects
on demand. Web packaging prunes unreachable scene imports and their JavaScript.
The shared development runtime contains the backend code and initializes
scene resources only on use.

See [Beacon Island](../samples/hybrid_island/main.stasis) for a complete example.


## GPU timing

Set `scene.profile = true` before submission to request asynchronous GPU
timestamps. The default is off. After a successful `end_scene`, read the
following fields only when `scene.sample_ready` is true.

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
