# A bounded cache for procedural sprites

Use `SurfaceCache<N>` when a few repeated designs are expensive to paint. The
cache stores integer keys and slot metadata. The game owns a matching array of
`N` sprites and decides how to paint a miss. Multiple placements of the same
design can share one slot.

## Contract

- Start with zeroed storage. Call `start_pass(generation, max_builds, max_pixels)`
  once before preparing a set of draws. Pass `published_sprite_generation()`
  for painted sprites. A generation change drops all mappings, so recovery
  follows the same budget as initial painting. Keep a fallback available.
- Use a unique i32 key for each distinct raster, including any palette,
  resolution or recipe version that changes the pixels. Zero and negative
  keys work. Omit position when moving the image does not change its pixels.
- `lookup(key)` returns a slot or -1. Hits and successful builds pin slots
  until the next pass. Consume the prepared draws before starting another
  pass. For a busy scene, look up all visible keys before filling misses so
  an early miss cannot displace a later visible hit.
- On a miss, `reserve(key, pixels)` chooses an unused slot or the least
  recently used unpinned slot. It returns -1 for an existing key, a
  nonpositive cost, another pending reservation, insufficient budget or no
  available slot. Use a positive, representable pixel count. Nonpositive
  budgets disable builds. Oversized requests need a smaller raster or a
  larger budget to succeed.
- After a successful reservation, publish into that slot and call
  `finish(success)` with the exact return value of the publish call before
  any other cache operation. Never release the old sprite first. On failure the prior
  mapping survives, matching the replace-on-success behavior of
  `Sprite.publish_rgba` and `Sprite.publish_indexed`. A failed attempt
  consumes budget. Retry deferred work in a later pass.
- `invalidate(key)` forgets one mapping, retaining any current pin. It
  does not free textures. Keep the pool for reuse or call `release()` on
  its owning sprites when retiring it. Discard stale references in retained
  draw lists before reusing slots. Do not copy sprite ownership.

Read `hits`, `misses`, `builds` (attempts), `used_pixels`, `evictions`
(successful replacements) and `deferred` (capacity or budget refusals)
before the next pass resets them. Only lookups count as hits or misses.
Other fields are implementation state.

Storage and worst-case work per operation are linear in N. Choose a small
pool and cap dimensions separately. The pixel allowance bounds submitted
work per pass, not resident GPU memory or elapsed time. The game can lower
the allowance to zero during a busy frame. This module does not schedule
background threads or implement a GPU render target.

## Example

In a project with this stdlib version, use the following as `src/main.stasis`.
The first tick paints one striped tile and uses it twice. The other two
positions draw solid placeholders until the second tick paints their tile.
Subsequent ticks reuse both. A game can draw its regular uncached art in the
fallback branch instead.

```stasis
import "/vendor/stasis/stdlib/graphics.stasis";
import "/vendor/stasis/stdlib/surface_cache.stasis";

global cache: SurfaceCache<2>;
global tiles: Sprite[2];
global pixels: i32[4096];
global visible: i32[4];

function main(): i32 {
    init_window(320, 128, "Surface cache");
    return 0;
}

function prepare_tile(key: i32): i32 {
    let slot: i32 = cache.lookup(key);
    if (slot >= 0) {
        return slot;
    }
    slot = cache.reserve(key, 4096);
    if (slot < 0) {
        return -1;
    }
    for (let i: i32 = 0; i < 4096; i += 1) {
        let stripe: i32 =(i % 64 + i / 64) / 8 % 2;
        pixels[i] = sprite_tint(60 + key * 140, 160 + stripe * 50, 180 - key * 80, 255);
    }
    let ok: bool = tiles[slot].publish_rgba(pixels, 0, 64, 64);
    cache.finish(ok);
    if (!ok) {
        return -1;
    }
    return slot;
}

function tick(): i32 {
    let generation: i32 = published_sprite_generation();
    cache.start_pass(generation, 1, 4096);
    for (let i: i32 = 0; i < 4; i += 1) {
        visible[i] = prepare_tile(i % 2);
    }
    return 0;
}

function render(): i32 {
    clear(0.08, 0.12, 0.16, 1.0);
    for (let i: i32 = 0; i < 4; i += 1) {
        let x: f32 = 8.0 + i32_to_f32(i) * 80.0;
        let slot: i32 = visible[i];
        if (slot >= 0) {
            tiles[slot].draw(x, 32.0, 255, 0);
        } else {
            fill_rect(x, 32.0, 64.0, 64.0, 0.8, 0.7, 0.4, 1.0);
        }
    }
    return 0;
}

function on_code_swap(): void {
    cache.invalidate(0);
    cache.invalidate(1);
}
```
