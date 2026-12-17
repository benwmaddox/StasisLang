# GPU surface composition experiment

This opt-in Windows probe tests whether a game can reuse two procedural
tiles to rebuild a larger texture on the GPU. It adds no public API or
shipping renderer path.

## Run

Use a Windows x64 MSVC developer prompt, Python 3.10+, a D3D11 device and
a Windows Stasis SDK containing the prebuilt static SDL3 library. From
the repository root:

```powershell
python tools/surface_rtt/run.py --soak
```

Pass `--stasis path/to/stasis.exe` to select a release. Omit `--soak`
to skip the minute-long retention test. Each run creates a fresh
`artifacts/surface-rtt-*` directory with the inputs, captures, executable
and CSV. No game checkout is needed.

## Workload

The Stasis JIT paints the two 102 x 52 grass variants from the first
Playground Tycoon ground block (cd46389) and assembles the 388 x 196
CPU reference with the checkout's surface2d and surface_compose modules.
The test exports the packed pixels outside the timing loop. The standalone
native probe links the selected SDK's SDL3 and uses a hidden D3D11 window.
It uploads the same two source rasters, clears a transparent target and
draws 16 tiles into it in the original order. Both warm cases draw twelve
placements at 1x. There is no readback in the timed path.

- **empty** measures the overhead of a flush and event query.
- **cpu_block_upload** recreates and uploads the completed reference texture.
- **gpu_new_tiles_target** recreates both source textures and the target,
  uploads the two tiles and composes the block.
- **cpu_update** uploads the already composed pixels into an existing texture.
- **gpu_recompose** redraws the target with both tiles resident.
- **warm / late** measure the same draws before and after the optional soak.
  The soak draws the cached target for one minute with a 16 ms delay per batch.

The CSV reports microseconds. Submit measures wall time through SDL flush.
Fenced measures total elapsed time until a D3D11 event signals completion,
including CPU, driver, query and synchronization costs. It is not a GPU
timestamp. Samples are serialized and exclude presentation, Stasis painting,
atlas management and JIT compilation. Eight warmups precede each case.
These numbers cannot establish game FPS or mobile performance.

## Correctness and limits

The GPU target contains premultiplied RGB after blending onto transparent
black. It must be drawn with premultiplied blending. The probe checks
both dark and light backgrounds at 1x and compares again after timing.
At 2x, linear filtering before and after premultiplication can produce
different edge colors. The probe reports this difference against the
ordinary straight-alpha texture, then checks a reference premultiplied
before filtering. Like-for-like comparisons fail above one RGB level.

Only the resident rebuild case avoids uploading the full block and reuses
all texture allocations. A cached target still costs 304,192 logical RGBA
bytes in addition to the 42,432 bytes of source textures, before driver
overhead. A production implementation would need renderer-state restoration,
generation recovery, resource accounting, a fallback path and validation
on other backends. Keep immutable assets on the ordinary sprite path
unless measurements of a specific workload justify the extra resources.
