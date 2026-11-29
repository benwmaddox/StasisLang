#ifndef STASIS_MIXED_QUAD_PLANNER_H
#define STASIS_MIXED_QUAD_PLANNER_H

#include <stdint.h>
#include <math.h>

#define STASIS_MIXED_SOLID_DOMAIN (-1)

typedef struct {
    uint32_t submissions;
    uint32_t domain_transitions;
} StasisMixedQuadPlan;

typedef struct {
    float x;
    float y;
    float w;
    float h;
} StasisRasterCrop;

/* Sprite instance flag: draw the whole image (source lanes are all zero). */
#define STASIS_SPRITE_INSTANCE_FULL_SOURCE 1

/* Source crops are expressed in logical image pixels. Convert both endpoints
 * independently so non-uniform and non-integer raster density is preserved.
 * `full_source` selects the whole image; otherwise a zero-size crop is an
 * error rather than an implicit whole-image request. */
static inline int stasis_logical_crop_to_raster(
    int full_source,
    float src_x, float src_y, float src_w, float src_h,
    float logical_w, float logical_h, float raster_w, float raster_h,
    StasisRasterCrop* out
) {
    if (!out || !isfinite(logical_w) || !isfinite(logical_h) ||
        !isfinite(raster_w) || !isfinite(raster_h) ||
        logical_w <= 0.0f || logical_h <= 0.0f ||
        raster_w <= 0.0f || raster_h <= 0.0f) return 0;

    if (full_source) {
        out->x = 0.0f;
        out->y = 0.0f;
        out->w = raster_w;
        out->h = raster_h;
        return 1;
    }

    if (!isfinite(src_x) || !isfinite(src_y) ||
        !isfinite(src_w) || !isfinite(src_h) ||
        src_x < 0.0f || src_y < 0.0f || src_w <= 0.0f || src_h <= 0.0f) return 0;
    const float src_x1 = src_x + src_w;
    const float src_y1 = src_y + src_h;
    if (!isfinite(src_x1) || !isfinite(src_y1) ||
        src_x1 > logical_w || src_y1 > logical_h) return 0;

    const float raster_x0 = src_x * raster_w / logical_w;
    const float raster_y0 = src_y * raster_h / logical_h;
    const float raster_x1 = src_x1 * raster_w / logical_w;
    const float raster_y1 = src_y1 * raster_h / logical_h;
    if (!isfinite(raster_x0) || !isfinite(raster_y0) ||
        !isfinite(raster_x1) || !isfinite(raster_y1)) return 0;
    out->x = raster_x0;
    out->y = raster_y0;
    out->w = raster_x1 - raster_x0;
    out->h = raster_y1 - raster_y0;
    return out->w > 0.0f && out->h > 0.0f;
}

/* Domain ids are host-private atlas page indices. Solids are page-neutral:
 * they inherit an active page or look ahead to the next sprite page. */
static inline StasisMixedQuadPlan stasis_mixed_quad_plan_domains(
    const int32_t* domains, int32_t count, int32_t capacity, int32_t fallback_domain
) {
    StasisMixedQuadPlan plan = {0, 0};
    if (!domains || count <= 0 || capacity <= 0 || fallback_domain < 0) return plan;
    int32_t active = -1;
    int32_t used = 0;
    for (int32_t i = 0; i < count; i++) {
        int32_t domain = domains[i];
        if (domain == STASIS_MIXED_SOLID_DOMAIN) {
            domain = active;
            if (domain < 0) {
                for (int32_t next = i + 1; next < count && next - i <= capacity; next++) {
                    if (domains[next] >= 0) { domain = domains[next]; break; }
                }
            }
            if (domain < 0) domain = fallback_domain;
        }
        if (active >= 0 && domain != active) {
            if (used > 0) plan.submissions++;
            plan.domain_transitions++;
            used = 0;
        }
        active = domain;
        used++;
        if (used == capacity) {
            plan.submissions++;
            used = 0;
        }
    }
    if (used > 0) plan.submissions++;
    return plan;
}

static inline void stasis_mixed_quad_transform(
    float x, float y, float w, float h, float pivot_x, float pivot_y,
    float scale_x, float scale_y, float rotation_degrees, float out_xy[8]
) {
    const float radians = rotation_degrees * (3.14159265f / 180.0f);
    const float c = cosf(radians);
    const float s = sinf(radians);
    const float lx[4] = {0, w, w, 0};
    const float ly[4] = {0, 0, h, h};
    for (int i = 0; i < 4; i++) {
        const float dx = (lx[i] - pivot_x) * scale_x;
        const float dy = (ly[i] - pivot_y) * scale_y;
        out_xy[i * 2] = x + pivot_x + dx * c - dy * s;
        out_xy[i * 2 + 1] = y + pivot_y + dx * s + dy * c;
    }
}

/* SDL's software triangle rasterizer multiplies each triangle's fixed-point
 * area (FP_BITS=1, so 4x the parallelogram area in pixels) by a source texel
 * coordinate in 32-bit ints and silently drops a triangle that overflows. That
 * cut a whole triangle off large rotated sprites in `stasis record`. Return the
 * per-side split count that keeps every sub-triangle within half that range:
 * 1 leaves the quad whole. `edge_a_px`/`edge_b_px` are the physical lengths of
 * two adjacent quad edges and `max_texel` is the largest source texel
 * coordinate the quad samples. */
#define STASIS_SOFTWARE_QUAD_MAX_SPLITS 32
static inline int stasis_software_quad_splits(
    float edge_a_px, float edge_b_px, float max_texel
) {
    if (!isfinite(edge_a_px) || !isfinite(edge_b_px) || !isfinite(max_texel)) return 1;
    const double budget = 1073741823.0; /* INT_MAX / 2 */
    const double cost = 4.0 * fabs((double)edge_a_px) * fabs((double)edge_b_px) *
        (fabs((double)max_texel) + 1.0);
    if (cost <= budget) return 1;
    const int splits = (int)ceil(sqrt(cost / budget));
    return splits > STASIS_SOFTWARE_QUAD_MAX_SPLITS ? STASIS_SOFTWARE_QUAD_MAX_SPLITS : splits;
}

#endif
