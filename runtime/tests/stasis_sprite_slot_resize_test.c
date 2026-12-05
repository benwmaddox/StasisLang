/* Atlas slots follow the raster: when the screen scale drops, a re-prepared
 * sprite must not keep its larger slot, and emptied shared pages must not pile
 * up. Recording presentation gives a fixed physical size, so changing the
 * logical size changes the preparation scale deterministically. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#include "stasis_render_contract.h"

void stasis_gfx_submit(int32_t* cmd_i32, const float* cmd_f32);
int stasis_init_window(int width, int height, const char* title);
void stasis_set_window_size(int width, int height);
void stasis_shutdown(void);
int stasis_gfx_set_sprite_atlas_page_size(int page_size);
int stasis_gfx_set_shrink_unused_sprites(int enabled);
int stasis_gfx_load_sprite(const char* path, int max_w, int max_h);
void stasis_gfx_release_sprite(int handle);
void stasis_gfx_draw_sprite(int handle, float x, float y, float w, float h, int rot_degrees, int a);
int stasis_test_get_sprite_state(int handle, int32_t* out_i32, int32_t capacity);

#define CHECK(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "check failed at %s:%d: %s\n", __FILE__, __LINE__, #condition); \
        exit(1); \
    } \
} while (0)

enum { RASTER_W = 7, RASTER_H = 8, MAX_W = 10, MAX_H = 11, PAGE = 12, ALLOC_W = 15, ALLOC_H = 16, PAGE_COUNT = 17 };

static void set_env(const char* name, const char* value) {
#if defined(_WIN32)
    _putenv_s(name, value);
#else
    setenv(name, value, 1);
#endif
}

static void state_of(int handle, int32_t state[18]) {
    CHECK(stasis_test_get_sprite_state(handle, state, 18) == 1);
}

/* Starts at preparation scale 2: a 300x200 logical canvas on 600x400 pixels. */
static void start_dense(int page_size) {
    CHECK(stasis_init_window(300, 200, "Atlas slot resize") == 1);
    CHECK(stasis_gfx_set_sprite_atlas_page_size(page_size) == 1);
    /* Recording starts the canvas at the physical size; halve it. */
    stasis_set_window_size(300, 200);
}

/* Moves to preparation scale 1 and draws, which re-prepares the sprite. */
static void redraw_at_scale_one(int handle, int size) {
    stasis_set_window_size(600, 400);
    stasis_gfx_draw_sprite(handle, 0.0f, 0.0f, (float)size, (float)size, 0, 255);
}

static void shrunk_raster_gets_a_fitting_slot(void) {
    int32_t before[18], after[18];
    start_dense(512);
    const int handle = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 100, 100);
    CHECK(handle > 0);
    state_of(handle, before);
    CHECK(before[RASTER_W] == 200 && before[ALLOC_W] == 202 && before[ALLOC_H] == 202);
    redraw_at_scale_one(handle, 100);
    state_of(handle, after);
    CHECK(after[RASTER_W] == 100 && after[RASTER_H] == 100);
    CHECK(after[ALLOC_W] == 102 && after[ALLOC_H] == 102);
    stasis_shutdown();
}

static void shrunk_dedicated_sprite_gives_its_page_back(void) {
    int32_t before[18], after[18];
    start_dense(512);
    const int handle = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 300, 300);
    CHECK(handle > 0);
    state_of(handle, before);
    /* 600px cannot share a 512px page. */
    CHECK(before[ALLOC_W] == 602);
    redraw_at_scale_one(handle, 300);
    state_of(handle, after);
    CHECK(after[RASTER_W] == 300 && after[ALLOC_W] == 302 && after[ALLOC_H] == 302);
    CHECK(after[PAGE] != before[PAGE] || after[PAGE_COUNT] <= before[PAGE_COUNT]);
    stasis_shutdown();
}

static void only_one_empty_shared_page_is_kept(void) {
    int32_t state[18];
    int handles[4];
    start_dense(512);
    /* 400px rasters: one per 512px page. Distinct sizes are distinct sprites. */
    for (int i = 0; i < 4; i++) {
        handles[i] = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 200, 200 - i);
        CHECK(handles[i] > 0);
    }
    state_of(handles[3], state);
    const int32_t full = state[PAGE_COUNT];
    CHECK(full >= 4);
    /* The first page to empty becomes the spare. The later two are destroyed,
     * and being at the tail they leave the page count. */
    stasis_gfx_release_sprite(handles[1]);
    stasis_gfx_release_sprite(handles[2]);
    stasis_gfx_release_sprite(handles[3]);
    state_of(handles[0], state);
    CHECK(state[PAGE_COUNT] <= full - 2);
    /* The spare is reused rather than a new page being made. */
    const int again = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 200, 195);
    CHECK(again > 0);
    state_of(again, state);
    CHECK(state[PAGE_COUNT] <= full - 2);
    stasis_shutdown();
}

/* Zoom: a raster grows in quarter-octave steps and comes back down once the
 * larger size has gone unused for a while. HOLD matches the runtime. */
enum { HOLD = 300, MARGIN = 20 };

/* One accepted frame drawing each handle at its logical width; count may be 0. */
static void frame(const int* handles, const float* sizes, int count) {
    int32_t* cmd_i32 = (int32_t*)calloc(STASIS_RENDER_I32_COUNT, sizeof(*cmd_i32));
    float* cmd_f32 = (float*)calloc(STASIS_RENDER_F32_COUNT, sizeof(*cmd_f32));
    CHECK(cmd_i32 && cmd_f32);
    cmd_i32[STASIS_RENDER_I_MAGIC] = STASIS_RENDER_MAGIC;
    cmd_i32[STASIS_RENDER_I_VERSION] = STASIS_RENDER_VERSION;
    cmd_i32[STASIS_RENDER_I_FLAGS] = STASIS_RENDER_FLAG_CLEAR | STASIS_RENDER_FLAG_PRESENT;
    cmd_i32[STASIS_RENDER_I_SPRITE_COUNT] = count;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_COUNT] = count > 0 ? 1 : 0;
    cmd_i32[STASIS_RENDER_I_ORDER_COUNT] = count > 0 ? 1 : 0;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_BASE] = 0;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_BASE + 1] = count;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_BASE + 2] = STASIS_RENDER_SPRITE_CLIP_ORDERED;
    cmd_i32[STASIS_RENDER_I_ORDER_BASE] = STASIS_RENDER_ORDER_SPRITE * STASIS_RENDER_ORDER_KIND_SCALE;
    for (int i = 0; i < count; i++) {
        int32_t* sprite_i = cmd_i32 + STASIS_RENDER_I_SPRITE_BASE + i * STASIS_RENDER_SPRITE_I32_STRIDE;
        float* sprite_f = cmd_f32 + STASIS_RENDER_F_SPRITE_BASE + i * STASIS_RENDER_SPRITE_F32_STRIDE;
        sprite_i[0] = handles[i];
        sprite_i[1] = (int32_t)UINT32_C(0xffffffff);
        sprite_f[2] = sizes[i];
        sprite_f[3] = sizes[i];
        /* The whole image, in its logical size. */
        int32_t state[18];
        state_of(handles[i], state);
        sprite_f[6] = (float)state[MAX_W];
        sprite_f[7] = (float)state[MAX_H];
        sprite_f[10] = 1.0f;
        sprite_f[11] = 1.0f;
    }
    stasis_gfx_submit(cmd_i32, cmd_f32);
    free(cmd_i32);
    free(cmd_f32);
}

static void frames(int handle, float size, int count) {
    for (int i = 0; i < count; i++) frame(&handle, &size, 1);
}

static int raster_of(int handle) {
    int32_t state[18];
    state_of(handle, state);
    CHECK(state[RASTER_W] == state[RASTER_H]);
    return state[RASTER_W];
}

static int start_zoom(void) {
    CHECK(stasis_gfx_set_shrink_unused_sprites(1) == 1);
    CHECK(stasis_init_window(600, 400, "Sprite zoom") == 1);
    CHECK(stasis_gfx_set_sprite_atlas_page_size(512) == 1);
    const int handle = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 100, 100);
    CHECK(handle > 0);
    CHECK(raster_of(handle) == 100);
    return handle;
}

static void growth_is_stepped(void) {
    const int handle = start_zoom();
    frames(handle, 215.0f, 1);
    /* 2^(5/4) = 2.378 covers 2.15. */
    CHECK(raster_of(handle) == 238);
    frames(handle, 222.0f, 1);
    frames(handle, 237.0f, 1);
    frames(handle, 205.0f, 1);
    CHECK(raster_of(handle) == 238);
    stasis_shutdown();
}

/* Without asking for it, a grown raster stays, so a loading warm-up holds.
 * Runs before anything turns shrinking on. */
static void growth_is_kept_by_default(void) {
    CHECK(stasis_init_window(600, 400, "Sprite zoom default") == 1);
    CHECK(stasis_gfx_set_sprite_atlas_page_size(512) == 1);
    const int handle = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 100, 100);
    CHECK(handle > 0);
    frames(handle, 220.0f, 1);
    frames(handle, 100.0f, 2 * HOLD);
    CHECK(raster_of(handle) == 238);
    for (int i = 0; i < 2 * HOLD; i++) frame(NULL, NULL, 0);
    CHECK(raster_of(handle) == 238);
    stasis_shutdown();
}

/* Turning it off again stops further shrinking. */
static void shrinking_can_be_turned_off(void) {
    const int handle = start_zoom();
    CHECK(stasis_gfx_set_shrink_unused_sprites(0) == 1);
    frames(handle, 220.0f, 1);
    frames(handle, 100.0f, 2 * HOLD);
    CHECK(raster_of(handle) == 238);
    CHECK(stasis_gfx_set_shrink_unused_sprites(1) == 1);
    frames(handle, 100.0f, 1);
    CHECK(raster_of(handle) == 100);
    stasis_shutdown();
}

static void unused_growth_is_given_back(void) {
    int32_t state[18];
    const int handle = start_zoom();
    frames(handle, 220.0f, 1);
    frames(handle, 100.0f, HOLD - MARGIN);
    CHECK(raster_of(handle) == 238);
    frames(handle, 100.0f, 2 * MARGIN);
    state_of(handle, state);
    CHECK(state[RASTER_W] == 100);
    CHECK(state[ALLOC_W] == 102 && state[ALLOC_H] == 102);
    stasis_shutdown();
}

static void recurring_use_keeps_the_large_raster(void) {
    const int handle = start_zoom();
    for (int i = 0; i < 4; i++) {
        frames(handle, 220.0f, 1);
        frames(handle, 100.0f, HOLD - MARGIN);
        CHECK(raster_of(handle) == 238);
    }
    stasis_shutdown();
}

static void shrinking_stops_at_what_is_still_drawn(void) {
    const int handle = start_zoom();
    frames(handle, 220.0f, 1);
    frames(handle, 150.0f, HOLD + MARGIN);
    /* 2^(3/4) = 1.682 covers 1.5. */
    CHECK(raster_of(handle) == 169);
    frames(handle, 150.0f, 2 * HOLD);
    CHECK(raster_of(handle) == 169);
    stasis_shutdown();
}

static void zooming_out_rebuilds_once(void) {
    const int handle = start_zoom();
    for (float size = 220.0f; size > 100.0f; size -= 4.0f) frames(handle, size, 1);
    for (int i = 0; i < HOLD + MARGIN; i++) {
        frames(handle, 100.0f, 1);
        const int raster = raster_of(handle);
        CHECK(raster == 238 || raster == 100);
    }
    CHECK(raster_of(handle) == 100);
    stasis_shutdown();
}

static void undrawn_sprites_shrink_one_per_frame(void) {
    int handles[2];
    float sizes[2] = {220.0f, 220.0f};
    handles[0] = start_zoom();
    handles[1] = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 100, 99);
    CHECK(handles[1] > 0);
    frame(handles, sizes, 2);
    int32_t state[18];
    int shrunk_before = 0;
    for (int i = 0; i < HOLD + MARGIN; i++) {
        frame(NULL, NULL, 0);
        int shrunk = 0;
        for (int h = 0; h < 2; h++) {
            state_of(handles[h], state);
            if (state[RASTER_W] == 100) shrunk++;
        }
        CHECK(shrunk - shrunk_before <= 1);
        shrunk_before = shrunk;
    }
    CHECK(shrunk_before == 2);
    stasis_shutdown();
}

static void direct_draws_count_as_use(void) {
    const int handle = start_zoom();
    for (int i = 0; i < 2 * HOLD; i++) {
        stasis_gfx_draw_sprite(handle, 0.0f, 0.0f, 220.0f, 220.0f, 0, 255);
        frame(NULL, NULL, 0);
    }
    CHECK(raster_of(handle) == 238);
    stasis_shutdown();
}

int main(void) {
    set_env("STASIS_ENABLE_TEST_INPUT", "1");
    set_env("STASIS_RECORDING_PRESENTATION", "1");
    set_env("STASIS_RECORDING_WIDTH", "600");
    set_env("STASIS_RECORDING_HEIGHT", "400");
    set_env("STASIS_RECORDING_FPS", "60");
    shrunk_raster_gets_a_fitting_slot();
    shrunk_dedicated_sprite_gives_its_page_back();
    only_one_empty_shared_page_is_kept();
    growth_is_kept_by_default();
    growth_is_stepped();
    shrinking_can_be_turned_off();
    unused_growth_is_given_back();
    recurring_use_keeps_the_large_raster();
    shrinking_stops_at_what_is_still_drawn();
    zooming_out_rebuilds_once();
    undrawn_sprites_shrink_one_per_frame();
    direct_draws_count_as_use();
    puts("sprite atlas slot-resize contracts passed");
    return 0;
}
