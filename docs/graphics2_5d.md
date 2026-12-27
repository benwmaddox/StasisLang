# 2.5D sprites and scenery

Keep movement, collision and animation in your usual tick code. Use a GPU
scene when a sprite needs to disappear behind a wall or stand among meshes.
Stasis calls this combination 2.5D here. It uses the same `graphics3d.stasis`
API as a perspective scene. There is no separate simulation mode.

If your game only needs parallax or a fixed stacking order, the
[2D API](public_graphics_api.md) is the most mature choice. Before adding
a GPU scene, check [where it runs](graphics3d.md#power-and-platform-limits).

## Put a character on either side of a wall

This example assumes an existing game with a 320 by 180 logical canvas and
a loaded `Sprite` containing two equal animation frames side by side. It
uses X for left and right, Z for movement along the ground and Y for height.
With zero yaw, positive Z is closer to the camera. Orthographic projection
keeps the character the same size on both sides of the wall.

Add these declarations and helpers to a project using the toolchain standard
library. Call `build_wall()` once during setup and check its result.

```stasis
import "/.stasis_cache/toolchain/src/stdlib/graphics3d.stasis";

global street: Scene3D<2, 1, 1>;
global lens: Camera3D;
global wall: Mesh3D;

function build_wall(): bool {
    lens.distance = 0.0;
    lens.yaw = 0.0;
    lens.elevation = 20.0;
    lens.pixels_per_unit = 32.0;
    street.clear_meshes();
    street.start_mesh(wall);
    if (!street.triangle(wall, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.3, 0.5, 0.8)) {
        return false;
    }
    return street.triangle(wall, -1.0, 0.0, 0.0, 1.0, 1.0, 0.0, -1.0, 1.0, 0.0, 0.3, 0.5, 0.8);
}

function refresh_street(actor: Sprite, x: f32, z: f32, second_pose: bool): bool {
    street.begin_scene(lens);
    if (!street.draw_mesh(wall, 0.0, 0.0, 0.0, 0.0, 1.0)) {
        return false;
    }
    let u: f32 = 0.0;
    if (second_pose) {
        u = 0.5;
    }
    let sheet: SpriteRef = actor.reference();
    if (!street.draw_billboard(sheet, x, 0.0, z, 1.0, 1.5, u, 0.0, u + 0.5, 1.0)) {
        return false;
    }
    return street.end_layer();
}
```

In `render()`, draw the background first. Call
`refresh_street(actor, 0.0, -1.0, false)` and, on success, draw
`street.image.draw(0.0, 0.0, 255, 0)`. Draw the HUD last. If publication
fails, draw a 2D fallback or report the unsupported renderer.

The scene automatically follows [display resolution](graphics3d.md#display-resolution).
At 2x content scale the 320 by 180 game uses 640 by 360 scene pixels.
Keep the camera at 32 logical pixels per unit.

Try changing one argument at a time.

| Change | Expected result |
| --- | --- |
| Change Z from -1.0 to 1.0 | The actor moves from behind the wall to in front of it. |
| Set X to 2.0 | The actor clears the right edge of the wall. |
| Pass `true` for `second_pose` | The actor uses the right half of the sheet. |
| Set `lens.elevation` to 0.0 | The view becomes side-on. Z still determines depth. |

## Adapt it to a game

- **Movement.** For a top-down simulation whose second coordinate grows
  down the screen, map it to positive Z at this camera angle. Keep collision
  in the simulation. A rendered wall provides occlusion only.
- **Animation.** Change the source rectangle as tick state advances. The
  billboard is camera-facing and anchored at its bottom center. The four
  final arguments are normalized left, top, right and bottom. Swap left
  and right to mirror a frame. Alpha below 0.5 is discarded and surviving
  pixels are opaque. Draw translucent overlays through the 2D API.
- **Crowds.** Change the declaration to `Scene3D<2, 1, 500>` for up to
  500 actors. Submit the wall once, loop over visible actors using one
  sheet, then call `end_layer` once. All billboards in the scene share a
  single instanced draw. Check every submission for failure.
- **Idle frames.** Refresh only when the camera, scene or animation changes.
  Also refresh when `street.layer_changed()` reports a display or resource change.
  Keep drawing the cached image each frame. After a resource generation
  change, restore the source sprite and refresh the scene before reuse.
  Call `street.release_scene()` when finished.

For a working game, see [Beacon Island](../samples/hybrid_island/README.md).
In [main.stasis](../samples/hybrid_island/main.stasis), follow `draw_fox`
for frame selection, `update_scene` for batching and `render` for composition.
For moving cameras, shared geometry and profiling, continue to
[Mixing 2D and 3D](graphics3d.md).
