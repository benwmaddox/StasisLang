# Beacon Island and Rail Works

Start on the island for [2.5D sprite animation and occlusion](../../docs/graphics2_5d.md).
Press T for [3D mesh instancing](../../docs/graphics3d.md#sharing-meshes-and-choosing-a-pass).
Both modes use the ordinary 2D API for the background and HUD.

Use a toolchain built with [graphics3d](../../docs/graphics3d.md). From the
repository root, run the following commands to build the Windows game.

```sh
stasis --workspace samples/hybrid_island prepare
stasis --workspace samples/hybrid_island build --mode release
```

For WebGL 2, run `stasis --workspace samples/hybrid_island package --target web`
and serve the generated web directory over HTTP.

Walk with WASD. Orbit with the left and right arrows or hold the pointer.
Tilt with up and down. R resets the view and player. Space switches between
the single fox and a crowd of 500 animated foxes drawn in one billboard batch.

The island uses the scenery, fox and typeface from the Beacon Island prototype.
The sample builds the geometry and projected shadows once. The rotating
crate uses colored triangles for its pattern. Water and labels use ordinary
2D draws. After input stops, the scene updates every tick for 30 ticks,
then every other tick until tick 180. It reuses the last image until
input resumes or the renderer needs new resources.

Press Start 2P is distributed under the [SIL Open Font License](assets/OFL.txt).

Both interactive modes use [display-density layers](../../docs/graphics3d.md#display-resolution)
by default. The 960 by 540 layout stays the same on a higher-density display.
The cached benchmark sweep fixes the target at 960 by 540 pixels for comparison
with earlier runs. Direct views follow the active render target on Windows and web.

## Measuring the GPU

The upper-right display averages recent GPU scene times in milliseconds.
It keeps the most recent reading when idle. A dash means there is no valid
reading yet. The label below it shows foxes or submitted mesh triangles.
Timing is opt-in per scene. See [GPU timing](../../docs/graphics3d.md#gpu-timing)
for scope and backend support.

| Key | Action |
| --- | --- |
| Space | Toggle 1 or 500 animated foxes on the island |
| T | Switch between Beacon Island and Rail Works |
| Q / E | Halve or double the train grid width, bounded to 1 through 32 |
| L | Toggle automatic and full train detail |
| P | Toggle perspective outside the sweep |
| V | Toggle direct fullscreen drawing during interaction and sweeps |
| B | Start or interrupt a 14-stage sweep |
| R | Return to the starting camera and single-engine grid |

The sweep drives both fox counts through the same 120 camera poses.
Then it draws grids of 1, 4, 16, 25, 64, 144, 256, 576, 784, 900, 961 and
1,024 engines, 120 submissions each. The train is built lazily. One asset
holds four ranges of 15,396, 2,924, 640 and 152 triangles. Automatic detail
chooses the largest range at 300 projected pixels, medium at 100, low at 40
and tiny below 40. The grid uses one instanced draw. Press T then L before B
to benchmark full geometry. The lower display reports draws, uploaded bytes
and rejected instances. The direct option returns to caching when input stops. Increasing
the grid shrinks the engines to keep the view comparable. Millions of tiny
triangles can be much more expensive than their contribution to the image.
Use fewer segments or a simpler distant model for a playable scene.

To collect raw measurements on Windows, run the following from the repo root
in PowerShell 7. Press B once after startup, wait for the sweep to end and
then press Escape. Use a separate log for each run.

```powershell
$env:STASIS_SCENE3D_TRACE = "1"
samples/hybrid_island/build/hybrid_island.exe 2> build/sweep.log
Remove-Item Env:STASIS_SCENE3D_TRACE
python samples/hybrid_island/summarize.py build/sweep.log
```

The native trace records the time the host received a result in nanoseconds,
mesh triangles, billboard count, GPU scene milliseconds and GPU billboard
milliseconds. Readback may skip samples, so host receipt intervals cannot
measure presentation rate. The script discards the first 20 returned samples
of each workload per log. For a clean start, begin tracing with the sweep
at startup by changing the initial `sweep = false` in `main()` to true before
building. Otherwise the initial one-fox group includes interactive play too.
Pass multiple log paths to pool runs. GPU timings exclude the HUD, window
presentation and CPU work. The single-mesh test measures geometry throughput.
It does not establish a budget for independent meshes, lighting or materials.

## Reference measurements

GPU scene times in milliseconds on Intel Arc Graphics (0x7D55), Windows,
960 x 540 cached target. Each entry gives median / p95. Full detail uses
indexing and backface culling together. Automatic detail changes geometry too.

| 1,024 engines | Previous | Full detail | Automatic detail |
| --- | ---: | ---: | ---: |
| Submitted triangles | 15,765,504 | 15,765,504 | 155,648 |
| Direct3D 11 | 17.09 / 17.86 | 8.49 / 9.97 | 0.183 / 0.489 |
| Chrome WebGL 2 via ANGLE | 13.16 / 14.07 | 7.78 / 10.52 | 0.239 / 0.479 |

The native figures pool three sweeps per mode. Chrome used three baseline
sweeps and one new sweep per mode. Each stage drops 20 warm-up samples or
submissions and excludes missing or mismatched GPU results. Both new modes
draw the entire train grid in one call. WebGL reported 469,080 bytes of
resident geometry including all four levels, plus 28,672 bytes of instance
uploads per frame at 1,024 engines. No instances were outside the view at
the final pose. The large gain in automatic mode comes from smaller meshes.

The fox workloads are the same in both modes. Medians across the two new
sweep modes ranged from 0.098 to 0.128 ms for one fox and 0.092 to 0.154 ms
for 500 on D3D11. WebGL measured 0.144 to 0.146 ms and 0.141 to 0.148 ms
respectively. These small differences varied between runs. Use a physical
device for sustained thermal and battery measurements.
