/* Atlas slots follow the raster: when the screen scale drops, a re-prepared
 * sprite must not keep its larger slot, and emptied shared pages must not pile
 * up. Recording presentation gives a fixed physical size, so changing the
 * logical size changes the preparation scale deterministically. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

int stasis_init_window(int width, int height, const char* title);
void stasis_set_window_size(int width, int height);
void stasis_shutdown(void);
int stasis_gfx_set_sprite_atlas_page_size(int page_size);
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

enum { RASTER_W = 7, RASTER_H = 8, PAGE = 12, ALLOC_W = 15, ALLOC_H = 16, PAGE_COUNT = 17 };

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

int main(void) {
    set_env("STASIS_ENABLE_TEST_INPUT", "1");
    set_env("STASIS_RECORDING_PRESENTATION", "1");
    set_env("STASIS_RECORDING_WIDTH", "600");
    set_env("STASIS_RECORDING_HEIGHT", "400");
    set_env("STASIS_RECORDING_FPS", "60");
    shrunk_raster_gets_a_fitting_slot();
    shrunk_dedicated_sprite_gives_its_page_back();
    only_one_empty_shared_page_is_kept();
    puts("sprite atlas slot-resize contracts passed");
    return 0;
}
