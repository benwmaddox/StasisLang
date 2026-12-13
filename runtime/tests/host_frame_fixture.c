/* Deterministic external inputs for the verbatim desktop HostFrame writer.
 * No ABI output indices belong here: those come only from stasis_graphics.c.
 */
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define STASIS_EXPORT
#define STASIS_MAX_POINTERS 8
#define SDL_WINDOW_INPUT_FOCUS 1
typedef uint32_t Uint32;
typedef struct {
    int id, is_down, went_down, went_up;
    float x_px, y_px, x_n, y_n;
} StasisPointer;
static struct {
    StasisPointer pointers[STASIS_MAX_POINTERS];
    int pointer_count, dropped_pointers;
} g_input_frame;
static struct {
    int native_w, native_h, drawable_w, drawable_h;
    float content_scale, raster_scale, logical_w, logical_h;
    struct { float x, y, w, h; } safe_logical_viewport;
} g_display_metrics = {1280, 720, 1920, 1080, 1.5f, 2.0f, 320, 180, {10, 5, 300, 170}};
static bool g_window_resized = true, g_window_minimized = false;
static int g_available_width = 640, g_available_height = 360;
static int g_display_generation = 7, g_density_generation = 9;
static int g_keyboard_event_state[512];
static uint16_t g_host_keyboard_scancodes[512];
static int g_host_keyboard_scancode_count = -1;
static uint16_t g_host_pointer_fields[STASIS_MAX_POINTERS];
static bool g_host_has_pointer_fields = false;
static float g_prev_x_px[STASIS_MAX_POINTERS];
static float g_prev_y_px[STASIS_MAX_POINTERS];
static void* g_window = &g_window_resized;
static int stasis_should_quit(void) { return 1; }
static int stasis_get_time_ms(void) { return 101; }
static int stasis_get_time_us(void) { return 1001; }
static Uint32 SDL_GetWindowFlags(void* window) { (void)window; return SDL_WINDOW_INPUT_FOCUS; }
static int keyboard_reads = 0;
static bool held_keys[512];
static const bool* SDL_GetKeyboardState(int* count) {
    keyboard_reads++;
    *count = 512;
    return held_keys;
}

/* NATIVE_WRITER */

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    g_input_frame.pointer_count = atoi(argv[1]);
    g_input_frame.dropped_pointers = 2;
    for (int i = 0; i < 512; i++) g_keyboard_event_state[i] = (i * 3 + 1) % 11;
    for (int i = 0; i < STASIS_MAX_POINTERS; i++) {
        StasisPointer* p = &g_input_frame.pointers[i];
        p->id = 100 + i;
        p->is_down = i % 2;
        p->went_down = i == 0 || i == 7;
        p->went_up = i == 7;
        p->x_px = i * 10.0f + 0.25f;
        p->y_px = i * 10.0f + 0.5f;
        g_prev_x_px[i] = -0.5f;
        g_prev_y_px[i] = -0.5f;
        p->x_n = i / 8.0f;
        p->y_n = (8 - i) / 8.0f;
    }
    int32_t integers[768] = {0};
    float floats[64] = {0};
    stasis_host_get_frame(integers, floats);
    for (int i = 0; i < 768; i++) printf("%d\n", integers[i]);
    for (int i = 0; i < 64; i++) printf("%.9g\n", (double)floats[i]);

    int32_t selected[768] = {0};
    selected[32 + 41] = 99;
    selected[32 + 42] = 99;
    selected[547] = 99;
    selected[544 + 7 * 4 + 3] = 99;
    floats[0] = 99.0f;
    floats[1] = 99.0f;
    uint16_t pointer_fields[STASIS_MAX_POINTERS] = {1u << 5};
    pointer_fields[7] = 1u << 3;
    stasis_host_get_frame_for_input(selected, floats, NULL, 0, pointer_fields);
    if (keyboard_reads != 1 || selected[32 + 41] != 99 || selected[7] != integers[7]) return 3;
    if (selected[547] != 99 || selected[544 + 7 * 4 + 3] != 1 ||
        floats[0] != 99.0f || floats[1] != 0.5f) return 9;

    const uint16_t scancodes[] = {41, 511};
    held_keys[41] = true;
    g_keyboard_event_state[41] = -1;
    g_keyboard_event_state[511] = 0;
    held_keys[511] = true;
    stasis_host_get_frame_for_input(selected, floats, scancodes, 2, pointer_fields);
    if (keyboard_reads != 2 || selected[32 + 41] != 1 ||
        selected[32 + 511] != 0 || selected[32 + 42] != 99) return 4;

    held_keys[41] = false;
    stasis_host_get_frame_for_input(selected, floats, scancodes, 2, pointer_fields);
    if (selected[32 + 41] != 0) return 5;

    stasis_host_set_input_usage_v1(NULL, 0, pointer_fields);
    pointer_fields[7] = 0;
    selected[544 + 7 * 4 + 3] = 99;
    const int reads_before = keyboard_reads;
    stasis_host_get_frame(selected, floats);
    if (keyboard_reads != reads_before || selected[32 + 42] != 99) return 6;
    if (selected[544 + 7 * 4 + 3] != 1 || selected[547] != 99) return 10;

    uint16_t packaged_scancode = 42;
    stasis_host_set_input_usage_v1(&packaged_scancode, 1, NULL);
    packaged_scancode = 41;
    stasis_host_get_frame(selected, floats);
    if (selected[32 + 42] != integers[32 + 42]) return 7;

    stasis_host_set_input_usage_v1(NULL, -1, NULL);
    selected[32 + 43] = 99;
    stasis_host_get_frame(selected, floats);
    if (selected[32 + 43] != integers[32 + 43]) return 8;
    return 0;
}
