/* Growing a sprite's raster in the background: the draw that asks for the
 * larger size keeps the old raster, a worker makes the new pixels, and the
 * drawing thread uploads them in bands over later frames. Recording presentation
 * gives a fixed physical size; it also finishes growth inside the requesting
 * frame, which these tests turn off. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#include "stasis_render_contract.h"

void stasis_gfx_submit(int32_t* cmd_i32, const float* cmd_f32);
int stasis_init_window(int width, int height, const char* title);
void stasis_set_window_size(int width, int height);
void stasis_shutdown(void);
int stasis_gfx_set_sprite_atlas_page_size(int page_size);
int stasis_gfx_load_sprite(const char* path, int max_w, int max_h);
void stasis_gfx_release_sprite(int handle);
int stasis_test_get_sprite_state(int handle, int32_t* out_i32, int32_t capacity);
int stasis_gfx_set_async_sprite_growth(int enabled);
void stasis_gfx_test_set_growth_drain(int enabled);
void stasis_gfx_test_set_growth_band_pixels(int pixels);
int stasis_test_get_growth_state(int handle, int32_t* out_i32, int32_t capacity);
void stasis_gfx_test_reset_renderer_resources(void);
void SDL_Delay(uint32_t ms);
int stasis_asset_request_sprite(const char* path, int max_w, int max_h);
int stasis_asset_task_poll(int task);
int stasis_asset_task_take_handle(int task);
int stasis_test_count_decoded_asset_tasks(void);
int stasis_host_read_loading_progress(int* started, int* outstanding);

#define CHECK(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "check failed at %s:%d: %s\n", __FILE__, __LINE__, #condition); \
        exit(1); \
    } \
} while (0)

enum { RASTER_W = 7, RASTER_H = 8, MAX_W = 10, MAX_H = 11, PAGE_COUNT = 17 };
/* stasis_test_get_growth_state fields. */
enum { WANTED_MILLI = 0, IN_FLIGHT = 1, UPLOADING = 2, ROWS_DONE = 3, ROWS_TOTAL = 4 };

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

static void growth_of(int handle, int32_t state[8]) {
    CHECK(stasis_test_get_growth_state(handle, state, 8) == 1);
}

static int raster_of(int handle) {
    int32_t state[18];
    state_of(handle, state);
    CHECK(state[RASTER_W] == state[RASTER_H]);
    return state[RASTER_W];
}

/* One accepted frame drawing the sprite at `size` logical units (square). */
static void frame_at(int handle, float size) {
    int32_t* cmd_i32 = (int32_t*)calloc(STASIS_RENDER_I32_COUNT, sizeof(*cmd_i32));
    float* cmd_f32 = (float*)calloc(STASIS_RENDER_F32_COUNT, sizeof(*cmd_f32));
    CHECK(cmd_i32 && cmd_f32);
    cmd_i32[STASIS_RENDER_I_MAGIC] = STASIS_RENDER_MAGIC;
    cmd_i32[STASIS_RENDER_I_VERSION] = STASIS_RENDER_VERSION;
    cmd_i32[STASIS_RENDER_I_FLAGS] = STASIS_RENDER_FLAG_CLEAR | STASIS_RENDER_FLAG_PRESENT;
    cmd_i32[STASIS_RENDER_I_SPRITE_COUNT] = 1;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_COUNT] = 1;
    cmd_i32[STASIS_RENDER_I_ORDER_COUNT] = 1;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_BASE + 1] = 1;
    cmd_i32[STASIS_RENDER_I_SPRITE_RUN_BASE + 2] = STASIS_RENDER_SPRITE_CLIP_ORDERED;
    cmd_i32[STASIS_RENDER_I_ORDER_BASE] = STASIS_RENDER_ORDER_SPRITE * STASIS_RENDER_ORDER_KIND_SCALE;
    int32_t shape[18];
    state_of(handle, shape);
    cmd_i32[STASIS_RENDER_I_SPRITE_BASE] = handle;
    cmd_i32[STASIS_RENDER_I_SPRITE_BASE + 1] = (int32_t)UINT32_C(0xffffffff);
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 2] = size;
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 3] = size;
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 6] = (float)shape[MAX_W];
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 7] = (float)shape[MAX_H];
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 10] = 1.0f;
    cmd_f32[STASIS_RENDER_F_SPRITE_BASE + 11] = 1.0f;
    stasis_gfx_submit(cmd_i32, cmd_f32);
    free(cmd_i32);
    free(cmd_f32);
}

/* Draws frames at `size` until the raster reaches `want`; returns the frames it took, or -1. */
static int frames_until_raster(int handle, float size, int want, int limit) {
    for (int i = 1; i <= limit; i++) {
        frame_at(handle, size);
        if (raster_of(handle) == want) return i;
        SDL_Delay(2);
    }
    return -1;
}

static int start(int async, int drain, int band_pixels, int logical) {
    CHECK(stasis_init_window(600, 400, "Async growth") == 1);
    CHECK(stasis_gfx_set_sprite_atlas_page_size(512) == 1);
    CHECK(stasis_gfx_set_async_sprite_growth(async) == 1);
    stasis_gfx_test_set_growth_drain(drain);
    stasis_gfx_test_set_growth_band_pixels(band_pixels);
    const int handle = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, logical, logical);
    CHECK(handle > 0);
    CHECK(raster_of(handle) == logical);
    return handle;
}

static void the_requesting_frame_keeps_the_old_raster(void) {
    const int handle = start(1, 0, 0, 100);
    frame_at(handle, 215.0f);
    CHECK(raster_of(handle) == 100);
    int32_t growth[8];
    growth_of(handle, growth);
    CHECK(growth[WANTED_MILLI] > 2000 && growth[WANTED_MILLI] < 2500);
    stasis_shutdown();
}

static void the_larger_raster_arrives_without_another_request(void) {
    const int handle = start(1, 0, 0, 100);
    /* 2^(5/4) = 2.378 covers 2.15. */
    const int took = frames_until_raster(handle, 215.0f, 238, 3000);
    CHECK(took > 1);
    int32_t state[18];
    state_of(handle, state);
    CHECK(state[15] == 240 && state[16] == 240);
    stasis_shutdown();
}

static void a_big_upload_goes_in_bands_and_the_old_raster_draws_meanwhile(void) {
    /* 300 logical grows to 714 px: a page of its own, uploaded 4000 pixels at a time. */
    const int handle = start(1, 0, 4000, 300);
    int saw_partial = 0;
    int took = 0;
    for (int i = 1; i <= 4000 && took == 0; i++) {
        frame_at(handle, 645.0f);
        int32_t growth[8];
        growth_of(handle, growth);
        if (growth[UPLOADING] == 1 && growth[ROWS_DONE] > 0 && growth[ROWS_DONE] < growth[ROWS_TOTAL]) {
            saw_partial = 1;
            CHECK(raster_of(handle) == 300);
        }
        if (raster_of(handle) == 714) took = i;
        SDL_Delay(1);
    }
    CHECK(took > 0 && saw_partial);
    stasis_shutdown();
}

static void releasing_in_the_middle_of_an_upload_frees_the_reserved_page(void) {
    const int handle = start(1, 0, 4000, 300);
    int32_t before[18];
    state_of(handle, before);
    int uploading = 0;
    for (int i = 1; i <= 4000 && !uploading; i++) {
        frame_at(handle, 645.0f);
        int32_t growth[8];
        growth_of(handle, growth);
        uploading = growth[UPLOADING] == 1 && growth[ROWS_DONE] > 0;
        SDL_Delay(1);
    }
    CHECK(uploading);
    int32_t during[18];
    state_of(handle, during);
    CHECK(during[PAGE_COUNT] > before[PAGE_COUNT]);
    const int other = stasis_gfx_load_sprite(STASIS_TEST_SPRITE_PATH, 50, 50);
    CHECK(other > 0);
    stasis_gfx_release_sprite(handle);
    frame_at(other, 50.0f);
    int32_t after[18];
    state_of(other, after);
    CHECK(after[PAGE_COUNT] < during[PAGE_COUNT]);
    stasis_shutdown();
}

static void a_renderer_reset_in_the_middle_of_a_job_leaves_a_working_sprite(void) {
    const int handle = start(1, 0, 4000, 300);
    int uploading = 0;
    for (int i = 1; i <= 4000 && !uploading; i++) {
        frame_at(handle, 645.0f);
        int32_t growth[8];
        growth_of(handle, growth);
        uploading = growth[UPLOADING] == 1 && growth[ROWS_DONE] > 0;
        SDL_Delay(1);
    }
    CHECK(uploading);
    stasis_gfx_test_reset_renderer_resources();
    for (int i = 0; i < 20; i++) frame_at(handle, 300.0f);
    CHECK(raster_of(handle) == 300);
    /* And it can still grow afterwards. */
    CHECK(frames_until_raster(handle, 645.0f, 714, 4000) > 0);
    stasis_shutdown();
}

static void a_density_change_discards_the_job_and_grows_for_the_new_scale(void) {
    const int handle = start(1, 0, 0, 100);
    frame_at(handle, 215.0f);
    stasis_set_window_size(300, 200);
    /* The canvas is half the physical size now: scale 2, so 238 * 2 = 476. */
    CHECK(frames_until_raster(handle, 215.0f, 476, 4000) > 0);
    stasis_shutdown();
}

/* A growth job is the runtime's own: it is not a guest load, so it must not show
 * as loading, count among decoded guest assets, or hold up a guest load. */
static void a_growth_job_is_not_a_guest_load(void) {
    const int handle = start(1, 0, 0, 100);
    int started_before = 0;
    int outstanding = 0;
    CHECK(stasis_host_read_loading_progress(&started_before, &outstanding) == 1);
    frame_at(handle, 215.0f);
    int32_t growth[8];
    growth_of(handle, growth);
    CHECK(growth[IN_FLIGHT] == 1);
    /* Give the worker time to finish decoding without any frame taking the result. */
    SDL_Delay(300);
    CHECK(stasis_test_count_decoded_asset_tasks() == 0);
    (void)stasis_asset_task_poll(0);
    int started = 0;
    CHECK(stasis_host_read_loading_progress(&started, &outstanding) == 1);
    CHECK(started == started_before && outstanding == 0);
    /* A guest load made now settles while the job waits for its frame. */
    const int task = stasis_asset_request_sprite(STASIS_TEST_SPRITE_PATH, 50, 50);
    CHECK(task > 0);
    int state = 0;
    for (int i = 0; i < 2000 && state != 3; i++) {
        state = stasis_asset_task_poll(task);
        CHECK(state == 1 || state == 2 || state == 3);
        SDL_Delay(1);
    }
    CHECK(state == 3);
    const int loaded = stasis_asset_task_take_handle(task);
    CHECK(loaded > 0);
    growth_of(handle, growth);
    CHECK(growth[IN_FLIGHT] == 1);
    CHECK(frames_until_raster(handle, 215.0f, 238, 3000) > 0);
    stasis_gfx_release_sprite(loaded);
    stasis_shutdown();
}

static void recording_finishes_growth_inside_the_requesting_frame(void) {
    const int handle = start(1, 1, 0, 100);
    frame_at(handle, 215.0f);
    CHECK(raster_of(handle) == 238);
    stasis_shutdown();
}

static void without_the_setting_growth_is_immediate_as_before(void) {
    const int handle = start(0, 1, 0, 100);
    frame_at(handle, 215.0f);
    CHECK(raster_of(handle) == 238);
    int32_t growth[8];
    growth_of(handle, growth);
    CHECK(growth[IN_FLIGHT] == 0 && growth[UPLOADING] == 0);
    stasis_shutdown();
}

int main(void) {
    set_env("STASIS_ENABLE_TEST_INPUT", "1");
    set_env("STASIS_RECORDING_PRESENTATION", "1");
    set_env("STASIS_RECORDING_WIDTH", "600");
    set_env("STASIS_RECORDING_HEIGHT", "400");
    set_env("STASIS_RECORDING_FPS", "60");
    without_the_setting_growth_is_immediate_as_before();
    the_requesting_frame_keeps_the_old_raster();
    the_larger_raster_arrives_without_another_request();
    a_big_upload_goes_in_bands_and_the_old_raster_draws_meanwhile();
    releasing_in_the_middle_of_an_upload_frees_the_reserved_page();
    a_renderer_reset_in_the_middle_of_a_job_leaves_a_working_sprite();
    a_density_change_discards_the_job_and_grows_for_the_new_scale();
    a_growth_job_is_not_a_guest_load();
    recording_finishes_growth_inside_the_requesting_frame();
    puts("sprite async growth contracts passed");
    return 0;
}
