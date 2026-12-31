# Mixing 2D and 3D

## Make a game with Model3D

Start with [Star Garden](../samples/star_garden/README.md), a playable
mouse and touch game. Its [main file](../samples/star_garden/main.stasis)
builds an island, animates five collectibles and handles picking and replay.
All geometry comes from Stasis. For a new vendored project, use this import
and call `build_toy` once during setup.

```stasis
import "/vendor/stasis/stdlib/model3d.stasis";

global toy: Model3D<1024, 16>;
global coin: i32;

function build_toy(): bool {
    toy.reset_model();
    toy.camera.pixels_per_unit = 64.0;
    toy.camera.elevation = 25.0;
    toy.add_box(0, rgb3(82, 190, 136), 0.0, -0.4, 0.0, 5.0, 0.8, 4.0);
    coin = toy.add_actor(0.0, 1.0, 0.0);
    toy.add_ring(coin, rgb3(255, 184, 42), 0.0, 0.0, 0.0, 0.5, 0.12);
    toy.turn_x(coin, 90.0);
    return toy.bake();
}
```

During a tick call `toy.move_actor(coin, x, y, z, yaw, scale)` with a
world position, yaw in degrees and positive uniform scale. On a tap,
`toy.hit_actor(coin, px, py, 0.65, width, height)` checks a circle around
the projected pivot. Pass logical pointer coordinates and viewport dimensions.
The radius is in world units and follows actor scale. Call `toy.show_actor(coin, false)`
to remove the coin from drawing and picking. Between drawing the sky and HUD,
call `toy.present(width, height)` and check its result.

- The limits reserve triangles and nodes. Node 0 is the static root.
  Groups, actors and shapes each take one node. Invalid parents and
  exhausted node capacity return -1 and make baking fail until reset.
  Check the bake result before playing. Reset keeps camera and light settings.
- `add_group` gives a local origin to its children. Position comes first
  after parent and color on shapes. Boxes use full dimensions, spheres
  and balls use radii, cylinders take bottom radius, top radius and height,
  and rings take major and tube radii. Use `detail(id, sides, bands)` on
  round shapes. Cylinders ignore bands.
- `turn_x`, `turn_y`, `turn_z` and `resize_node` compose local transforms.
  You can adjust parents after adding children. Bake again after edits.
  Static shapes share a mesh. Each `add_actor` creates a separate mesh.
  Actor movement and visibility changes reuse the baked vertices.
- Set `toy.builder.sun` before baking. For static shadows import
  `shadow3d.stasis`, declare `global shadows: ShadowMap3D;` and call
  `toy.bake_with_shadows(shadows, 4.0, 0.01, 0.3)` in place of `bake()`.
  The last three arguments are extent, depth bias and strength.
  Moving actors keep their baked colors and do not cast moving shadows.

### Orbit, zoom and follow

Import `/vendor/stasis/stdlib/camera3d.stasis` and declare
`global controls: OrbitControls3D;`. Pass a refreshed `HostFrame` once per
tick. The controller rotates the camera on drag and reports a tap on release.

```stasis
if (controls.update_orbit(toy.camera, input)) {
    let id: i32 = toy.pick_actor(controls.x, controls.y, 0.65, width, height);
    toy.show_actor(id, false);
}
```

The default drag threshold is six logical pixels. Tune `degrees_per_pixel`,
`min_elevation` and `max_elevation` per view. Call `controls.cancel_orbit()`
when a menu takes over input. [Star Garden](../samples/star_garden/main.stasis)
also reserves space for its HUD when the camera tilts.

- `toy.camera.focus_on(x, y, z)` sets the orbit center. With perspective,
  `distance` is the distance from that center to the eye.
- `toy.camera.orbit(10.0, 5.0, 10.0, 80.0)` adds ten degrees of yaw and
  five of elevation, clamping elevation between ten and eighty degrees.
- `toy.camera.zoom(1.1, 32.0, 96.0)` increases pixels per unit by 10%
  within the supplied limits and keeps perspective distance unchanged.
- `toy.follow_actor(coin, seconds, 0.2)` moves the center toward the actor
  pivot. Pass elapsed seconds each tick. For a stationary target the gap
  halves every 0.2 seconds. Use zero half-life to snap immediately.
  Hidden actors can still be tracked. The function returns false for
  invalid actors or negative time arguments.

### Rotate an actor during play

```stasis
toy.rotate_actor(coin, 20.0, 45.0, -12.0);
toy.pose_actor(coin, 1.5, 1.0, 0.0, 20.0, 45.0, -12.0, 1.25);
```

The first call sets orientation only. The second sets position, orientation
and uniform scale together. Both take absolute angles in **pitch, yaw, roll**
order in degrees. The mesh rotates around the actor origin. Pitch turns +Y
toward +Z, then roll turns +X toward +Y, then yaw turns +X toward +Z.
This last convention preserves the existing instance yaw. `move_actor`
updates yaw while retaining pitch and roll. Pass three zeros to
`rotate_actor` to restore the baked orientation.

These calls reuse the same geometry and work independently on shared
instances. They return false on invalid IDs. `pose_actor` also rejects
nonpositive scales before changing the actor. Exact picking follows all
three axes. Baked colors and shadows rotate with the mesh and do not
respond to a change in the direction of the sun relative to the actor.

### Reuse a model

`let second: i32 = toy.add_instance(coin, 1.5, 1.0, 0.0);` creates a
visible copy with zero rotation and unit scale. It costs one node and no
additional triangles. You can do this before baking or spawn it during
play. Check for -1 on failure. A failed live spawn leaves the scene usable.
Edit geometry on the original and bake again to update all copies. Use
`move_actor` and `show_actor` independently on any copy. Hide the original
if it should only serve as a template. Keep copies consecutive in creation
order so the renderer can batch them into a single instanced draw.

### Build a prefab and choose its material

Import `prefab3d.stasis` and `model3d.stasis`. Define each prototype once,
before baking. Build its shapes under the returned hidden actor.

```stasis
let pine: i32 = village.define_prefab();
let trunk: i32 = village.add_cylinder(pine, rgb3(110, 68, 36), 0.0, 0.5, 0.0, 0.2, 0.14, 1.0);
let crown: i32 = village.add_cylinder(pine, rgb3(42, 135, 83), 0.0, 1.4, 0.0, 0.8, 0.02, 1.8);
village.set_material(trunk, MATERIAL_WOOD);
village.set_material(crown, MATERIAL_FOLIAGE);
let tree: i32 = village.add_prefab(pine, 3.0, 0.0, 1.0, 25.0, 1.2);
let grove: i32 = village.stamp_prefab(pine, 0, -3.0, 0.0, 1.0, 25.0, 1.2);
```

Both placements take position, yaw in degrees and uniform scale. Check for
negative IDs before using them.

- `add_prefab` uses one actor slot. It shares the original vertices and
  lighting, even when rotated. You can spawn it after baking without
  reuploading the mesh.
- `stamp_prefab` takes an extra static parent ID. It copies the hierarchy
  before baking. Budget nodes and triangles for each copy. Stamps can be
  edited independently and participate in the scenery shadow bake.

`set_material` changes how vertex lighting responds to the sun. Presets are
`MATERIAL_MATTE`, `MATERIAL_WOOD`, `MATERIAL_STONE`, `MATERIAL_FOLIAGE`,
`MATERIAL_METAL`, `MATERIAL_WATER` and `MATERIAL_EMISSIVE`. Water is opaque.
Emissive surfaces keep their base color during lighting and do not illuminate
neighbors. The shadow bake is a separate pass. The default `MATERIAL_INHERIT`
uses the nearest group or actor finish, falling back to the scene sun.
Change a shared finish on the source, then bake and republish the mesh.

### Choose a target

Both orthographic and perspective cameras accept logical pixels in the
original view. Undo any extra sprite translation, scaling or rotation first.

| Goal | Call | Result |
| --- | --- | --- |
| Check one generous target | `toy.hit_actor(coin, x, y, 0.65, w, h)` | Whether the tap falls in the projected circle |
| Choose among targets | `toy.pick_actor(x, y, 0.65, w, h)` | Nearest matching actor by pivot depth, or -1 |
| Pick a visible surface | `toy.pick_mesh(x, y, w, h)` | Actor ID, 0 for scenery, or -1 for empty space |

Circle tests ignore occlusion. For surface picking import
`/vendor/stasis/stdlib/picking3d.stasis`. The ray checks bounding spheres
before testing triangles. On large scenes run this on taps. For a floating
label, declare `global label: ScreenPoint3D;` and call
`label.project_point(toy.camera, x, y, z, w, h)`. When it returns true,
`label.x` and `label.y` hold logical pixels. A point within the camera's
depth range can still lie outside the viewport.

### Route characters around obstacles

Use `collision3d.stasis` to describe solid footprints. Set a `Box3D` with
`set_box(x, y, z, half_width, half_height, half_depth)`. Check the result.
Invalid input leaves the previous box unchanged. `overlaps(other)` and
`touches_sphere(x, y, z, radius)` include touching boundaries. A finite
`segment_hit(ax, ay, az, bx, by, bz)` returns the first hit fraction from
zero to one, or -1 for a miss.

For a walkable floor, import `navigation.stasis` and declare a
`NavGrid<1024>`. Call `reset_grid(width, height)` with up to 1,024 cells,
then `block_cell(x, z, true)` at walls. Test each cell against a sphere
the size of the character so routes leave space around corners.

`find_path(sx, sz, gx, gz)` runs a four-neighbor breadth-first search.
On success, read `path[0]` through `path[count - 1]`, including both endpoints.
Decode each cell as `x = id % width`, `z = id / width`. A failed search or a
changed obstacle clears the count. Copy a route before reusing the grid for
another character. [River Market](../samples/river_market/delivery.stasis)
shows how to interrupt a route between simulation ticks.

## Cache a mesh as a sprite

[Lantern Glen](../samples/lantern_glen/main.stasis) draws a village once,
repeats a single lantern image and animates a live fox. A fixed view of a
complex mesh makes a good sprite. Keep freely rotating objects and objects
that need mutual depth testing in the same live scene.

Import `sprite3d.stasis` alongside `model3d.stasis` and `graphics3d.stasis`.
For a baked model named `props` and its actor ID `lamp`, declare the pool
and asset globally. Call this helper once per rendered frame.

```stasis
global icons: SpriteCache3D<4>;
global shapes: MeshAsset;

function draw_icons(): bool {
    if (!shapes.valid() && !props.scene.publish_meshes(shapes)) {
        return false;
    }
    icons.prelit = true;
    icons.begin_sprites(1, 6400);
    let slot: i32 = icons.capture(7, shapes, props.nodes[lamp].mesh, props.camera, 80, 80, 0.0, 0.0, 0.0);
    if (slot < 0) {
        return false;
    }
    icons.draw_cached(slot, 10.0, 20.0);
    return icons.draw_cached(slot, 100.0, 20.0);
}
```

The three angles are pitch, yaw and roll in degrees. Capture draws a single
mesh at the origin with unit scale. Aim the camera at the mesh's local
center. Actor visibility and world transforms do not affect this portrait.
Use mesh 0 for a model's static parts. For a live pass with the same upload,
call `props.present_shared(shapes, width, height)`. Republish after rebaking.

- Call `begin_sprites(max_builds, max_pixels)` once per pool per frame.
  These limits cover rasterization attempts. Geometry uploads and resident
  texture memory are separate costs. Size the pool and its targets accordingly.
- Use a stable integer key per desired image. The cache checks the asset,
  mesh range, angles, camera, dimensions and lighting flags. Separate keys
  keep different directions or animation frames resident. A hit spends no
  build budget. Inspect `icons.budget.hits`, `builds`, `used_pixels` and
  `deferred` to tune a scene.
- Slots remain pinned for the frame. A miss may replace the least recently
  used unpinned image. A negative return means no usable image. Draw a
  fallback or retry next frame. Request the slot again each frame.
- On graphics resource loss, republish invalid assets. The next pass drops
  old mappings. Call `icons.release_sprites()` and `shapes.release_meshes()`
  when leaving the scene after the last queued draw has finished.

For tap-to-walk movement, import `picking3d.stasis` and declare a
`GroundPoint3D`. Call `point.pick_ground(camera, px, py, ground_y, width, height)`
with logical coordinates and the original scene camera. On success,
`point.x` and `point.z` locate the horizontal plane intersection. A miss
leaves the last point intact. Check walkability separately.

## Animate a model in ticks

Import `rig3d.stasis` with `model3d.stasis`. Give each moving part its own
actor. Place the geometry relative to its hinge. A joint's position and
rotation are local to its parent. Actor ID zero creates an empty pivot.
Parents must precede children. The rig validates bindings before applying
any actor updates. Hidden parts keep their transforms.

```stasis
global toy_rig: Rig3D<3>;
global wave: RotationTrack3D<3>;
global wrist: i32;

function bind_toy(torso: i32, hand: i32): bool {
    toy_rig.reset_rig();
    let body: i32 = toy_rig.add_joint(-1, torso, 0.0, 0.0, 0.0);
    let elbow: i32 = toy_rig.add_joint(body, 0, 0.25, 0.7, 0.0);
    wrist = toy_rig.add_joint(elbow, hand, 0.0, 0.25, 0.0);
    wave.reset_track();
    wave.key_rotation(0, 0.0, 0.0, -20.0);
    wave.key_rotation(8, 0.0, 0.0, 20.0);
    wave.key_rotation(16, 0.0, 0.0, -20.0);
    return !toy_rig.failed;
}

function pose_toy(tick_index: i32): bool {
    wave.play_rotation(toy_rig.joints[wrist], tick_index, true);
    return toy_rig.apply_rig(toy.nodes, toy.count);
}
```

Call `bind_toy` once with two actors in the model named `toy`. Call
`pose_toy` with a simulation counter before picking or drawing. The final
argument to `play_rotation` selects looping. A one-shot holds its final pose.
Use `rig_wave(tick_index, period, degrees)` for a periodic stride and
`rig_smooth(start, end, tick_index, duration)` for an eased transition.
Applying a pose preserves the mesh upload.

## Change the sun and cast moving shadows

Import `sunlight3d.stasis`. For a small baked model, call
`model.builder.sun.direction(x, y, z)` and `model.relight(scratch)` where
`scratch` is a caller-owned `Pose3D`. The light is in world coordinates.
This step evaluates analytic normals at the current actor orientations,
expands shared instances into independently shaded geometry and replaces
vertex colors. Budget for the expanded triangles. Republish any shared
asset afterward. Keep static scenery on `bake_with_shadows` and rebuild
when the sun changes. Relighting alone discards a previous shadow bake.

For moving shadows use `CastShadow3D<K>` with room for K actor meshes.
See [the fox and lanterns](../samples/lantern_glen/main.stasis). Call
`shadow_basis(camera, sun)` when the view or sun changes. Pass the
animated actor IDs to `cast_shadow` with the shared geometry, an anchor
on the floor, the square span in world units and the raster size. Call
`draw_shadow` at the projected anchor with the span in logical pixels and
the desired opacity. Release `view.release_scene()` on teardown.
The shadow is a silhouette on a horizontal plane. It requires a downward
orthographic camera and a sun above the horizon. Keep casters above
the plane and within the capture bounds. It cannot wrap onto walls.

## Sprite depth, resolution and inspection

Import `stage3d.stasis`. Call `detail.choose_detail(diameter, density, cap)`
on a persistent `Detail3D` for each independently sized asset. Pass logical
pixels, display content scale and a maximum side length. The result selects
coarse, medium or fine detail. The retained thresholds prevent chatter.
`model.detail_actor(id, detail)` replaces curved-part subdivisions on a
source actor. Bake and republish on a level change. The raster target in
`detail.pixels` can change independently. `capture_icon` uses that size
and restores the camera's original scale.

For true mesh occlusion, submit the live meshes first and call
`scene.draw_cached_billboard(pool.views[slot], camera, x, y, z, w, h, lift)`
for each copy before ending the same pass. Reserve billboard capacity.
The cached image is a flat cutout centered at the world anchor. Width,
height and vertical offset are in world units. Transparent pixels leave
the scene visible. All copies in one pass must use the same image.
For different images or translucent 2D layers use `DepthQueue3D<N>`,
reset `count` to zero and add world anchors with `order_at`. Draw sorted
IDs in order. This second method sorts whole images.

`Inspector3D.inspect_keys` takes two held-key states and the actor count.
Use I and N (SDL scancodes 12 and 17) to match the panel's prompts.
Set `scene.profile` only while inspecting. Call `scene.observe_pass(panel)`
after rendering, then `panel.inspect_pass(line, label, model.nodes,
model.actors, model.actor_count, font, x, y)`. Supply an `ascii[96]` line
buffer and a loaded font. The overlay reports submitted triangles, draws,
uploaded bytes, culled instances, the selected mesh and GPU microseconds.
Timing can be pending on a cached frame or unavailable in software.

## Lower-level drawing

[2D drawing](public_graphics_api.md) is the most mature graphics path in
Stasis. Use the newer `graphics3d.stasis` module when meshes, camera projection
or depth testing help your game. It includes `graphics.stasis`. For a game
that keeps its existing 2D controls and animation, start with the
[2.5D walkthrough](graphics2_5d.md).

The mesh API draws colored triangles with position, three-axis rotation and uniform
scale per instance. Flat lighting is the default. For smooth models, use
[procedural solids and baked shadows](#procedural-solids-and-baked-shadows).
Sprites can appear in the scene as camera-facing billboards.
Mesh textures, skeletal animation and general transparent materials are
outside this API.

## Procedural solids and baked shadows

Build static meshes once, before drawing. This example uses two solids in a
single local space so that the smaller shape casts a shadow on the ground.
The two imports supplement `graphics3d.stasis`. Use the same stdlib prefix
as your project.

```stasis
import "/vendor/stasis/stdlib/graphics3d.stasis";
import "/vendor/stasis/stdlib/mesh3d.stasis";
import "/vendor/stasis/stdlib/shadow3d.stasis";

global garden: Scene3D<2048, 1, 0>;
global island: Mesh3D;
global tools3d: MeshBuilder3D;
global ground: Pose3D;
global tree: Pose3D;
global shade: ShadowMap3D;

function build_garden(): bool {
    garden.clear_meshes();
    garden.start_mesh(island);
    garden.prelit = true;
    ground.identity_pose();
    tree.child_pose(ground, 0.0, 0.55, 0.0);
    tools3d.sun.direction(-5.0, 9.0, 5.0);
    tools3d.sun.ambient = 0.68;
    tools3d.sun.diffuse = 0.42;
    if (!garden.ellipsoid(tools3d, island, ground, 9626685, 1.0, 0.2, 1.0, 40, 24)) {
        return false;
    }
    if (!garden.tapered_cylinder(tools3d, island, tree, 2513032, 0.23, 0.0, 0.8, 16)) {
        return false;
    }
    return garden.bake_shadows(shade, island, -5.0, 9.0, 5.0, 1.3, 0.008, 0.25);
}
```

Use `identity_pose()` on a root. Set translation and positive uniform
`scale` before creating children. A child copies its parent's transform
at creation. `align_up(x, y, z)` replaces the basis with a rotation from
+Y to a local surface normal. Pitch, yaw and roll use degrees via
`pitch_local`, `yaw_local` and `roll_local`. Shape colors are packed
24-bit RGB integers. Call the helpers on the scene with builder, mesh,
pose and color followed by these dimensions.

| Helper | Dimensions | Triangle cost |
| --- | --- | --- |
| `ellipsoid` | X, Y, Z radii, sides, bands | 2 x sides x (bands - 1) |
| `tapered_cylinder` | bottom radius, top radius, height, sides | 4 x sides, or 2 x sides for a zero top radius |
| `torus` | major radius, tube radius, sides, bands | 2 x sides x bands |

Use 3-96 sides and 2-96 bands (at least 3 for a torus in the XY plane).
The tube radius must be smaller than the major radius. The builder checks
capacity before appending a solid. It computes analytic normals, including
inverse scaling for ellipsoids and separate normals at cylinder rims.
Use `color_triangle(mesh, a, b, c)` with three `LitVertex3D` values for
custom geometry. Each vertex stores XYZ and RGB in the existing format.
RGB components must be in [0, 1].

The sun direction points **toward** the light. Optional `rim`, `warmth`
and `gloss` tune the fill and highlights. A bake projects the selected
mesh onto a reusable 512 by 512 depth map (1 MiB). The last three arguments
are half-width about the local origin, depth bias in local units and shadow
strength from 0 to 1. Set `radial_fade` only for a globe centered at the
origin. A 3 by 3 depth comparison shades each vertex. Use enough receiver
vertices to resolve small shadows. The bake multiplies existing RGB in
place. Rebuild before changing the light or baking a second time.

Lighting and shadows rotate with the mesh. They do not track moving lights
or cast between independent instances. The entire view uses one lighting
mode. `prelit` skips the usual per-face light and interpolates RGB directly
on WebGL, D3D11 and GLES. The v3 view trailer uses bit 8 without changing
record sizes. Rebuild with matching stdlib and runtime before enabling it.

## Voxel terrain

Use `VoxelChunk3D` from `mesh3d.stasis` to append opaque blocks to a
prelit mesh. Reuse one scratch chunk across the world. Each dimension is
1 to 16 cells. A reset clears the cells and restores unit spacing.

```stasis
global chunk: VoxelChunk3D;

function build_step(): bool {
    garden.start_mesh(island);
    ground.identity_pose();
    chunk.reset_chunk(2, 1, 1);
    chunk.unit[1] = 0.5;
    chunk.set_voxel(0, 0, 0, 16755200);
    chunk.set_voxel(1, 0, 0, 16755200);
    return garden.voxel_mesh(tools3d, island, ground, chunk);
}
```

This uses the scene, mesh, builder and pose declared above. The pose locates
the minimum corner. Cell coordinates start at zero. Use RGB 0 through
16777215 for solids and -1 for air. Supply neighbors at -1 and at the
dimension itself to hide shared faces along chunk boundaries. These border
cells never emit geometry. Refresh both chunks when a boundary changes.

The builder skips interior faces and greedily merges same-color rectangles
on each exposed plane. The two cells above produce 12 triangles. An empty
chunk succeeds without adding vertices. Skip drawing zero-length meshes.
If capacity runs out, the previous mesh range and bounds remain usable.
Build before publishing a mesh asset and republish after changing geometry.

### Updating and drawing a voxel world

Import `voxel_cache3d.stasis` and keep a `VoxelCache3D<K>` with one slot
per grid region. After building fixed meshes, call
`cache.reset_chunks(scene.vertex_count)`. Use the row-major region index
with `cache.dirty_chunk(id, columns, west, east, north, south)`. The flags
describe which boundaries the edit touches. Supply current border cells
when remeshing each dirty slot with
`scene.refresh_chunk(cache.slots[id], scratchMesh, builder, pose, chunk)`.
Publish once after the batch. The cache needs scratch space at the end of
the vertex array for one replacement mesh. If growth exhausts that space,
rewind the scene to the saved base, reset and rebuild all slots before
publishing. Keep game data separate so this rebuild is lossless.

For patterned blocks use `set_material_voxel(x,y,z,rgb,material_id)` with
IDs 0 through 63. Materials participate in face merging. Draw these meshes
with `scene.draw_chunk(mesh,x,y,z,detail_distance)`. The distance is from
the camera target to the chunk origin. Windows D3D11 repeats a 16-pixel
tile per world unit and fades fine detail as it shrinks on screen. Distant
chunks and other renderers use the base tint. Use plain `draw_mesh` for
RGB-only geometry. The instance layout is unchanged. D3D11 reserves exact
yaw 36000 degrees for tiled draws and decodes six material bits below
the eight red tint bits. Normalize ordinary yaw before submission.

For sparse blocks build one shared white unit cube with
`scene.material_cube(builder, cube, scratchPose)`. Its origin is the center
of its bottom face. Submit each block with
`scene.draw_material_cube(cube, x, y, z, rgb, tile)`. Any combination of
24-bit RGB colors and tile IDs 0 through 63 can share one draw after
grouping. The extended v5 record uses the reserved yaw 36000 and stores
`-(tile + 1)` and RGB in the two tilt words. The cube stays axis-aligned.
D3D11 samples the same atlas as the merged surfaces. The other rendering
paths use the base tint.

D3D11 keeps mesh and billboard instance buffers across frames. It strips
the two CPU draw-range fields from mesh records, compares the remaining
data with a CPU copy, and updates at most four ranges per stream. The
fourth range can include unchanged records between edits. Identical
instance data requires no upload. Visibility or ordering changes can
still shift many records. `uploaded_bytes` counts actual transfers.
Set `STASIS_SCENE3D_UPLOAD_TRACE=1` to log submitted bytes, uploaded
bytes and update count for the two streams combined.

For opaque scenes, `batch3d.stasis` provides `scene.group_meshes(scratch)`
with `MeshGroups3D<M>` scratch matching the scene capacity. Call once
before closing the view. This changes mesh order, so avoid it for draws
where submission order determines visibility. To reject hidden regions,
import `occlusion3d.stasis`, call `begin_occlusion(camera)` each frame,
and register solid boxes with `add_occluder`. Test enclosing bounds with
`occluded`. Never register a hollow building or a cutaway as a solid box.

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
  billboards. The float arrays take `4 * (18*T + 24 + 9*M + 9*B)` bytes.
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
  Use `draw_mesh(mesh, x, y, z, yaw, scale)` for yaw only or
  `draw_rotated_mesh(mesh, x, y, z, pitch, yaw, roll, scale)` for full rotation.
  Both require positive uniform scale and can be mixed in one scene.
- A yaw-only frame uses version 3 with seven floats per instance. The first
  visible pitch or roll switches that frame to version 5. Two floats
  (pitch and roll) follow the original seven on every mesh record. Billboard
  and trailer layouts stay unchanged. Version 4 still publishes geometry.
  Rebuild with a matching runtime before using rotated frames.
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
Android and iOS use a cache at the supplied view dimensions for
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
| Packaged iOS | SDL Metal renderer and a private depth pass | Cached target drawn for you |
| [Desktop software recording](headless_recording.md#recording-3d-scenes) | CPU rasterization, retained meshes, depth and billboard cutouts | GPU timing unavailable |
| Embedded Workshop and other unsupported backends | Scene publication unavailable | Provide a 2D fallback |

The CPU renderer is available for desktop software recording. Check the
result of publication on the target device. If the scene is required,
report the missing renderer to the player.

### Budgeting for mobile

Android packaging checks the emitted objects for a reference to
`stasis_jit_scene3d`. When present, the manifest requests ES 3.0 and the
runtime selects an ES 3 context. The Android package receipt records
`android_gles_version`. A 2D game retains its ES 2.0 minimum.

On iOS, the first scene builds the Metal pipelines. Mesh uploads belong to
their geometry sprite. Static atlas pages are copied on first use and after
new uploads. SDL supplies the final render encoder, so the separate depth
pass waits for GPU completion before compositing. The scene GPU timer
excludes that copy. Measure frame time on the target device as well.

To check retained geometry, record River Market at 960×640 on desktop and
capture the same daylight scene on mobile after several seconds and again
after a background/resume cycle. Leave system overlays hidden. From the
repository root, run the following with Pillow installed.

```sh
python tools/ci/verify_river_market_capture.py desktop.png mobile.png resumed.png
```

The comparison ignores the HUD, which can remain visible even if a graphics
driver has lost the mesh instance layout.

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
