# Star Garden

Tap or click the five gold stars. Each lights one score marker. Drag to
orbit the island, use minus and plus to zoom, or tap the house to reset
the view. Tap again after the last star to play another round.
The sample uses Stasis shapes
and a tiny pixel alphabet, with no external assets or mesh generation step.

Use a Stasis toolchain with the version 5 scene renderer and `pose_actor`.
From this directory:

```sh
stasis prepare
stasis check
stasis test
stasis package --target web
```

Serve the generated web directory over HTTP and open it in a WebGL 2
browser. For a desktop build, run `stasis build --mode release`.

## Try changing the game

- Start with `build_garden` in [main.stasis](main.stasis). The camera looks
  down 28 degrees. Positive Y is up and positive Z initially faces the player.
- Adjust `orbit_input` to change the camera limits. `update_orbit` separates
  drags from taps. `frame_garden` keeps the floating stars below the score
  by limiting zoom at steep angles. It runs only when the view changes.
- Add another `plant(x, z, size)` before `garden.bake()`. Grouping lets
  you move and scale a whole tree together. All scenery under node 0
  shares one mesh.
- Move one of the five `add_star` calls. The first star defines the mesh.
  Four calls to `add_instance` reuse it. Each star can still bob, turn
  and disappear independently. The tick loop never rebuilds triangles.
- In `animate_stars`, adjust `tilt`, `facing` and `rock` to change pitch,
  yaw and roll. The mesh already has a 28-degree tilt toward the opening
  camera, so the live pitch compensates as you orbit. All five stars still
  share one instanced draw. Try `garden.rotate_actor(id, 0.0, 0.0, 45.0)`
  to set a fixed roll while keeping position and scale.
- `pick_actor` gives the stars generous circular touch targets. For exact
  selection, import `picking3d.stasis` and try `garden.pick_mesh(x, y,
  WIDTH, HEIGHT)` as shown in the tests. This also checks whether scenery
  blocks a star. The tests use screen
  coordinates, so update the corresponding tap if you relocate a star.
- Change the sky, score markers or lettering in [hud.stasis](hud.stasis).
  Draw the sky first, call `garden.present`, then draw the overlay.

The two `Model3D` limits reserve space for triangles and nodes, respectively.
Groups and the root also count as nodes. If you expand the scene, check
the return value of `bake` before starting play.
