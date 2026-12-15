# Painting and composing procedural sprites

Use `surface2d.stasis` to paint pixels on the CPU and `surface_compose.stasis`
to assemble larger sprites from reusable parts. Publish the final pixels once
and reuse the sprite wherever it appears. The modules use ordinary Stasis
storage and do not call the graphics host.

## Example

This complete program paints one leaf cluster, copies it three times onto
a trunk and publishes a single tree. A graphics reset or code swap rebuilds
it. Use the [surface cache](surface_cache.md) to budget many such designs.

```stasis
import "/vendor/stasis/stdlib/graphics.stasis";
import "/vendor/stasis/stdlib/surface2d.stasis";
import "/vendor/stasis/stdlib/surface_compose.stasis";

global leaf: Surface2D<256>;
global crown: Surface2D<1024>;
global tree: Sprite;
global last_generation: i32;
global tree_ready: bool;

function main(): i32 {
    init_window(320, 240, "Composed sprite");
    return 0;
}

function build_tree(): bool {
    let green: i32 = surface_rgba(70, 170, 94, 255);
    let brown: i32 = surface_rgba(133, 82, 52, 255);
    let lime: i32 = surface_rgba(166, 221, 82, 210);
    leaf.resize(16, 16);
    leaf.disc(8.0, 8.0, 7.5, green);
    leaf.disc(6.0, 5.0, 3.0, lime);
    crown.resize(32, 32);
    crown.box(14, 12, 4, 20, brown);
    surface_blit(crown, leaf.pixels, 16, 16, 1, 8, 255);
    surface_blit(crown, leaf.pixels, 16, 16, 15, 8, 255);
    surface_blit(crown, leaf.pixels, 16, 16, 8, 0, 255);
    return tree.publish_rgba(crown.pixels, 0, 32, 32);
}

function tick(): i32 {
    let generation: i32 = published_sprite_generation();
    if (!tree_ready || generation != last_generation) {
        tree_ready = build_tree();
        last_generation = generation;
    }
    return 0;
}

function render(): i32 {
    clear(0.12, 0.18, 0.2, 1.0);
    if (tree_ready) {
        tree.draw(144.0, 104.0, 255, 0);
    }
    return 0;
}

function on_code_swap(): void {
    tree_ready = false;
}
```

## Pixel and storage contract

- `Surface2D<N>` owns N packed i32 pixels (4N bytes plus dimensions).
  Use global storage for sprites you will publish. Treat width and height
  as read-only. Successful `resize(w, h)` sets the active size and clears
  it to transparent, including when the size is unchanged. Nonpositive
  dimensions or an area larger than N return false without changing it.
- Coordinates start at the top left. The active region is tightly packed in
  row order with stride `width`. Pixel (0, 0) has center (0.5, 0.5).
  Use finite coordinates and radii in the surface's working range.
- `surface_rgba(r, g, b, a)` clamps each channel to 0 through 255 and packs
  straight alpha as 0xRRGGBBAA. `surface_over(dst, src, opacity)` composites
  source over destination. Opacity scales source alpha, from 0 through 255.
- `paint(color)` replaces all active pixels. `gradient(top, bottom)` replaces
  rows with a vertical linear interpolation of the four stored channels.
  A single row uses the top color.
- `box(x, y, w, h, color)` fills an integer rectangle. `disc(cx, cy, r, color)`,
  `stroke(x1, y1, x2, y2, width, color)` and `diamond(cx, cy, rx, ry, color)`
  use floating-point geometry with antialiased edges. Stroke ends are round.
  All shapes clip and blend. Nonpositive sizes draw nothing.

## Composition

`surface_blit(dst, pixels, src_width, src_height, x, y, opacity)` composites
a tightly packed image at integer destination coordinates. Pass its active
width and height, even if its buffer is larger. For a crop, use
`surface_blit_rect(dst, pixels, src_width, src_height, src_x, src_y, width, height, x, y, opacity)`.
An invalid source rectangle draws nothing. An offscreen destination clips.
Source and destination must be distinct. Compose in painter order and use
the result as another layer by passing its pixels and dimensions. The
compositor reads CPU pixels, so there is no GPU readback.

## Invalidating dependent recipes

Use a zeroed `SurfaceDependencies<N>` for at most N recipe input links.
Register `link_surface(child_key, parent_key)` once per input. Repeating
a link succeeds. Self-links and capacity overflow return false. Check that
result before relying on selective invalidation. Use `unlink_inputs(parent)`
when replacing a recipe. Links describe design keys, independent of eviction
or placement. Keep recipes acyclic even though traversal tolerates cycles.

For example, if leaf 1 feeds tree 2 and tree 2 feeds grove 3, record links
(1, 2) and (2, 3). On a change to the leaf, invalidate it and its parents:

```stasis
cache.invalidate(1);
let count: i32 = links.collect_parents(1);
for (let i: i32 = 0; i < count; i += 1) {
    cache.invalidate(links.affected[i]);
}
```

Only the first `count` results are valid until the next collection. A shared
ancestor appears once. This bounded traversal uses linear storage and up to
quadratic work in the number of links. Run it on edits, outside the draw
loop. The caller rebuilds children before parents and chooses the fallback
when the cache budget is exhausted.
