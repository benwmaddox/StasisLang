# Lantern Glen

Tap each lantern to walk over and collect it. Return to the middle cottage
with all three, then tap to restart. Tap open ground to walk there.
On a keyboard, press **L** to move the sun between morning and afternoon.

Use a Stasis toolchain with the 3D stage, lighting and software recording modules.

```sh
stasis prepare
stasis check
stasis test
stasis package --target web
stasis record --output glen.png --width 640 --height 720 --fps 60 --frames 3
```

## Changing the game

- [scenery.stasis](scenery.stasis) builds cottages, flowers, trees and paths
  from grouped primitives. Mesh 0 holds the whole village. Changing the sun
  rebuilds its lighting and static shadow map once.
- [cast.stasis](cast.stasis) creates an articulated fox and a lantern.
  The lantern stays hidden in the live cast. The fox and lantern share
  a geometry upload. The three visible fox parts also cast a moving shadow.
- [main.stasis](main.stasis) turns ground taps into destinations. Movement
  advances by 0.09 world units per tick. Edit the three `place_light` calls
  in `restart` to move the pickups.
- [hud.stasis](hud.stasis) draws the objective, progress and sparkles.

## Rendering choices

The camera stays fixed. A two-slot sprite cache holds one 640 by 720
village and one square lantern. The lantern uses up to 256 pixels per side
depending on display density. Geometry detail follows the projected size.
At peak size, the color images alone take about 2 MiB at four bytes per pixel.
The sample budgets for both targets on a cold frame.

The live pass submits fox meshes first and then the three lanterns as
depth-tested cutouts. Each cached lantern has one depth. Its transparent
pixels leave the fox visible. The entire village remains behind them.
Keep walkable space clear or put foreground props in the live pass.
The moving shadow lands on a flat plane. For a moving camera, keep
the world live and cache individual props or poses.

There are no imported models, image files or external JavaScript libraries.
The clearing uses rectangular movement limits. Walls and paths around
obstacles need their own movement rules.
