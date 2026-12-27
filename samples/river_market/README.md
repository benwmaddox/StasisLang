# River Market

Guide a fox delivering apples to 20 cottages. Tap a rooftop to visit its
door, or tap open ground to walk there. The gold pointer follows the fox.
A star marks each completed trade. Use the sun or moon button or press L
to change the light. After 20 deliveries, tap the town to start over.

Use a Stasis toolchain with `prefab3d.stasis`, `collision3d.stasis`,
`navigation.stasis` and the material presets in `model3d.stasis`.
From this folder, run the following commands.

```sh
stasis prepare
stasis check
stasis test
stasis play
```

To try the source checkout with nightly 497, run `stasis prepare` first,
then copy those four files from this checkout's `src/stdlib` into the
sample's `.stasis_cache/toolchain/src/stdlib`. Repeat after preparing again.
The downloadable source bundle includes a setup script for this step.

## How it works

- [Scenery](scenery.stasis) stamps four tree prototypes into the static
  mesh, assembles 20 cottages and four bridges, and tiles the ground
  so the baked directional shadow can vary across it.
- [People](people.stasis) shares meshes across 19 traders and a courier.
  Body bob, boot motion, foot shadows and river glints advance by integer
  tick. The foot shadows are simplified moving ovals. Villagers patrol
  fixed paths and can pass through each other.
- [Delivery](delivery.stasis) marks house footprints, verge trees and
  unbridged river cells as blocked. The courier advances one eighth of
  a world unit per tick along the shortest four-way route. A new order
  returns to the nearest cell center before turning.
- [Main](main.stasis) submits the scene in one depth-tested view.
  Buildings hide passing characters. The first frame prepares both day and
  night using one CPU mesh buffer and two immutable renderer assets.
  Each bake must keep the same mesh ranges. Switching selects a handle
  without rebuilding geometry. This costs an extra bake at startup and
  roughly 2.4 MB of extra geometry. Reloading the scene or losing the
  renderer resources rebuilds both assets.
- [HUD](hud.stasis) draws the apple counter, delivery dialogue and controls
  from rectangles. All in-game art is procedural.

## Profile the market

Run the scripted tour in PowerShell from the sample directory.

```powershell
$env:STASIS_SCENE3D_TRACE = "1"
stasis play main.stasis --ticks 420 --input-script tour.json 2> market.log
Remove-Item Env:STASIS_SCENE3D_TRACE
python ../hybrid_island/summarize.py market.log
```

The scene requests GPU timestamps. The summary discards the first 20
samples of each workload. It excludes CPU setup, HUD rendering, presentation
and time spent waiting for a new light bake. Recording uses a CPU renderer
and cannot measure GPU performance. A missing timer sample is not zero.

```sh
stasis package --target desktop
stasis package --target web
stasis package-mobile --target android-arm64 --out dist/arm64
stasis record --width 960 --height 640 --fps 60 --frames 325 --input-script tour.json --output market.mp4
```

For Android, assemble the generated Gradle project in `dist/arm64/android`.
The project uses landscape orientation. See the repository's
[mobile packaging guide](../../docs/mobile_packaging.md) for prerequisites.
