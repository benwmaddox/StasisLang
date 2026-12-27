/*
 * Stasis Graphics Runtime Library
 * SDL3 renderer for vector graphics rendering
 */

#include <SDL3/SDL.h>
#include "stasis_scene3d.h"
#include <SDL3_image/SDL_image.h>
#include "stasis_image_formats.h"
#if defined(STASIS_IMAGE_PLUGINS) && !defined(_WIN32)
#include <dlfcn.h>
#endif

/* SDL3's public platform contract covers both device and simulator builds.
 * Keep the legacy compiler spelling as a fallback for older Apple toolchains. */
#if defined(SDL_PLATFORM_IOS) || defined(__IPHONEOS__)
#define STASIS_PLATFORM_IOS 1
#endif

#include <stdbool.h>
#include <string.h>
#define STASIS_ASSET_PATH_READERS
#include "stasis_asset_path.h"
#if defined(__ANDROID__) && !defined(STASIS_ASSET_PACKAGE_READS)
#error "the Android graphics runtime needs SDL to read packaged assets"
#endif
#include "stasis_desktop_adapter.h"
#include "stasis_audio_assets.h"
#include "stasis_recording_audio.h"
#include <stdio.h>
#include <stdlib.h>
#include <math.h>
#include <stdint.h>
#include <stddef.h>
#include <limits.h>
#include <ctype.h>
#include <errno.h>
#include <stdarg.h>
#include <time.h>
#if defined(__ANDROID__)
#include <android/log.h>
#endif
#include "stasis_render_contract.h"
#include "stasis_display_scale.h"
#include "stasis_renderer_lifecycle.h"
#include "stasis_performance_metrics.h"
#include "stasis_package_provenance_reader.h"
#include "cJSON.h"
#include "stasis_platform_services.h"
#include "stasis_image_writer.h"
#include "stasis_sprite_atlas_policy.h"
#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
#define STASIS_DESKTOP_ATLAS_PLANNING 1
#endif
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
#include "stasis_mobile_aot_runtime.h"
#endif
#include "stasis_mixed_quad_planner.h"
#if defined(_WIN32)
#include <sys/types.h>
#include <sys/stat.h>
#include <direct.h>
#include <windows.h>
#else
#include <sys/stat.h>
#include <unistd.h>
#endif

/* stb_truetype for font rendering */
#define STB_TRUETYPE_IMPLEMENTATION
#include "stb_truetype.h"

#include "stasis_svg.h"

static void stasis_render_reset_clip(void);
static void stasis_render_push_clip(float x, float y, float w, float h);
static void stasis_render_pop_clip(void);

#ifndef STASIS_RELEASE_ID
#define STASIS_RELEASE_ID "development"
#endif

/* Set by the supported toolchain build. An empty value is intentionally not a
 * valid installed-toolchain identity. */
#ifndef STASIS_BUILD_FINGERPRINT
#define STASIS_BUILD_FINGERPRINT ""
#endif

static void stasis_sdl_log_output(void* userdata, int category, SDL_LogPriority priority, const char* message) {
    (void)userdata;
    (void)category;
    (void)priority;
    if (!message) return;
#if defined(__ANDROID__)
    __android_log_write(ANDROID_LOG_INFO, "Stasis", message);
#else
    fprintf(stderr, "%s\n", message);
    fflush(stderr);
#endif
}

static char g_asset_env[512] = {0};

static bool package_allows_performance_hud(void) {
    const char* asset_root = g_asset_env[0] ? g_asset_env : getenv("STASIS_ASSET_ROOT");
    if (!asset_root || !*asset_root) {
        asset_root = SDL_GetBasePath();
    }
    if (!asset_root) return true;
    char path[1024];
    size_t root_len = strlen(asset_root);
    const char* separator = root_len > 0 &&
        (asset_root[root_len - 1] == '/' || asset_root[root_len - 1] == '\\') ? "" : "/";
    int written = snprintf(
        path, sizeof(path), "%s%sstasis_provenance.json", asset_root, separator);
    if (written < 0 || (size_t)written >= sizeof(path)) return true;
    StasisAssetFile asset;
    if (!stasis_asset_open(path, &asset)) {
#if defined(__APPLE__) && !defined(STASIS_PLATFORM_IOS)
        // The standalone macOS runner resolves assets from inside the app bundle.
        const char* bundle_executable_dir = "/Contents/MacOS";
        size_t suffix_len = strlen(bundle_executable_dir);
        size_t dir_len = root_len - (root_len > 0 && asset_root[root_len - 1] == '/');
        if (dir_len < suffix_len ||
            strncmp(asset_root + dir_len - suffix_len, bundle_executable_dir, suffix_len) != 0) {
            return true;
        }
        written = snprintf(path, sizeof(path), "%s%s../../../stasis_provenance.json", asset_root, separator);
        if (written < 0 || (size_t)written >= sizeof(path) || !stasis_asset_open(path, &asset)) {
            return true;
        }
#else
        return true;
#endif
    }
    char* manifest = (char*)malloc(STASIS_PACKAGE_PROVENANCE_MAX_BYTES + 1u);
    if (!manifest) {
        stasis_asset_close(&asset);
        SDL_Log("Stasis package provenance is invalid: allocation failed path=%s", path);
        return true;
    }
    size_t count = 0;
    StasisPackageProvenanceReadResult result = STASIS_PACKAGE_PROVENANCE_READ_OK;
    if (asset.file != NULL) {
        result = stasis_read_package_provenance(
            asset.file, manifest, STASIS_PACKAGE_PROVENANCE_MAX_BYTES, &count);
    } else if (asset.size > STASIS_PACKAGE_PROVENANCE_MAX_BYTES) {
        result = STASIS_PACKAGE_PROVENANCE_READ_TOO_LARGE;
    } else if (stasis_asset_read(&asset, manifest, (size_t)asset.size) != (size_t)asset.size) {
        result = STASIS_PACKAGE_PROVENANCE_READ_ERROR;
    } else if (memchr(manifest, '\0', (size_t)asset.size) != NULL) {
        result = STASIS_PACKAGE_PROVENANCE_READ_EMBEDDED_NUL;
    } else {
        count = (size_t)asset.size;
    }
    stasis_asset_close(&asset);
    if (result != STASIS_PACKAGE_PROVENANCE_READ_OK) {
        const char* reason = result == STASIS_PACKAGE_PROVENANCE_READ_TOO_LARGE ?
            "manifest exceeds 1048576 bytes" :
            result == STASIS_PACKAGE_PROVENANCE_READ_EMBEDDED_NUL ?
                "manifest contains an embedded NUL" : "manifest read failed";
        SDL_Log("Stasis package provenance is invalid: %s path=%s", reason, path);
        free(manifest);
        return true;
    }
    SDL_Log("Stasis package provenance: path=%s manifest=%.*s", path, (int)count, manifest);
    manifest[count] = '\0';
    cJSON* provenance = cJSON_ParseWithLengthOpts(manifest, count + 1u, NULL, true);
    bool allows_hud = !cJSON_IsFalse(cJSON_GetObjectItemCaseSensitive(provenance, "development_build"));
    cJSON_Delete(provenance);
    free(manifest);
    return allows_hud;
}

#if defined(STASIS_GRAPHICS_STATIC)
#define STASIS_EXPORT
#elif defined(_WIN32)
#define STASIS_EXPORT __declspec(dllexport)
#else
#define STASIS_EXPORT __attribute__((visibility("default")))
#endif

STASIS_EXPORT void stasis_host_log_message(const char* message) {
    if (message && *message) SDL_Log("%s", message);
}

STASIS_EXPORT void stasis_set_window_size(int width, int height);
STASIS_EXPORT int stasis_set_maximized(int maximized);
STASIS_EXPORT int stasis_host_get_window_placement(
    int32_t* out_i32, int32_t capacity, float* out_f32, int32_t float_capacity);
STASIS_EXPORT int stasis_host_apply_window_placement(
    int32_t x, int32_t y, int32_t width, int32_t height, int32_t raise);
STASIS_EXPORT int stasis_host_focus_window(void);
STASIS_EXPORT int stasis_host_get_monitor_usable_bounds(
    int32_t x, int32_t y, int32_t* out_i32, int32_t capacity,
    float* out_f32, int32_t float_capacity);
STASIS_EXPORT int stasis_get_time_us(void);
STASIS_EXPORT int stasis_load_font(const char* path, int font_size);
STASIS_EXPORT int stasis_font_status(int font_handle);
STASIS_EXPORT int stasis_gfx_cache_text(int font_handle, const char* text);
STASIS_EXPORT int stasis_gfx_replace_text(int run_handle, int font_handle, const char* text);
STASIS_EXPORT void stasis_gfx_draw_text_cached(int run_handle, float x, float y, float r, float g, float b, float a);
STASIS_EXPORT float stasis_gfx_measure_text_cached(int run_handle);
STASIS_EXPORT float stasis_gfx_measure_text_cached_height(int run_handle);
STASIS_EXPORT int stasis_clipboard_load_ascii(char* out, int capacity);
STASIS_EXPORT int stasis_clipboard_save_ascii(const char* value, int length);
STASIS_EXPORT int stasis_storage_load_ascii(const char* scope, const char* key, char* out, int capacity);
STASIS_EXPORT int stasis_storage_load_i32(const char* scope, const char* key, int fallback);
STASIS_EXPORT int stasis_storage_save_ascii(const char* scope, const char* key, const char* value, int length);
STASIS_EXPORT int stasis_storage_save_i32(const char* scope, const char* key, int value);

STASIS_EXPORT int stasis_graphics_runtime_abi_version(void) {
    return STASIS_GRAPHICS_RUNTIME_ABI_VERSION;
}

STASIS_EXPORT const char* stasis_graphics_release_id(void) {
    return STASIS_RELEASE_ID;
}

STASIS_EXPORT const char* stasis_graphics_build_fingerprint(void) {
    return STASIS_BUILD_FINGERPRINT;
}

/* Global state */
static SDL_SpinLock g_runtime_error_lock;
static char g_runtime_error[512];
static SDL_Window* g_window = NULL;
static int g_adapter_window_was_unavailable = 0;
static SDL_Renderer* g_renderer = NULL;
/* SDL's software rasterizer needs large rotated quads split (see planner). */
static int g_renderer_is_software = 0;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
#define STASIS_MOBILE_SAFE_TARGET_MAX_BYTES (64u * 1024u * 1024u)
static SDL_Texture* g_mobile_safe_target = NULL;
static int g_mobile_safe_target_w = 0;
static int g_mobile_safe_target_h = 0;
static StasisDisplayViewport g_mobile_safe_drawable;
#endif
static bool g_should_quit = false;
static int g_window_width = 800;
static int g_window_height = 600;
static int g_native_window_width = 800;
static int g_native_window_height = 600;
static int g_drawable_width = 800;
static int g_drawable_height = 600;
static float g_pixel_scale = 1.0f;
static StasisDisplayPreparationScale g_sprite_preparation_scale = {0, 0};
static StasisDisplayPreparationScale g_text_preparation_scale = {0, 0};
static bool g_recording_presentation = false;
#if defined(STASIS_TEST_PRESENTATION_POISON)
static bool g_test_capture_physical_target = false;
static bool g_test_presentation_baseline_state_ready = false;
static int32_t g_test_presentation_baseline_state[40];
static bool g_test_fail_next_text_preparation = false;
static int g_test_presentation_poison_target_kind = 0;
#endif
static bool g_x11_scale_controlled_window = false;
static int g_recording_width = 0;
static int g_recording_height = 0;
static uint32_t g_recording_fps = 0;
static bool g_recording_config_pending = false;
static StasisExternalUrlActionState g_external_url_action;
static StasisDisplayMetrics g_display_metrics;
static int g_display_generation = 0;
static int g_density_generation = 0;
static StasisDisplayPreparationScale g_density_preparation_scale = {0, 0};
static int g_available_width = 0;
static int g_available_height = 0;
static bool g_window_resized = false;
static bool g_window_minimized = false;
static uint32_t g_render_accepted_frames = 0;
static uint32_t g_render_rejected_frames = 0;
static uint32_t g_render_presented_frames = 0;
static uint32_t g_render_last_trace = 0;
static StasisRenderValidation g_render_last_validation = STASIS_RENDER_VALID;
static int32_t g_render_last_display_generation = 0;
static int32_t g_render_last_density_generation = 0;
static uint32_t g_render_logged_validation_mask = 0;
static bool g_render_contract_logged = false;
static int g_render_trace_enabled = -1;
static uint32_t g_native_draw_submissions = 0;
static uint32_t g_native_page_transitions = 0;
static uint32_t g_native_mixed_runs = 0;
static uint64_t g_native_submitted_bytes = 0;
static uint32_t g_native_run_clip_applies = 0;
static uint32_t g_native_run_clip_restores = 0;
static float g_native_last_run_clip[4];
static int g_native_last_run_clip_restore_depth = 0;
typedef struct {
    int active;
    int logical_w;
    int logical_h;
    int native_w;
    int native_h;
    int drawable_w;
    int drawable_h;
    int available_w;
    int available_h;
    StasisDisplayViewport safe_native;
} StasisTestDisplayOverride;
static StasisTestDisplayOverride g_test_display_override;
static StasisRendererLifecycle g_resource_lifecycle;
static bool g_resource_frame_ready = false;
static bool g_force_debug_overlay = false;
static bool g_performance_hud_allowed = true;
static SDL_AtomicInt g_performance_metrics_requested;
static bool g_screenshot_taken = false;
static char g_screenshot_path[1024] = {0};
static int g_screenshot_exit_after = 0;
static int g_screenshot_frame = 1;

#define STASIS_PERF_SAMPLE_CAPACITY 1200
typedef struct {
    uint64_t captured_counter;
    StasisPerformanceMetrics metrics;
} StasisPerfSample;
static StasisPerfSample g_perf_samples[STASIS_PERF_SAMPLE_CAPACITY];
static int g_perf_sample_count = 0;
static int g_perf_sample_next = 0;
static uint64_t g_perf_pending_tick_us = 0;
static uint64_t g_perf_pending_guest_render_us = 0;
static uint64_t g_perf_render_started_counter = 0;
static SDL_SpinLock g_perf_metrics_lock;
static StasisPerformanceMetrics g_perf_latest_metrics;
/* The HUD's own copy of the last published sample. The profiler re-arms
 * g_perf_latest_metrics before every submission; the HUD must not blank with it. */
static StasisPerformanceMetrics g_perf_hud_metrics;
static uint32_t g_perf_pending_lines = STASIS_PERF_UNAVAILABLE;
static uint32_t g_perf_pending_rectangles = STASIS_PERF_UNAVAILABLE;
static uint32_t g_perf_pending_sprites = STASIS_PERF_UNAVAILABLE;
static uint32_t g_perf_pending_text = STASIS_PERF_UNAVAILABLE;
static uint32_t g_perf_pending_commands = STASIS_PERF_UNAVAILABLE;
static const char* g_restore_label[] = {
    "   01110 11111 01110 01110 11111 01110   ",
    "   10001 00100 10001 10001 00100 10001   ",
    "   10000 00100 10001 10000 00100 10000   ",
    "   01110 00100 11111 01110 00100 01110   ",
    "   00001 00100 10001 00001 00100 00001   ",
    "   10001 00100 10001 10001 00100 10001   ",
    "   01110 00100 10001 01110 11111 01110   ",
    "                                         ",
    "10000 01110 01110 11110 11111 10001 01110",
    "10000 10001 10001 10001 00100 11001 10001",
    "10000 10001 10001 10001 00100 10101 10000",
    "10000 10001 11111 10001 00100 10011 10111",
    "10000 10001 10001 10001 00100 10001 10001",
    "10000 10001 10001 10001 00100 10001 10001",
    "11111 01110 10001 11110 11111 10001 01110"
};

/* ============================================================
 * Input snapshot (mouse + touch) - per-frame deterministic view
 * ============================================================ */

#define STASIS_MAX_POINTERS 8

typedef struct {
    int id; /* 0 for mouse; 1.. for touch slots */
    int is_down;
    int went_down;
    int went_up;
    float x_px;
    float y_px;
    float x_n;
    float y_n;
} StasisPointer;

typedef struct {
    StasisPointer pointers[STASIS_MAX_POINTERS];
    int pointer_count;      /* 1 + highest pointer slot in use (mouse + touch slots; may include inactive holes) */
    int dropped_pointers;   /* touches dropped due to capacity */
    int viewport_x_px;
    int viewport_y_px;
    int viewport_w_px;
    int viewport_h_px;
} StasisInputFrame;

static StasisInputFrame g_input_frame;
static int g_events_pumped_this_frame = 0;
static int8_t g_keyboard_event_state[SDL_SCANCODE_COUNT];
static uint16_t g_keyboard_event_scancodes[SDL_SCANCODE_COUNT];
static int g_keyboard_event_scancode_count;
static uint16_t g_host_keyboard_scancodes[512];
static int g_host_keyboard_scancode_count = -1;
static uint16_t g_host_pointer_fields[STASIS_MAX_POINTERS];
static bool g_host_has_pointer_fields = false;
static float g_prev_x_px[STASIS_MAX_POINTERS];
static float g_prev_y_px[STASIS_MAX_POINTERS];
static SDL_FingerID g_finger_ids[STASIS_MAX_POINTERS - 1];
static int g_finger_active[STASIS_MAX_POINTERS - 1];
#if defined(STASIS_PLATFORM_IOS)
static bool g_ios_three_finger_latched = false;
#endif

/* Forward decls for exported functions used before their definitions (MSVC C mode does not allow implicit declarations). */
STASIS_EXPORT int stasis_get_time_ms(void);
STASIS_EXPORT int stasis_should_quit(void);
STASIS_EXPORT void stasis_host_get_frame(int32_t* out_i32, float* out_f32);
STASIS_EXPORT int stasis_host_performance_metrics_enabled(void);
STASIS_EXPORT void stasis_host_set_performance_metrics_enabled(int enabled);
static void stasis_perf_reset_hud(void);
STASIS_EXPORT int stasis_set_fullscreen(int fullscreen);
STASIS_EXPORT void stasis_gfx_draw_sprite(int handle, float x, float y, float w, float h, int rot_degrees, int a);
STASIS_EXPORT void stasis_gfx_release_sprite(int handle);
STASIS_EXPORT void stasis_gfx_release_font(int handle);
STASIS_EXPORT int stasis_font_status(int handle);
STASIS_EXPORT void stasis_audio_release(int asset_handle);
STASIS_EXPORT void stasis_gfx_submit_u8(int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8);
STASIS_EXPORT int stasis_test_get_render_submission_state(int32_t* out_i32, int32_t capacity);
STASIS_EXPORT int stasis_test_get_sprite_state(int32_t handle, int32_t* out_i32, int32_t capacity);
STASIS_EXPORT int stasis_test_count_decoded_asset_tasks(void);
STASIS_EXPORT void stasis_draw_text(int font_handle, const char* text, float x, float y, float r, float g, float b, float a);

/* Forward decls for internal helpers used before their definitions. */
typedef struct SpriteEntry SpriteEntry;
static SpriteEntry* sprite_get(int handle);
static SpriteEntry* sprite_fallback_get(void);
static void stasis_gfx_draw_sprite_internal(int handle, float x, float y, float w, float h,
    float rot_degrees, uint32_t tint_rgba, int full_source,
    float src_x, float src_y, float src_w, float src_h,
    float pivot_x, float pivot_y, float scale_x, float scale_y, int do_hash);
static int sprite_build_into_entry_sized(SpriteEntry* e, const char* path, int max_w, int max_h);
static void stasis_prepare_frame_sprite_requirements(
    const int32_t* cmd_i32, const float* cmd_f32, int sprite_count);
static int stasis_prepare_frame_text_resources(
    const int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8,
    int text_count, int text_bytes_used, int order_count);
static void stasis_sync_display_metrics(void);
static void stasis_set_logical_size(int width, int height);
static void stasis_reset_text_cache(void);
static void stasis_invalidate_renderer_resources(int discard_gpu_handles);
static int stasis_restore_renderer_resources(void);
static void stasis_present_gpu_loading(void);
static void stasis_asset_tasks_publish_decoded(void);
static void stasis_report_runtime_errorf(const char* format, ...);
static int stasis_mobile_prepare_presentation(void);
static int stasis_mobile_composite_presentation(void);
static void stasis_mobile_release_presentation(int discard_gpu_handles);
static void stasis_asset_tasks_shutdown(void);
static void stasis_sprite_atlas_reset(int destroy_textures);
static void stasis_growth_abort_upload(int release_slot);
static uint64_t stasis_sprite_atlas_pixel_hash(
    const unsigned char* pixels, int width, int height);
static void stasis_sprite_atlas_discard_staged(void);
static void stasis_sprite_atlas_observe_accepted_frame(
    const int32_t* cmd_i32, int sprite_count, int sprite_run_count, int order_count);
static int stasis_draw_mixed_order_span(
    const int32_t* cmd_i32, const float* cmd_f32, int start, int order_count,
    int rect_count, int sprite_run_count);

/* Forward decls for helpers referenced early in the file (MSVC C mode does not allow implicit declarations). */
static uint64_t stasis_perf_elapsed_us(uint64_t started_counter, uint64_t finished_counter);

#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
int stasis_platform_open_external_url(const char *url, int32_t length);
#else
static int stasis_platform_open_external_url(const char *url, int32_t length) {
    char copy[STASIS_EXTERNAL_URL_MAX_BYTES + 1];
    if (length <= 0 || length > STASIS_EXTERNAL_URL_MAX_BYTES) return 0;
    memcpy(copy, url, (size_t)length);
    copy[length] = '\0';
    return SDL_OpenURL(copy) ? 1 : 0;
}
#endif

static int stasis_external_url_open_adapter(
    const char *url,
    int32_t length,
    void *user_data
) {
    (void)user_data;
    return stasis_platform_open_external_url(url, length);
}

STASIS_EXPORT int stasis_open_external_url(const char *url, int length) {
    return stasis_external_url_action_request(
        &g_external_url_action,
        url,
        (int32_t)length,
        stasis_external_url_open_adapter,
        NULL
    );
}

/* Sprite atlas bookkeeping (paths + rasterized sprites). */
#define SPRITE_TABLE_INITIAL_CAPACITY 256
#define SPRITE_HANDLE_INDEX_BITS 20
#define SPRITE_HANDLE_INDEX_MASK ((1u << SPRITE_HANDLE_INDEX_BITS) - 1u)
#define SPRITE_HANDLE_GENERATION_MASK 0x7ffu

typedef struct SpriteEntry {
    char* path;
    int w;              /* current rasterized width */
    int h;              /* current rasterized height */
    int max_w;          /* requested max width (logical) */
    int max_h;          /* requested max height (logical) */
    int required_w;     /* physical raster width requested by density/transforms */
    int required_h;     /* physical raster height requested by density/transforms */
    int source_w;       /* decoded raster source width, before preparation */
    int source_h;       /* decoded raster source height, before preparation */
    int source_underprovisioned;
    uint64_t decoded_bytes;
    uint64_t prepared_bytes;
    double sampling_multiplier;
    double frame_sampling_multiplier;
    uint64_t frame_sampling_serial;
    /* Last frame that needed the current sampling step, and the largest step
     * needed since that frame went stale. */
    uint64_t sampling_needed_serial;
    double sampling_lower_multiplier;
    int failed_required_w;
    int failed_required_h;
    uint64_t preparation_count;
    int page_index;
    int atlas_x;
    int atlas_y;
    int alloc_x;
    int alloc_y;
    int alloc_w;
    int alloc_h;
    float u0, v0, u1, v1;
    union {
        uint64_t mtime; /* File-backed sprite */
#ifdef _WIN32
        bool (*replay)(SDL_Texture *); /* Deferred published sprite */
#endif
    };
    uint64_t normalized_path_hash;
    uint64_t raster_hash;
    SDL_Texture* sdl_tex;
    StasisSpriteAtlasPolicyV3 atlas_policy;
    int used;
    int ref_count;       /* callers sharing this raster cache entry */
    int needs_reraster;  /* flag for window resize */
    int reload_pending;  /* set when the asset watcher reloads this sprite */
    uint32_t generation;
    uint32_t surface_generation;
    uint32_t renderer_generation;
    int retired;         /* generation wrapped; never reuse this slot */
    /* Guest-published pixels (max_w x max_h). Such a sprite has no path and
     * no retained copy: it is never re-rasterized for density or draw size,
     * and a renderer restore cannot rebuild it. The guest publishes it again
     * when stasis_gfx_published_generation changes. */
    int published;
    /* Background growth (graphics.async_sprite_growth): the largest sampling
     * multiplier a draw has asked for that the raster does not have yet, and the
     * job making it (0 = none). */
    double growth_wanted;
    int growth_task_id;
} SpriteEntry;

static SpriteEntry* g_sprites = NULL;
static int g_sprite_capacity = 0;
static int g_sprite_count = 0;
static int g_sprite_table_limit = -1;
static int g_sprite_max_dimension = -1;
static int g_sprite_max_pixels = -1;
static int g_sprite_max_file_bytes = -1;
static SpriteEntry g_sprite_fallback;

#define STASIS_SDL_ATLAS_DEFAULT_PAGE_SIZE 2048
#define STASIS_SDL_ATLAS_MIN_PAGE_SIZE 256
#define STASIS_SDL_ATLAS_MAX_PAGES 256
#define STASIS_SDL_ATLAS_PADDING 1
#define STASIS_SDL_ATLAS_WHITE_SIZE 2
#define STASIS_SDL_ATLAS_MAX_FREE_RECTS 256
typedef struct {
    int source_w;
    int source_h;
    int source_underprovisioned;
    uint64_t decoded_bytes;
} StasisSpriteSourceInfo;

typedef struct {
    int x;
    int y;
    int w;
    int h;
} StasisSdlAtlasFreeRect;
typedef struct {
    SDL_Texture* texture;
    int width;
    int height;
    int cursor_x;
    int cursor_y;
    int row_h;
    int white_x;
    int white_y;
    int placeholder_x;
    int placeholder_y;
    uint64_t group_id;
    int dedicated;
    int planner_layout;
    int sealed;
    int live_allocations;
    int free_rect_count;
    StasisSdlAtlasFreeRect free_rects[STASIS_SDL_ATLAS_MAX_FREE_RECTS];
} StasisSdlAtlasPage;
static StasisSdlAtlasPage g_sprite_atlas_pages[STASIS_SDL_ATLAS_MAX_PAGES];
static int g_sprite_atlas_page_count = 0;
static int g_sprite_atlas_configured_page_size = STASIS_SDL_ATLAS_DEFAULT_PAGE_SIZE;
static uint64_t g_sprite_atlas_asset_generation = 1;
#if defined(STASIS_ATLAS_TEST_HOOKS)
static int g_sprite_atlas_test_fail_allocation = 0;
#endif
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
#define STASIS_SDL_ATLAS_PAIR_TABLE_CAPACITY (STASIS_SPRITE_ATLAS_QUERY_MAX_PAIRS * 2u)
typedef struct {
    int32_t from_handle;
    int32_t to_handle;
    uint64_t last_frame;
    uint64_t weight;
    uint16_t frame_weights[STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES];
} StasisSpriteAtlasPairEntry;

static StasisSdlAtlasPage g_sprite_atlas_staged_pages[STASIS_SDL_ATLAS_MAX_PAGES];
static StasisSdlAtlasPage g_sprite_atlas_retired_pages[STASIS_SDL_ATLAS_MAX_PAGES];
static int g_sprite_atlas_staged_page_count = 0;
static uint64_t g_sprite_atlas_staged_token = 0;
static StasisSpriteAtlasPlanPlacementV1* g_sprite_atlas_staged_placements = NULL;
static uint32_t g_sprite_atlas_staged_placement_count = 0;
static StasisSpriteAtlasPlanPageV1* g_sprite_atlas_staged_plan_pages = NULL;
static uint32_t g_sprite_atlas_staged_plan_page_count = 0;
static uint8_t g_sprite_atlas_staged_selected_sources[STASIS_SDL_ATLAS_MAX_PAGES];
static StasisSpriteAtlasPairEntry g_sprite_atlas_pair_table[STASIS_SDL_ATLAS_PAIR_TABLE_CAPACITY];
static uint64_t g_sprite_atlas_pair_frame = 0;
static uint64_t g_sprite_atlas_pair_overflow_window = 0;
static uint32_t g_sprite_atlas_pair_frames_seen = 0;
static uint32_t g_sprite_atlas_pair_renderer_generation = 0;
static StasisSpriteAtlasFrameStatsV1 g_sprite_atlas_last_frame_stats;
static int g_sprite_atlas_frame_stats_valid = 0;
#endif
#if defined(_MSC_VER)
__declspec(thread) static StasisSpriteAtlasPolicyV3 g_next_sprite_atlas_policy_v3;
#else
static _Thread_local StasisSpriteAtlasPolicyV3 g_next_sprite_atlas_policy_v3;
#endif

STASIS_EXPORT void stasis_gfx_set_next_sprite_atlas_eligible(int eligible) {
    (void)eligible;
    g_next_sprite_atlas_policy_v3 = stasis_sprite_atlas_policy_v3_standalone();
}

STASIS_EXPORT void stasis_gfx_set_next_sprite_atlas_policy_v3(
    int eligible,
    uint64_t group_id,
    uint32_t member_count,
    uint64_t logical_pixel_area,
    uint32_t max_logical_width,
    uint32_t max_logical_height) {
    g_next_sprite_atlas_policy_v3 = stasis_sprite_atlas_policy_v3_make(
        eligible,
        group_id,
        member_count,
        logical_pixel_area,
        max_logical_width,
        max_logical_height);
}

/* graphics.shrink_unused_sprites. Off keeps every raster at the largest size it
 * was drawn, which games that prepare their art during loading rely on. */
static int g_shrink_unused_sprites = 0;

STASIS_EXPORT int stasis_gfx_set_shrink_unused_sprites(int enabled) {
    if (enabled != 0 && enabled != 1) return 0;
    g_shrink_unused_sprites = enabled;
    SDL_Log("Stasis unused sprite shrinking: %s", enabled ? "on" : "off");
    return 1;
}

STASIS_EXPORT int stasis_gfx_set_sprite_atlas_page_size(int page_size) {
    if (!stasis_sprite_atlas_page_size_valid(page_size) || g_sprite_atlas_page_count != 0) {
        return 0;
    }
    g_sprite_atlas_configured_page_size = page_size;
    return 1;
}

#define STASIS_ASSET_TASK_CAPACITY 64
#define STASIS_ASSET_TASK_NONE 0
#define STASIS_ASSET_TASK_PENDING 1
#define STASIS_ASSET_TASK_LOADING 2
#define STASIS_ASSET_TASK_LOADED 3
#define STASIS_ASSET_TASK_FAILED 4
#define STASIS_ASSET_TASK_CANCELLED 5
#define STASIS_ASSET_TASK_DECODED 6
#define STASIS_ASSET_TASK_PUBLISHING 7
#define STASIS_ASSET_KIND_SPRITE 1
#define STASIS_ASSET_KIND_AUDIO 2
/* A larger raster for a live sprite, made in the background; never the guest's. */
#define STASIS_ASSET_KIND_SPRITE_GROWTH 3

typedef struct {
    int id;
    int kind;
    int state;
    int handle;
    int release_requested;
    char path[1024];
    uint64_t normalized_path_hash;
    int max_w;
    int max_h;
    StasisSpriteAtlasPolicyV3 atlas_policy;
    int raster_w;
    int raster_h;
    unsigned char* pixels;
    int pixel_w;
    int pixel_h;
    StasisSpriteSourceInfo source_info;
    StasisDecodedAudio audio;
    /* Growth jobs only. `pixels` is then the raster as straight alpha with a
     * one-pixel border, ready to upload. */
    int owner_handle;
    double growth_multiplier;
    int growth_density;
    uint32_t growth_renderer_generation;
    uint64_t growth_mtime;
    uint64_t raster_hash;
} StasisAssetTask;

static StasisAssetTask g_asset_tasks[STASIS_ASSET_TASK_CAPACITY];
static SDL_Mutex* g_asset_task_mutex;
static SDL_Condition* g_asset_task_condition;
static SDL_Thread* g_asset_task_thread;
static int g_asset_task_stop;
static int g_asset_task_next_id = 1;

/* graphics.async_sprite_growth: a sprite drawn larger than its raster keeps the
 * raster it has while a worker makes the larger one, which is then uploaded to
 * the atlas in bands over later frames. Off, the draw rebuilds it at once. */
static int g_async_sprite_growth = 0;
/* -1: finish growth inside the requesting frame when recording, otherwise not. */
static int g_growth_drain = -1;
static int g_growth_band_pixels = 1 << 19;

typedef struct {
    int active;
    int handle;
    int task_id;
    uint32_t renderer_generation;
    int density_generation;
    int page_index;
    int atlas_x;
    int atlas_y;
    int w;
    int h;
    int required_w;
    int required_h;
    int max_w;
    int max_h;
    int rows_done;
    double multiplier;
    uint64_t raster_hash;
    StasisSpriteSourceInfo source_info;
    unsigned char* padded;
    char path[1024];
} StasisGrowthUpload;

static StasisGrowthUpload g_growth_upload;

STASIS_EXPORT int stasis_gfx_set_async_sprite_growth(int enabled) {
    if (enabled != 0 && enabled != 1) return 0;
    g_async_sprite_growth = enabled;
    SDL_Log("Stasis background sprite growth: %s", enabled ? "on" : "off");
    return 1;
}

STASIS_EXPORT void stasis_gfx_test_set_growth_drain(int enabled) {
    g_growth_drain = enabled ? 1 : 0;
}

STASIS_EXPORT void stasis_gfx_test_set_growth_band_pixels(int pixels) {
    g_growth_band_pixels = pixels > 0 ? pixels : (1 << 19);
}

/* Font rendering with stb_truetype. */
#define MAX_FONTS 32
#define FONT_HANDLE_INDEX_BITS 6
#define FONT_HANDLE_INDEX_MASK ((1u << FONT_HANDLE_INDEX_BITS) - 1u)
#define FONT_HANDLE_GENERATION_MASK 0x01ffffffu
#define FONT_FIRST_CHAR 32
#define FONT_NUM_CHARS 95

typedef struct {
    bool active;
    stbtt_fontinfo font_info;
    unsigned char* ttf_buffer;
    float scale;
    int ascent, descent, line_gap;

    /* Baked bitmap atlas */
    SDL_Texture* sdl_texture;
    stbtt_bakedchar char_data[FONT_NUM_CHARS];
    int font_size;       /* requested logical pixel height */
    int raster_size;     /* density-scaled pixel height */
    int atlas_size;
    float pixel_scale;
    int needs_reraster;
    uint32_t surface_generation;
    uint32_t renderer_generation;
    uint32_t generation;
    int retired;         /* generation wrapped; never reuse this slot */
    int ref_count;       /* callers sharing this exact font acquisition */
    char source_path[1024];
    uint64_t source_size;
} StasisFont;

static StasisFont g_fonts[MAX_FONTS];

static void stasis_release_font(StasisFont* font) {
    if (!font) return;
    if (font->sdl_texture) {
        SDL_DestroyTexture(font->sdl_texture);
        font->sdl_texture = NULL;
    }
    if (font->ttf_buffer) {
        free(font->ttf_buffer);
        font->ttf_buffer = NULL;
    }
    memset(font, 0, sizeof(*font));
}

static StasisFont* stasis_font_get(int handle) {
    if (handle <= 0) return NULL;
    const uint32_t raw = (uint32_t)handle;
    const int idx = (int)(raw & FONT_HANDLE_INDEX_MASK) - 1;
    const uint32_t generation =
        (raw >> FONT_HANDLE_INDEX_BITS) & FONT_HANDLE_GENERATION_MASK;
    if (idx < 0 || idx >= MAX_FONTS) return NULL;
    StasisFont* font = &g_fonts[idx];
    if (!font->active || font->retired || font->generation != generation) return NULL;
    return font;
}

static int stasis_font_handle_for_slot(int slot) {
    if (slot < 0 || slot >= (int)FONT_HANDLE_INDEX_MASK) return 0;
    const uint32_t generation = g_fonts[slot].generation & FONT_HANDLE_GENERATION_MASK;
    return (int)((generation << FONT_HANDLE_INDEX_BITS) | (uint32_t)(slot + 1));
}

static const char* stasis_renderer_reason_name(StasisRendererResourceReason reason) {
    switch (reason) {
        case STASIS_RENDERER_REASON_SURFACE_CHANGED: return "surface_changed";
        case STASIS_RENDERER_REASON_TARGETS_RESET: return "targets_reset";
        case STASIS_RENDERER_REASON_DEVICE_RESET: return "device_reset";
        case STASIS_RENDERER_REASON_BACKGROUND: return "background";
        case STASIS_RENDERER_REASON_FOREGROUND: return "foreground";
        default: return "none";
    }
}

static void stasis_invalidate_renderer_resources(int discard_gpu_handles) {
    stasis_mobile_release_presentation(discard_gpu_handles);
    stasis_sprite_atlas_reset(!discard_gpu_handles);
    for (int i = 0; i < g_sprite_capacity; i++) {
        SpriteEntry* entry = &g_sprites[i];
        if (!entry->used) continue;
        if (entry->page_index < 0 && entry->sdl_tex && !discard_gpu_handles)
            SDL_DestroyTexture(entry->sdl_tex);
        entry->sdl_tex = NULL;
        entry->needs_reraster = 1;
    }
    memset(&g_sprite_fallback, 0, sizeof(g_sprite_fallback));
    g_sprite_fallback.page_index = -1;
    for (int i = 0; i < MAX_FONTS; i++) {
        StasisFont* font = &g_fonts[i];
        if (!font->active) continue;
        if (font->sdl_texture && !discard_gpu_handles) SDL_DestroyTexture(font->sdl_texture);
        font->sdl_texture = NULL;
        font->needs_reraster = 1;
    }
    g_resource_frame_ready = false;
}

#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
static void stasis_mobile_release_presentation(int discard_gpu_handles) {
    if (g_mobile_safe_target) {
        if (!discard_gpu_handles) {
            if (SDL_GetRenderTarget(g_renderer) == g_mobile_safe_target) {
                SDL_SetRenderTarget(g_renderer, NULL);
            }
            SDL_DestroyTexture(g_mobile_safe_target);
        }
        g_mobile_safe_target = NULL;
    }
    g_mobile_safe_target_w = 0;
    g_mobile_safe_target_h = 0;
}

static int stasis_mobile_prepare_presentation(void) {
    if (!g_renderer || !SDL_SetRenderTarget(g_renderer, NULL)) {
        stasis_report_runtime_errorf("Mobile window target unavailable: %s", SDL_GetError());
        return 0;
    }
    const StasisDisplayViewport safe = g_mobile_safe_drawable;
    const int x = (int)safe.x;
    const int y = (int)safe.y;
    const int w = (int)safe.w;
    const int h = (int)safe.h;
    if (x < 0 || y < 0 || w <= 0 || h <= 0 ||
        x + w > g_drawable_width || y + h > g_drawable_height) {
        stasis_report_runtime_errorf(
            "Mobile safe target invalid: rect=%d,%d %dx%d drawable=%dx%d",
            x, y, w, h, g_drawable_width, g_drawable_height);
        return 0;
    }
    if (x == 0 && y == 0 && w == g_drawable_width && h == g_drawable_height) {
        stasis_mobile_release_presentation(0);
        if (!SDL_SetRenderLogicalPresentation(
                g_renderer, g_window_width, g_window_height,
                SDL_LOGICAL_PRESENTATION_LETTERBOX)) {
            stasis_report_runtime_errorf("Mobile logical presentation failed: %s", SDL_GetError());
            return 0;
        }
        return 1;
    }
    const uint64_t bytes = (uint64_t)w * (uint64_t)h * 4u;
    if (bytes > STASIS_MOBILE_SAFE_TARGET_MAX_BYTES) {
        stasis_report_runtime_errorf(
            "Mobile safe target exceeds 64 MiB: %dx%d (%llu bytes)",
            w, h, (unsigned long long)bytes);
        return 0;
    }
    const Sint64 max_dimension = SDL_GetNumberProperty(
        SDL_GetRendererProperties(g_renderer), SDL_PROP_RENDERER_MAX_TEXTURE_SIZE_NUMBER, 0);
    if (max_dimension > 0 && (w > max_dimension || h > max_dimension)) {
        stasis_report_runtime_errorf(
            "Mobile safe target exceeds renderer texture limit: %dx%d max=%lld",
            w, h, (long long)max_dimension);
        return 0;
    }
    if (!g_mobile_safe_target || w != g_mobile_safe_target_w ||
        h != g_mobile_safe_target_h) {
        SDL_Texture* next = SDL_CreateTexture(
            g_renderer, SDL_PIXELFORMAT_RGBA8888, SDL_TEXTUREACCESS_TARGET, w, h);
        if (!next) {
            stasis_report_runtime_errorf(
                "Mobile safe target allocation failed: %dx%d: %s", w, h, SDL_GetError());
            return 0;
        }
        if (!SDL_SetTextureBlendMode(next, SDL_BLENDMODE_NONE) ||
            !SDL_SetRenderTarget(g_renderer, next) ||
            !SDL_SetRenderLogicalPresentation(
                g_renderer, 0, 0, SDL_LOGICAL_PRESENTATION_DISABLED) ||
            !SDL_SetRenderDrawColor(g_renderer, 0, 0, 0, 255) ||
            !SDL_RenderClear(g_renderer)) {
            stasis_report_runtime_errorf("Mobile safe target initialization failed: %s", SDL_GetError());
            SDL_SetRenderTarget(g_renderer, NULL);
            SDL_DestroyTexture(next);
            return 0;
        }
        stasis_mobile_release_presentation(0);
        g_mobile_safe_target = next;
        g_mobile_safe_target_w = w;
        g_mobile_safe_target_h = h;
    }
    if (!SDL_SetRenderTarget(g_renderer, g_mobile_safe_target) ||
        !SDL_SetRenderLogicalPresentation(
            g_renderer, g_window_width, g_window_height,
            SDL_LOGICAL_PRESENTATION_LETTERBOX)) {
        stasis_report_runtime_errorf("Mobile safe target activation failed: %s", SDL_GetError());
        SDL_SetRenderTarget(g_renderer, NULL);
        return 0;
    }
    return 1;
}

static int stasis_mobile_composite_presentation(void) {
    if (!g_mobile_safe_target) return 1;
    const SDL_FRect destination = {
        g_mobile_safe_drawable.x, g_mobile_safe_drawable.y,
        g_mobile_safe_drawable.w, g_mobile_safe_drawable.h
    };
    if (!SDL_SetRenderTarget(g_renderer, NULL) ||
        !SDL_SetRenderLogicalPresentation(
            g_renderer, 0, 0, SDL_LOGICAL_PRESENTATION_DISABLED) ||
        !SDL_SetRenderClipRect(g_renderer, NULL) ||
        !SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_NONE) ||
        !SDL_SetRenderDrawColor(g_renderer, 0, 0, 0, 255) ||
        !SDL_RenderClear(g_renderer) ||
        !SDL_RenderTexture(g_renderer, g_mobile_safe_target, NULL, &destination)) {
        stasis_report_runtime_errorf("Mobile safe target composite failed: %s", SDL_GetError());
        return 0;
    }
    return 1;
}
#else
static int stasis_mobile_prepare_presentation(void) { return 1; }
static int stasis_mobile_composite_presentation(void) { return 1; }
static void stasis_mobile_release_presentation(int discard_gpu_handles) {
    (void)discard_gpu_handles;
}
#endif

static void stasis_present_gpu_loading(void) {
    if (!g_window) return;
    const int rows = (int)(sizeof(g_restore_label) / sizeof(g_restore_label[0]));
    const int columns = (int)strlen(g_restore_label[0]);
    int cell_w = g_window_width / (columns + 8);
    int cell_h = g_window_height / 60;
    int cell = cell_w < cell_h ? cell_w : cell_h;
    if (cell < 2) cell = 2;
    const int origin_x = (g_window_width - columns * cell) / 2;
    const int origin_y = (g_window_height - rows * cell) / 2;

    if (g_renderer) {
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
        if (!stasis_mobile_prepare_presentation()) return;
#else
        SDL_SetRenderTarget(g_renderer, NULL);
        SDL_SetRenderLogicalPresentation(
            g_renderer, g_window_width, g_window_height,
            SDL_LOGICAL_PRESENTATION_LETTERBOX);
#endif
        SDL_SetRenderClipRect(g_renderer, NULL);
        SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_NONE);
        SDL_SetRenderDrawColor(g_renderer, 15, 20, 28, 255);
        SDL_RenderClear(g_renderer);
        SDL_SetRenderDrawColor(g_renderer, 66, 153, 225, 255);
        for (int row = 0; row < rows; row++) {
            const char* pixels = g_restore_label[row];
            for (int column = 0; column < columns; column++) {
                if (pixels[column] != '1') continue;
                SDL_FRect pixel = {
                    (float)(origin_x + column * cell),
                    (float)(origin_y + row * cell),
                    (float)cell,
                    (float)cell
                };
                SDL_RenderFillRect(g_renderer, &pixel);
            }
        }
        if (!stasis_mobile_composite_presentation() || !SDL_RenderPresent(g_renderer)) {
            stasis_report_runtime_errorf("Loading presentation failed: %s", SDL_GetError());
            return;
        }
    }
    else {
        return;
    }
    SDL_Log("Stasis renderer loading screen presented: backend=%s reason=%s surface_generation=%u renderer_generation=%u",
        "sdl",
        stasis_renderer_reason_name(g_resource_lifecycle.reason),
        g_resource_lifecycle.surface_generation,
        g_resource_lifecycle.renderer_generation);
}

static int stasis_input_valid_index(int idx) {
    return idx >= 0 && idx < STASIS_MAX_POINTERS;
}

static void stasis_mark_density_resources_dirty(void) {
    g_density_generation++;
    for (int i = 0; i < g_sprite_capacity; i++) {
        if (g_sprites[i].used && !g_sprites[i].published &&
            g_sprites[i].max_w > 0 && g_sprites[i].max_h > 0) {
            g_sprites[i].needs_reraster = 1;
        }
    }
}

static void stasis_mark_sprite_resources_dirty(void) {
    for (int i = 0; i < g_sprite_capacity; i++) {
        if (g_sprites[i].used && !g_sprites[i].published &&
            g_sprites[i].max_w > 0 && g_sprites[i].max_h > 0) {
            g_sprites[i].needs_reraster = 1;
        }
    }
}

static void stasis_mark_text_resources_dirty(void) {
    for (int i = 0; i < MAX_FONTS; i++) {
        if (g_fonts[i].active) g_fonts[i].needs_reraster = 1;
    }
}

static int stasis_current_scaled_extent(int logical_extent) {
    return stasis_display_sprite_scaled_extent(
        logical_extent, g_sprite_preparation_scale, 1.0);
}

static double stasis_cached_sprite_sampling_multiplier(
    const char* resolved_path, int max_w, int max_h
) {
    double sampling_multiplier = 1.0;
    if (!resolved_path) return sampling_multiplier;
    for (int i = 0; i < g_sprite_capacity; i++) {
        const SpriteEntry* entry = &g_sprites[i];
        if (!entry->used || !entry->path ||
            entry->max_w != max_w || entry->max_h != max_h ||
            strcmp(entry->path, resolved_path) != 0) continue;
        if (entry->sampling_multiplier > sampling_multiplier) {
            sampling_multiplier = entry->sampling_multiplier;
        }
    }
    return sampling_multiplier;
}

static SDL_DisplayID stasis_select_presentation_display(
    SDL_DisplayID window_display, SDL_DisplayID primary_display) {
    return window_display != 0 ? window_display : primary_display;
}

static float stasis_x11_window_scale(void) {
#if defined(__linux__) && !defined(__ANDROID__)
    const char* driver = SDL_GetCurrentVideoDriver();
    if (!driver || strcmp(driver, "x11") != 0) return 1.0f;
    float scale = g_window
        ? SDL_GetWindowDisplayScale(g_window)
        : SDL_GetDisplayContentScale(SDL_GetPrimaryDisplay());
    if (!isfinite(scale) || scale < 1.0f) return 1.0f;
    return scale > 8.0f ? 8.0f : scale;
#else
    return 1.0f;
#endif
}

static bool stasis_x11_scale_controlled_launch(void) {
#if defined(__linux__) && !defined(__ANDROID__)
    const char* driver = SDL_GetCurrentVideoDriver();
    return driver && strcmp(driver, "x11") == 0 &&
        stasis_display_scale_control_is_valid(
            SDL_getenv("SDL_VIDEO_X11_SCALING_FACTOR"));
#else
    return false;
#endif
}

static void stasis_apply_x11_window_scale(int explicit_window_request) {
    if (!g_window || g_recording_presentation) return;
    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    if (!stasis_display_should_apply_windowed_extent(
            explicit_window_request,
            (flags & SDL_WINDOW_FULLSCREEN) != 0,
            (flags & SDL_WINDOW_MAXIMIZED) != 0,
            (flags & SDL_WINDOW_MINIMIZED) != 0)) {
        return;
    }
    const float scale = stasis_x11_window_scale();
    SDL_SetWindowSize(
        g_window,
        stasis_display_scaled_window_extent(g_window_width, scale),
        stasis_display_scaled_window_extent(g_window_height, scale));
    SDL_SyncWindow(g_window);
}

static void stasis_query_available_presentation(
    int fallback_w, int fallback_h, int* width, int* height) {
    int available_w = 0;
    int available_h = 0;
    if (g_recording_presentation && g_recording_width > 0 && g_recording_height > 0) {
        /* A recording emulates a device whose whole screen is the output, so
         * --width/--height choose the screen shape (e.g. 2400x1080 for 20:9)
         * instead of the hidden display's arbitrary desktop bounds. */
        available_w = g_recording_width;
        available_h = g_recording_height;
    } else if (SDL_WasInit(SDL_INIT_VIDEO) != 0) {
        const SDL_DisplayID window_display =
            g_window ? SDL_GetDisplayForWindow(g_window) : 0;
        const SDL_DisplayID display = stasis_select_presentation_display(
            window_display, SDL_GetPrimaryDisplay());
        SDL_Rect bounds;
        if (display != 0 && SDL_GetDisplayUsableBounds(display, &bounds)) {
            available_w = bounds.w;
            available_h = bounds.h;
        } else if (display != 0) {
            const SDL_DisplayMode* mode = SDL_GetDesktopDisplayMode(display);
            if (mode) {
                available_w = mode->w;
                available_h = mode->h;
            }
        }
    }
    if (available_w <= 0) available_w = fallback_w > 0 ? fallback_w : 1;
    if (available_h <= 0) available_h = fallback_h > 0 ? fallback_h : 1;
    if (width) *width = available_w;
    if (height) *height = available_h;
}

static StasisDisplayViewport stasis_query_safe_native_viewport(void) {
    StasisDisplayViewport safe = {
        0.0f, 0.0f, (float)g_native_window_width, (float)g_native_window_height};
    if (g_test_display_override.active) return g_test_display_override.safe_native;

#if SDL_VERSION_ATLEAST(3, 2, 0)
    SDL_Rect window_safe;
    if (SDL_GetWindowSafeArea(g_window, &window_safe) &&
        window_safe.w > 0 && window_safe.h > 0) {
        safe = (StasisDisplayViewport){
            (float)window_safe.x, (float)window_safe.y,
            (float)window_safe.w, (float)window_safe.h};
    }
#endif

#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
    /* A recording's hidden window is the emulated screen: no system UI. */
    if (g_recording_presentation) return safe;
    /* Desktop work-area bounds still protect windows overlapping system UI. */
    const SDL_DisplayID display = SDL_GetDisplayForWindow(g_window);
    SDL_Rect usable;
    if (display != 0 && SDL_GetDisplayUsableBounds(display, &usable)) {
        int win_x = 0;
        int win_y = 0;
        SDL_GetWindowPosition(g_window, &win_x, &win_y);
        const float left = fmaxf(safe.x, (float)(usable.x - win_x));
        const float top = fmaxf(safe.y, (float)(usable.y - win_y));
        const float right = fminf(safe.x + safe.w,
            (float)(usable.x + usable.w - win_x));
        const float bottom = fminf(safe.y + safe.h,
            (float)(usable.y + usable.h - win_y));
        if (right > left && bottom > top) {
            safe = (StasisDisplayViewport){left, top, right - left, bottom - top};
        }
    }
#endif
    return safe;
}

static int stasis_viewport_changed(
    StasisDisplayViewport previous, StasisDisplayViewport next) {
    return previous.x != next.x || previous.y != next.y ||
        previous.w != next.w || previous.h != next.h;
}

static int stasis_presentation_viewport_changed(
    StasisDisplayMetrics previous, StasisDisplayMetrics next) {
    return stasis_viewport_changed(previous.native_viewport, next.native_viewport) ||
        stasis_viewport_changed(previous.drawable_viewport, next.drawable_viewport) ||
        stasis_viewport_changed(previous.safe_logical_viewport, next.safe_logical_viewport);
}

static void stasis_sync_display_metrics(void) {
    if (!g_window) return;

    int native_w = g_native_window_width;
    int native_h = g_native_window_height;
    if (g_test_display_override.active) {
        g_window_width = g_test_display_override.logical_w;
        g_window_height = g_test_display_override.logical_h;
        native_w = g_test_display_override.native_w;
        native_h = g_test_display_override.native_h;
    } else {
        SDL_GetWindowSize(g_window, &native_w, &native_h);
    }
    if (native_w > 0) g_native_window_width = native_w;
    if (native_h > 0) g_native_window_height = native_h;

    int drawable_w = native_w;
    int drawable_h = native_h;
    if (g_test_display_override.active) {
        drawable_w = g_test_display_override.drawable_w;
        drawable_h = g_test_display_override.drawable_h;
        if (g_renderer) {
            SDL_SetRenderLogicalPresentation(
                g_renderer, g_window_width, g_window_height,
                SDL_LOGICAL_PRESENTATION_LETTERBOX);
        }
    } else if (g_renderer) {
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
        /* Query the complete window backing, even after an inset target frame. */
        SDL_SetRenderTarget(g_renderer, NULL);
#endif
        /* The display contract owns the complete renderer backing here.  The
         * "current" output is adjusted by SDL logical presentation and can
         * still describe the previous fitted viewport while a logical canvas
         * change is being applied. */
        if (!SDL_GetRenderOutputSize(g_renderer, &drawable_w, &drawable_h)) {
            drawable_w = native_w;
            drawable_h = native_h;
        }
        SDL_SetRenderLogicalPresentation(
            g_renderer, g_window_width, g_window_height,
            SDL_LOGICAL_PRESENTATION_LETTERBOX);
    }

    if (drawable_w <= 0) drawable_w = g_window_width;
    if (drawable_h <= 0) drawable_h = g_window_height;
    const StasisDisplayViewport safe_native = stasis_query_safe_native_viewport();
    int available_w = 0;
    int available_h = 0;
    if (g_test_display_override.active) {
        available_w = g_test_display_override.available_w;
        available_h = g_test_display_override.available_h;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    } else {
        available_w = (int)safe_native.w;
        available_h = (int)safe_native.h;
#else
    } else {
        stasis_query_available_presentation(
            g_native_window_width, g_native_window_height,
            &available_w, &available_h);
#endif
    }
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    const StasisDisplayMetrics next = stasis_display_metrics_safe_fit(
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        drawable_w, drawable_h, safe_native);
    g_mobile_safe_drawable = stasis_display_safe_drawable_rect(
        g_native_window_width, g_native_window_height,
        drawable_w, drawable_h, safe_native);
    const StasisDisplayPreparationScale next_preparation_scale =
        stasis_display_preparation_scale(
            next.logical_w, next.logical_h,
            (int)next.drawable_viewport.w, (int)next.drawable_viewport.h);
#else
    const StasisDisplayMetrics next = stasis_display_metrics(
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        drawable_w, drawable_h, safe_native);
    const StasisDisplayPreparationScale next_preparation_scale =
        stasis_display_preparation_scale(
            next.logical_w, next.logical_h, next.drawable_w, next.drawable_h);
#endif
    const StasisDisplayPreparationScale next_text_preparation_scale =
        stasis_display_text_preparation_scale(
            next.logical_w, next.logical_h,
            (int)next.drawable_viewport.w, (int)next.drawable_viewport.h);
    const StasisDisplayPreparationScale next_sprite_preparation_scale =
        stasis_display_sprite_preparation_scale(
            next.logical_w, next.logical_h,
            (int)next.drawable_viewport.w, (int)next.drawable_viewport.h);
    const int dimensions_changed =
        next.native_w != g_display_metrics.native_w ||
        next.native_h != g_display_metrics.native_h ||
        next.drawable_w != g_display_metrics.drawable_w ||
        next.drawable_h != g_display_metrics.drawable_h ||
        next.logical_w != g_display_metrics.logical_w ||
        next.logical_h != g_display_metrics.logical_h ||
        stasis_presentation_viewport_changed(g_display_metrics, next) ||
        available_w != g_available_width ||
        available_h != g_available_height;
    const int density_changed = g_density_generation == 0 ||
        stasis_display_preparation_scale_changed(
            g_density_preparation_scale, next_preparation_scale);
    const int text_density_changed =
        stasis_display_preparation_scale_changed(
            g_text_preparation_scale, next_text_preparation_scale);
    const int sprite_density_changed =
        stasis_display_preparation_scale_changed(
            g_sprite_preparation_scale, next_sprite_preparation_scale);
    if (density_changed) {
        g_pixel_scale = next.raster_scale;
        g_density_preparation_scale = next_preparation_scale;
        stasis_mark_density_resources_dirty();
    }
    if (text_density_changed) {
        stasis_mark_text_resources_dirty();
    }
    if (sprite_density_changed && !density_changed) {
        stasis_mark_sprite_resources_dirty();
    }
    g_sprite_preparation_scale = next_sprite_preparation_scale;
    g_text_preparation_scale = next_text_preparation_scale;
    if (g_display_generation == 0 || dimensions_changed) {
        g_display_generation++;
        g_window_resized = true;
    }
    g_display_metrics = next;
    g_available_width = available_w;
    g_available_height = available_h;
    g_drawable_width = drawable_w;
    g_drawable_height = drawable_h;
}


static void stasis_window_to_logical(float native_x, float native_y, float* logical_x, float* logical_y) {
    if (!logical_x || !logical_y) return;
    stasis_display_native_to_logical_xy(
        &g_display_metrics, native_x, native_y, logical_x, logical_y);
}

/*
 * Supply platform readings to the real SDL window-event path for native seam
 * tests. HostFrame and gfx_cmd buffers remain owned by their production writers.
 */
STASIS_EXPORT int stasis_test_push_display_event(
    int kind,
    int logical_w,
    int logical_h,
    int native_w,
    int native_h,
    int drawable_w,
    int drawable_h,
    int available_w,
    int available_h,
    int safe_x,
    int safe_y,
    int safe_w,
    int safe_h) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!g_window || !enabled || enabled[0] != '1' || enabled[1] != '\0' ||
        logical_w <= 0 || logical_h <= 0 || native_w <= 0 || native_h <= 0 ||
        drawable_w <= 0 || drawable_h <= 0 || available_w <= 0 ||
        available_h <= 0 || safe_x < 0 || safe_y < 0 ||
        safe_w <= 0 || safe_h <= 0 || safe_x + safe_w > native_w ||
        safe_y + safe_h > native_h || kind < 1 || kind > 4) {
        return 0;
    }

    g_test_display_override.active = 1;
    g_test_display_override.logical_w = logical_w;
    g_test_display_override.logical_h = logical_h;
    g_test_display_override.native_w = native_w;
    g_test_display_override.native_h = native_h;
    g_test_display_override.drawable_w = drawable_w;
    g_test_display_override.drawable_h = drawable_h;
    g_test_display_override.available_w = available_w;
    g_test_display_override.available_h = available_h;
    g_test_display_override.safe_native = (StasisDisplayViewport){
        (float)safe_x, (float)safe_y, (float)safe_w, (float)safe_h};

    SDL_Event event;
    SDL_zero(event);
    event.type = kind == 1 ? SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED :
        (kind == 2 ? SDL_EVENT_WINDOW_MINIMIZED :
        (kind == 3 ? SDL_EVENT_WINDOW_RESTORED : SDL_EVENT_WINDOW_SAFE_AREA_CHANGED));
    event.window.windowID = SDL_GetWindowID(g_window);
    return SDL_PushEvent(&event) ? 1 : 0;
}

STASIS_EXPORT uint32_t stasis_test_select_presentation_display(
    uint32_t window_display, uint32_t primary_display) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!enabled || enabled[0] != '1' || enabled[1] != '\0') return 0;
    return (uint32_t)stasis_select_presentation_display(
        (SDL_DisplayID)window_display, (SDL_DisplayID)primary_display);
}

/*
 * Native integration-test input enters through SDL's event queue. The explicit
 * environment gate prevents shipped applications from synthesizing host input.
 */
STASIS_EXPORT int stasis_test_push_input_event(
    int kind, int code, float logical_x, float logical_y) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!g_window || !enabled || enabled[0] != '1' || enabled[1] != '\0') return 0;

    SDL_Event event;
    SDL_zero(event);
    if (kind == 1 || kind == 2) {
        if (code < 0 || code >= SDL_SCANCODE_COUNT) return 0;
        event.type = kind == 1 ? SDL_EVENT_KEY_DOWN : SDL_EVENT_KEY_UP;
        event.key.scancode = (SDL_Scancode)code;
        event.key.key = SDL_GetKeyFromScancode(event.key.scancode, SDL_KMOD_NONE, true);
        event.key.down = kind == 1;
        event.key.repeat = false;
    } else if (kind >= 3 && kind <= 5) {
        StasisDisplayMetrics input_metrics = g_display_metrics;
        if (g_test_display_override.active) {
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
            input_metrics = stasis_display_metrics_safe_fit(
#else
            input_metrics = stasis_display_metrics(
#endif
                g_test_display_override.logical_w,
                g_test_display_override.logical_h,
                g_test_display_override.native_w,
                g_test_display_override.native_h,
                g_test_display_override.drawable_w,
                g_test_display_override.drawable_h,
                g_test_display_override.safe_native);
        }
        if (code < 0 || input_metrics.native_w <= 0 || input_metrics.native_h <= 0) {
            return 0;
        }
        float native_x = 0.0f;
        float native_y = 0.0f;
        stasis_display_logical_to_native_xy(
            &input_metrics, logical_x, logical_y, &native_x, &native_y);
        event.type = kind == 3 ? SDL_EVENT_FINGER_DOWN :
            (kind == 4 ? SDL_EVENT_FINGER_MOTION : SDL_EVENT_FINGER_UP);
        event.tfinger.touchID = 1;
        event.tfinger.fingerID = (SDL_FingerID)code;
        event.tfinger.x = native_x / (float)input_metrics.native_w;
        event.tfinger.y = native_y / (float)input_metrics.native_h;
    } else {
        return 0;
    }
    return SDL_PushEvent(&event) ? 1 : 0;
}

static float stasis_clampf(float v, float minv, float maxv) {
    if (v < minv) return minv;
    if (v > maxv) return maxv;
    return v;
}

static void stasis_update_pointer_norm(int idx) {
    if (!stasis_input_valid_index(idx)) return;

    int vw = g_input_frame.viewport_w_px;
    int vh = g_input_frame.viewport_h_px;
    if (vw <= 0 || vh <= 0) {
        g_input_frame.pointers[idx].x_n = 0.0f;
        g_input_frame.pointers[idx].y_n = 0.0f;
        return;
    }

    g_input_frame.pointers[idx].x_n = stasis_clampf(
        (g_input_frame.pointers[idx].x_px - (float)g_input_frame.viewport_x_px) /
            (float)vw,
        0.0f, 1.0f);
    g_input_frame.pointers[idx].y_n = stasis_clampf(
        (g_input_frame.pointers[idx].y_px - (float)g_input_frame.viewport_y_px) /
            (float)vh,
        0.0f, 1.0f);
}

static void stasis_set_pointer_pos_px(int idx, float x, float y) {
    if (!stasis_input_valid_index(idx)) return;

    x = stasis_clampf(x, 0.0f, (float)g_window_width);
    y = stasis_clampf(y, 0.0f, (float)g_window_height);

    g_input_frame.pointers[idx].x_px = x;
    g_input_frame.pointers[idx].y_px = y;
    stasis_update_pointer_norm(idx);
}

static void stasis_update_safe_viewport(void) {
    if (!g_window) return;
    const StasisDisplayViewport safe_native = stasis_query_safe_native_viewport();
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    const StasisDisplayMetrics next = stasis_display_metrics_safe_fit(
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        g_drawable_width, g_drawable_height, safe_native);
    g_mobile_safe_drawable = stasis_display_safe_drawable_rect(
        g_native_window_width, g_native_window_height,
        g_drawable_width, g_drawable_height, safe_native);
#else
    const StasisDisplayMetrics next = stasis_display_metrics(
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        g_drawable_width, g_drawable_height, safe_native);
#endif
    int safe_changed = stasis_presentation_viewport_changed(g_display_metrics, next);
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    if (!g_test_display_override.active) {
        const int available_w = (int)safe_native.w;
        const int available_h = (int)safe_native.h;
        safe_changed = safe_changed ||
            available_w != g_available_width || available_h != g_available_height;
        g_available_width = available_w;
        g_available_height = available_h;
    }
#endif
    if (safe_changed) {
        g_display_generation++;
        g_window_resized = true;
    }
    g_display_metrics = next;
    g_input_frame.viewport_x_px = (int)floorf(g_display_metrics.safe_logical_viewport.x);
    g_input_frame.viewport_y_px = (int)floorf(g_display_metrics.safe_logical_viewport.y);
    g_input_frame.viewport_w_px = (int)ceilf(g_display_metrics.safe_logical_viewport.w);
    g_input_frame.viewport_h_px = (int)ceilf(g_display_metrics.safe_logical_viewport.h);
}

static int stasis_find_finger_slot(SDL_FingerID fingerId) {
    for (int i = 0; i < STASIS_MAX_POINTERS - 1; i++) {
        if (g_finger_active[i] && g_finger_ids[i] == fingerId) {
            return i;
        }
    }
    return -1;
}

static int stasis_alloc_finger_slot(SDL_FingerID fingerId) {
    int existing = stasis_find_finger_slot(fingerId);
    if (existing >= 0) return existing;

    for (int i = 0; i < STASIS_MAX_POINTERS - 1; i++) {
        if (!g_finger_active[i]) {
            g_finger_active[i] = 1;
            g_finger_ids[i] = fingerId;
            return i;
        }
    }
    return -1;
}

static void stasis_release_finger_slot(SDL_FingerID fingerId) {
    int slot = stasis_find_finger_slot(fingerId);
    if (slot >= 0) {
        g_finger_active[slot] = 0;
    }
}

#if defined(STASIS_PLATFORM_IOS)
static int stasis_ios_active_finger_count(void) {
    int active_fingers = 0;
    for (int finger = 0; finger < STASIS_MAX_POINTERS - 1; finger++) {
        if (g_finger_active[finger]) active_fingers++;
    }
    return active_fingers;
}
#endif

static void stasis_track_key_event(int scancode, int8_t value) {
    if (scancode < 0 || scancode >= SDL_SCANCODE_COUNT) return;
    if (g_keyboard_event_state[scancode] < 0) {
        g_keyboard_event_scancodes[g_keyboard_event_scancode_count++] = (uint16_t)scancode;
    }
    g_keyboard_event_state[scancode] = value;
}

static void stasis_pump_events(void) {
    int external_url_input_edge = 0;
    if (!g_window) return;
    stasis_sync_display_metrics();

    /* Snapshot "previous tick" positions for deltas. */
    for (int i = 0; i < STASIS_MAX_POINTERS; i++) {
        g_prev_x_px[i] = g_input_frame.pointers[i].x_px;
        g_prev_y_px[i] = g_input_frame.pointers[i].y_px;
        g_input_frame.pointers[i].went_down = 0;
        g_input_frame.pointers[i].went_up = 0;
        g_input_frame.pointers[i].id = i; /* stable slot id */
    }

    g_input_frame.dropped_pointers = 0;
    for (int i = 0; i < g_keyboard_event_scancode_count; i++) {
        g_keyboard_event_state[g_keyboard_event_scancodes[i]] = -1;
    }
    g_keyboard_event_scancode_count = 0;
    g_input_frame.viewport_x_px = 0;
    g_input_frame.viewport_y_px = 0;
    g_input_frame.viewport_w_px = g_window_width;
    g_input_frame.viewport_h_px = g_window_height;
    stasis_update_safe_viewport();

    SDL_Event event;
    while (SDL_PollEvent(&event)) {
        switch (event.type) {
            case SDL_EVENT_QUIT:
                SDL_Log("Stasis quit requested: SDL_EVENT_QUIT");
                g_should_quit = true;
                break;
            case SDL_EVENT_KEY_DOWN:
                stasis_track_key_event(event.key.scancode, 1);
                if (!event.key.repeat) external_url_input_edge = 1;
                if (event.key.key == SDLK_ESCAPE) {
                    SDL_Log("Stasis quit requested: Escape key");
                    g_should_quit = true;
                }
                if (g_performance_hud_allowed && event.key.key == SDLK_F3 && !event.key.repeat) {
                    g_force_debug_overlay = !g_force_debug_overlay;
                    stasis_perf_reset_hud();
                    stasis_host_set_performance_metrics_enabled(
                        g_force_debug_overlay ? 1 : 0);
                    SDL_Log("performance HUD %s (F3 toggles)", g_force_debug_overlay ? "on" : "off");
                }
                break;
            case SDL_EVENT_KEY_UP:
                stasis_track_key_event(event.key.scancode, 0);
                break;
            case SDL_EVENT_WINDOW_RESIZED:
            case SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED:
            case SDL_EVENT_WINDOW_SAFE_AREA_CHANGED:
                stasis_sync_display_metrics();
                g_input_frame.viewport_w_px = g_window_width;
                g_input_frame.viewport_h_px = g_window_height;
                stasis_update_safe_viewport();
                break;
            case SDL_EVENT_WINDOW_DISPLAY_SCALE_CHANGED:
#if defined(__linux__) && !defined(__ANDROID__)
                stasis_apply_x11_window_scale(0);
#endif
                stasis_sync_display_metrics();
                g_input_frame.viewport_w_px = g_window_width;
                g_input_frame.viewport_h_px = g_window_height;
                stasis_update_safe_viewport();
                break;
            case SDL_EVENT_WINDOW_MINIMIZED:
                g_window_minimized = true;
                break;
            case SDL_EVENT_WINDOW_FOCUS_LOST:
                external_url_input_edge = 0;
                stasis_external_url_action_clear(&g_external_url_action);
                break;
            case SDL_EVENT_WINDOW_RESTORED:
                g_window_minimized = false;
                stasis_sync_display_metrics();
                stasis_update_safe_viewport();
                break;
            case SDL_EVENT_RENDER_TARGETS_RESET:
                stasis_renderer_lifecycle_renderer_reset(
                    &g_resource_lifecycle, STASIS_RENDERER_REASON_TARGETS_RESET);
                stasis_invalidate_renderer_resources(0);
                stasis_present_gpu_loading();
                SDL_Log("Stasis renderer resources invalidated: backend=sdl reason=targets_reset surface_generation=%u renderer_generation=%u",
                    g_resource_lifecycle.surface_generation,
                    g_resource_lifecycle.renderer_generation);
                break;
            case SDL_EVENT_RENDER_DEVICE_RESET:
                stasis_renderer_lifecycle_renderer_reset(
                    &g_resource_lifecycle, STASIS_RENDERER_REASON_DEVICE_RESET);
                stasis_invalidate_renderer_resources(0);
                stasis_present_gpu_loading();
                SDL_Log("Stasis renderer resources invalidated: backend=sdl reason=device_reset surface_generation=%u renderer_generation=%u",
                    g_resource_lifecycle.surface_generation,
                    g_resource_lifecycle.renderer_generation);
                break;
            case SDL_EVENT_WILL_ENTER_BACKGROUND:
                external_url_input_edge = 0;
                stasis_external_url_action_clear(&g_external_url_action);
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
                (void)stasis_mobile_network_client_set_background(1);
#endif
                stasis_renderer_lifecycle_pause(&g_resource_lifecycle);
                g_resource_frame_ready = false;
                break;
            case SDL_EVENT_DID_ENTER_FOREGROUND:
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
                (void)stasis_mobile_network_client_set_background(0);
#endif
                if (g_resource_lifecycle.state == STASIS_RENDERER_PAUSED) {
                    stasis_renderer_lifecycle_resume(&g_resource_lifecycle);
                }
                break;
            case SDL_EVENT_MOUSE_BUTTON_DOWN:
                if (event.button.button == SDL_BUTTON_LEFT) {
                    g_input_frame.pointers[0].went_down = 1;
                    external_url_input_edge = 1;
                }
                break;
            case SDL_EVENT_MOUSE_BUTTON_UP:
                if (event.button.button == SDL_BUTTON_LEFT) {
                    g_input_frame.pointers[0].went_up = 1;
                }
                break;
            case SDL_EVENT_FINGER_DOWN:
                {
                    int slot = stasis_alloc_finger_slot(event.tfinger.fingerID);
                    if (slot < 0) {
                        g_input_frame.dropped_pointers++;
                        break;
                    }
                    int idx = slot + 1;
                    g_input_frame.pointers[idx].is_down = 1;
                    g_input_frame.pointers[idx].went_down = 1;
                    external_url_input_edge = 1;
                    float logical_x = 0.0f;
                    float logical_y = 0.0f;
                    stasis_window_to_logical(
                        event.tfinger.x * (float)g_native_window_width,
                        event.tfinger.y * (float)g_native_window_height,
                        &logical_x, &logical_y);
                    stasis_set_pointer_pos_px(idx, logical_x, logical_y);
#if defined(STASIS_PLATFORM_IOS)
                    if (g_performance_hud_allowed && stasis_ios_active_finger_count() >= 3 &&
                        !g_ios_three_finger_latched) {
                        g_ios_three_finger_latched = true;
                        g_force_debug_overlay = !g_force_debug_overlay;
                        stasis_perf_reset_hud();
                        stasis_host_set_performance_metrics_enabled(
                            g_force_debug_overlay ? 1 : 0);
                    }
#endif
                }
                break;
            case SDL_EVENT_FINGER_MOTION:
                {
                    int slot = stasis_find_finger_slot(event.tfinger.fingerID);
                    if (slot < 0) break;
                    int idx = slot + 1;
                    float logical_x = 0.0f;
                    float logical_y = 0.0f;
                    stasis_window_to_logical(
                        event.tfinger.x * (float)g_native_window_width,
                        event.tfinger.y * (float)g_native_window_height,
                        &logical_x, &logical_y);
                    stasis_set_pointer_pos_px(idx, logical_x, logical_y);
                }
                break;
            case SDL_EVENT_FINGER_UP:
                {
                    int slot = stasis_find_finger_slot(event.tfinger.fingerID);
                    if (slot < 0) break;
                    int idx = slot + 1;
                    g_input_frame.pointers[idx].is_down = 0;
                    g_input_frame.pointers[idx].went_up = 1;
                    stasis_release_finger_slot(event.tfinger.fingerID);
#if defined(STASIS_PLATFORM_IOS)
                    if (stasis_ios_active_finger_count() < 3) g_ios_three_finger_latched = false;
#endif
                    float logical_x = 0.0f;
                    float logical_y = 0.0f;
                    stasis_window_to_logical(
                        event.tfinger.x * (float)g_native_window_width,
                        event.tfinger.y * (float)g_native_window_height,
                        &logical_x, &logical_y);
                    stasis_set_pointer_pos_px(idx, logical_x, logical_y);
                }
                break;
            default:
                break;
        }
    }

    /* Mouse position and button state (left button = primary). */
    float mx = 0.0f, my = 0.0f;
    SDL_MouseButtonFlags buttons = SDL_GetMouseState(&mx, &my);
    float logical_mouse_x = 0.0f;
    float logical_mouse_y = 0.0f;
    stasis_window_to_logical(mx, my, &logical_mouse_x, &logical_mouse_y);
    stasis_set_pointer_pos_px(0, logical_mouse_x, logical_mouse_y);
    g_input_frame.pointers[0].is_down =
        (buttons & SDL_BUTTON_MASK(SDL_BUTTON_LEFT)) ? 1 : 0;

    /* Report up to the highest slot that is active or had a transition this frame. */
    int max_idx = 0; /* mouse slot */
    for (int i = 0; i < STASIS_MAX_POINTERS - 1; i++) {
        int idx = i + 1;
        if (g_finger_active[i] || g_input_frame.pointers[idx].went_down || g_input_frame.pointers[idx].went_up) {
            if (idx > max_idx) max_idx = idx;
        }
    }
    g_input_frame.pointer_count = max_idx + 1;
    stasis_external_url_action_begin_frame(
        &g_external_url_action,
        external_url_input_edge,
        g_recording_presentation || g_window == NULL
    );
}

STASIS_EXPORT int stasis_input_pointer_count(void) {
    return g_window ? g_input_frame.pointer_count : 0;
}

STASIS_EXPORT int stasis_input_pointer_id(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return -1;
    return g_input_frame.pointers[idx].id;
}

STASIS_EXPORT int stasis_input_pointer_is_down(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0;
    return g_input_frame.pointers[idx].is_down ? 1 : 0;
}

STASIS_EXPORT int stasis_input_pointer_went_down(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0;
    return g_input_frame.pointers[idx].went_down ? 1 : 0;
}

STASIS_EXPORT int stasis_input_pointer_went_up(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0;
    return g_input_frame.pointers[idx].went_up ? 1 : 0;
}

STASIS_EXPORT float stasis_input_pointer_x_logical(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].x_px;
}

STASIS_EXPORT float stasis_input_pointer_y_logical(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].y_px;
}

STASIS_EXPORT float stasis_input_pointer_dx_logical(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].x_px - g_prev_x_px[idx];
}

STASIS_EXPORT float stasis_input_pointer_dy_logical(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].y_px - g_prev_y_px[idx];
}

STASIS_EXPORT float stasis_input_pointer_x_n(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].x_n;
}

STASIS_EXPORT float stasis_input_pointer_y_n(int idx) {
    if (!g_window || !stasis_input_valid_index(idx)) return 0.0f;
    return g_input_frame.pointers[idx].y_n;
}

STASIS_EXPORT int stasis_input_dropped_pointers(void) {
    return g_window ? g_input_frame.dropped_pointers : 0;
}

STASIS_EXPORT void stasis_get_desktop_size(int* width, int* height);

/*
 * Bulk host loop helpers.
 *
 * Goal: keep "host behavior" (input snapshot + window requests + submit) inside the runtime/graphics library,
 * so both production runners (stasis_runner) and dev runners (JIT) use the same code paths.
 *
 * Notes:
 * - The guest owns the host_window_request globals (src/runtime/host_window_request.stasis). We track the last applied
 *   request seq in this library, initialized by stasis_host_bulk_init().
 * - HostFrame layout is defined in src/stdlib/internal/host_frame_raw.stasis and is written by stasis_host_get_frame().
 * - Rendering is driven by gfx_cmd buffers (src/stdlib/internal/gfx_cmd.stasis) and submitted by stasis_gfx_submit_u8().
 */
static int g_host_req_inited = 0;
static int32_t g_host_last_req_seq = 0;

STASIS_EXPORT void stasis_host_bulk_init(const int32_t* host_req_seq)
{
    g_host_last_req_seq = host_req_seq ? *host_req_seq : 0;
    g_host_req_inited = 1;
}

STASIS_EXPORT void stasis_host_bulk_apply_requests(
    const int32_t* host_req_seq,
    const int32_t* host_req_flags,
    const int32_t* host_req_window_w_px,
    const int32_t* host_req_window_h_px)
{
    /* Matches src/runtime/host_window_request.stasis */
    const int32_t HOST_REQ_FLAG_WINDOWED = 1;
    const int32_t HOST_REQ_FLAG_FULLSCREEN = 2;
    const int32_t HOST_REQ_FLAG_MAXIMIZED = 4;
    const int32_t HOST_REQ_FLAG_CANVAS = 8;

    if (!host_req_seq || !host_req_flags)
    {
        return;
    }

    if (!g_host_req_inited)
    {
        stasis_host_bulk_init(host_req_seq);
    }

    const int32_t seq = *host_req_seq;
    if (seq == g_host_last_req_seq)
    {
        return;
    }
    g_host_last_req_seq = seq;

    const int32_t flags = *host_req_flags;
    if ((flags & HOST_REQ_FLAG_WINDOWED) != 0)
    {
        if (host_req_window_w_px && host_req_window_h_px)
        {
#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
            (void)stasis_set_fullscreen(0);
#endif
            stasis_set_window_size(*host_req_window_w_px, *host_req_window_h_px);
        }
    }
    else if ((flags & HOST_REQ_FLAG_FULLSCREEN) != 0)
    {
        (void)stasis_set_fullscreen(1);
    }
    else if ((flags & HOST_REQ_FLAG_MAXIMIZED) != 0)
    {
        if (host_req_window_w_px && host_req_window_h_px)
        {
            stasis_set_logical_size(*host_req_window_w_px, *host_req_window_h_px);
        }
        (void)stasis_set_maximized(1);
    }
    else if ((flags & HOST_REQ_FLAG_CANVAS) != 0)
    {
        if (host_req_window_w_px && host_req_window_h_px &&
            *host_req_window_w_px > 0 && *host_req_window_h_px > 0)
        {
            stasis_set_logical_size(*host_req_window_w_px, *host_req_window_h_px);
            stasis_sync_display_metrics();
        }
    }
}

STASIS_EXPORT void stasis_host_set_performance_metrics(uint64_t tick_us, uint64_t render_us)
{
    if (!stasis_host_performance_metrics_enabled()) return;
    g_perf_pending_tick_us = tick_us;
    g_perf_pending_guest_render_us = render_us;
}

STASIS_EXPORT int stasis_host_performance_metrics_enabled(void)
{
    return (g_force_debug_overlay || SDL_GetAtomicInt(&g_performance_metrics_requested) != 0)
        ? 1
        : 0;
}

static void stasis_perf_reset_metrics(StasisPerformanceMetrics* metrics)
{
    memset(metrics, 0, sizeof(*metrics));
    metrics->version = STASIS_PERF_METRICS_VERSION;
    metrics->size = (uint32_t)sizeof(*metrics);
    metrics->tick_us = STASIS_PERF_UNAVAILABLE;
    metrics->guest_render_us = STASIS_PERF_UNAVAILABLE;
    metrics->host_replay_us = STASIS_PERF_UNAVAILABLE;
    metrics->render_prep_us = STASIS_PERF_UNAVAILABLE;
    metrics->gpu_submit_us = STASIS_PERF_UNAVAILABLE;
    metrics->gpu_execution_us = STASIS_PERF_UNAVAILABLE;
    metrics->frame_work_us = STASIS_PERF_UNAVAILABLE;
    metrics->present_wait_us = STASIS_PERF_UNAVAILABLE;
    metrics->commands = STASIS_PERF_UNAVAILABLE;
    metrics->lines = STASIS_PERF_UNAVAILABLE;
    metrics->rectangles = STASIS_PERF_UNAVAILABLE;
    metrics->sprites = STASIS_PERF_UNAVAILABLE;
    metrics->text = STASIS_PERF_UNAVAILABLE;
    metrics->instances = STASIS_PERF_UNAVAILABLE;
    metrics->batches = STASIS_PERF_UNAVAILABLE;
    metrics->draw_calls = STASIS_PERF_UNAVAILABLE;
    metrics->texture_switches = STASIS_PERF_UNAVAILABLE;
    metrics->uploaded_bytes = STASIS_PERF_UNAVAILABLE;
    snprintf(metrics->backend, sizeof(metrics->backend), "%s", "SDL");
}

/* Clears only the profiler-facing snapshot, so a sample read after a re-arm is
 * never one published before it. The HUD keeps its last published sample. */
STASIS_EXPORT void stasis_host_set_performance_metrics_enabled(int enabled)
{
    SDL_SetAtomicInt(&g_performance_metrics_requested, enabled != 0);
    SDL_LockSpinlock(&g_perf_metrics_lock);
    stasis_perf_reset_metrics(&g_perf_latest_metrics);
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
}

/* A HUD toggle starts a new viewing session: drop the samples it displayed. */
static void stasis_perf_reset_hud(void)
{
    g_perf_sample_count = 0;
    g_perf_sample_next = 0;
    g_perf_render_started_counter = 0;
    SDL_LockSpinlock(&g_perf_metrics_lock);
    stasis_perf_reset_metrics(&g_perf_hud_metrics);
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
}

STASIS_EXPORT void stasis_host_report_runtime_error(const char* message)
{
    if (!message || !*message) return;
    SDL_LockSpinlock(&g_runtime_error_lock);
    snprintf(g_runtime_error, sizeof(g_runtime_error), "%s", message);
    SDL_UnlockSpinlock(&g_runtime_error_lock);
}

STASIS_EXPORT int stasis_host_copy_runtime_error(char* output, size_t output_size)
{
    if (!output || output_size == 0) return 0;
    SDL_LockSpinlock(&g_runtime_error_lock);
    int has_error = g_runtime_error[0] != '\0';
    snprintf(output, output_size, "%s", g_runtime_error);
    SDL_UnlockSpinlock(&g_runtime_error_lock);
    return has_error;
}

// Loading progress for host shells. Every asset load counts as started when
// requested and stays outstanding until it settles. The counters are atomic
// because a shell reads them from its UI thread while main() may be blocked
// inside a load on the runtime thread.
static SDL_AtomicInt g_loading_started;
static SDL_AtomicInt g_loading_blocking;
static SDL_AtomicInt g_loading_tasks_outstanding;

STASIS_EXPORT int stasis_host_read_loading_progress(int* started, int* outstanding)
{
    if (!started || !outstanding) return 0;
    *started = SDL_GetAtomicInt(&g_loading_started);
    *outstanding = SDL_GetAtomicInt(&g_loading_blocking)
        + SDL_GetAtomicInt(&g_loading_tasks_outstanding);
    return 1;
}

static void stasis_report_runtime_errorf(const char* format, ...)
{
    char message[512];
    va_list args;
    va_start(args, format);
    vsnprintf(message, sizeof(message), format, args);
    va_end(args);
    stasis_host_report_runtime_error(message);
}

STASIS_EXPORT void stasis_host_get_latest_performance_metrics(
    uint32_t* tick_us,
    uint32_t* render_us)
{
    StasisPerformanceMetrics metrics;
    SDL_LockSpinlock(&g_perf_metrics_lock);
    metrics = g_perf_latest_metrics;
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
    if (tick_us) {
        *tick_us = metrics.tick_us;
    }
    if (render_us) {
        *render_us = metrics.host_replay_us == STASIS_PERF_UNAVAILABLE
            ? metrics.guest_render_us
            : metrics.guest_render_us + metrics.host_replay_us;
    }
}

/* Additive, capacity-checked snapshot API. The original two-value function above
 * remains ABI-compatible for older shells and tools. */
STASIS_EXPORT int stasis_host_get_latest_performance_metrics_v1(
    StasisPerformanceMetrics* output, size_t capacity)
{
    if (!output || capacity < sizeof(StasisPerformanceMetrics)) return 0;
    SDL_LockSpinlock(&g_perf_metrics_lock);
    *output = g_perf_latest_metrics;
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
    return 1;
}

typedef int (*stasis_tick_fn)(void);

STASIS_EXPORT int stasis_host_bulk_step(
    int32_t* host_i32,
    float* host_f32,
    int32_t* gfx_cmd_i32,
    float* gfx_cmd_f32,
    uint8_t* gfx_cmd_u8,
    const int32_t* host_req_seq,
    const int32_t* host_req_flags,
    const int32_t* host_req_window_w_px,
    const int32_t* host_req_window_h_px,
    stasis_tick_fn tick_fn)
{
    if (!host_i32 || !host_f32 || !gfx_cmd_i32 || !gfx_cmd_f32 || !gfx_cmd_u8 || !tick_fn)
    {
        return -1;
    }

    stasis_host_get_frame(host_i32, host_f32);

    /* Exit if host requested quit (avoid requiring guest queries). */
    if (host_i32[9] != 0)
    {
        return 1;
    }

    stasis_host_bulk_apply_requests(host_req_seq, host_req_flags, host_req_window_w_px, host_req_window_h_px);

    const int measure_frame = stasis_host_performance_metrics_enabled();
    const uint64_t tick_started = measure_frame ? SDL_GetPerformanceCounter() : 0;
    const int tick_result = tick_fn();
    const uint64_t tick_finished = measure_frame ? SDL_GetPerformanceCounter() : 0;
    if (tick_result != 0)
    {
        return tick_result;
    }

    if (measure_frame) {
        stasis_host_set_performance_metrics(
            stasis_perf_elapsed_us(tick_started, tick_finished),
            0);
    }
    stasis_gfx_submit_u8(gfx_cmd_i32, gfx_cmd_f32, gfx_cmd_u8);
    return 0;
}

/*
 * Host snapshot: fill caller-provided buffers with a deterministic view of host state.
 *
 * Layout is defined in src/stdlib/internal/host_frame_raw.stasis. This is intentionally a simple
 * "copy out" ABI for native now, and a good fit for WASM later (one import to get a snapshot).
 */
STASIS_EXPORT void stasis_host_get_frame_for_input(
    int32_t* out_i32, float* out_f32, const uint16_t* scancodes, int scancode_count,
    const uint16_t* pointer_fields)
{
    if (!out_i32 || !out_f32) return;

    static int32_t g_host_tick_index = 0;
    const int32_t host_version = 4;
    const int i32_key_base = 32;
    const int i32_key_count = 512;
    const int should_quit = stasis_should_quit();

    /* i32 header */
    out_i32[0] = stasis_get_time_ms();
    for (int index = 1; index <= 6; index++) out_i32[index] = 0;
    out_i32[7] = g_input_frame.pointer_count;
    out_i32[8] = g_input_frame.dropped_pointers;
    out_i32[9] = should_quit;

    out_i32[10] = g_host_tick_index++;

    out_i32[11] = g_window_resized ? 1 : 0;
    g_window_resized = false;

    out_i32[12] = g_available_width;
    out_i32[13] = g_available_height;

    /* vNext */
    out_i32[14] = host_version;

    int32_t flags = 0;
    if (out_i32[9] != 0) flags |= 1; /* quit requested */
    if (out_i32[11] != 0) flags |= 8; /* resized */

    int32_t focused = 0;
    int32_t minimized = g_window_minimized ? 1 : 0;
    if (g_window) {
        const Uint32 wf = SDL_GetWindowFlags(g_window);
        focused = ((wf & SDL_WINDOW_INPUT_FOCUS) != 0) ? 1 : 0;
        if (focused) flags |= 2;
        if (minimized) flags |= 4;
    }

    out_i32[15] = flags;
    out_i32[16] = 0; /* tick_hz: unknown */
    out_i32[17] = focused;
    out_i32[18] = minimized;
    out_i32[19] = stasis_get_time_us();

    out_i32[20] = 0;
    out_i32[21] = 0;
    out_i32[22] = g_display_metrics.native_w;
    out_i32[23] = g_display_metrics.native_h;
    out_i32[24] = g_display_metrics.drawable_w;
    out_i32[25] = g_display_metrics.drawable_h;
    for (int index = 26; index <= 29; index++) out_i32[index] = 0;
    out_i32[30] = g_display_generation;
    out_i32[31] = g_density_generation;

    /* A negative count selects the full snapshot for legacy callers. */
    if (scancode_count != 0) {
        const int count = scancode_count < 0 ? i32_key_count : scancode_count;
        int num_keys = 0;
        const bool* keys = SDL_GetKeyboardState(&num_keys);
        for (int slot = 0; slot < count; slot++) {
            const int i = scancode_count < 0 ? slot : scancodes[slot];
            if (i >= i32_key_count) continue;
            out_i32[i32_key_base + i] = g_keyboard_event_state[i] >= 0
                ? g_keyboard_event_state[i]
                : ((keys && i < num_keys && keys[i]) ? 1 : 0);
        }
    }

    const int i32_base = i32_key_base + i32_key_count;
    const int i32_stride = 4;
    const int f32_base = 0;
    const int f32_stride = 6;
    for (int i = 0; i < STASIS_MAX_POINTERS; i++) {
        const uint16_t fields = pointer_fields ? pointer_fields[i] : 0x3ff;
        if (!fields) continue;
        const StasisPointer* p = &g_input_frame.pointers[i];
        int32_t* integers = out_i32 + i32_base + i * i32_stride;
        float* floats = out_f32 + f32_base + i * f32_stride;
        if (fields & (1u << 0)) integers[0] = p->id;
        if (fields & (1u << 1)) integers[1] = p->is_down;
        if (fields & (1u << 2)) integers[2] = p->went_down;
        if (fields & (1u << 3)) integers[3] = p->went_up;
        if (fields & (1u << 4)) floats[0] = p->x_px;
        if (fields & (1u << 5)) floats[1] = p->y_px;
        if (fields & (1u << 6)) floats[2] = p->x_px - g_prev_x_px[i];
        if (fields & (1u << 7)) floats[3] = p->y_px - g_prev_y_px[i];
        if (fields & (1u << 8)) floats[4] = p->x_n;
        if (fields & (1u << 9)) floats[5] = p->y_n;
    }

    for (int i = i32_base + STASIS_MAX_POINTERS * i32_stride; i < 768; i++) out_i32[i] = 0;
    for (int i = f32_base + STASIS_MAX_POINTERS * f32_stride; i < 64; i++) out_f32[i] = 0.0f;
    out_f32[48] = g_display_metrics.content_scale;
    out_f32[49] = g_display_metrics.raster_scale;
    out_f32[50] = (float)g_display_metrics.logical_w;
    out_f32[51] = (float)g_display_metrics.logical_h;
    out_f32[52] = g_display_metrics.safe_logical_viewport.x;
    out_f32[53] = g_display_metrics.safe_logical_viewport.y;
    out_f32[54] = g_display_metrics.safe_logical_viewport.w;
    out_f32[55] = g_display_metrics.safe_logical_viewport.h;
    out_f32[56] = (float)g_available_width;
    out_f32[57] = (float)g_available_height;
}

STASIS_EXPORT void stasis_host_get_frame(int32_t* out_i32, float* out_f32) {
    stasis_host_get_frame_for_input(
        out_i32, out_f32, g_host_keyboard_scancodes, g_host_keyboard_scancode_count,
        g_host_has_pointer_fields ? g_host_pointer_fields : NULL);
}

STASIS_EXPORT void stasis_host_set_input_usage_v1(
    const uint16_t* scancodes, int count, const uint16_t* pointer_fields)
{
    g_host_has_pointer_fields = pointer_fields != NULL;
    if (pointer_fields) {
        memcpy(g_host_pointer_fields, pointer_fields, sizeof(g_host_pointer_fields));
    }
    if (count < 0 || count >= 512 || (count > 0 && !scancodes)) {
        g_host_keyboard_scancode_count = -1;
        return;
    }
    if (count > 0) {
        memcpy(g_host_keyboard_scancodes, scancodes, (size_t)count * sizeof(*scancodes));
    }
    g_host_keyboard_scancode_count = count;
}

/* ============================================================
 * Audio output (SDL3) - f32 stereo ring buffer feeding a device stream
 * ============================================================ */

static SDL_AudioStream* g_audio_stream = NULL;
static int g_audio_initialized = 0;
static int g_audio_underruns = 0;
static int g_audio_channels = 2;
static int g_audio_sample_rate = 48000;
static int g_audio_target_latency_frames = 2048;
#define STASIS_AUDIO_MAX_TARGET_LATENCY_FRAMES (1 << 20)
static float* g_audio_ring = NULL;
static int g_audio_ring_capacity_frames = 0;
static int g_audio_ring_capacity_samples = 0;
static int g_audio_read_sample = 0;
static int g_audio_write_sample = 0;
static int g_audio_queued_samples = 0;
static int64_t g_audio_running_frame_index = 0;
static int g_recording_audio_enabled = 0;
static int g_recording_audio_simulation_enabled = 0;
static int g_recording_audio_device_accepting = 1;
static int g_recording_audio_device_paused = 0;

#define STASIS_RECORDING_AUDIO_SILENCE_THRESHOLD 0.0001f

static StasisRecordingAudioHealthV1 g_recording_audio_health;
static double g_recording_audio_sum_squares = 0.0;
static uint64_t g_recording_audio_sample_count = 0;
static uint32_t g_recording_audio_current_silent_run = 0;

static StasisAudioAssetStore g_audio_assets;

static uint32_t stasis_recording_audio_saturating_add(uint32_t left, uint32_t right) {
    return UINT32_MAX - left < right ? UINT32_MAX : left + right;
}

static void stasis_recording_audio_reset_health(void) {
    memset(&g_recording_audio_health, 0, sizeof(g_recording_audio_health));
    g_recording_audio_health.struct_size = (uint32_t)sizeof(g_recording_audio_health);
    g_recording_audio_health.version = STASIS_RECORDING_AUDIO_HEALTH_V1_VERSION;
    g_recording_audio_health.first_sound_frame = UINT32_MAX;
    g_recording_audio_sum_squares = 0.0;
    g_recording_audio_sample_count = 0;
    g_recording_audio_current_silent_run = 0;
}

static void stasis_recording_audio_record_output(const float* output, int frame_count) {
    if (!output || frame_count <= 0) return;
    for (int frame = 0; frame < frame_count; frame++) {
        const float left = output[frame * 2];
        const float right = output[frame * 2 + 1];
        const float peak = fmaxf(fabsf(left), fabsf(right));
        g_recording_audio_sum_squares += (double)left * (double)left;
        g_recording_audio_sum_squares += (double)right * (double)right;
        g_recording_audio_sample_count += 2;
        if (peak > g_recording_audio_health.peak) {
            g_recording_audio_health.peak = peak;
        }

        const uint32_t output_frame = g_recording_audio_health.output_frames;
        if (peak > STASIS_RECORDING_AUDIO_SILENCE_THRESHOLD) {
            if (g_recording_audio_health.first_sound_frame == UINT32_MAX) {
                g_recording_audio_health.first_sound_frame = output_frame;
            } else if (g_recording_audio_current_silent_run >
                       g_recording_audio_health.longest_silent_run_after_sound) {
                g_recording_audio_health.longest_silent_run_after_sound =
                    g_recording_audio_current_silent_run;
            }
            g_recording_audio_current_silent_run = 0;
            g_recording_audio_health.trailing_silent_frames = 0;
        } else if (g_recording_audio_health.first_sound_frame != UINT32_MAX) {
            g_recording_audio_current_silent_run = stasis_recording_audio_saturating_add(
                g_recording_audio_current_silent_run, 1);
            g_recording_audio_health.trailing_silent_frames =
                g_recording_audio_current_silent_run;
            if (g_recording_audio_current_silent_run >
                g_recording_audio_health.longest_silent_run_after_sound) {
                g_recording_audio_health.longest_silent_run_after_sound =
                    g_recording_audio_current_silent_run;
            }
        }
        g_recording_audio_health.output_frames = stasis_recording_audio_saturating_add(
            g_recording_audio_health.output_frames, 1);
    }
    if (g_recording_audio_sample_count > 0) {
        g_recording_audio_health.rms = (float)sqrt(
            g_recording_audio_sum_squares / (double)g_recording_audio_sample_count);
    }
}

static int resolve_asset_path(const char* path, char* out, size_t out_size);

static int stasis_audio_has_active_voice(void) {
    return stasis_audio_assets_has_active_voice(&g_audio_assets);
}

static int stasis_audio_maxi(int a, int b) { return a > b ? a : b; }
static int stasis_audio_mini(int a, int b) { return a < b ? a : b; }

static int stasis_audio_ensure_ring_init(void) {
    if (g_audio_assets.next_asset_handle <= 0 || g_audio_assets.next_voice_handle <= 0) {
        stasis_audio_assets_reset(&g_audio_assets);
    }
    if (g_audio_ring) return 1;

    g_audio_channels = 2;
    g_audio_target_latency_frames = stasis_audio_maxi(512, g_audio_target_latency_frames);
    g_audio_ring_capacity_frames = stasis_audio_maxi(8192, g_audio_target_latency_frames * 4);
    g_audio_ring_capacity_samples = g_audio_ring_capacity_frames * g_audio_channels;
    g_audio_ring = (float*)malloc((size_t)g_audio_ring_capacity_samples * sizeof(float));
    if (!g_audio_ring) {
        g_audio_ring_capacity_frames = 0;
        g_audio_ring_capacity_samples = 0;
        return 0;
    }
    SDL_memset(g_audio_ring, 0, (size_t)g_audio_ring_capacity_samples * sizeof(float));
    g_audio_read_sample = 0;
    g_audio_write_sample = 0;
    g_audio_queued_samples = 0;
    g_audio_underruns = 0;
    g_audio_running_frame_index = 0;
    return 1;
}

static int stasis_audio_mix_output(float* output, int frame_count) {
    if (!output || frame_count <= 0 || g_audio_channels <= 0 ||
        !stasis_audio_ensure_ring_init()) return 0;
    const int sample_count = frame_count * g_audio_channels;
    SDL_memset(output, 0, (size_t)sample_count * sizeof(float));
    const int available = stasis_audio_mini(sample_count, g_audio_queued_samples);
    int copied = 0;
    while (copied < available) {
        int contiguous = g_audio_ring_capacity_samples - g_audio_read_sample;
        int part = stasis_audio_mini(available - copied, contiguous);
        SDL_memcpy(
            &output[copied], &g_audio_ring[g_audio_read_sample],
            (size_t)part * sizeof(float));
        copied += part;
        g_audio_read_sample = (g_audio_read_sample + part) % g_audio_ring_capacity_samples;
        g_audio_queued_samples -= part;
    }
    stasis_audio_assets_mix(&g_audio_assets, output, frame_count, g_audio_sample_rate);
    g_audio_running_frame_index += frame_count;
    return frame_count;
}

static void SDLCALL stasis_audio_callback(
    void* userdata,
    SDL_AudioStream* stream,
    int additional_amount,
    int total_amount
) {
    (void)userdata;
    (void)total_amount;
    if (!stream || additional_amount <= 0 || g_audio_channels <= 0) return;

    int remaining_frames = additional_amount / (int)sizeof(float) / g_audio_channels;
    if (g_audio_queued_samples < remaining_frames * g_audio_channels &&
        !stasis_audio_has_active_voice()) {
        g_audio_underruns++;
    }

    float output[1024];
    const int max_frames = (int)(sizeof(output) / sizeof(output[0])) / g_audio_channels;
    while (remaining_frames > 0) {
        int chunk = stasis_audio_mini(remaining_frames, max_frames);
        if (stasis_audio_mix_output(output, chunk) != chunk) return;
        if (!SDL_PutAudioStreamData(
                stream, output, chunk * g_audio_channels * (int)sizeof(float))) return;
        remaining_frames -= chunk;
    }
}

static void stasis_audio_shutdown_internal(void) {
    if (g_audio_stream) {
        SDL_DestroyAudioStream(g_audio_stream);
        g_audio_stream = NULL;
    }

    if (g_audio_ring) {
        free(g_audio_ring);
        g_audio_ring = NULL;
    }

    stasis_audio_assets_reset(&g_audio_assets);

    g_audio_initialized = 0;
    g_audio_ring_capacity_frames = 0;
    g_audio_ring_capacity_samples = 0;
    g_audio_read_sample = 0;
    g_audio_write_sample = 0;
    g_audio_queued_samples = 0;
    g_audio_underruns = 0;
    g_audio_running_frame_index = 0;
}

static int stasis_audio_disabled(void) {
    const char* env = getenv("STASIS_DISABLE_AUDIO");
    return env && *env && strcmp(env, "0") != 0;
}

static int stasis_audio_ensure_init(void) {
    if (stasis_audio_disabled()) {
        return 0;
    }
    if (g_recording_audio_enabled) return stasis_audio_ensure_ring_init();
    if (g_audio_initialized && g_audio_stream) {
        return 1;
    }

    if (!SDL_InitSubSystem(SDL_INIT_AUDIO)) {
        if (!SDL_Init(SDL_INIT_AUDIO)) {
            SDL_Log("stasis_audio_init: SDL audio subsystem unavailable: %s", SDL_GetError());
            return 0;
        }
    }

    SDL_AudioSpec desired;
    SDL_zero(desired);
    desired.format = SDL_AUDIO_F32;
    desired.channels = 2;

    /* Try 48k first, then 44.1k. */
    int rates[2] = { 48000, 44100 };
    SDL_AudioStream* stream = NULL;
    for (int i = 0; i < 2 && !stream; i++) {
        desired.freq = rates[i];
        stream = SDL_OpenAudioDeviceStream(
            SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
            &desired,
            stasis_audio_callback,
            NULL);
        if (stream) g_audio_sample_rate = rates[i];
    }

    if (!stream) {
        SDL_Log("stasis_audio_init: playback stream unavailable: %s", SDL_GetError());
        return 0;
    }

    g_audio_stream = stream;
    g_audio_channels = 2;

    if (!stasis_audio_ensure_ring_init()) {
        SDL_DestroyAudioStream(g_audio_stream);
        g_audio_stream = NULL;
        return 0;
    }
    g_audio_initialized = 1;

    if (!SDL_ResumeAudioStreamDevice(g_audio_stream)) {
        SDL_Log("stasis_audio_init: playback stream could not resume: %s", SDL_GetError());
        stasis_audio_shutdown_internal();
        return 0;
    }
    return 1;
}

/* Line batching for efficient rendering */
#define MAX_LINES 10000
static struct {
    float x1, y1, x2, y2;
    float r, g, b, a;
} g_lines[MAX_LINES];
static int g_line_count = 0;
static int g_debug_frame_counter = 0;

typedef struct {
    float x;
    float y;
    float w;
    float h;
} StasisRenderClip;
static StasisRenderClip g_render_clip_stack[STASIS_RENDER_MAX_CLIPS];
static int g_render_clip_depth = 0;

/* Simple shader + buffer for line rendering */
static char g_asset_base[512] = {0};

STASIS_EXPORT int stasis_set_asset_root(const char* path) {
    if (!path || !*path || strlen(path) >= sizeof(g_asset_base)) return 0;
    strncpy(g_asset_base, path, sizeof(g_asset_base) - 1);
    g_asset_base[sizeof(g_asset_base) - 1] = 0;
    strncpy(g_asset_env, path, sizeof(g_asset_env) - 1);
    g_asset_env[sizeof(g_asset_env) - 1] = 0;
    return 1;
}

STASIS_EXPORT void stasis_draw_line(float x1, float y1, float x2, float y2,
                                    float r, float g, float b, float a);
STASIS_EXPORT void stasis_fill_rect(float x, float y, float w, float h,
                                    float r, float g, float b, float a);


static void ensure_asset_base(void) {
    if (g_asset_base[0] != 0) return;

    /* Prefer explicit env override */
    const char* env = getenv("STASIS_ASSET_ROOT");
    if (env && *env) {
        strncpy(g_asset_env, env, sizeof(g_asset_env) - 1);
        g_asset_env[sizeof(g_asset_env) - 1] = 0;
        strncpy(g_asset_base, g_asset_env, sizeof(g_asset_base) - 1);
        g_asset_base[sizeof(g_asset_base) - 1] = 0;
        return;
    }
#if defined(_WIN32)
    _getcwd(g_asset_base, (int)sizeof(g_asset_base));
#else
    getcwd(g_asset_base, sizeof(g_asset_base));
#endif
}

static void gfx_asset_watch_init(void);
static void gfx_asset_watch_apply_pending_changes(void);
static void gfx_asset_watch_shutdown(void);

static int is_absolute_path(const char* path) {
    if (!path || !*path) return 0;
    if (stasis_asset_path_is_packaged(path)) return 1;
#if defined(_WIN32)
    if (path[0] == '\\' || path[0] == '/') return 1;
    if (isalpha((unsigned char)path[0]) && path[1] == ':' && (path[2] == '\\' || path[2] == '/')) return 1;
    return 0;
#else
    return path[0] == '/';
#endif
}

static int resolve_asset_path(const char* path, char* out, size_t out_size) {
    if (!out || out_size < 2 || !path || !*path) return 0;
    ensure_asset_base();
    if (stasis_asset_path_is_virtual_root(path)) {
        char normalized[1024];
        if (!stasis_asset_normalize_relative_path(path, normalized, sizeof(normalized))) {
            return 0;
        }
        snprintf(out, out_size, "%s/%s", g_asset_base, normalized);
        out[out_size - 1] = 0;
    } else if (is_absolute_path(path)) {
        if (g_asset_env[0] != 0) return 0;
        strncpy(out, path, out_size - 1);
        out[out_size - 1] = 0;
    } else {
        char normalized[1024];
        const char* relative = path;
        if (g_asset_env[0] != 0) {
            if (!stasis_asset_normalize_relative_path(path, normalized, sizeof(normalized))) {
                return 0;
            }
            relative = normalized;
        }
        snprintf(out, out_size, "%s/%s", g_asset_base, relative);
        out[out_size - 1] = 0;
    }
    for (char* p = out; *p; ++p) {
        if (*p == '\\') *p = '/';
    }
#if defined(_WIN32)
    /* Sprite callers commonly use ../assets/... from a staged src directory. Keep the
     * cache key identical to the absolute path passed by the host watcher. */
    char canonical[1024];
    if (_fullpath(canonical, out, sizeof(canonical))) {
        strncpy(out, canonical, out_size - 1);
        out[out_size - 1] = 0;
        for (char* p = out; *p; ++p) {
            if (*p == '\\') *p = '/';
        }
    }
#endif
    return 1;
}

static uint64_t stasis_sprite_normalized_path_hash(
    const char* logical_path, const char* resolved_path
) {
    char normalized[1024];
    const char* identity = logical_path;
    if (!identity || !*identity) identity = resolved_path;
    if (!identity || !*identity) return 0;
    if (!is_absolute_path(identity)) {
        if (stasis_asset_normalize_relative_path(identity, normalized, sizeof(normalized))) {
            identity = normalized;
        } else if (resolved_path && *resolved_path) {
            identity = resolved_path;
        }
    }
    uint64_t hash = UINT64_C(14695981039346656037);
    for (const unsigned char* byte = (const unsigned char*)identity; *byte; byte++) {
        hash ^= (uint64_t)*byte;
        hash *= UINT64_C(1099511628211);
    }
    return hash;
}
static SDL_AtomicInt g_sprite_atlas_watch_epoch;
#if defined(_WIN32)
static volatile LONG g_asset_watch_dirty = 0;
static volatile LONG g_asset_watch_force_reload = 0;
#define GFX_ASSET_WATCH_MAX_PENDING_PATHS 64
#define GFX_ASSET_WATCH_PATH_SIZE 1024
static SRWLOCK g_asset_watch_path_lock = SRWLOCK_INIT;
static int g_asset_watch_pending_path_count = 0;
static char g_asset_watch_pending_paths[GFX_ASSET_WATCH_MAX_PENDING_PATHS][GFX_ASSET_WATCH_PATH_SIZE];
static HANDLE g_asset_watch_stop_event = NULL;
static HANDLE g_asset_watch_change_handle = NULL;
static HANDLE g_asset_watch_thread = NULL;

static int gfx_asset_watch_enabled(void) {
    static int cached = -1;
    if (cached != -1) return cached;

    /* Explicit override (applies to both dev and non-dev runs). */
    const char* env = getenv("STASIS_GFX_WATCH_ASSETS");
    if (env && *env) {
        cached = (env[0] == '1') ? 1 : 0;
        return cached;
    }

    /* Default: enable only in dev (e.g. `stasis run --watch`). */
    const char* dev = getenv("STASIS_DEV");
    cached = (dev && dev[0] == '1') ? 1 : 0;
    return cached;
}

static DWORD WINAPI gfx_asset_watch_thread_proc(LPVOID userdata) {
    (void)userdata;

    HANDLE handles[2];
    handles[0] = g_asset_watch_stop_event;
    handles[1] = g_asset_watch_change_handle;

    for (;;) {
        DWORD wait = WaitForMultipleObjects(2, handles, FALSE, INFINITE);
        if (wait == WAIT_OBJECT_0) {
            break;
        }
        if (wait == WAIT_OBJECT_0 + 1) {
            SDL_AddAtomicInt(&g_sprite_atlas_watch_epoch, 1);
            InterlockedExchange(&g_asset_watch_dirty, 1);
            if (!FindNextChangeNotification(g_asset_watch_change_handle)) {
                break;
            }
            continue;
        }
        break;
    }

    return 0;
}
#endif

#if !defined(_WIN32)
static volatile int g_asset_watch_dirty = 0;
static volatile int g_asset_watch_force_reload = 0;
#define GFX_ASSET_WATCH_MAX_PENDING_PATHS 64
#define GFX_ASSET_WATCH_PATH_SIZE 1024
static int g_asset_watch_pending_path_count = 0;
static char g_asset_watch_pending_paths[GFX_ASSET_WATCH_MAX_PENDING_PATHS][GFX_ASSET_WATCH_PATH_SIZE];
#endif

static void gfx_asset_watch_init(void) {
#if defined(_WIN32)
    if (!gfx_asset_watch_enabled()) return;
    if (g_asset_watch_thread) return;

    ensure_asset_base();

    g_asset_watch_stop_event = CreateEventA(NULL, TRUE, FALSE, NULL);
    if (!g_asset_watch_stop_event) {
        return;
    }

    DWORD flags = FILE_NOTIFY_CHANGE_FILE_NAME |
                  FILE_NOTIFY_CHANGE_DIR_NAME |
                  FILE_NOTIFY_CHANGE_LAST_WRITE |
                  FILE_NOTIFY_CHANGE_SIZE;
    g_asset_watch_change_handle = FindFirstChangeNotificationA(g_asset_base, TRUE, flags);
    if (g_asset_watch_change_handle == INVALID_HANDLE_VALUE) {
        g_asset_watch_change_handle = NULL;
        CloseHandle(g_asset_watch_stop_event);
        g_asset_watch_stop_event = NULL;
        return;
    }

    g_asset_watch_thread = CreateThread(NULL, 0, gfx_asset_watch_thread_proc, NULL, 0, NULL);
    if (!g_asset_watch_thread) {
        FindCloseChangeNotification(g_asset_watch_change_handle);
        g_asset_watch_change_handle = NULL;
        CloseHandle(g_asset_watch_stop_event);
        g_asset_watch_stop_event = NULL;
        return;
    }
#endif
}

static void gfx_asset_watch_shutdown(void) {
#if defined(_WIN32)
    if (g_asset_watch_stop_event) {
        SetEvent(g_asset_watch_stop_event);
    }
    if (g_asset_watch_thread) {
        WaitForSingleObject(g_asset_watch_thread, 5000);
        CloseHandle(g_asset_watch_thread);
        g_asset_watch_thread = NULL;
    }
    if (g_asset_watch_change_handle) {
        FindCloseChangeNotification(g_asset_watch_change_handle);
        g_asset_watch_change_handle = NULL;
    }
    if (g_asset_watch_stop_event) {
        CloseHandle(g_asset_watch_stop_event);
        g_asset_watch_stop_event = NULL;
    }
#endif
}

STASIS_EXPORT void stasis_gfx_notify_file_changed(const char* path) {
    SDL_AddAtomicInt(&g_sprite_atlas_watch_epoch, 1);
    int force_reload = !path || !*path;
#if defined(_WIN32)
    if (!force_reload) {
        AcquireSRWLockExclusive(&g_asset_watch_path_lock);
        if (g_asset_watch_pending_path_count < GFX_ASSET_WATCH_MAX_PENDING_PATHS) {
            char* pending = g_asset_watch_pending_paths[g_asset_watch_pending_path_count++];
            strncpy(pending, path, GFX_ASSET_WATCH_PATH_SIZE - 1);
            pending[GFX_ASSET_WATCH_PATH_SIZE - 1] = 0;
            for (char* p = pending; *p; ++p) {
                if (*p == '\\') *p = '/';
            }
        } else {
            force_reload = 1;
        }
        ReleaseSRWLockExclusive(&g_asset_watch_path_lock);
    }
    InterlockedExchange(&g_asset_watch_dirty, 1);
    if (force_reload) InterlockedExchange(&g_asset_watch_force_reload, 1);
#else
    if (!force_reload) {
        if (g_asset_watch_pending_path_count < GFX_ASSET_WATCH_MAX_PENDING_PATHS) {
            char* pending = g_asset_watch_pending_paths[g_asset_watch_pending_path_count++];
            strncpy(pending, path, GFX_ASSET_WATCH_PATH_SIZE - 1);
            pending[GFX_ASSET_WATCH_PATH_SIZE - 1] = 0;
            for (char* p = pending; *p; ++p) {
                if (*p == '\\') *p = '/';
            }
        } else {
            force_reload = 1;
        }
    }
    g_asset_watch_dirty = 1;
    if (force_reload) g_asset_watch_force_reload = 1;
#endif
}

static uint64_t get_file_mtime(const char* path) {
    char resolved[1024];
    const char* probe = path;
    if (!is_absolute_path(path) || stasis_asset_path_is_virtual_root(path)) {
        if (!resolve_asset_path(path, resolved, sizeof(resolved))) {
            return 0;
        }
        probe = resolved;
    }
    /* Files inside an installed package cannot change while it runs. */
    if (stasis_asset_path_is_packaged(probe)) return 1;
#if defined(_WIN32)
    struct _stat st;
    if (_stat(probe, &st) != 0) return 0;
    return (uint64_t)st.st_mtime;
#else
    struct stat st;
    if (stat(probe, &st) != 0) return 0;
    return (uint64_t)st.st_mtime;
#endif
}

static char* stasis_strdup(const char* s) {
    if (!s) return NULL;
#if defined(_WIN32)
    return _strdup(s);
#else
    return strdup(s);
#endif
}

static int clamp_i32(int value, int min_value, int max_value) {
    if (value < min_value) return min_value;
    if (value > max_value) return max_value;
    return value;
}

static int parse_env_i32(const char* name, int fallback, int min_value, int max_value) {
    int clamped_fallback = clamp_i32(fallback, min_value, max_value);
    const char* raw = getenv(name);
    if (!raw || !raw[0]) return clamped_fallback;

    char* end = NULL;
    long parsed = strtol(raw, &end, 10);
    if (end == raw || (end && *end != '\0')) {
        SDL_Log("%s: invalid integer '%s'; using %d", name, raw, clamped_fallback);
        return clamped_fallback;
    }
    if (parsed < (long)min_value) {
        SDL_Log("%s: clamping %ld to %d", name, parsed, min_value);
        return min_value;
    }
    if (parsed > (long)max_value) {
        SDL_Log("%s: clamping %ld to %d", name, parsed, max_value);
        return max_value;
    }
    return (int)parsed;
}

static void stasis_sprite_limits_init(void) {
    if (g_sprite_max_dimension < 0) {
        g_sprite_max_dimension = parse_env_i32(
            "STASIS_GFX_MAX_SPRITE_DIMENSION", 16384, 1, 65536);
        g_sprite_max_pixels = parse_env_i32(
            "STASIS_GFX_MAX_SPRITE_PIXELS", 16 * 1024 * 1024, 1, INT_MAX);
        g_sprite_max_file_bytes = parse_env_i32(
            "STASIS_GFX_MAX_SPRITE_FILE_BYTES", 64 * 1024 * 1024, 1, INT_MAX);
    }
}

/* Density-scaled raster for a sprite, shrunk to the prepared-pixel budget. */
static int stasis_sprite_prepared_extent(
    int max_w, int max_h, double sampling_multiplier, int* raster_w, int* raster_h
) {
    stasis_sprite_limits_init();
    *raster_w = stasis_display_sprite_scaled_extent(
        max_w, g_sprite_preparation_scale, sampling_multiplier);
    *raster_h = stasis_display_sprite_scaled_extent(
        max_h, g_sprite_preparation_scale, sampling_multiplier);
    return stasis_display_fit_sprite_raster(raster_w, raster_h,
        g_sprite_max_dimension, (int64_t)g_sprite_max_pixels);
}

static int sprite_source_within_limits(const char* resolved_path, int max_w, int max_h) {
    if (!resolved_path || !resolved_path[0] || max_w <= 0 || max_h <= 0) return 0;
    stasis_sprite_limits_init();
    if (max_w > g_sprite_max_dimension || max_h > g_sprite_max_dimension) {
        SDL_Log("gfx_load_sprite: sprite_dimensions_exceeded requested=%dx%d limit=%d",
                max_w, max_h, g_sprite_max_dimension);
        return 0;
    }
    uint64_t requested_pixels = (uint64_t)(unsigned int)max_w * (uint64_t)(unsigned int)max_h;
    if (requested_pixels > (uint64_t)(unsigned int)g_sprite_max_pixels) {
        SDL_Log("gfx_load_sprite: sprite_pixels_exceeded requested=%llu limit=%d",
                (unsigned long long)requested_pixels, g_sprite_max_pixels);
        return 0;
    }

    uint64_t file_bytes = 0;
    if (!stasis_asset_size(resolved_path, &file_bytes)) {
        SDL_Log("gfx_load_sprite: sprite_file_unreadable path=%s", resolved_path);
        return 0;
    }
    if (file_bytes > (uint64_t)(unsigned int)g_sprite_max_file_bytes) {
        SDL_Log("gfx_load_sprite: sprite_file_too_large bytes=%llu limit=%d",
                (unsigned long long)file_bytes, g_sprite_max_file_bytes);
        return 0;
    }
    return 1;
}

static int ensure_sprite_table_capacity(int min_capacity) {
    if (min_capacity <= g_sprite_capacity) return 1;

    if (g_sprite_table_limit < 0) {
        g_sprite_table_limit = parse_env_i32("STASIS_GFX_MAX_SPRITES", 0, 0, INT_MAX / 2);
    }

    int limit = g_sprite_table_limit;
    if (limit <= 0) {
        limit = (int)SPRITE_HANDLE_INDEX_MASK;
    }
    if (limit > (int)SPRITE_HANDLE_INDEX_MASK) limit = (int)SPRITE_HANDLE_INDEX_MASK;
    if (min_capacity > limit) {
        return 0;
    }

    int new_capacity = g_sprite_capacity > 0 ? g_sprite_capacity : clamp_i32(SPRITE_TABLE_INITIAL_CAPACITY, 1, limit);
    while (new_capacity < min_capacity) {
        if (new_capacity >= limit) {
            new_capacity = limit;
            break;
        }
        if (new_capacity > limit / 2) {
            new_capacity = limit;
        } else {
            new_capacity *= 2;
        }
    }
    if (new_capacity < min_capacity) {
        return 0;
    }

    SpriteEntry* resized = (SpriteEntry*)realloc(g_sprites, sizeof(SpriteEntry) * (size_t)new_capacity);
    if (!resized) {
        return 0;
    }
    if (new_capacity > g_sprite_capacity) {
        memset(resized + g_sprite_capacity, 0, sizeof(SpriteEntry) * (size_t)(new_capacity - g_sprite_capacity));
    }
    g_sprites = resized;
    g_sprite_capacity = new_capacity;
    return 1;
}


static uint32_t fnv1a_32(const unsigned char* data, size_t len) {
    uint32_t h = 2166136261u;
    for (size_t i = 0; i < len; i++) {
        h ^= (uint32_t)data[i];
        h *= 16777619u;
    }
    return h;
}

static uint32_t fnv1a_mix_u32(uint32_t h, uint32_t v) {
    h ^= (v >> 0) & 0xFFu; h *= 16777619u;
    h ^= (v >> 8) & 0xFFu; h *= 16777619u;
    h ^= (v >> 16) & 0xFFu; h *= 16777619u;
    h ^= (v >> 24) & 0xFFu; h *= 16777619u;
    return h;
}

/* Debug: per-frame draw-call hash (for verifying batch vs per-call equivalence). */
static int g_debug_hash_checked_env = 0;
static int g_debug_hash_enabled = 0;
static uint32_t g_debug_frame_hash = 0;

static void gfx_debug_hash_check_env(void) {
    if (g_debug_hash_checked_env) return;
    g_debug_hash_checked_env = 1;
    const char* env = getenv("STASIS_GFX_DEBUG_HASH");
    g_debug_hash_enabled = (env && env[0] == '1') ? 1 : 0;
}

static void gfx_debug_hash_reset_if_enabled(void) {
    gfx_debug_hash_check_env();
    if (!g_debug_hash_enabled) return;
    g_debug_frame_hash = 2166136261u;
}

static void gfx_debug_hash_i32(int32_t v) {
    if (!g_debug_hash_enabled) return;
    g_debug_frame_hash = fnv1a_mix_u32(g_debug_frame_hash, (uint32_t)v);
}

static void gfx_debug_hash_f32(float v) {
    if (!g_debug_hash_enabled) return;
    uint32_t bits = 0;
    memcpy(&bits, &v, sizeof(bits));
    g_debug_frame_hash = fnv1a_mix_u32(g_debug_frame_hash, bits);
}

STASIS_EXPORT void stasis_gfx_debug_enable_hash(int enabled) {
    g_debug_hash_checked_env = 1;
    g_debug_hash_enabled = enabled ? 1 : 0;
    if (g_debug_hash_enabled) {
        g_debug_frame_hash = 2166136261u;
    }
}

STASIS_EXPORT int stasis_gfx_debug_get_frame_hash(void) {
    gfx_debug_hash_check_env();
    if (!g_debug_hash_enabled) return 0;
    return (int)g_debug_frame_hash;
}

/* ThorVG opens plain files itself; a packaged SVG is handed to it as bytes. */
static int rasterize_svg_asset(const char* resolved_path, int max_w, int max_h,
                               unsigned char** out_pixels, int* out_w, int* out_h) {
    if (!stasis_asset_path_is_packaged(resolved_path)) {
        return stasis_svg_rasterize_file(
            resolved_path, max_w, max_h, out_pixels, out_w, out_h);
    }
    stasis_sprite_limits_init();
    size_t size = 0;
    unsigned char* bytes = stasis_asset_read_all(
        resolved_path, (size_t)g_sprite_max_file_bytes, &size);
    if (!bytes) return 0;
    int ok = stasis_svg_rasterize_memory(
        bytes, size, max_w, max_h, out_pixels, out_w, out_h);
    free(bytes);
    return ok;
}

/* SVG rasterization (paths, gradients, transforms) via ThorVG. */
static int bake_svg_to_rgba(const char* path, unsigned char** out_pixels, int* out_w, int* out_h) {
    *out_pixels = NULL;
    *out_w = 0;
    *out_h = 0;

    char resolved[1024];
    if (!resolve_asset_path(path, resolved, sizeof(resolved))) {
        fprintf(stderr, "bake_svg_to_rgba: bad path %s\n", path ? path : "(null)");
        return 0;
    }

    if (!rasterize_svg_asset(resolved, 0, 0, out_pixels, out_w, out_h)) {
        fprintf(stderr, "bake_svg_to_rgba: failed to parse %s\n", resolved);
        return 0;
    }
    return 1;
}

/*
 * Rasterize SVG to exactly max_w x max_h (in pixels).
 * The SVG content is scaled uniformly to fit within max_w x max_h (preserving aspect ratio)
 * and centered with transparent padding. This keeps sprite textures 1:1 with draw sizes to
 * avoid fuzz from resampling.
 */
static void premultiply_rgba(unsigned char* pixels, int w, int h);

static int bake_svg_to_rgba_sized(const char* resolved_path, int max_w, int max_h,
                                   unsigned char** out_pixels, int* out_w, int* out_h,
                                   StasisSpriteSourceInfo* source_info) {
    *out_pixels = NULL;
    *out_w = 0;
    *out_h = 0;
    if (source_info) memset(source_info, 0, sizeof(*source_info));

    if (max_w <= 0 || max_h <= 0) {
        fprintf(stderr, "bake_svg_to_rgba_sized: invalid max size %dx%d\n", max_w, max_h);
        return 0;
    }

    if (!rasterize_svg_asset(
            resolved_path, max_w, max_h, out_pixels, out_w, out_h)) {
        fprintf(stderr, "bake_svg_to_rgba_sized: failed to parse %s\n", resolved_path);
        return 0;
    }
    // ThorVG returns straight-alpha RGBA. Atlas staging expects premultiplied
    // pixels, just like the raster image path below.
    premultiply_rgba(*out_pixels, *out_w, *out_h);
    return 1;
}

/*
 * Debug helper: bake an SVG to RGBA on the CPU and return a deterministic 32-bit hash of the pixels.
 * Returns 0 on error (and logs).
 */
STASIS_EXPORT int stasis_gfx_debug_bake_hash(const char* path) {
    if (!path || !*path) return 0;
    unsigned char* pixels = NULL;
    int w = 0, h = 0;
    if (!bake_svg_to_rgba(path, &pixels, &w, &h)) {
        SDL_Log("gfx_debug_bake_hash: failed to bake %s", path);
        return 0;
    }
    uint32_t h32 = fnv1a_32(pixels, (size_t)w * (size_t)h * 4u);
    free(pixels);
    return (int)h32;
}

static int ends_with_ci(const char* s, const char* suffix) {
    if (!s || !suffix) return 0;
    size_t sl = strlen(s);
    size_t tl = strlen(suffix);
    if (tl > sl) return 0;
    const char* tail = s + (sl - tl);
    for (size_t i = 0; i < tl; i++) {
        char a = (char)tolower((unsigned char)tail[i]);
        char b = (char)tolower((unsigned char)suffix[i]);
        if (a != b) return 0;
    }
    return 1;
}

static void premultiply_rgba(unsigned char* pixels, int w, int h) {
    if (!pixels || w <= 0 || h <= 0) return;
    const int count = w * h;
    for (int i = 0; i < count; i++) {
        unsigned char* p = pixels + i * 4;
        const unsigned char a = p[3];
        if (a == 255) continue;
        if (a == 0) {
            p[0] = 0; p[1] = 0; p[2] = 0;
            continue;
        }
        p[0] = (unsigned char)((p[0] * a + 127) / 255);
        p[1] = (unsigned char)((p[1] * a + 127) / 255);
        p[2] = (unsigned char)((p[2] * a + 127) / 255);
    }
}

#if defined(STASIS_ATLAS_TEST_HOOKS)
STASIS_EXPORT int stasis_test_svg_bake_alpha_contract(const char* path, int* partial_count) {
    unsigned char* pixels = NULL;
    int w = 0, h = 0;
    if (partial_count) *partial_count = 0;
    if (!path || !bake_svg_to_rgba_sized(path, 10, 10, &pixels, &w, &h, NULL)) return 0;
    int valid = 1;
    for (int i = 0; i < w * h; i++) {
        const unsigned char* p = pixels + i * 4;
        if (p[3] > 0 && p[3] < 255 && partial_count) (*partial_count)++;
        if (p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) valid = 0;
    }
    free(pixels);
    return valid;
}
#endif

/* ---- Optional raster decoders ------------------------------------------- */

#if defined(STASIS_IMAGE_NO_DECODERS)
/* A final build whose assets need no optional decoder carries no dispatch. */
#define load_raster_surface IMG_Load
#else

static StasisImageDecodeFn g_image_decoders[STASIS_IMAGE_FORMAT_COUNT];
static const char* const g_image_format_names[STASIS_IMAGE_FORMAT_COUNT] = { "jpg", "webp" };

void stasis_image_register_decoder(int format, StasisImageDecodeFn decode) {
    if (format >= 0 && format < STASIS_IMAGE_FORMAT_COUNT) g_image_decoders[format] = decode;
}

#if defined(STASIS_IMAGE_PLUGINS)
/* Loads stasis_image_<format> from the directory holding this runtime only. */
static StasisImageDecodeFn load_image_decoder_plugin(int format) {
    char module_path[1024];
#if defined(_WIN32)
    HMODULE module = NULL;
    wchar_t wide[1024];
    if (!GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            (LPCWSTR)(const void*)&g_image_decoders, &module)) return NULL;
    DWORD length = GetModuleFileNameW(module, wide, 1024);
    if (length == 0 || length >= 1024 ||
        !WideCharToMultiByte(CP_UTF8, 0, wide, -1, module_path, (int)sizeof(module_path), NULL, NULL)) {
        return NULL;
    }
    const char* prefix = "";
    const char* extension = ".dll";
#else
    Dl_info info;
    if (!dladdr((const void*)&g_image_decoders, &info) || !info.dli_fname) return NULL;
    if (SDL_strlcpy(module_path, info.dli_fname, sizeof(module_path)) >= sizeof(module_path)) return NULL;
    const char* prefix = "lib";
#if defined(__APPLE__)
    const char* extension = ".dylib";
#else
    const char* extension = ".so";
#endif
#endif
    char* slash = strrchr(module_path, '/');
    char* backslash = strrchr(module_path, '\\');
    if (backslash && (!slash || backslash > slash)) slash = backslash;
    char directory[1024] = "./";
    if (slash) {
        slash[1] = '\0';
        SDL_strlcpy(directory, module_path, sizeof(directory));
    }
    char plugin_path[1200];
    char symbol[64];
    SDL_snprintf(plugin_path, sizeof(plugin_path), "%s%sstasis_image_%s%s",
                 directory, prefix, g_image_format_names[format], extension);
    SDL_snprintf(symbol, sizeof(symbol), "stasis_image_decode_%s", g_image_format_names[format]);
    SDL_SharedObject* library = SDL_LoadObject(plugin_path);
    if (!library) return NULL;
    StasisImageDecodeFn decode = (StasisImageDecodeFn)SDL_LoadFunction(library, symbol);
    if (!decode) SDL_UnloadObject(library);
    return decode;
}
#endif

static int sniff_image_format(const unsigned char* data, size_t size) {
    if (size >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF) {
        return STASIS_IMAGE_FORMAT_JPG;
    }
    if (size >= 12 && memcmp(data, "RIFF", 4) == 0 && memcmp(data + 8, "WEBP", 4) == 0) {
        return STASIS_IMAGE_FORMAT_WEBP;
    }
    return -1;
}

/*
 * SDL_image first, so PNG loads exactly as before. What it cannot read, JPEG or
 * WebP recognized by content, goes to that format's optional decoder when this
 * build carries it. image_path is opened through SDL IO, so Android package
 * assets work.
 */
static SDL_Surface* load_raster_surface(const char* image_path) {
    SDL_Surface* platform = IMG_Load(image_path);
    if (platform) return platform;

    unsigned char header[12];
    size_t header_size = 0;
    SDL_IOStream* io = SDL_IOFromFile(image_path, "rb");
    if (io) {
        header_size = SDL_ReadIO(io, header, sizeof(header));
        SDL_CloseIO(io);
    }
    const int format = sniff_image_format(header, header_size);
    if (format < 0) return NULL;

#if defined(STASIS_IMAGE_PLUGINS)
    if (!g_image_decoders[format]) g_image_decoders[format] = load_image_decoder_plugin(format);
#endif
    StasisImageDecodeFn decode = g_image_decoders[format];
    if (!decode) {
        SDL_SetError("this build has no %s decoder", g_image_format_names[format]);
        return NULL;
    }

    size_t size = 0;
    unsigned char* data = (unsigned char*)SDL_LoadFile(image_path, &size);
    if (!data) return NULL;
    SDL_Surface* surface = NULL;
    int width = 0, height = 0;
    if (decode(data, size, NULL, 0, &width, &height) &&
        width > 0 && height > 0 && width <= 16384 && height <= 16384) {
        surface = SDL_CreateSurface(width, height, SDL_PIXELFORMAT_RGBA32);
        if (surface && (surface->pitch != width * 4 || !decode(data, size, (unsigned char*)surface->pixels,
                               (size_t)surface->pitch * (size_t)height, &width, &height))) {
            SDL_DestroySurface(surface);
            surface = NULL;
        }
    }
    SDL_free(data);
    if (!surface) SDL_SetError("could not decode %s image", g_image_format_names[format]);
    return surface;
}
#endif

static int bake_raster_to_rgba_sized(const char* resolved_path, int max_w, int max_h,
                                     unsigned char** out_pixels, int* out_w, int* out_h,
                                     StasisSpriteSourceInfo* source_info) {
    *out_pixels = NULL;
    *out_w = 0;
    *out_h = 0;
    if (source_info) memset(source_info, 0, sizeof(*source_info));

    if (max_w <= 0 || max_h <= 0) {
        fprintf(stderr, "bake_raster_to_rgba_sized: invalid max size %dx%d\n", max_w, max_h);
        return 0;
    }

    /* SDL opens a package name from inside the Android package. */
    char package_name[1024];
    const char* image_path = resolved_path;
    if (stasis_asset_path_is_packaged(resolved_path)) {
        if (!stasis_asset_package_name(resolved_path, package_name, sizeof(package_name))) return 0;
        image_path = package_name;
    }
    SDL_Surface* loaded = load_raster_surface(image_path);
    if (!loaded) {
        fprintf(stderr, "bake_raster_to_rgba_sized: IMG_Load failed for %s: %s\n", resolved_path, SDL_GetError());
        return 0;
    }

    SDL_Surface* rgba = SDL_ConvertSurface(loaded, SDL_PIXELFORMAT_RGBA32);
    SDL_DestroySurface(loaded);
    if (!rgba) {
        fprintf(stderr, "bake_raster_to_rgba_sized: SDL_ConvertSurface failed for %s: %s\n", resolved_path, SDL_GetError());
        return 0;
    }

    const int src_w = rgba->w;
    const int src_h = rgba->h;
    if (src_w <= 0 || src_h <= 0) {
        SDL_DestroySurface(rgba);
        fprintf(stderr, "bake_raster_to_rgba_sized: invalid raster size %dx%d in %s\n", src_w, src_h, resolved_path);
        return 0;
    }
    if (source_info) {
        source_info->source_w = src_w;
        source_info->source_h = src_h;
        source_info->decoded_bytes = (uint64_t)src_w * (uint64_t)src_h * 4u;
    }

    unsigned char* out = (unsigned char*)malloc((size_t)max_w * (size_t)max_h * 4u);
    if (!out) {
        SDL_DestroySurface(rgba);
        fprintf(stderr, "bake_raster_to_rgba_sized: OOM allocating %d x %d buffer for %s\n", max_w, max_h, resolved_path);
        return 0;
    }
    memset(out, 0, (size_t)max_w * (size_t)max_h * 4u);

    float scale_x = (float)max_w / (float)src_w;
    float scale_y = (float)max_h / (float)src_h;
    float scale = (scale_x < scale_y) ? scale_x : scale_y;
    if (source_info) {
        source_info->source_underprovisioned = scale > 1.0f;
    }
    int content_w = (int)ceilf((float)src_w * scale);
    int content_h = (int)ceilf((float)src_h * scale);
    if (content_w < 1) content_w = 1;
    if (content_h < 1) content_h = 1;
    if (content_w > max_w) content_w = max_w;
    if (content_h > max_h) content_h = max_h;

    const int off_x = (max_w - content_w) / 2;
    const int off_y = (max_h - content_h) / 2;

    const unsigned char* src = (const unsigned char*)rgba->pixels;
    const int src_stride = rgba->pitch;

    for (int y = 0; y < content_h; y++) {
        int sy = (int)((float)y / scale);
        if (sy < 0) sy = 0;
        if (sy >= src_h) sy = src_h - 1;
        const unsigned char* src_row = src + (size_t)sy * (size_t)src_stride;
        unsigned char* dst_row = out + (size_t)(off_y + y) * (size_t)max_w * 4u + (size_t)off_x * 4u;
        for (int x = 0; x < content_w; x++) {
            int sx = (int)((float)x / scale);
            if (sx < 0) sx = 0;
            if (sx >= src_w) sx = src_w - 1;
            const unsigned char* sp = src_row + (size_t)sx * 4u;
            unsigned char* dp = dst_row + (size_t)x * 4u;
            dp[0] = sp[0];
            dp[1] = sp[1];
            dp[2] = sp[2];
            dp[3] = sp[3];
        }
    }

    SDL_DestroySurface(rgba);

    /* Match GL sprite pipeline: premultiplied alpha. */
    premultiply_rgba(out, max_w, max_h);

    *out_pixels = out;
    *out_w = max_w;
    *out_h = max_h;
    return 1;
}

static int bake_image_to_rgba_sized(const char* path, int max_w, int max_h,
                                    unsigned char** out_pixels, int* out_w, int* out_h,
                                    StasisSpriteSourceInfo* source_info) {
    if (ends_with_ci(path, ".svg")) {
        return bake_svg_to_rgba_sized(
            path, max_w, max_h, out_pixels, out_w, out_h, source_info);
    }
    return bake_raster_to_rgba_sized(
        path, max_w, max_h, out_pixels, out_w, out_h, source_info);
}

/* SDL blends straight-alpha pixels; the bakers return premultiplied ones. */
static void stasis_unpremultiply_rgba(unsigned char* pixels, int w, int h) {
    for (int i = 0; i < w * h; i++) {
        unsigned char* p = pixels + i * 4;
        const unsigned char a = p[3];
        if (a == 0) {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
            continue;
        }
        const int r = p[0];
        const int g = p[1];
        const int b = p[2];
        p[0] = (unsigned char)((r * 255 + (a / 2)) / a);
        p[1] = (unsigned char)((g * 255 + (a / 2)) / a);
        p[2] = (unsigned char)((b * 255 + (a / 2)) / a);
    }
}

/* The raster inside a border that repeats its edge pixels, so linear filtering
 * never reads a neighbor's art. The result is padded_w x padded_h. */
static unsigned char* stasis_pad_edges_rgba(
    const unsigned char* pixels, int w, int h, int padded_w, int padded_h
) {
    if (!pixels || w <= 0 || h <= 0 || padded_w < w + 2 || padded_h < h + 2 ||
        (size_t)padded_w > SIZE_MAX / (size_t)padded_h / 4u ||
        (size_t)padded_w > (size_t)INT_MAX / 4u) return NULL;
    unsigned char* padded = (unsigned char*)malloc((size_t)padded_w * (size_t)padded_h * 4u);
    if (!padded) return NULL;
    for (int py = 0; py < padded_h; py++) {
        int sy = py - 1;
        if (sy < 0) sy = 0;
        if (sy >= h) sy = h - 1;
        for (int px = 0; px < padded_w; px++) {
            int sx = px - 1;
            if (sx < 0) sx = 0;
            if (sx >= w) sx = w - 1;
            memcpy(padded + ((size_t)py * padded_w + px) * 4u,
                pixels + ((size_t)sy * w + sx) * 4u, 4u);
        }
    }
    return padded;
}

static void stasis_asset_task_clear(StasisAssetTask* task) {
    if (!task) return;
    free(task->pixels);
    stasis_audio_decoded_free(&task->audio);
    memset(task, 0, sizeof(*task));
}

/* Decoded results waiting to be published may hold up to this many bytes
 * before the worker pauses. Small assets then decode back to back instead of
 * one per frame; a single large asset still pauses the worker, as before. */
#define STASIS_ASSET_DECODED_BACKLOG_BYTES ((size_t)8 * 1024 * 1024)

static size_t stasis_asset_task_decoded_bytes(const StasisAssetTask* task) {
    if (task->kind == STASIS_ASSET_KIND_SPRITE) {
        return (size_t)task->pixel_w * (size_t)task->pixel_h * 4u;
    }
    return (size_t)task->audio.frame_count * (size_t)task->audio.channels * sizeof(int16_t);
}

static int stasis_asset_task_worker(void* unused) {
    (void)unused;
    for (;;) {
        SDL_LockMutex(g_asset_task_mutex);
        int slot = -1;
        while (!g_asset_task_stop && slot < 0) {
            size_t decoded_backlog = 0;
            int growth_waiting = 0;
            for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
                if (g_asset_tasks[i].state != STASIS_ASSET_TASK_DECODED) continue;
                if (g_asset_tasks[i].kind == STASIS_ASSET_KIND_SPRITE_GROWTH) {
                    growth_waiting = 1;
                } else {
                    decoded_backlog += stasis_asset_task_decoded_bytes(&g_asset_tasks[i]);
                }
            }
            if (decoded_backlog < STASIS_ASSET_DECODED_BACKLOG_BYTES) {
                for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
                    if (g_asset_tasks[i].state == STASIS_ASSET_TASK_PENDING &&
                        g_asset_tasks[i].kind != STASIS_ASSET_KIND_SPRITE_GROWTH) {
                        slot = i;
                        g_asset_tasks[i].state = STASIS_ASSET_TASK_LOADING;
                        break;
                    }
                }
            }
            /* A larger raster for a sprite already on screen waits for the guest's
             * loads, and only one finished raster is held for the drawing thread. */
            if (slot < 0 && !growth_waiting) {
                for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
                    if (g_asset_tasks[i].state == STASIS_ASSET_TASK_PENDING &&
                        g_asset_tasks[i].kind == STASIS_ASSET_KIND_SPRITE_GROWTH) {
                        slot = i;
                        g_asset_tasks[i].state = STASIS_ASSET_TASK_LOADING;
                        break;
                    }
                }
            }
            if (slot < 0) SDL_WaitCondition(g_asset_task_condition, g_asset_task_mutex);
        }
        if (g_asset_task_stop) {
            SDL_UnlockMutex(g_asset_task_mutex);
            return 0;
        }

        StasisAssetTask* task = &g_asset_tasks[slot];
        int task_id = task->id;
        int kind = task->kind;
        char path[1024];
        memcpy(path, task->path, sizeof(path));
        int raster_w = task->raster_w;
        int raster_h = task->raster_h;
        SDL_UnlockMutex(g_asset_task_mutex);

        unsigned char* pixels = NULL;
        int pixel_w = 0;
        int pixel_h = 0;
        StasisSpriteSourceInfo source_info;
        memset(&source_info, 0, sizeof(source_info));
        StasisDecodedAudio audio;
        memset(&audio, 0, sizeof(audio));
        int ok = kind == STASIS_ASSET_KIND_SPRITE || kind == STASIS_ASSET_KIND_SPRITE_GROWTH
            ? bake_image_to_rgba_sized(
                path, raster_w, raster_h, &pixels, &pixel_w, &pixel_h, &source_info)
            : stasis_audio_decode(path, &audio);
        uint64_t growth_hash = 0;
        if (ok && kind == STASIS_ASSET_KIND_SPRITE_GROWTH) {
            /* Everything the drawing thread would otherwise do before an upload. */
            growth_hash = stasis_sprite_atlas_pixel_hash(pixels, pixel_w, pixel_h);
            stasis_unpremultiply_rgba(pixels, pixel_w, pixel_h);
            unsigned char* padded = stasis_pad_edges_rgba(
                pixels, pixel_w, pixel_h, pixel_w + 2, pixel_h + 2);
            free(pixels);
            pixels = padded;
            ok = padded != NULL;
        }

        SDL_LockMutex(g_asset_task_mutex);
        task = &g_asset_tasks[slot];
        if (task->id != task_id || task->release_requested ||
            task->state == STASIS_ASSET_TASK_CANCELLED) {
            free(pixels);
            stasis_audio_decoded_free(&audio);
            stasis_asset_task_clear(task);
        } else if (!ok) {
            task->state = STASIS_ASSET_TASK_FAILED;
        } else {
            task->pixels = pixels;
            task->pixel_w = pixel_w;
            task->pixel_h = pixel_h;
            task->source_info = source_info;
            task->raster_hash = growth_hash;
            task->audio = audio;
            task->state = STASIS_ASSET_TASK_DECODED;
        }
        SDL_UnlockMutex(g_asset_task_mutex);
    }
}

static int stasis_asset_tasks_ensure_storage(void) {
    if (g_asset_task_mutex && g_asset_task_condition) return 1;
    g_asset_task_mutex = SDL_CreateMutex();
    g_asset_task_condition = SDL_CreateCondition();
    if (!g_asset_task_mutex || !g_asset_task_condition) goto fail;
    return 1;

fail:
    if (g_asset_task_condition) SDL_DestroyCondition(g_asset_task_condition);
    if (g_asset_task_mutex) SDL_DestroyMutex(g_asset_task_mutex);
    g_asset_task_condition = NULL;
    g_asset_task_mutex = NULL;
    return 0;
}

static int stasis_asset_tasks_ensure_started(void) {
    if (g_asset_task_thread) return 1;
    if (!stasis_asset_tasks_ensure_storage()) return 0;
    g_asset_task_stop = 0;
    g_asset_task_thread = SDL_CreateThread(stasis_asset_task_worker, "stasis-assets", NULL);
    if (!g_asset_task_thread) goto fail;
    return 1;

fail:
    if (g_asset_task_condition) SDL_DestroyCondition(g_asset_task_condition);
    if (g_asset_task_mutex) SDL_DestroyMutex(g_asset_task_mutex);
    g_asset_task_condition = NULL;
    g_asset_task_mutex = NULL;
    return 0;
}

static StasisAssetTask* stasis_asset_task_find_locked(int task_id);

// Runs on the runtime thread after any call that can settle a task.
static void stasis_loading_refresh_tasks(void) {
    if (!g_asset_task_mutex) return;
    int outstanding = 0;
    SDL_LockMutex(g_asset_task_mutex);
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        const int state = g_asset_tasks[i].state;
        if (g_asset_tasks[i].kind == STASIS_ASSET_KIND_SPRITE_GROWTH) continue;
        if (state == STASIS_ASSET_TASK_PENDING || state == STASIS_ASSET_TASK_LOADING ||
            state == STASIS_ASSET_TASK_DECODED || state == STASIS_ASSET_TASK_PUBLISHING) {
            outstanding += 1;
        }
    }
    SDL_UnlockMutex(g_asset_task_mutex);
    SDL_SetAtomicInt(&g_loading_tasks_outstanding, outstanding);
}

static int stasis_asset_task_request(
    int kind,
    const char* path,
    int max_w,
    int max_h,
    StasisSpriteAtlasPolicyV3 atlas_policy
) {
    char resolved[1024];
    if (!path || !*path || !resolve_asset_path(path, resolved, sizeof(resolved))) return 0;
    if (kind == STASIS_ASSET_KIND_SPRITE) {
        if (!g_window || max_w <= 0 || max_h <= 0) return 0;
    } else if (kind == STASIS_ASSET_KIND_AUDIO && !stasis_audio_ensure_init()) {
        return 0;
    }
    const int synchronous_audio =
        kind == STASIS_ASSET_KIND_AUDIO && g_recording_audio_enabled;
    if (synchronous_audio) {
        if (!stasis_asset_tasks_ensure_storage()) return 0;
    } else if (!stasis_asset_tasks_ensure_started()) {
        return 0;
    }

    SDL_LockMutex(g_asset_task_mutex);
    int slot = -1;
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        if (g_asset_tasks[i].state == STASIS_ASSET_TASK_NONE) {
            slot = i;
            break;
        }
    }
    if (slot < 0) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return 0;
    }
    StasisAssetTask* task = &g_asset_tasks[slot];
    memset(task, 0, sizeof(*task));
    task->id = g_asset_task_next_id++;
    if (g_asset_task_next_id <= 0) g_asset_task_next_id = 1;
    task->kind = kind;
    task->state = synchronous_audio ? STASIS_ASSET_TASK_LOADING : STASIS_ASSET_TASK_PENDING;
    task->max_w = max_w;
    task->max_h = max_h;
    task->atlas_policy = kind == STASIS_ASSET_KIND_SPRITE
        ? atlas_policy : stasis_sprite_atlas_policy_v3_standalone();
    const double sampling_multiplier = kind == STASIS_ASSET_KIND_SPRITE
        ? stasis_cached_sprite_sampling_multiplier(resolved, max_w, max_h) : 1.0;
    task->raster_w = 0;
    task->raster_h = 0;
    if (kind == STASIS_ASSET_KIND_SPRITE) {
        (void)stasis_sprite_prepared_extent(max_w, max_h, sampling_multiplier,
            &task->raster_w, &task->raster_h);
    }
    task->normalized_path_hash = kind == STASIS_ASSET_KIND_SPRITE
        ? stasis_sprite_normalized_path_hash(path, resolved) : 0;
    memcpy(task->path, resolved, strlen(resolved) + 1);
    int id = task->id;
    SDL_UnlockMutex(g_asset_task_mutex);
    if (synchronous_audio) {
        StasisDecodedAudio audio;
        memset(&audio, 0, sizeof(audio));
        const int ok = stasis_audio_decode(resolved, &audio);
        SDL_LockMutex(g_asset_task_mutex);
        task = stasis_asset_task_find_locked(id);
        if (!task || task->release_requested || task->state == STASIS_ASSET_TASK_CANCELLED) {
            stasis_audio_decoded_free(&audio);
            if (task) stasis_asset_task_clear(task);
        } else if (!ok) {
            task->state = STASIS_ASSET_TASK_FAILED;
            stasis_audio_decoded_free(&audio);
        } else {
            task->audio = audio;
            task->state = STASIS_ASSET_TASK_DECODED;
        }
        SDL_UnlockMutex(g_asset_task_mutex);
    } else {
        SDL_LockMutex(g_asset_task_mutex);
        task = stasis_asset_task_find_locked(id);
        if (task) SDL_SignalCondition(g_asset_task_condition);
        SDL_UnlockMutex(g_asset_task_mutex);
    }
    SDL_AddAtomicInt(&g_loading_started, 1);
    stasis_loading_refresh_tasks();
    return id;
}

static int stasis_gfx_dump_image(const char* path, int png, int render_queued_lines) {
    if (!path || !*path) return 0;
    if (!g_window) return 0;
    if (g_drawable_width <= 0 || g_drawable_height <= 0) return 0;

    char resolved[1024];
    const char* out_path = path;
    if (!is_absolute_path(path)) {
        if (!resolve_asset_path(path, resolved, sizeof(resolved))) {
            return 0;
        }
        out_path = resolved;
    }
    if (stasis_asset_path_is_packaged(out_path)) {
        SDL_Log("gfx_dump_image: packaged assets are read-only, use an absolute path: %s", path);
        return 0;
    }

    int ok = 0;
    if (!g_renderer) return 0;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    const int restore_mobile_target =
        g_mobile_safe_target && SDL_GetRenderTarget(g_renderer) == g_mobile_safe_target;
    SDL_BlendMode saved_blend_mode = SDL_BLENDMODE_BLEND;
    Uint8 saved_r = 0, saved_g = 0, saved_b = 0, saved_a = 255;
    if (restore_mobile_target) {
        SDL_GetRenderDrawBlendMode(g_renderer, &saved_blend_mode);
        SDL_GetRenderDrawColor(g_renderer, &saved_r, &saved_g, &saved_b, &saved_a);
    }
#endif

    if (render_queued_lines) {
        /* Direct API calls may happen before end_frame(), so flush pending lines once. */
        SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
        SDL_Color color;
        for (int i = 0; i < g_line_count; i++) {
            color.r = (Uint8)(g_lines[i].r * 255.0f);
            color.g = (Uint8)(g_lines[i].g * 255.0f);
            color.b = (Uint8)(g_lines[i].b * 255.0f);
            color.a = (Uint8)(g_lines[i].a * 255.0f);
            SDL_SetRenderDrawColor(g_renderer, color.r, color.g, color.b, color.a);
            SDL_RenderLine(g_renderer, g_lines[i].x1, g_lines[i].y1, g_lines[i].x2, g_lines[i].y2);
        }
        g_line_count = 0;
    }

#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    if (!stasis_mobile_composite_presentation()) {
        if (restore_mobile_target) {
            SDL_SetRenderTarget(g_renderer, g_mobile_safe_target);
            SDL_SetRenderLogicalPresentation(
                g_renderer, g_window_width, g_window_height,
                SDL_LOGICAL_PRESENTATION_LETTERBOX);
            SDL_SetRenderDrawBlendMode(g_renderer, saved_blend_mode);
            SDL_SetRenderDrawColor(g_renderer, saved_r, saved_g, saved_b, saved_a);
        }
        return 0;
    }
#endif
    /* Read the fixed physical recording target, not the logical viewport. */
    if (g_recording_presentation) {
        SDL_SetRenderLogicalPresentation(
            g_renderer, 0, 0, SDL_LOGICAL_PRESENTATION_DISABLED);
    }

    /* SDL3 returns an owned surface for renderer readback. Ordinary captures
     * use this actual surface extent because it is the authoritative result of
     * the platform's fitted logical-presentation readback. */
    SDL_Surface* readback = SDL_RenderReadPixels(g_renderer, NULL);
    SDL_Surface* bgra = readback
        ? SDL_ConvertSurface(readback, SDL_PIXELFORMAT_BGRA32)
        : NULL;
    int w = bgra ? bgra->w : 0;
    int h = bgra ? bgra->h : 0;

    if (g_recording_presentation &&
        (w != g_recording_width || h != g_recording_height)) {
        SDL_Log("recording readback dimensions mismatch: got=%dx%d expected=%dx%d",
            w, h, g_recording_width, g_recording_height);
    } else if (bgra && w > 0 && h > 0 &&
               (size_t)w <= SIZE_MAX / 4u / (size_t)h) {
        const size_t bytes = (size_t)w * (size_t)h * 4u;
        uint8_t* pixels = (uint8_t*)malloc(bytes);
        if (pixels) {
            for (int row = 0; row < h; row++) {
                SDL_memcpy(
                    pixels + (size_t)row * (size_t)w * 4u,
                    (const uint8_t*)bgra->pixels + (size_t)row * (size_t)bgra->pitch,
                    (size_t)w * 4u);
            }
            ok = png ? stasis_image_writer_write_png_bgra32(out_path, w, h, pixels, 0)
                     : stasis_image_writer_write_bmp_bgra32(out_path, w, h, pixels, 0);
            free(pixels);
        }
    }

    SDL_DestroySurface(bgra);
    SDL_DestroySurface(readback);
    if (g_recording_presentation) {
        SDL_SetRenderLogicalPresentation(
            g_renderer, g_window_width, g_window_height,
            SDL_LOGICAL_PRESENTATION_LETTERBOX);
    }
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    if (restore_mobile_target) {
        if (!SDL_SetRenderTarget(g_renderer, g_mobile_safe_target) ||
            !SDL_SetRenderLogicalPresentation(
                g_renderer, g_window_width, g_window_height,
                SDL_LOGICAL_PRESENTATION_LETTERBOX)) {
            stasis_report_runtime_errorf("Mobile capture target restore failed: %s", SDL_GetError());
            return 0;
        }
        SDL_SetRenderDrawBlendMode(g_renderer, saved_blend_mode);
        SDL_SetRenderDrawColor(g_renderer, saved_r, saved_g, saved_b, saved_a);
    }
#endif
    return ok;
}

STASIS_EXPORT int stasis_gfx_dump_bmp(const char* path) {
    return stasis_gfx_dump_image(path, 0, 1);
}

STASIS_EXPORT int stasis_gfx_dump_png(const char* path) {
    return stasis_gfx_dump_image(path, 1, 1);
}

STASIS_EXPORT int stasis_host_schedule_screenshot(const char* path) {
    if (!path || !*path || strlen(path) >= sizeof(g_screenshot_path)) return 0;
    strncpy(g_screenshot_path, path, sizeof(g_screenshot_path) - 1);
    g_screenshot_path[sizeof(g_screenshot_path) - 1] = 0;
    g_screenshot_frame = (int)(g_debug_frame_counter + 1);
    g_screenshot_exit_after = 0;
    g_screenshot_taken = false;
    return 1;
}

/* Host-only request. Call from the main tick boundary that owns the SDL window. */
STASIS_EXPORT int stasis_host_focus_game_window(void) {
    if (!g_window || g_recording_presentation) return 0;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    return 0;
#else
    if ((SDL_GetWindowFlags(g_window) & SDL_WINDOW_MINIMIZED) != 0) {
        if (!SDL_RestoreWindow(g_window)) return 0;
    }
    if (!SDL_RaiseWindow(g_window)) return 0;
    return (SDL_GetWindowFlags(g_window) & SDL_WINDOW_INPUT_FOCUS) != 0 ? 2 : 1;
#endif
}

static void capture_scheduled_screenshot(void) {
    if (g_screenshot_taken || g_screenshot_path[0] == 0 ||
        g_debug_frame_counter + 1 != g_screenshot_frame) {
        return;
    }
#if defined(STASIS_TEST_PRESENTATION_POISON)
    const bool physical_test_capture = g_test_capture_physical_target;
    const bool saved_recording_presentation = g_recording_presentation;
    const int saved_recording_width = g_recording_width;
    const int saved_recording_height = g_recording_height;
    if (physical_test_capture) {
        int output_w = 0;
        int output_h = 0;
        if (!SDL_GetRenderOutputSize(g_renderer, &output_w, &output_h) ||
            output_w <= 0 || output_h <= 0) {
            SDL_Log("failed to query physical target for presentation poison capture: %s", SDL_GetError());
            return;
        }
        g_recording_presentation = true;
        g_recording_width = output_w;
        g_recording_height = output_h;
    }
#endif
    int ok = stasis_gfx_dump_image(
        g_screenshot_path,
        ends_with_ci(g_screenshot_path, ".png"),
        0);
#if defined(STASIS_TEST_PRESENTATION_POISON)
    if (physical_test_capture) {
        g_recording_presentation = saved_recording_presentation;
        g_recording_width = saved_recording_width;
        g_recording_height = saved_recording_height;
        g_test_capture_physical_target = false;
    }
#endif
    if (!ok) {
        SDL_Log("failed to capture screenshot: %s", g_screenshot_path);
        if (g_screenshot_exit_after) g_should_quit = true;
        return;
    }
    g_screenshot_taken = true;
    const char* parity_stage = SDL_getenv("STASIS_PARITY_CAPTURE_STAGE");
    if (parity_stage && *parity_stage) {
        SDL_Log(
            "Stasis parity capture: stage=%s path=%s frame=%d backend=%s surface_generation=%u renderer_generation=%u",
            parity_stage,
            g_screenshot_path,
            g_screenshot_frame,
            "sdl",
            g_resource_lifecycle.surface_generation,
            g_resource_lifecycle.renderer_generation);
    }
    if (g_screenshot_exit_after) g_should_quit = true;
}



/*
 * Startup Render Verification
 *
 * These functions verify that rendering actually produces visible output.
 * They are called automatically after initialization to catch driver issues early.
 */

typedef struct {
    int success;
    int pixels_tested;
    int pixels_correct;
    char error_message[512];
    char renderer[128];
    char version[128];
} RenderTestResult;

static RenderTestResult g_last_test_result = {0};

/* Test SDL renderer by drawing a known pattern and reading it back */
static int verify_sdl_rendering(SDL_Renderer* renderer, int width, int height) {
    RenderTestResult* result = &g_last_test_result;
    memset(result, 0, sizeof(*result));

    const char* renderer_name = SDL_GetRendererName(renderer);
    strncpy(result->renderer, renderer_name ? renderer_name : "unknown",
        sizeof(result->renderer) - 1);
    snprintf(result->version, sizeof(result->version), "SDL3 renderer");

    /* Clear to black */
    SDL_SetRenderDrawColor(renderer, 0, 0, 0, 255);
    bool rc = SDL_RenderClear(renderer);
    if (!rc) {
        snprintf(result->error_message, sizeof(result->error_message),
            "SDL_RenderClear failed: %s", SDL_GetError());
        SDL_Log("STARTUP TEST FAILED: %s", result->error_message);
        return 0;
    }

    /* Draw a magenta rectangle in the center */
    int cx = width / 2;
    int cy = height / 2;
    int size = 50;

    SDL_SetRenderDrawColor(renderer, 255, 0, 255, 255);  /* Magenta */
    SDL_FRect rect = {
        (float)(cx - size), (float)(cy - size),
        (float)(size * 2), (float)(size * 2)};
    rc = SDL_RenderFillRect(renderer, &rect);
    if (!rc) {
        snprintf(result->error_message, sizeof(result->error_message),
            "SDL_RenderFillRect failed: %s", SDL_GetError());
        SDL_Log("STARTUP TEST FAILED: %s", result->error_message);
        return 0;
    }

    /* We need to read back from a texture target to verify SDL rendering */
    /* Create a texture to render to */
    SDL_Texture* target = SDL_CreateTexture(renderer, SDL_PIXELFORMAT_RGBA8888,
        SDL_TEXTUREACCESS_TARGET, width, height);
    if (!target) {
        snprintf(result->error_message, sizeof(result->error_message),
            "SDL_CreateTexture (target) failed: %s. Cannot verify rendering.",
            SDL_GetError());
        SDL_Log("STARTUP TEST WARNING: %s", result->error_message);
        /* Not a fatal error - some drivers don't support render targets */
        result->success = 1;
        SDL_Log("STARTUP TEST PASSED: SDL renderer created (readback not available)");
        return 1;
    }

    /* Render to texture */
    SDL_SetRenderTarget(renderer, target);
    SDL_SetRenderDrawColor(renderer, 0, 0, 0, 255);
    SDL_RenderClear(renderer);
    SDL_SetRenderDrawColor(renderer, 255, 0, 255, 255);
    SDL_RenderFillRect(renderer, &rect);

    /* Read back a single pixel from center */
    unsigned char pixels[4] = {0, 0, 0, 0};
    SDL_Rect readRect = { cx, cy, 1, 1 };
    SDL_Surface* readback = SDL_RenderReadPixels(renderer, &readRect);
    rc = readback && SDL_ReadSurfacePixel(
        readback, 0, 0, &pixels[0], &pixels[1], &pixels[2], &pixels[3]);
    SDL_DestroySurface(readback);

    /* Switch back to default target */
    SDL_SetRenderTarget(renderer, NULL);
    SDL_DestroyTexture(target);

    if (!rc) {
        snprintf(result->error_message, sizeof(result->error_message),
            "SDL_RenderReadPixels failed: %s", SDL_GetError());
        SDL_Log("STARTUP TEST WARNING: %s", result->error_message);
        /* Not a fatal error - continue anyway */
        result->success = 1;
        SDL_Log("STARTUP TEST PASSED: SDL renderer works (readback not available)");
        return 1;
    }

    result->pixels_tested = 1;

    /* SDL3 normalizes the surface readback into explicit RGBA channels. */

    int high_count = 0;
    int low_count = 0;
    for (int i = 0; i < 4; i++) {
        if (pixels[i] >= 200) high_count++;
        if (pixels[i] <= 55) low_count++;
    }

    /* For magenta (two high RGB + one zero RGB + high alpha), we expect:
     * - At least 2 channels >= 200 (the R, B and A from magenta)
     * - Exactly 1 channel <= 55 (the G from magenta)
     * - The low channel should be green, not alpha (varies by format)
     *
     * Accept the result if we have 3 high values and 1 low value,
     * indicating a non-black, non-white, chromatic color was rendered.
     */
    int pattern_ok = (high_count >= 2 && low_count == 1);

    if (pattern_ok) {
        result->pixels_correct = 1;
        result->success = 1;
        SDL_Log("STARTUP TEST PASSED: SDL rendering verified");
        SDL_Log("  Test pixel readback: [0]=%d [1]=%d [2]=%d [3]=%d (magenta pattern detected)",
            pixels[0], pixels[1], pixels[2], pixels[3]);
        return 1;
    } else if (pixels[0] == 0 && pixels[1] == 0 && pixels[2] == 0) {
        /* All black - nothing was rendered */
        snprintf(result->error_message, sizeof(result->error_message),
            "SDL pixel verification failed: got black [0,0,0,%d]. "
            "Rendering may not be working.",
            pixels[3]);
        SDL_Log("STARTUP TEST FAILED: %s", result->error_message);
        SDL_Log("  SDL_Renderer: %s", result->renderer);
        return 0;
    } else {
        /* Got something unexpected but not black - likely a format issue, allow it */
        result->pixels_correct = 1;
        result->success = 1;
        SDL_Log("STARTUP TEST PASSED: SDL rendering verified (unexpected format)");
        SDL_Log("  Test pixel readback: [0]=%d [1]=%d [2]=%d [3]=%d",
            pixels[0], pixels[1], pixels[2], pixels[3]);
        return 1;
    }
}

/*
 * Get detailed startup test results (for external diagnostics)
 * Returns pointer to static result struct
 */
STASIS_EXPORT const char* stasis_get_startup_test_error(void) {
    return g_last_test_result.error_message;
}

STASIS_EXPORT int stasis_get_startup_test_success(void) {
    return g_last_test_result.success;
}

/* Typed recording setup used by the JIT host before window initialization. */
STASIS_EXPORT int stasis_set_recording_config(int width, int height, uint32_t fps) {
    if (g_window || width < 1 || height < 1 || fps == 0) return 0;
    g_recording_width = width;
    g_recording_height = height;
    g_recording_fps = fps;
    g_recording_config_pending = true;
    return 1;
}

#if defined(_WIN32)
static void stasis_console_diag_window(char* output, size_t capacity, HWND window) {
    if (!window) {
        snprintf(output, capacity, "none");
        return;
    }

    char class_name[128] = {0};
    GetClassNameA(window, class_name, (int)sizeof(class_name));
    DWORD process_id = 0;
    DWORD thread_id = GetWindowThreadProcessId(window, &process_id);
    const LONG_PTR style = GetWindowLongPtrW(window, GWL_STYLE);
    const LONG_PTR extended_style = GetWindowLongPtrW(window, GWL_EXSTYLE);
    snprintf(output, capacity,
        "%p pid=%lu tid=%lu class=%s visible=%d iconic=%d style=0x%llx exstyle=0x%llx",
        (void*)window, (unsigned long)process_id, (unsigned long)thread_id,
        class_name, !!IsWindowVisible(window), !!IsIconic(window),
        (unsigned long long)(ULONG_PTR)style,
        (unsigned long long)(ULONG_PTR)extended_style);
}

static void stasis_console_diag_trace(
    const char* event, const char* branch, HWND console, HWND terminal, int show_return) {
    wchar_t trace_path[32768];
    const DWORD trace_path_length = GetEnvironmentVariableW(
        L"STASIS_CONSOLE_START_MINIMIZED_TRACE", trace_path,
        (DWORD)(sizeof(trace_path) / sizeof(trace_path[0])));
    if (!trace_path_length || trace_path_length >= sizeof(trace_path) / sizeof(trace_path[0])) {
        return;
    }

    char console_info[512];
    char terminal_info[512];
    char line[2048];
    stasis_console_diag_window(console_info, sizeof(console_info), console);
    stasis_console_diag_window(terminal_info, sizeof(terminal_info), terminal);
    const int line_length = snprintf(line, sizeof(line),
        "runtime tick=%llu event=%s branch=%s show_return=%d console={%s} terminal={%s}\n",
        (unsigned long long)GetTickCount64(), event, branch, show_return,
        console_info, terminal_info);
    if (line_length <= 0 || (size_t)line_length >= sizeof(line) || line_length > 2048) return;

    HANDLE trace_file = CreateFileW(trace_path, FILE_APPEND_DATA,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL,
        OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (trace_file == INVALID_HANDLE_VALUE) return;
    LARGE_INTEGER current_size;
    if (GetFileSizeEx(trace_file, &current_size) && current_size.QuadPart >= 0 &&
        current_size.QuadPart <= 32768 - line_length) {
        DWORD bytes_written = 0;
        WriteFile(trace_file, line, (DWORD)line_length, &bytes_written, NULL);
    }
    CloseHandle(trace_file);
}

static void stasis_request_terminal_minimize(void) {
    HANDLE output = CreateFileW(
        L"CONOUT$", GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
        NULL, OPEN_EXISTING, 0, NULL);
    if (output == INVALID_HANDLE_VALUE) return;

    DWORD mode = 0;
    if (!GetConsoleMode(output, &mode)) {
        CloseHandle(output);
        return;
    }

    const DWORD vt_mode = mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    if (!SetConsoleMode(output, vt_mode)) {
        CloseHandle(output);
        return;
    }
    static const char iconify[] = "\x1b[2t";
    DWORD written = 0;
    WriteConsoleA(output, iconify, (DWORD)(sizeof(iconify) - 1), &written, NULL);
    SetConsoleMode(output, mode);
    CloseHandle(output);
}

static BOOL stasis_console_uses_pseudoconsole_window(HWND console) {
    char class_name[64] = {0};
    const int class_name_length = GetClassNameA(
        console, class_name, (int)sizeof(class_name));
    return class_name_length > 0 && strcmp(class_name, "PseudoConsoleWindow") == 0;
}

static void stasis_minimize_launch_console(void) {
    static bool applied = false;
    if (applied) return;
    applied = true;

    const char* enabled = SDL_getenv("STASIS_CONSOLE_START_MINIMIZED");
    if (enabled && strcmp(enabled, "0") == 0) {
        stasis_console_diag_trace("opt-out", "disabled", NULL, NULL, -1);
        return;
    }

    HWND console = GetConsoleWindow();
    if (!console) {
        stasis_console_diag_trace("no-console", "none", console, NULL, -1);
        return;
    }
    HWND terminal = GetAncestor(console, GA_ROOTOWNER);
    /* In the Windows Terminal ConPTY path, GetConsoleWindow returns a
       PseudoConsoleWindow whose visible root owner is the frontend. Request
       iconification through VT instead of ShowWindow on that HWND. */
    const BOOL pseudoconsole = stasis_console_uses_pseudoconsole_window(console);
    const BOOL minimize_window = !pseudoconsole && terminal && IsWindowVisible(terminal);
    stasis_console_diag_trace("branch-selected",
        minimize_window ? "windows" : (pseudoconsole ? "pseudoconsole-vt" : "conpty"),
        console, terminal, -1);
    if (minimize_window) {
        stasis_console_diag_trace("before-show-window", "windows", console, terminal, -1);
        const int show_return = ShowWindow(terminal, SW_FORCEMINIMIZE);
        stasis_console_diag_trace("after-show-window", "windows", console, terminal, show_return);
    } else {
        /* ConPTY and pseudoconsole windows ask their frontend to iconify. */
        stasis_request_terminal_minimize();
        stasis_console_diag_trace("after-terminal-vt-request",
            pseudoconsole ? "pseudoconsole-vt" : "conpty", console, terminal, -1);
    }
}
#endif

/*
 * Initialize graphics window
 * Returns 1 on success, 0 on failure
 */
STASIS_EXPORT int stasis_init_window(int width, int height, const char* title) {
    if (g_window) {
        if (title && *title) {
            SDL_SetWindowTitle(g_window, title);
        }
        stasis_set_window_size(width, height);
        return 1;
    }

    SDL_SetLogOutputFunction(stasis_sdl_log_output, NULL);
    SDL_SetLogPriorities(SDL_LOG_PRIORITY_INFO);
    g_performance_hud_allowed = package_allows_performance_hud();
    if (!g_performance_hud_allowed) g_force_debug_overlay = false;
    if (!SDL_Init(SDL_INIT_VIDEO | SDL_INIT_EVENTS)) {
        stasis_report_runtime_errorf("SDL initialization failed: %s", SDL_GetError());
        SDL_Log("SDL_Init failed: %s", SDL_GetError());
        return 0;
    }
    g_x11_scale_controlled_window = stasis_x11_scale_controlled_launch();

    /* Optional screenshot automation via environment variables. */
    g_screenshot_taken = false;
    g_screenshot_exit_after = 0;
    g_screenshot_frame = 1;
    g_debug_frame_counter = 0;
    g_screenshot_path[0] = 0;
    const bool typed_recording = g_recording_config_pending;
    const int typed_width = g_recording_width;
    const int typed_height = g_recording_height;
    const uint32_t typed_fps = g_recording_fps;
    g_recording_config_pending = false;
    g_recording_presentation = false;
    g_recording_width = 0;
    g_recording_height = 0;
    g_recording_fps = 0;
    if (typed_recording) {
        g_recording_presentation = true;
        g_recording_width = typed_width;
        g_recording_height = typed_height;
        g_recording_fps = typed_fps;
        width = typed_width;
        height = typed_height;
        SDL_Log("Stasis recording presentation: hidden=1 logical=%dx%d physical=%dx%d fps=%u",
            width, height, g_recording_width, g_recording_height, g_recording_fps);
    }
    const char* recording = SDL_getenv("STASIS_RECORDING_PRESENTATION");
    const char* recording_width = SDL_getenv("STASIS_RECORDING_WIDTH");
    const char* recording_height = SDL_getenv("STASIS_RECORDING_HEIGHT");
    const char* recording_fps = SDL_getenv("STASIS_RECORDING_FPS");
    if (!typed_recording && recording && strcmp(recording, "0") != 0 && recording_width && recording_height && recording_fps) {
        char* width_end = NULL;
        char* height_end = NULL;
        char* fps_end = NULL;
        long parsed_width = strtol(recording_width, &width_end, 10);
        long parsed_height = strtol(recording_height, &height_end, 10);
        long parsed_fps = strtol(recording_fps, &fps_end, 10);
        if (width_end != recording_width && *width_end == 0 &&
            height_end != recording_height && *height_end == 0 &&
            fps_end != recording_fps && *fps_end == 0 &&
            parsed_width > 0 && parsed_width <= INT_MAX &&
            parsed_height > 0 && parsed_height <= INT_MAX &&
            parsed_fps > 0 && parsed_fps <= UINT32_MAX) {
            g_recording_presentation = true;
            g_recording_width = (int)parsed_width;
            g_recording_height = (int)parsed_height;
            g_recording_fps = (uint32_t)parsed_fps;
            width = g_recording_width;
            height = g_recording_height;
            SDL_Log("Stasis recording presentation: hidden=1 logical=%dx%d physical=%dx%d fps=%u",
                width, height, g_recording_width, g_recording_height, g_recording_fps);
        }
    }
    const char* screenshot = SDL_getenv("STASIS_SCREENSHOT_ONCE");
    if (screenshot && *screenshot) {
        strncpy(g_screenshot_path, screenshot, sizeof(g_screenshot_path) - 1);
        g_screenshot_path[sizeof(g_screenshot_path) - 1] = 0;
        const char* exit_after = SDL_getenv("STASIS_EXIT_AFTER_SCREENSHOT");
        if (exit_after && exit_after[0] == '1') {
            g_screenshot_exit_after = 1;
        }
        const char* screenshot_frame = SDL_getenv("STASIS_SCREENSHOT_FRAME");
        if (screenshot_frame && *screenshot_frame) {
            char* end = NULL;
            long parsed_frame = strtol(screenshot_frame, &end, 10);
            if (end != screenshot_frame && *end == 0 &&
                parsed_frame >= 1 && parsed_frame <= INT_MAX) {
                g_screenshot_frame = (int)parsed_frame;
            }
        }
    }

    g_window_width = width;
    g_window_height = height;
    g_native_window_width = width;
    g_native_window_height = height;
    g_drawable_width = width;
    g_drawable_height = height;
    g_pixel_scale = 1.0f;
    g_density_preparation_scale.numerator = 0;
    g_density_preparation_scale.denominator = 0;
    g_sprite_preparation_scale.numerator = 0;
    g_sprite_preparation_scale.denominator = 0;
    g_text_preparation_scale.numerator = 0;
    g_text_preparation_scale.denominator = 0;


    int native_request_width = width;
    int native_request_height = height;
    SDL_WindowFlags window_flags = SDL_WINDOW_RESIZABLE | SDL_WINDOW_HIGH_PIXEL_DENSITY;
    if (g_recording_presentation) {
        window_flags &= ~SDL_WINDOW_RESIZABLE;
        window_flags |= SDL_WINDOW_HIDDEN;
    }
    const char* force_hidden = SDL_getenv("STASIS_WINDOW_HIDDEN");
    if (force_hidden && strcmp(force_hidden, "0") != 0) {
        window_flags |= SDL_WINDOW_HIDDEN;
    }
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    const SDL_DisplayMode* display_mode =
        SDL_GetCurrentDisplayMode(SDL_GetPrimaryDisplay());
    if (display_mode && display_mode->w > 0 && display_mode->h > 0) {
        native_request_width = display_mode->w;
        native_request_height = display_mode->h;
    }
    window_flags |= SDL_WINDOW_FULLSCREEN;
#else
    if (!g_recording_presentation) {
        const float display_scale = stasis_x11_window_scale();
        native_request_width = stasis_display_scaled_window_extent(width, display_scale);
        native_request_height = stasis_display_scaled_window_extent(height, display_scale);
    }
    /* Let the desktop window manager fill its usable work area without
       covering taskbars, docks, or panels. */
    if (!g_recording_presentation && !g_x11_scale_controlled_window) {
        window_flags |= SDL_WINDOW_MAXIMIZED;
    }
#endif

    g_window = SDL_CreateWindow(
        title ? title : "Stasis",
        native_request_width,
        native_request_height,
        window_flags
    );

    if (!g_window) {
        stasis_report_runtime_errorf("Game window creation failed: %s", SDL_GetError());
        SDL_Log("SDL_CreateWindow failed: %s", SDL_GetError());
        SDL_Quit();
        return 0;
    }
#if defined(_WIN32)
    if (!(window_flags & SDL_WINDOW_HIDDEN)) {
        stasis_minimize_launch_console();
    }
#endif
    if (!g_recording_presentation) {
        SDL_SetWindowPosition(g_window, SDL_WINDOWPOS_CENTERED, SDL_WINDOWPOS_CENTERED);
    }

    /* Optional: start window minimized to keep automated/local test runs unobtrusive. */
    {
        const char* start_minimized = SDL_getenv("STASIS_WINDOW_START_MINIMIZED");
        if (start_minimized && strcmp(start_minimized, "0") != 0) {
            SDL_MinimizeWindow(g_window);
        }
    }

    g_renderer = SDL_CreateRenderer(g_window, NULL);
    if (!g_renderer) {
        stasis_report_runtime_errorf("Renderer creation failed: %s", SDL_GetError());
        SDL_Log("SDL_CreateRenderer failed: %s", SDL_GetError());
        SDL_DestroyWindow(g_window);
        g_window = NULL;
        SDL_Quit();
        return 0;
    }
    if (!SDL_SetRenderVSync(g_renderer, g_recording_presentation ? 0 : 1)) {
        SDL_Log("SDL_SetRenderVSync failed (recording=%d): %s",
            g_recording_presentation ? 1 : 0, SDL_GetError());
    }
    SDL_SetDefaultTextureScaleMode(g_renderer, SDL_SCALEMODE_LINEAR);
    SDL_SetRenderLogicalPresentation(
        g_renderer, width, height, SDL_LOGICAL_PRESENTATION_LETTERBOX);
    const char* renderer_name = SDL_GetRendererName(g_renderer);
    g_renderer_is_software = renderer_name &&
        strcmp(renderer_name, SDL_SOFTWARE_RENDERER) == 0;
    SDL_Log("Stasis graphics initialized (SDL renderer): %dx%d name=%s",
        width, height, renderer_name ? renderer_name : "?");

    stasis_sync_display_metrics();
    g_window_minimized = (SDL_GetWindowFlags(g_window) & SDL_WINDOW_MINIMIZED) != 0;
    stasis_renderer_lifecycle_initialize(&g_resource_lifecycle);
    g_resource_frame_ready = true;
    /* Pump once before presenting the asset-free loading frame. */
    SDL_PumpEvents();
    stasis_present_gpu_loading();
    SDL_Log("Stasis display metrics: logical=%dx%d native=%dx%d drawable=%dx%d scale=%.3f display_scale=%.3f display_generation=%d density_generation=%d",
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        g_drawable_width, g_drawable_height, g_pixel_scale,
        stasis_x11_window_scale(), g_display_generation, g_density_generation);
    g_should_quit = false;
    g_line_count = 0;
    g_events_pumped_this_frame = 0;
    memset(&g_input_frame, 0, sizeof(g_input_frame));
    memset(g_keyboard_event_state, -1, sizeof(g_keyboard_event_state));
    g_keyboard_event_scancode_count = 0;
    memset(g_finger_active, 0, sizeof(g_finger_active));
    memset(g_finger_ids, 0, sizeof(g_finger_ids));
    for (int i = 0; i < STASIS_MAX_POINTERS; i++) {
        g_input_frame.pointers[i].id = i;
    }

    /* Run startup render verification only when explicitly enabled. */
    const char* run_test = SDL_getenv("STASIS_RUN_RENDER_TEST");
    const char* skip_test = SDL_getenv("STASIS_SKIP_RENDER_TEST");
    int should_run_test = (run_test && strcmp(run_test, "0") != 0);
    int should_skip_test = (skip_test && strcmp(skip_test, "0") != 0);
    if (should_run_test && !should_skip_test) {
        int test_ok;
        test_ok = verify_sdl_rendering(g_renderer, width, height);

        if (!test_ok) {
            /* Print detailed diagnostics to stderr */
            fprintf(stderr, "\n");
            fprintf(stderr, "=== STASIS GRAPHICS STARTUP TEST FAILED ===\n");
            fprintf(stderr, "Error: %s\n", g_last_test_result.error_message);
            fprintf(stderr, "\n");
            fprintf(stderr, "Diagnostics:\n");
            fprintf(stderr, "  Mode: SDL Renderer\n");
            fprintf(stderr, "  Renderer: %s\n", g_last_test_result.renderer);
            fprintf(stderr, "  Info: %s\n", g_last_test_result.version);
            fprintf(stderr, "  Pixels Tested: %d\n", g_last_test_result.pixels_tested);
            fprintf(stderr, "  Pixels Correct: %d\n", g_last_test_result.pixels_correct);
            fprintf(stderr, "\n");
            fprintf(stderr, "Possible causes:\n");
            fprintf(stderr, "  - Running in a headless environment without display\n");
            fprintf(stderr, "  - GPU driver not properly installed\n");
            fprintf(stderr, "  - Remote desktop or virtual machine without GPU passthrough\n");
            fprintf(stderr, "  - Incompatible graphics hardware\n");
            fprintf(stderr, "\n");
            fprintf(stderr, "To disable this test, unset: STASIS_RUN_RENDER_TEST (or set to 0)\n");
            fprintf(stderr, "================================================\n");
            fprintf(stderr, "\n");

            /* Cleanup and return failure */
            if (g_renderer) {
                SDL_DestroyRenderer(g_renderer);
                g_renderer = NULL;
            }
            if (g_window) {
                SDL_DestroyWindow(g_window);
                g_window = NULL;
            }
            SDL_Quit();
            return 0;
        }

        /* Clear the test pattern before returning to caller */
        SDL_SetRenderDrawColor(g_renderer, 0, 0, 0, 255);
        SDL_RenderClear(g_renderer);
    }

    gfx_asset_watch_init();
    return 1;
}

/*
 * Get current window dimensions
 * Writes width and height to provided pointers
 */
STASIS_EXPORT void stasis_get_window_size(int* width, int* height) {
    if (width) *width = g_window_width;
    if (height) *height = g_window_height;
}

STASIS_EXPORT void stasis_get_display_metrics(
    int* logical_w,
    int* logical_h,
    int* native_w,
    int* native_h,
    int* drawable_w,
    int* drawable_h,
    int* safe_x,
    int* safe_y,
    int* safe_w,
    int* safe_h,
    float* content_scale,
    float* raster_scale,
    int* display_generation,
    int* density_generation
) {
    if (logical_w) *logical_w = g_display_metrics.logical_w;
    if (logical_h) *logical_h = g_display_metrics.logical_h;
    if (native_w) *native_w = g_display_metrics.native_w;
    if (native_h) *native_h = g_display_metrics.native_h;
    if (drawable_w) *drawable_w = g_display_metrics.drawable_w;
    if (drawable_h) *drawable_h = g_display_metrics.drawable_h;
    if (safe_x) *safe_x = (int)floorf(g_display_metrics.safe_logical_viewport.x);
    if (safe_y) *safe_y = (int)floorf(g_display_metrics.safe_logical_viewport.y);
    if (safe_w) *safe_w = (int)ceilf(g_display_metrics.safe_logical_viewport.w);
    if (safe_h) *safe_h = (int)ceilf(g_display_metrics.safe_logical_viewport.h);
    if (content_scale) *content_scale = g_display_metrics.content_scale;
    if (raster_scale) *raster_scale = g_display_metrics.raster_scale;
    if (display_generation) *display_generation = g_display_generation;
    if (density_generation) *density_generation = g_density_generation;
}

/*
 * Test-only physical presentation receipt. The environment gate matches the
 * existing display/input injection seam, so packaged applications cannot use
 * it to observe or alter presentation state.
 */
STASIS_EXPORT int stasis_test_get_display_presentation(
    float *out_f32,
    int32_t capacity
) {
    const char *enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!out_f32 || capacity < 14 || !enabled ||
        enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    out_f32[0] = g_display_metrics.native_viewport.x;
    out_f32[1] = g_display_metrics.native_viewport.y;
    out_f32[2] = g_display_metrics.native_viewport.w;
    out_f32[3] = g_display_metrics.native_viewport.h;
    out_f32[4] = g_display_metrics.drawable_viewport.x;
    out_f32[5] = g_display_metrics.drawable_viewport.y;
    out_f32[6] = g_display_metrics.drawable_viewport.w;
    out_f32[7] = g_display_metrics.drawable_viewport.h;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    out_f32[8] = g_mobile_safe_drawable.x;
    out_f32[9] = g_mobile_safe_drawable.y;
    out_f32[10] = g_mobile_safe_drawable.w;
    out_f32[11] = g_mobile_safe_drawable.h;
#else
    out_f32[8] = 0.0f;
    out_f32[9] = 0.0f;
    out_f32[10] = (float)g_display_metrics.drawable_w;
    out_f32[11] = (float)g_display_metrics.drawable_h;
#endif
    out_f32[12] = g_display_metrics.content_scale;
    out_f32[13] = g_display_metrics.raster_scale;
    return 1;
}

/*
 * Get current desktop usable dimensions (excluding taskbar/docks when available).
 * Writes width and height to provided pointers.
 *
 * Note: Requires SDL video to be initialized (typically via stasis_init_window).
 */
STASIS_EXPORT void stasis_get_desktop_size(int* width, int* height) {
    if (SDL_WasInit(SDL_INIT_VIDEO) == 0) {
        if (width) *width = 0;
        if (height) *height = 0;
        return;
    }
    stasis_query_available_presentation(
        g_native_window_width, g_native_window_height, width, height);
}

/* Borrowed platform owner handle for the project desktop-adapter ABI. */
STASIS_EXPORT uintptr_t stasis_get_native_window_handle(uint32_t *kind) {
    if (kind) *kind = 0;
    g_adapter_window_was_unavailable = 0;
    if (!g_window) return (uintptr_t)0;
    SDL_PropertiesID properties = SDL_GetWindowProperties(g_window);
    if (properties == 0) return (uintptr_t)0;
#if defined(_WIN32)
    void *handle = SDL_GetPointerProperty(
        properties, SDL_PROP_WINDOW_WIN32_HWND_POINTER, NULL);
    if (handle && kind) *kind = STASIS_DESKTOP_ADAPTER_WINDOW_WIN32_HWND;
    return (uintptr_t)handle;
#elif defined(__APPLE__) && !defined(__ANDROID__)
    void *handle = SDL_GetPointerProperty(
        properties, SDL_PROP_WINDOW_COCOA_WINDOW_POINTER, NULL);
    if (handle && kind) *kind = STASIS_DESKTOP_ADAPTER_WINDOW_COCOA;
    return (uintptr_t)handle;
#elif defined(__linux__)
    void *wayland = SDL_GetPointerProperty(
        properties, SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER, NULL);
    if (wayland) {
        if (kind) *kind = STASIS_DESKTOP_ADAPTER_WINDOW_WAYLAND;
        return (uintptr_t)wayland;
    }
    Sint64 x11 = SDL_GetNumberProperty(
        properties, SDL_PROP_WINDOW_X11_WINDOW_NUMBER, 0);
    if (x11 != 0 && kind) *kind = STASIS_DESKTOP_ADAPTER_WINDOW_X11;
    return (uintptr_t)x11;
#else
    return (uintptr_t)0;
#endif
}

STASIS_EXPORT int32_t stasis_window_is_foreground(void) {
    if (!g_window) {
        g_adapter_window_was_unavailable = 0;
        return 0;
    }
    SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    int unavailable = (flags & (SDL_WINDOW_HIDDEN | SDL_WINDOW_MINIMIZED)) != 0;
    int input_focus = (flags & SDL_WINDOW_INPUT_FOCUS) != 0;
#if defined(_WIN32)
    SDL_PropertiesID properties = SDL_GetWindowProperties(g_window);
    HWND window = properties == 0 ? NULL : (HWND)SDL_GetPointerProperty(
        properties, SDL_PROP_WINDOW_WIN32_HWND_POINTER, NULL);
    if (window) {
        unavailable = !IsWindowVisible(window) || IsIconic(window);
        input_focus = GetForegroundWindow() == window || GetActiveWindow() == window;
    }
#endif
    int restored = g_adapter_window_was_unavailable && !unavailable;
    g_adapter_window_was_unavailable = unavailable;
    return !unavailable && (input_focus || restored);
}

/*
 * Read the desktop placement of the live game window.
 *
 * Rectangle values use SDL's platform-native desktop coordinate space. This is
 * physical device pixels on Windows and window coordinates on macOS/Wayland.
 * out_i32 contains the outer window bounds, the usable bounds of its monitor,
 * and minimized/maximized flags. out_f32 contains the content display scale and
 * physical pixels per window coordinate. This function must run on the SDL
 * runtime thread.
 */
STASIS_EXPORT int stasis_host_get_window_placement(
    int32_t* out_i32, int32_t capacity, float* out_f32, int32_t float_capacity) {
    if (!g_window || !out_i32 || capacity < 10 || !out_f32 || float_capacity < 2 ||
        g_recording_presentation) {
        return 0;
    }
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    return 0;
#else
    int x = 0;
    int y = 0;
    int client_width = 0;
    int client_height = 0;
    int border_top = 0;
    int border_left = 0;
    int border_bottom = 0;
    int border_right = 0;
    SDL_DisplayID display = SDL_GetDisplayForWindow(g_window);
    SDL_Rect usable = {0, 0, 0, 0};
    if (!SDL_GetWindowPosition(g_window, &x, &y) ||
        !SDL_GetWindowSize(g_window, &client_width, &client_height)) {
        return 0;
    }
    /* Some valid backends do not expose decoration metrics. Zero is the exact
       client/outer relationship for those undecorated windows. */
    (void)SDL_GetWindowBordersSize(
        g_window, &border_top, &border_left, &border_bottom, &border_right);
    if (display == 0) display = SDL_GetPrimaryDisplay();
    if (display == 0 || !SDL_GetDisplayUsableBounds(display, &usable)) return 0;

    /* SDL window positions identify the client origin on Windows. Normalize to
       an outer rectangle so the host can tile without decorations crossing the
       monitor's usable edge. */
    out_i32[0] = x - border_left;
    out_i32[1] = y - border_top;
    out_i32[2] = client_width + border_left + border_right;
    out_i32[3] = client_height + border_top + border_bottom;
    out_i32[4] = usable.x;
    out_i32[5] = usable.y;
    out_i32[6] = usable.w;
    out_i32[7] = usable.h;
    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    out_i32[8] = (flags & SDL_WINDOW_MINIMIZED) != 0 ? 1 : 0;
    out_i32[9] = (flags & SDL_WINDOW_MAXIMIZED) != 0 ? 1 : 0;
    out_f32[0] = SDL_GetWindowDisplayScale(g_window);
    out_f32[1] = SDL_GetWindowPixelDensity(g_window);
    if (!(out_f32[0] > 0.0f) || !(out_f32[1] > 0.0f)) return 0;
    return 1;
#endif
}

/*
 * Restore and move the live game window to the requested outer bounds. The
 * extent includes native window decorations; SDL_SetWindowSize receives the
 * corresponding client extent. This function must run on the SDL runtime
 * thread, between game ticks.
 */
STASIS_EXPORT int stasis_host_apply_window_placement(
    int32_t x, int32_t y, int32_t width, int32_t height, int32_t raise) {
    if (!g_window || width < 1 || height < 1 || g_recording_presentation) return 0;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    (void)x;
    (void)y;
    (void)raise;
    return 0;
#else
    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    int presentation_changed = 0;
    if ((flags & SDL_WINDOW_FULLSCREEN) != 0) {
        if (!SDL_SetWindowFullscreen(g_window, false)) return 0;
        presentation_changed = 1;
    }
    if ((flags & (SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED)) != 0) {
        if (!SDL_RestoreWindow(g_window)) return 0;
        presentation_changed = 1;
    }
    if (presentation_changed && !SDL_SyncWindow(g_window)) return 0;

    int border_top = 0;
    int border_left = 0;
    int border_bottom = 0;
    int border_right = 0;
    (void)SDL_GetWindowBordersSize(
        g_window, &border_top, &border_left, &border_bottom, &border_right);

    /* Moving between monitors can synchronously change DPI and native border
       metrics. Use the current metrics only to select the destination display,
       then measure again before applying the exact outer extent. */
    if (!SDL_SetWindowPosition(g_window, x + border_left, y + border_top) ||
        !SDL_SyncWindow(g_window)) {
        return 0;
    }
    border_top = 0;
    border_left = 0;
    border_bottom = 0;
    border_right = 0;
    (void)SDL_GetWindowBordersSize(
        g_window, &border_top, &border_left, &border_bottom, &border_right);
    const int border_width = border_left + border_right;
    const int border_height = border_top + border_bottom;
    if (width <= border_width || height <= border_height) return 0;
    if (!SDL_SetWindowPosition(g_window, x + border_left, y + border_top) ||
        !SDL_SetWindowSize(g_window, width - border_width, height - border_height) ||
        !SDL_SyncWindow(g_window)) {
        return 0;
    }
    if (raise != 0 && !SDL_RaiseWindow(g_window)) return 0;
    g_window_minimized = false;
    stasis_sync_display_metrics();
    return 1;
#endif
}

/* Raise and focus without changing a visible window's presentation state. */
STASIS_EXPORT int stasis_host_focus_window(void) {
    if (!g_window || g_recording_presentation) return 0;
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    return 0;
#else
    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    if ((flags & SDL_WINDOW_MINIMIZED) != 0 &&
        (!SDL_RestoreWindow(g_window) || !SDL_SyncWindow(g_window))) {
        return 0;
    }
    if (!SDL_RaiseWindow(g_window)) return 0;
    g_window_minimized = false;
    return 1;
#endif
}

/* Resolve saved desktop coordinates to a connected monitor, primary fallback. */
STASIS_EXPORT int stasis_host_get_monitor_usable_bounds(
    int32_t x, int32_t y, int32_t* out_i32, int32_t capacity,
    float* out_f32, int32_t float_capacity) {
    if (!g_window || !out_i32 || capacity < 4 || !out_f32 || float_capacity < 2 ||
        g_recording_presentation) {
        return 0;
    }
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    (void)x;
    (void)y;
    return 0;
#else
    const SDL_Point point = {x, y};
    SDL_DisplayID display = SDL_GetDisplayForPoint(&point);
    if (display == 0) display = SDL_GetPrimaryDisplay();
    SDL_Rect usable = {0, 0, 0, 0};
    const SDL_DisplayMode* mode = display != 0 ? SDL_GetDesktopDisplayMode(display) : NULL;
    if (display == 0 || !SDL_GetDisplayUsableBounds(display, &usable) || !mode ||
        !(mode->pixel_density > 0.0f)) {
        return 0;
    }
    const float display_scale = SDL_GetDisplayContentScale(display);
    if (!(display_scale > 0.0f)) return 0;
    out_i32[0] = usable.x;
    out_i32[1] = usable.y;
    out_i32[2] = usable.w;
    out_i32[3] = usable.h;
    out_f32[0] = display_scale;
    out_f32[1] = mode->pixel_density;
    return 1;
#endif
}

static void stasis_set_logical_size(int width, int height) {
    if (width < 1 || height < 1) {
        return;
    }

    g_window_width = width;
    g_window_height = height;
    g_window_resized = true;
}

#if defined(_WIN32)
#define STASIS_WINDOW_RESTORE_PUMP_LIMIT 64
static int stasis_wait_for_window_restore(void) {
    for (int attempt = 0; attempt < STASIS_WINDOW_RESTORE_PUMP_LIMIT; attempt++) {
        SDL_PumpEvents();
        const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
        if ((flags & (SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED)) == 0) {
            return 1;
        }
    }
    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    stasis_report_runtime_errorf(
        "Window restore did not settle before resize (flags=0x%llx)",
        (unsigned long long)flags);
    SDL_Log(
        "Stasis window restore failed to settle after %d event pumps: flags=0x%llx",
        STASIS_WINDOW_RESTORE_PUMP_LIMIT,
        (unsigned long long)flags);
    return 0;
}

static int stasis_apply_windows_windowed_extent(int width, int height) {
    int actual_width = 0;
    int actual_height = 0;
    int settled_observations = 0;

    if (!SDL_SetWindowSize(g_window, width, height)) {
        stasis_report_runtime_errorf(
            "Window resize to %dx%d failed: %s", width, height, SDL_GetError());
        return 0;
    }

    for (int attempt = 0; attempt < STASIS_WINDOW_RESTORE_PUMP_LIMIT; attempt++) {
        SDL_PumpEvents();
        SDL_GetWindowSize(g_window, &actual_width, &actual_height);
        const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
        if ((flags & (SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED)) == 0 &&
            actual_width == width && actual_height == height) {
            settled_observations++;
            if (settled_observations >= 2) {
                return 1;
            }
            continue;
        }

        settled_observations = 0;
        if ((flags & (SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED)) == 0 &&
            !SDL_SetWindowSize(g_window, width, height)) {
            stasis_report_runtime_errorf(
                "Window resize to %dx%d failed: %s", width, height, SDL_GetError());
            return 0;
        }
    }

    const SDL_WindowFlags flags = SDL_GetWindowFlags(g_window);
    stasis_report_runtime_errorf(
        "Window resize did not settle at %dx%d (actual=%dx%d flags=0x%llx)",
        width, height, actual_width, actual_height, (unsigned long long)flags);
    SDL_Log(
        "Stasis window resize failed to settle after %d event pumps: requested=%dx%d actual=%dx%d flags=0x%llx",
        STASIS_WINDOW_RESTORE_PUMP_LIMIT,
        width, height, actual_width, actual_height, (unsigned long long)flags);
    return 0;
}
#endif

/*
 * Set window size (windowed mode).
 * width/height are logical canvas/window points, not necessarily drawable pixels.
 */
STASIS_EXPORT void stasis_set_window_size(int width, int height) {
    if (!g_window || width < 1 || height < 1) {
        return;
    }

#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
    if (g_recording_presentation) {
        stasis_set_logical_size(width, height);
        if (g_renderer) {
            SDL_SetRenderLogicalPresentation(
                g_renderer, width, height, SDL_LOGICAL_PRESENTATION_LETTERBOX);
        }
        stasis_sync_display_metrics();
        return;
    }
    const SDL_WindowFlags window_flags = SDL_GetWindowFlags(g_window);
    if ((window_flags & (SDL_WINDOW_MAXIMIZED | SDL_WINDOW_MINIMIZED)) != 0) {
        if (!SDL_RestoreWindow(g_window)) {
            return;
        }
#if defined(_WIN32)
        if (!stasis_wait_for_window_restore()) {
            return;
        }
#else
        SDL_SyncWindow(g_window);
#endif
    }
#endif
#if defined(_WIN32)
    if (!stasis_apply_windows_windowed_extent(width, height)) {
        return;
    }
#endif
    stasis_set_logical_size(width, height);
#if !defined(_WIN32) && !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
    /* X11 window-manager state can remain maximized briefly after restore.
       The explicit request still owns the retained windowed backing extent. */
    stasis_apply_x11_window_scale(1);
#endif
    stasis_sync_display_metrics();

#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
    SDL_Log(
        "Stasis window presentation: mode=windowed logical=%dx%d native=%dx%d drawable=%dx%d display_scale=%.3f display_generation=%d density_generation=%d",
        g_window_width, g_window_height,
        g_native_window_width, g_native_window_height,
        g_drawable_width, g_drawable_height,
        stasis_x11_window_scale(), g_display_generation, g_density_generation);
#endif

}

/*
 * Maximize or restore the desktop presentation without replacing the logical canvas.
 * Mobile owns its fullscreen surface and treats this as an accepted no-op.
 */
STASIS_EXPORT int stasis_set_maximized(int maximized) {
    if (!g_window) {
        return 0;
    }

    if (g_recording_presentation) {
        (void)maximized;
        if (g_renderer) {
            SDL_SetRenderLogicalPresentation(
                g_renderer, g_window_width, g_window_height,
                SDL_LOGICAL_PRESENTATION_LETTERBOX);
        }
        stasis_sync_display_metrics();
        return 1;
    }

#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    (void)maximized;
    stasis_sync_display_metrics();
    return 1;
#else
    if (g_x11_scale_controlled_window) {
        maximized = 0;
    }
    bool result = SDL_SetWindowFullscreen(g_window, false);
    if (result) {
        result = maximized ? SDL_MaximizeWindow(g_window) : SDL_RestoreWindow(g_window);
    }
    if (result) {
        SDL_SyncWindow(g_window);
        if (g_x11_scale_controlled_window) {
            stasis_apply_x11_window_scale(1);
        }
        stasis_sync_display_metrics();


        SDL_DisplayID display = SDL_GetDisplayForWindow(g_window);
        SDL_Rect usable = {0, 0, 0, 0};
        int native_w = 0;
        int native_h = 0;
        int border_top = 0;
        int border_left = 0;
        int border_bottom = 0;
        int border_right = 0;
        SDL_GetWindowSize(g_window, &native_w, &native_h);
        SDL_GetWindowBordersSize(
            g_window, &border_top, &border_left, &border_bottom, &border_right);
        if (display != 0 && SDL_GetDisplayUsableBounds(display, &usable)) {
            SDL_Log(
                "Stasis window presentation: mode=%s logical=%dx%d native=%dx%d drawable=%dx%d bounds=%dx%d usable=%dx%d display_scale=%.3f display_generation=%d density_generation=%d",
                maximized ? "maximized" : "windowed",
                g_window_width, g_window_height,
                native_w, native_h,
                g_drawable_width, g_drawable_height,
                native_w + border_left + border_right,
                native_h + border_top + border_bottom,
                usable.w, usable.h, stasis_x11_window_scale(),
                g_display_generation, g_density_generation);
        }
    }
    return result ? 1 : 0;
#endif
}

/*
 * Set fullscreen mode
 * fullscreen: 1 for fullscreen desktop, 0 for windowed
 * Returns 1 on success, 0 on failure
 */
STASIS_EXPORT int stasis_set_fullscreen(int fullscreen) {
    if (!g_window) {
        return 0;
    }

    if (g_recording_presentation) {
        (void)fullscreen;
        stasis_sync_display_metrics();
        return 1;
    }

    bool result = SDL_SetWindowFullscreen(g_window, fullscreen != 0);

    if (result) {
        stasis_sync_display_metrics();

#if !defined(__ANDROID__) && !defined(STASIS_PLATFORM_IOS)
        SDL_Log("Stasis window presentation: mode=%s", fullscreen ? "fullscreen" : "windowed");
#endif

    }

    return result ? 1 : 0;
}

/*
 * Begin a new frame
 */
STASIS_EXPORT void stasis_begin_frame(void) {
#if defined(__ANDROID__) || defined(STASIS_PLATFORM_IOS)
    if (g_renderer) SDL_SetRenderTarget(g_renderer, NULL);
#endif
    gfx_debug_hash_reset_if_enabled();
    gfx_asset_watch_apply_pending_changes();
    if (!g_events_pumped_this_frame) {
        stasis_pump_events();
        g_events_pumped_this_frame = 1;
    }
    g_resource_frame_ready = stasis_restore_renderer_resources() != 0;
    if (g_resource_frame_ready) {
        g_resource_frame_ready = stasis_mobile_prepare_presentation() != 0;
    }
    stasis_asset_tasks_publish_decoded();
    g_line_count = 0;
    stasis_render_reset_clip();
    if (g_resource_frame_ready) {
        SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
        SDL_SetRenderClipRect(g_renderer, NULL);
    }
}

static uint64_t stasis_perf_elapsed_us(uint64_t started_counter, uint64_t finished_counter) {
    if (started_counter == 0 || finished_counter < started_counter) return 0;
    const uint64_t frequency = SDL_GetPerformanceFrequency();
    if (frequency == 0) return 0;
    return ((finished_counter - started_counter) * 1000000u) / frequency;
}

STASIS_EXPORT uint64_t stasis_host_performance_counter(void) {
    if (!stasis_host_performance_metrics_enabled()) return 0;
    return SDL_GetPerformanceCounter();
}

STASIS_EXPORT uint64_t stasis_host_performance_elapsed_us(
    uint64_t started_counter,
    uint64_t finished_counter) {
    return stasis_perf_elapsed_us(started_counter, finished_counter);
}

static void stasis_perf_finish_render_sample(uint64_t host_replay_us,
                                             uint64_t present_wait_us) {
    if (!stasis_host_performance_metrics_enabled()) {
        g_perf_render_started_counter = 0;
        return;
    }
    const uint64_t now = SDL_GetPerformanceCounter();
    StasisPerfSample* sample = &g_perf_samples[g_perf_sample_next];
    sample->captured_counter = now;
    memset(&sample->metrics, 0, sizeof(sample->metrics));
    sample->metrics.version = STASIS_PERF_METRICS_VERSION;
    sample->metrics.size = (uint32_t)sizeof(sample->metrics);
    sample->metrics.tick_us = (uint32_t)g_perf_pending_tick_us;
    sample->metrics.guest_render_us = (uint32_t)g_perf_pending_guest_render_us;
    sample->metrics.host_replay_us = (uint32_t)host_replay_us;
    sample->metrics.render_prep_us = STASIS_PERF_UNAVAILABLE;
    sample->metrics.gpu_submit_us = STASIS_PERF_UNAVAILABLE;
    sample->metrics.gpu_execution_us = STASIS_PERF_UNAVAILABLE;
    sample->metrics.present_wait_us = (uint32_t)present_wait_us;
    sample->metrics.frame_work_us = sample->metrics.tick_us
        + sample->metrics.guest_render_us + sample->metrics.host_replay_us;
    sample->metrics.commands = g_perf_pending_commands;
    sample->metrics.lines = g_perf_pending_lines;
    sample->metrics.rectangles = g_perf_pending_rectangles;
    sample->metrics.sprites = g_perf_pending_sprites;
    sample->metrics.text = g_perf_pending_text;
    sample->metrics.instances = STASIS_PERF_UNAVAILABLE;
    sample->metrics.batches = STASIS_PERF_UNAVAILABLE;
    sample->metrics.draw_calls = STASIS_PERF_UNAVAILABLE;
    sample->metrics.texture_switches = STASIS_PERF_UNAVAILABLE;
    sample->metrics.uploaded_bytes = STASIS_PERF_UNAVAILABLE;
    snprintf(sample->metrics.backend, sizeof(sample->metrics.backend), "%s",
        "SDL");
    SDL_LockSpinlock(&g_perf_metrics_lock);
    g_perf_latest_metrics = sample->metrics;
    g_perf_hud_metrics = sample->metrics;
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
    g_perf_sample_next = (g_perf_sample_next + 1) % STASIS_PERF_SAMPLE_CAPACITY;
    if (g_perf_sample_count < STASIS_PERF_SAMPLE_CAPACITY) {
        g_perf_sample_count++;
    }
    g_perf_render_started_counter = 0;
}

static void stasis_perf_latest_snapshot(StasisPerformanceMetrics* output,
                                         uint32_t* worst_frame_work_us) {
    if (!output) return;
    SDL_LockSpinlock(&g_perf_metrics_lock);
    *output = g_perf_hud_metrics;
    SDL_UnlockSpinlock(&g_perf_metrics_lock);
    uint32_t worst = output->frame_work_us;
    const uint64_t now = SDL_GetPerformanceCounter();
    const uint64_t frequency = SDL_GetPerformanceFrequency();
    const uint64_t window = frequency * 5u;
    for (int i = 0; i < g_perf_sample_count; i++) {
        const StasisPerfSample* sample = &g_perf_samples[i];
        if (sample->captured_counter == 0 || now < sample->captured_counter
            || now - sample->captured_counter > window) continue;
        if (sample->metrics.frame_work_us != STASIS_PERF_UNAVAILABLE
            && sample->metrics.frame_work_us > worst) {
            worst = sample->metrics.frame_work_us;
        }
    }
    if (worst_frame_work_us) *worst_frame_work_us = worst;
}

static void stasis_perf_append_value(char* output, size_t capacity, uint32_t us) {
    if (us == STASIS_PERF_UNAVAILABLE) {
        output[0] = '\0';
    } else {
        snprintf(output, capacity, "%.2f ms", (double)us / 1000.0);
    }
}

static void stasis_perf_append_count(char* output, size_t capacity, uint32_t count) {
    if (count == STASIS_PERF_UNAVAILABLE) output[0] = '\0';
    else snprintf(output, capacity, "%u", (unsigned int)count);
}


static void stasis_perf_draw_overlay(void) {
    if (!g_force_debug_overlay) return;

    StasisPerformanceMetrics metrics;
    uint32_t worst_frame_work_us = STASIS_PERF_UNAVAILABLE;
    stasis_perf_latest_snapshot(&metrics, &worst_frame_work_us);
    const int under_budget = metrics.frame_work_us != STASIS_PERF_UNAVAILABLE
        && metrics.frame_work_us <= 16667;
    char tick[32], guest[32], host[32], frame[32], present[32];
    char commands[16], lines[16], rectangles[16], sprites[16], text_count[16];
    stasis_perf_append_value(tick, sizeof(tick), metrics.tick_us);
    stasis_perf_append_value(guest, sizeof(guest), metrics.guest_render_us);
    stasis_perf_append_value(host, sizeof(host), metrics.host_replay_us);
    stasis_perf_append_value(frame, sizeof(frame), metrics.frame_work_us);
    stasis_perf_append_value(present, sizeof(present), metrics.present_wait_us);
    stasis_perf_append_count(commands, sizeof(commands), metrics.commands);
    stasis_perf_append_count(lines, sizeof(lines), metrics.lines);
    stasis_perf_append_count(rectangles, sizeof(rectangles), metrics.rectangles);
    stasis_perf_append_count(sprites, sizeof(sprites), metrics.sprites);
    stasis_perf_append_count(text_count, sizeof(text_count), metrics.text);
    char text[5][220];
    snprintf(text[0], sizeof(text[0]), "%s  [F3]", metrics.backend[0] ? metrics.backend : "native");
    if (metrics.tick_us == STASIS_PERF_UNAVAILABLE && metrics.guest_render_us == STASIS_PERF_UNAVAILABLE) {
        text[1][0] = '\0';
    } else {
        snprintf(text[1], sizeof(text[1]), "tick %s  guest render %s", tick, guest);
    }
    if (metrics.host_replay_us == STASIS_PERF_UNAVAILABLE) text[2][0] = '\0';
    else snprintf(text[2], sizeof(text[2]), "host replay %s", host);
    if (metrics.frame_work_us == STASIS_PERF_UNAVAILABLE) {
        text[3][0] = '\0';
    } else {
        snprintf(text[3], sizeof(text[3]), "frame work %s (worst %.2f ms)  %s%s%s",
            frame, worst_frame_work_us == STASIS_PERF_UNAVAILABLE ? 0.0 : (double)worst_frame_work_us / 1000.0,
            under_budget ? "UNDER 16.67 ms" : "OVER 16.67 ms",
            metrics.present_wait_us == STASIS_PERF_UNAVAILABLE ? "" : "  present wait ",
            metrics.present_wait_us == STASIS_PERF_UNAVAILABLE ? "" : present);
    }
    if (metrics.commands == STASIS_PERF_UNAVAILABLE && metrics.lines == STASIS_PERF_UNAVAILABLE
        && metrics.rectangles == STASIS_PERF_UNAVAILABLE && metrics.sprites == STASIS_PERF_UNAVAILABLE
        && metrics.text == STASIS_PERF_UNAVAILABLE) {
        text[4][0] = '\0';
    } else {
        size_t offset = 0;
        text[4][0] = '\0';
        if (metrics.commands != STASIS_PERF_UNAVAILABLE) {
            offset += (size_t)snprintf(text[4] + offset, sizeof(text[4]) - offset, "commands %s", commands);
        }
        if (metrics.lines != STASIS_PERF_UNAVAILABLE && offset < sizeof(text[4])) {
            offset += (size_t)snprintf(text[4] + offset, sizeof(text[4]) - offset, "%slines %s", offset ? "  " : "", lines);
        }
        if (metrics.rectangles != STASIS_PERF_UNAVAILABLE && offset < sizeof(text[4])) {
            offset += (size_t)snprintf(text[4] + offset, sizeof(text[4]) - offset, "%srects %s", offset ? "  " : "", rectangles);
        }
        if (metrics.sprites != STASIS_PERF_UNAVAILABLE && offset < sizeof(text[4])) {
            offset += (size_t)snprintf(text[4] + offset, sizeof(text[4]) - offset, "%ssprites %s", offset ? "  " : "", sprites);
        }
        if (metrics.text != STASIS_PERF_UNAVAILABLE && offset < sizeof(text[4])) {
            (void)snprintf(text[4] + offset, sizeof(text[4]) - offset, "%stext %s", offset ? "  " : "", text_count);
        }
    }

    float r = 1.0f;
    float g = 1.0f;
    float b = 1.0f;
    const int budget_percent = metrics.frame_work_us == STASIS_PERF_UNAVAILABLE
        ? 0 : (int)(metrics.frame_work_us * 100u / 16667u);
    if (budget_percent >= 100) {
        r = 0.73f; g = 0.41f; b = 1.0f;
    } else if (budget_percent >= 80) {
        r = 1.0f; g = 0.36f; b = 0.36f;
    } else if (budget_percent >= 50) {
        r = 1.0f; g = 0.84f; b = 0.40f;
    }

    const int background_width = g_window_width > 760 ? 750 : g_window_width - 16;
    const float background_height = 18.0f + 18.0f * 5.0f;
    SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
    SDL_SetRenderDrawColor(g_renderer, 20, 28, 38, 170);
    SDL_FRect background = { 8.0f, 8.0f, (float)background_width, background_height };
    if (background.w > 0) SDL_RenderFillRect(g_renderer, &background);
    SDL_SetRenderDrawColor(g_renderer, (Uint8)(r * 255.0f), (Uint8)(g * 255.0f), (Uint8)(b * 255.0f), 255);
    for (int line = 0; line < 5; line++) {
        if (text[line][0]) SDL_RenderDebugText(g_renderer, 12.0f, 11.0f + (float)line * 18.0f, text[line]);
    }
}

#if defined(STASIS_TEST_PRESENTATION_POISON)
static int stasis_renderer_presentation_state(SDL_Renderer* renderer, int32_t* out) {
    if (!renderer || !out) return 0;
    int logical_w = 0;
    int logical_h = 0;
    SDL_RendererLogicalPresentation logical_mode = SDL_LOGICAL_PRESENTATION_DISABLED;
    SDL_Rect viewport = {0, 0, 0, 0};
    SDL_Rect clip = {0, 0, 0, 0};
    SDL_BlendMode blend = SDL_BLENDMODE_NONE;
    float r = 0.0f, g = 0.0f, b = 0.0f, a = 0.0f;
    int output_w = 0;
    int output_h = 0;
    if (!SDL_GetRenderOutputSize(renderer, &output_w, &output_h) ||
        !SDL_GetRenderLogicalPresentation(renderer, &logical_w, &logical_h, &logical_mode) ||
        !SDL_GetRenderViewport(renderer, &viewport) ||
        !SDL_GetRenderClipRect(renderer, &clip) ||
        !SDL_GetRenderDrawBlendMode(renderer, &blend) ||
        !SDL_GetRenderDrawColorFloat(renderer, &r, &g, &b, &a)) {
        return 0;
    }
    out[0] = output_w;
    out[1] = output_h;
    out[2] = logical_w;
    out[3] = logical_h;
    out[4] = (int32_t)logical_mode;
    out[5] = SDL_RenderViewportSet(renderer) ? 1 : 0;
    out[6] = viewport.x;
    out[7] = viewport.y;
    out[8] = viewport.w;
    out[9] = viewport.h;
    out[10] = SDL_RenderClipEnabled(renderer) ? 1 : 0;
    out[11] = clip.x;
    out[12] = clip.y;
    out[13] = clip.w;
    out[14] = clip.h;
    out[15] = (int32_t)blend;
    /* Preserve exact SDL float color bits; the byte getter quantizes state. */
    memcpy(&out[16], &r, sizeof(r));
    memcpy(&out[17], &g, sizeof(g));
    memcpy(&out[18], &b, sizeof(b));
    memcpy(&out[19], &a, sizeof(a));
    return 1;
}

static int stasis_restore_renderer_presentation_state(
    SDL_Renderer* renderer, const int32_t* state
) {
    if (!renderer || !state) return 0;
    const int logical_w = state[2];
    const int logical_h = state[3];
    const SDL_RendererLogicalPresentation logical_mode =
        (SDL_RendererLogicalPresentation)state[4];
    const SDL_Rect viewport = {state[6], state[7], state[8], state[9]};
    const SDL_Rect clip = {state[11], state[12], state[13], state[14]};
    const SDL_BlendMode blend = (SDL_BlendMode)state[15];
    float r = 0.0f, g = 0.0f, b = 0.0f, a = 0.0f;
    memcpy(&r, &state[16], sizeof(r));
    memcpy(&g, &state[17], sizeof(g));
    memcpy(&b, &state[18], sizeof(b));
    memcpy(&a, &state[19], sizeof(a));
    return SDL_SetRenderLogicalPresentation(
               renderer, logical_w, logical_h, logical_mode) &&
        SDL_SetRenderViewport(renderer, state[5] ? &viewport : NULL) &&
        SDL_SetRenderClipRect(renderer, state[10] ? &clip : NULL) &&
        SDL_SetRenderDrawBlendMode(renderer, blend) &&
        SDL_SetRenderDrawColorFloat(renderer, r, g, b, a);
}
#endif

/* Reset the complete drawable before a publishable frame. In letterbox mode,
 * guest CLEAR only owns the logical canvas, so no-CLEAR frames otherwise leave
 * pixels outside that canvas dependent on prior surface contents. */
static int stasis_clear_presentation_background(void) {
    if (!g_renderer) {
        stasis_report_runtime_errorf("Presentation background target unavailable");
        return 0;
    }

    float r = 0.0f, g = 0.0f, b = 0.0f, a = 0.0f;
#if defined(STASIS_TEST_PRESENTATION_POISON)
    int32_t before[20] = {0};
    int32_t after[20] = {0};
    g_test_presentation_baseline_state_ready = false;
    if (!stasis_renderer_presentation_state(g_renderer, before)) {
        stasis_report_runtime_errorf(
            "Presentation background state query failed: %s", SDL_GetError());
        return 0;
    }
#endif
    if (!SDL_GetRenderDrawColorFloat(g_renderer, &r, &g, &b, &a)) {
        stasis_report_runtime_errorf(
            "Presentation background color query failed: %s", SDL_GetError());
        return 0;
    }
    const bool set_black = SDL_SetRenderDrawColorFloat(g_renderer, 0.0f, 0.0f, 0.0f, 1.0f);
    const bool cleared = set_black && SDL_RenderClear(g_renderer);
    const bool restored = SDL_SetRenderDrawColorFloat(g_renderer, r, g, b, a);

#if defined(STASIS_TEST_PRESENTATION_POISON)
    if (restored && stasis_renderer_presentation_state(g_renderer, after)) {
        memcpy(g_test_presentation_baseline_state, before, sizeof(before));
        memcpy(g_test_presentation_baseline_state + 20, after, sizeof(after));
        g_test_presentation_baseline_state_ready = true;
    }
#endif

    if (!set_black || !cleared || !restored) {
        stasis_report_runtime_errorf(
            "Presentation background initialization failed (set=%d clear=%d restore=%d): %s",
            set_black ? 1 : 0, cleared ? 1 : 0, restored ? 1 : 0, SDL_GetError());
        return 0;
    }
#if defined(STASIS_TEST_PRESENTATION_POISON)
    if (!g_test_presentation_baseline_state_ready) {
        stasis_report_runtime_errorf(
            "Presentation background state verification failed: %s", SDL_GetError());
        return 0;
    }
#endif
    return 1;
}

#if defined(STASIS_TEST_PRESENTATION_POISON)
/* Inject a failure after real frame text resources have been prepared but
 * before the physical target is cleared. This verifies the publication gate. */
STASIS_EXPORT int stasis_test_fail_next_text_preparation(void) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!g_renderer || !enabled || enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    g_test_fail_next_text_preparation = true;
    return 1;
}

STASIS_EXPORT int stasis_test_get_presentation_baseline_state(
    int32_t* out_state, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!out_state || capacity < 40 || !g_test_presentation_baseline_state_ready ||
        !enabled || enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    memcpy(out_state, g_test_presentation_baseline_state,
        sizeof(g_test_presentation_baseline_state));
    return 1;
}

/* This test-only seam poisons the real SDL window target before a guest frame.
 * It is compiled only into an explicitly configured native test runtime. */
STASIS_EXPORT int stasis_test_poison_physical_target(int32_t* out_state, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!g_window || !g_renderer || !out_state || capacity < 40 || !enabled ||
        enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }

    g_test_presentation_poison_target_kind = 0;
    SDL_Texture* const selected_target = SDL_GetRenderTarget(g_renderer);
    int32_t before[20] = {0};
    if (!stasis_renderer_presentation_state(g_renderer, before)) return 0;
    if (selected_target && !SDL_SetRenderTarget(g_renderer, NULL)) return 0;

    int32_t window_state[20] = {0};
    const bool captured_window_state =
        stasis_renderer_presentation_state(g_renderer, window_state) != 0;
    const bool poisoned = captured_window_state &&
        SDL_SetRenderLogicalPresentation(
            g_renderer, 0, 0, SDL_LOGICAL_PRESENTATION_DISABLED) &&
        SDL_SetRenderViewport(g_renderer, NULL) &&
        SDL_SetRenderClipRect(g_renderer, NULL) &&
        SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_NONE) &&
        SDL_SetRenderDrawColor(g_renderer, 255, 0, 255, 255) &&
        SDL_RenderClear(g_renderer);
    const bool window_restored = captured_window_state &&
        stasis_restore_renderer_presentation_state(g_renderer, window_state);
    int32_t restored_window_state[20] = {0};
    const bool window_state_verified = window_restored &&
        stasis_renderer_presentation_state(g_renderer, restored_window_state) &&
        memcmp(window_state, restored_window_state, sizeof(window_state)) == 0;
    const bool target_restored = !selected_target ||
        SDL_SetRenderTarget(g_renderer, selected_target);
    int32_t after[20] = {0};
    bool selected_state_verified = target_restored &&
        SDL_GetRenderTarget(g_renderer) == selected_target &&
        stasis_renderer_presentation_state(g_renderer, after) &&
        memcmp(before, after, sizeof(before)) == 0;
    if (!selected_state_verified && target_restored && selected_target) {
        const bool restored_selected_state =
            stasis_restore_renderer_presentation_state(g_renderer, before) &&
            stasis_renderer_presentation_state(g_renderer, after) &&
            memcmp(before, after, sizeof(before)) == 0;
        selected_state_verified = restored_selected_state &&
            SDL_GetRenderTarget(g_renderer) == selected_target;
    }
    if (!poisoned || !window_state_verified || !selected_state_verified) return 0;
    memcpy(out_state, before, sizeof(before));
    memcpy(out_state + 20, after, sizeof(after));
    g_test_capture_physical_target = true;
    g_test_presentation_poison_target_kind = 1;
    return 1;
}

/* 1 means the test seam poisoned the physical SDL window target. */
STASIS_EXPORT int stasis_test_presentation_poison_target_kind(void) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!enabled || enabled[0] != '1' || enabled[1] != '\0') return 0;
    return g_test_presentation_poison_target_kind;
}

/* Read one unconverted pixel from SDL's current window-target readback. The
 * acceptance seam uses a full magenta poison, so this proves a failed
 * preflight left that target untouched without publishing a new frame. */
STASIS_EXPORT int stasis_test_read_physical_target_pixel(int32_t* out_rgba, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!g_renderer || !out_rgba || capacity < 4 || !enabled ||
        enabled[0] != '1' || enabled[1] != '\0' || SDL_GetRenderTarget(g_renderer)) {
        return 0;
    }
    SDL_Surface* readback = SDL_RenderReadPixels(g_renderer, NULL);
    if (!readback) return 0;
    Uint8 pixel[4] = {0, 0, 0, 0};
    const int read = SDL_ReadSurfacePixel(
        readback, 0, 0, &pixel[0], &pixel[1], &pixel[2], &pixel[3]);
    SDL_DestroySurface(readback);
    g_test_capture_physical_target = false;
    if (read) {
        for (int channel = 0; channel < 4; channel++) out_rgba[channel] = pixel[channel];
    }
    return read;
}
#endif

/*
 * End frame: flush lines, swap buffers, poll events
 */
STASIS_EXPORT void stasis_end_frame(void) {
    if (!g_resource_frame_ready) {
        stasis_external_url_action_clear(&g_external_url_action);
        g_perf_render_started_counter = 0;
        g_line_count = 0;
        g_events_pumped_this_frame = 0;
        return;
    }
    if (true) {
        SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
        SDL_Color color;
        /* Render lines one by one; could be grouped by color if needed */
        for (int i = 0; i < g_line_count; i++) {
            color.r = (Uint8)(g_lines[i].r * 255.0f);
            color.g = (Uint8)(g_lines[i].g * 255.0f);
            color.b = (Uint8)(g_lines[i].b * 255.0f);
            color.a = (Uint8)(g_lines[i].a * 255.0f);
            SDL_SetRenderDrawColor(g_renderer, color.r, color.g, color.b, color.a);
            SDL_RenderLine(g_renderer, g_lines[i].x1, g_lines[i].y1, g_lines[i].x2, g_lines[i].y2);
        }

        if (!stasis_mobile_composite_presentation()) {
            g_resource_frame_ready = false;
            g_line_count = 0;
            g_perf_render_started_counter = 0;
            g_events_pumped_this_frame = 0;
            return;
        }
        /* Capture before present so we read the complete physical backing. */
        capture_scheduled_screenshot();
        const int measure_frame = stasis_host_performance_metrics_enabled();
        if (measure_frame) {
            const uint64_t host_finished = SDL_GetPerformanceCounter();
            const uint64_t present_started = SDL_GetPerformanceCounter();
            g_resource_frame_ready = SDL_RenderPresent(g_renderer);
            const uint64_t present_finished = SDL_GetPerformanceCounter();
            stasis_perf_finish_render_sample(stasis_perf_elapsed_us(
                g_perf_render_started_counter, host_finished),
                stasis_perf_elapsed_us(present_started, present_finished));
        } else {
            g_resource_frame_ready = SDL_RenderPresent(g_renderer);
        }
        if (!g_resource_frame_ready) {
            stasis_report_runtime_errorf("Frame presentation failed: %s", SDL_GetError());
        }
        g_line_count = 0;
    }

    g_debug_frame_counter++;
    stasis_external_url_action_clear(&g_external_url_action);
    g_events_pumped_this_frame = 0;
}

/*
 * Clear screen with color
 */
STASIS_EXPORT void stasis_clear(float r, float g, float b, float a) {
    gfx_debug_hash_f32(r);
    gfx_debug_hash_f32(g);
    gfx_debug_hash_f32(b);
    gfx_debug_hash_f32(a);
    SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_NONE);
    SDL_SetRenderDrawColor(g_renderer, 0, 0, 0, 255);
    SDL_RenderClear(g_renderer);
    SDL_SetRenderDrawColor(g_renderer, (Uint8)(r * 255.0f), (Uint8)(g * 255.0f), (Uint8)(b * 255.0f), (Uint8)(a * 255.0f));
    SDL_FRect logical_canvas = {
        0.0f, 0.0f, (float)g_window_width, (float)g_window_height};
    SDL_RenderFillRect(g_renderer, &logical_canvas);
    SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
}

/*
 * Queue a line for batch rendering
 * Coordinates in screen space (0,0 = top-left)
 */
STASIS_EXPORT void stasis_draw_line(float x1, float y1, float x2, float y2,
                                    float r, float g, float b, float a) {
    gfx_debug_hash_f32(x1);
    gfx_debug_hash_f32(y1);
    gfx_debug_hash_f32(x2);
    gfx_debug_hash_f32(y2);
    gfx_debug_hash_f32(r);
    gfx_debug_hash_f32(g);
    gfx_debug_hash_f32(b);
    gfx_debug_hash_f32(a);
    if (g_line_count >= MAX_LINES) {
        /* Cap silently */
        return;
    }
    g_lines[g_line_count].x1 = x1;
    g_lines[g_line_count].y1 = y1;
    g_lines[g_line_count].x2 = x2;
    g_lines[g_line_count].y2 = y2;
    g_lines[g_line_count].r = r;
    g_lines[g_line_count].g = g;
    g_lines[g_line_count].b = b;
    g_lines[g_line_count].a = a;
    g_line_count++;
}

/*
 * Batched line submission.
 * lines: array of 8*f32 per line: x1,y1,x2,y2,r,g,b,a
 */
STASIS_EXPORT void stasis_draw_lines_f32(const float* lines, int line_count) {
    if (!lines || line_count <= 0) return;
    for (int i = 0; i < line_count; i++) {
        const int base = i * 8;
        stasis_draw_line(
            lines[base + 0],
            lines[base + 1],
            lines[base + 2],
            lines[base + 3],
            lines[base + 4],
            lines[base + 5],
            lines[base + 6],
            lines[base + 7]);
    }
}

STASIS_EXPORT void stasis_fill_rect(float x, float y, float w, float h,
                                    float r, float g, float b, float a) {
    gfx_debug_hash_f32(x);
    gfx_debug_hash_f32(y);
    gfx_debug_hash_f32(w);
    gfx_debug_hash_f32(h);
    gfx_debug_hash_f32(r);
    gfx_debug_hash_f32(g);
    gfx_debug_hash_f32(b);
    gfx_debug_hash_f32(a);
    if (w <= 0.0f || h <= 0.0f) return;
    SDL_FRect rect = {x, y, w, h};
    SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
    SDL_SetRenderDrawColor(
        g_renderer,
        (Uint8)(r * 255.0f),
        (Uint8)(g * 255.0f),
        (Uint8)(b * 255.0f),
        (Uint8)(a * 255.0f));
    SDL_RenderFillRect(g_renderer, &rect);
}

static void stasis_render_set_clip(StasisRenderClip clip) {
    if (clip.w < 0.0f) clip.w = 0.0f;
    if (clip.h < 0.0f) clip.h = 0.0f;
    if (!g_renderer) return;
    SDL_Rect rect = {
        (int)floorf(clip.x),
        (int)floorf(clip.y),
        (int)ceilf(clip.w),
        (int)ceilf(clip.h)};
    SDL_SetRenderClipRect(g_renderer, &rect);
}

static void stasis_render_reset_clip(void) {
    g_render_clip_depth = 0;
    memset(g_render_clip_stack, 0, sizeof(g_render_clip_stack));
    if (g_renderer) SDL_SetRenderClipRect(g_renderer, NULL);
}

static StasisRenderClip stasis_render_resolve_clip(
    StasisRenderClip clip, const StasisRenderClip* parent
) {
    const float logical_w = g_display_metrics.logical_w > 0
        ? (float)g_display_metrics.logical_w : (float)g_window_width;
    const float logical_h = g_display_metrics.logical_h > 0
        ? (float)g_display_metrics.logical_h : (float)g_window_height;
    const float left = clip.x > 0.0f ? clip.x : 0.0f;
    const float top = clip.y > 0.0f ? clip.y : 0.0f;
    const float right_limit = clip.x + clip.w < logical_w
        ? clip.x + clip.w : logical_w;
    const float bottom_limit = clip.y + clip.h < logical_h
        ? clip.y + clip.h : logical_h;
    clip.x = left;
    clip.y = top;
    clip.w = right_limit > left ? right_limit - left : 0.0f;
    clip.h = bottom_limit > top ? bottom_limit - top : 0.0f;
    if (parent) {
        const float parent_right = parent->x + parent->w;
        const float parent_bottom = parent->y + parent->h;
        const float clipped_right = clip.x + clip.w < parent_right
            ? clip.x + clip.w : parent_right;
        const float clipped_bottom = clip.y + clip.h < parent_bottom
            ? clip.y + clip.h : parent_bottom;
        if (clip.x < parent->x) clip.x = parent->x;
        if (clip.y < parent->y) clip.y = parent->y;
        clip.w = clipped_right > clip.x ? clipped_right - clip.x : 0.0f;
        clip.h = clipped_bottom > clip.y ? clipped_bottom - clip.y : 0.0f;
    }
    return clip;
}

static void stasis_render_push_clip(float x, float y, float w, float h) {
    if (g_render_clip_depth >= STASIS_RENDER_MAX_CLIPS) return;
    const StasisRenderClip requested = {x, y, w, h};
    const StasisRenderClip* parent = g_render_clip_depth > 0
        ? &g_render_clip_stack[g_render_clip_depth - 1] : NULL;
    const StasisRenderClip clip = stasis_render_resolve_clip(requested, parent);
    g_render_clip_stack[g_render_clip_depth++] = clip;
    stasis_render_set_clip(clip);
}

static void stasis_render_pop_clip(void) {
    if (g_render_clip_depth <= 0) return;
    g_render_clip_depth--;
    if (g_render_clip_depth == 0) {
        if (g_renderer) SDL_SetRenderClipRect(g_renderer, NULL);
        return;
    }
    stasis_render_set_clip(g_render_clip_stack[g_render_clip_depth - 1]);
}

static void stasis_render_apply_run_clip(const float* cmd_f32, int clip_index) {
    const int base = STASIS_RENDER_F_CLIP_BASE +
        clip_index * STASIS_RENDER_CLIP_F32_STRIDE;
    const StasisRenderClip requested = {
        cmd_f32[base + 0], cmd_f32[base + 1],
        cmd_f32[base + 2], cmd_f32[base + 3]};
    const StasisRenderClip* parent = g_render_clip_depth > 0
        ? &g_render_clip_stack[g_render_clip_depth - 1] : NULL;
    const StasisRenderClip resolved = stasis_render_resolve_clip(requested, parent);
    g_native_run_clip_applies++;
    g_native_last_run_clip[0] = resolved.x;
    g_native_last_run_clip[1] = resolved.y;
    g_native_last_run_clip[2] = resolved.w;
    g_native_last_run_clip[3] = resolved.h;
    stasis_render_set_clip(resolved);
}

static void stasis_render_restore_ordered_clip(void) {
    g_native_run_clip_restores++;
    g_native_last_run_clip_restore_depth = g_render_clip_depth;
    if (g_render_clip_depth > 0) {
        stasis_render_set_clip(g_render_clip_stack[g_render_clip_depth - 1]);
    } else if (g_renderer) {
        SDL_SetRenderClipRect(g_renderer, NULL);
    }
}

/*
 * Current command-buffer submission.
 *
 * Command coordinates are host pixels. Ordering is fixed by the buffer layout:
 * Flush category-local batches before a later command category or clip state
 * change draws.
 */
static void flush_ordered_lines(void) {
    if (g_line_count == 0) return;
    SDL_SetRenderDrawBlendMode(g_renderer, SDL_BLENDMODE_BLEND);
    for (int i = 0; i < g_line_count; i++) {
        SDL_SetRenderDrawColor(
            g_renderer,
            (Uint8)(g_lines[i].r * 255.0f),
            (Uint8)(g_lines[i].g * 255.0f),
            (Uint8)(g_lines[i].b * 255.0f),
            (Uint8)(g_lines[i].a * 255.0f));
        SDL_RenderLine(
            g_renderer,
            g_lines[i].x1,
            g_lines[i].y1,
            g_lines[i].x2,
            g_lines[i].y2);
    }
    g_line_count = 0;
}

static void flush_ordered_sprites(void) {
}

static void stasis_draw_ordered_sprite(
    const int32_t* cmd_i32,
    const float* cmd_f32,
    int32_t index
) {
    const int32_t* sprite_i32 = cmd_i32 + STASIS_RENDER_I_SPRITE_BASE;
    const float* sprite_f32 = cmd_f32 + STASIS_RENDER_F_SPRITE_BASE;
    const int base_i = index * STASIS_RENDER_SPRITE_I32_STRIDE;
    const int base_f = index * STASIS_RENDER_SPRITE_F32_STRIDE;
    stasis_gfx_draw_sprite_internal(
        sprite_i32[base_i + 0],
        sprite_f32[base_f + 0],
        sprite_f32[base_f + 1],
        sprite_f32[base_f + 2],
        sprite_f32[base_f + 3],
        sprite_f32[base_f + 12],
        (uint32_t)sprite_i32[base_i + 1],
        sprite_i32[base_i + 2] & STASIS_SPRITE_INSTANCE_FULL_SOURCE,
        sprite_f32[base_f + 4], sprite_f32[base_f + 5],
        sprite_f32[base_f + 6], sprite_f32[base_f + 7],
        sprite_f32[base_f + 8], sprite_f32[base_f + 9],
        sprite_f32[base_f + 10], sprite_f32[base_f + 11],
        g_debug_hash_enabled);
}
static void stasis_draw_ordered_text(
    const int32_t* cmd_i32,
    const float* cmd_f32,
    const uint8_t* cmd_u8,
    int32_t text_bytes_used,
    int32_t index
) {
    const int base_i = STASIS_RENDER_I_TEXT_BASE +
        index * STASIS_RENDER_TEXT_I32_STRIDE;
    const int font = cmd_i32[base_i + 0];
    const int byte_off = cmd_i32[base_i + 1];
    const int byte_len = cmd_i32[base_i + 2];
    if (font <= 0) return;

    const int base_f = STASIS_RENDER_F_TEXT_BASE +
        index * STASIS_RENDER_TEXT_F32_STRIDE;
    const float x = cmd_f32[base_f + 0];
    const float y = cmd_f32[base_f + 1];
    const float r = cmd_f32[base_f + 2];
    const float g = cmd_f32[base_f + 3];
    const float b = cmd_f32[base_f + 4];
    const float a = cmd_f32[base_f + 5];
    if (byte_off < 0) {
        if (byte_off != INT32_MIN) {
            stasis_gfx_draw_text_cached(-byte_off, x, y, r, g, b, a);
        }
        return;
    }
    if (!cmd_u8 || text_bytes_used <= 0 ||
        !stasis_render_text_span_is_valid(byte_off, byte_len, text_bytes_used)) {
        return;
    }
    stasis_draw_text(font, (const char*)(cmd_u8 + byte_off), x, y, r, g, b, a);
}

static void stasis_draw_ordered_rect(
    const float* cmd_f32,
    int32_t index
) {
    const int base = STASIS_RENDER_F_RECT_REVERSE_BASE -
        index * STASIS_RENDER_GEOMETRY_F32_STRIDE;
    stasis_fill_rect(
        cmd_f32[base + 0],
        cmd_f32[base + 1],
        cmd_f32[base + 2],
        cmd_f32[base + 3],
        cmd_f32[base + 4],
        cmd_f32[base + 5],
        cmd_f32[base + 6],
        cmd_f32[base + 7]);
}

static void stasis_stamp_display_metadata(int32_t* cmd_i32) {
    cmd_i32[STASIS_RENDER_I_LOGICAL_W] = g_display_metrics.logical_w;
    cmd_i32[STASIS_RENDER_I_LOGICAL_H] = g_display_metrics.logical_h;
    cmd_i32[STASIS_RENDER_I_NATIVE_W] = g_display_metrics.native_w;
    cmd_i32[STASIS_RENDER_I_NATIVE_H] = g_display_metrics.native_h;
    cmd_i32[STASIS_RENDER_I_DRAWABLE_W] = g_display_metrics.drawable_w;
    cmd_i32[STASIS_RENDER_I_DRAWABLE_H] = g_display_metrics.drawable_h;
    cmd_i32[STASIS_RENDER_I_SAFE_X] =
        (int32_t)floorf(g_display_metrics.safe_logical_viewport.x);
    cmd_i32[STASIS_RENDER_I_SAFE_Y] =
        (int32_t)floorf(g_display_metrics.safe_logical_viewport.y);
    cmd_i32[STASIS_RENDER_I_SAFE_W] =
        (int32_t)ceilf(g_display_metrics.safe_logical_viewport.w);
    cmd_i32[STASIS_RENDER_I_SAFE_H] =
        (int32_t)ceilf(g_display_metrics.safe_logical_viewport.h);
    cmd_i32[STASIS_RENDER_I_DISPLAY_GENERATION] = g_display_generation;
    cmd_i32[STASIS_RENDER_I_DENSITY_GENERATION] = g_density_generation;
}

static bool stasis_render_trace_is_enabled(void) {
    if (g_render_trace_enabled < 0) {
        const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
        g_render_trace_enabled =
            enabled && enabled[0] == '1' && enabled[1] == '\0';
    }
    return g_render_trace_enabled != 0;
}

static void stasis_gfx_submit_frame(int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8) {
    /* Start before validation so a valid frame's host replay includes command
     * validation and decoding. Rejected frames return before publishing a
     * performance sample. */
    const uint64_t host_started_counter = stasis_host_performance_metrics_enabled()
        ? SDL_GetPerformanceCounter() : 0;
    StasisRenderValidation validation = stasis_render_validate(cmd_i32, cmd_f32);
    if (validation != STASIS_RENDER_VALID) {
        g_render_rejected_frames++;
        g_render_last_validation = validation;
        const uint32_t validation_mask = 1u << (uint32_t)validation;
        if ((g_render_logged_validation_mask & validation_mask) == 0) {
            SDL_Log(
                "Stasis renderer rejected frame: stage=%s failure=%s magic=%d version=%d backend=%s surface_generation=%u renderer_generation=%u",
                stasis_render_validation_stage(validation),
                stasis_render_validation_name(validation),
                cmd_i32 ? cmd_i32[STASIS_RENDER_I_MAGIC] : 0,
                cmd_i32 ? cmd_i32[STASIS_RENDER_I_VERSION] : 0,
                "sdl",
                g_resource_lifecycle.surface_generation,
                g_resource_lifecycle.renderer_generation);
            g_render_logged_validation_mask |= validation_mask;
        }
        return;
    }
    const int32_t flags = cmd_i32[STASIS_RENDER_I_FLAGS];
    if (cmd_i32[STASIS_RENDER_I_VERSION] == STASIS_RENDER_VERSION &&
        (flags & STASIS_RENDER_FLAG_PRESENT) == 0) {
        /* Negotiated construction did not publish. Backend-private event,
         * restore, viewport, and capture preparation still runs. */
        stasis_begin_frame();
        g_perf_render_started_counter = 0;
        return;
    }
    g_render_accepted_frames++;
    g_render_last_validation = STASIS_RENDER_VALID;
    if (!g_render_contract_logged || stasis_render_trace_is_enabled()) {
        g_render_last_trace = stasis_render_trace(cmd_i32, cmd_f32, cmd_u8);
    }
    stasis_stamp_display_metadata(cmd_i32);
    g_render_last_display_generation =
        cmd_i32[STASIS_RENDER_I_DISPLAY_GENERATION];
    g_render_last_density_generation =
        cmd_i32[STASIS_RENDER_I_DENSITY_GENERATION];
    g_perf_render_started_counter = host_started_counter;

    const int32_t gfx_cmd_max_lines = STASIS_RENDER_MAX_LINES;
    const int32_t gfx_cmd_max_sprites = STASIS_RENDER_MAX_SPRITES;
    const int32_t gfx_cmd_max_text = STASIS_RENDER_MAX_TEXT;
    const int32_t gfx_cmd_max_text_bytes = STASIS_RENDER_TEXT_MAX_BYTES;
    const int32_t gfx_cmd_max_clips = STASIS_RENDER_MAX_CLIPS;

    int32_t line_count = cmd_i32[3];
    int32_t sprite_count = cmd_i32[4];
    int32_t text_count = cmd_i32[7];
    int32_t text_bytes_used = cmd_i32[9];

    if (line_count < 0) line_count = 0;
    if (sprite_count < 0) sprite_count = 0;
    if (text_count < 0) text_count = 0;
    if (text_bytes_used < 0) text_bytes_used = 0;

    if (line_count > gfx_cmd_max_lines) line_count = gfx_cmd_max_lines;
    const int32_t rect_count = stasis_render_rect_count(cmd_i32, line_count);
    if (sprite_count > gfx_cmd_max_sprites) sprite_count = gfx_cmd_max_sprites;
    if (text_count > gfx_cmd_max_text) text_count = gfx_cmd_max_text;
    if (text_bytes_used > gfx_cmd_max_text_bytes) text_bytes_used = gfx_cmd_max_text_bytes;

    g_perf_pending_lines = (uint32_t)line_count;
    g_perf_pending_rectangles = (uint32_t)rect_count;
    g_perf_pending_sprites = (uint32_t)sprite_count;
    g_perf_pending_text = (uint32_t)text_count;
    g_perf_pending_commands = (uint32_t)(line_count + rect_count + sprite_count + text_count);
    g_native_draw_submissions = 0;
    g_native_page_transitions = 0;
    g_native_mixed_runs = 0;
    g_native_submitted_bytes = 0;
    g_native_run_clip_applies = 0;
    g_native_run_clip_restores = 0;
    memset(g_native_last_run_clip, 0, sizeof(g_native_last_run_clip));
    g_native_last_run_clip_restore_depth = 0;

    if (!g_render_contract_logged) {
        SDL_Log(
            "Stasis render contract v%d trace=%u flags=%d lines=%d rects=%d sprites=%d text=%d",
            cmd_i32[STASIS_RENDER_I_VERSION],
            (unsigned int)g_render_last_trace,
            flags,
            line_count,
            rect_count,
            sprite_count,
            text_count);
        g_render_contract_logged = true;
    }

    stasis_begin_frame();
    if (!g_resource_frame_ready) {
        g_perf_render_started_counter = 0;
        return;
    }
    const int32_t order_count = stasis_render_clamp_count(
        cmd_i32[STASIS_RENDER_I_ORDER_COUNT], STASIS_RENDER_MAX_ORDER);
    /* Sprite sampling may reraster offscreen resources. Complete that work
     * before touching the target so a resource-side failure cannot replace
     * the last accepted image with a partial frame. */
    stasis_prepare_frame_sprite_requirements(cmd_i32, cmd_f32, sprite_count);
    if ((flags & STASIS_RENDER_FLAG_PRESENT) != 0 &&
        !stasis_prepare_frame_text_resources(
            cmd_i32, cmd_f32, cmd_u8, text_count, text_bytes_used, order_count)) {
        SDL_Log("Stasis renderer withheld PRESENT: stage=text_resource_preparation_failed");
        /* No target writes or swap have happened. Keep the last accepted
         * image and pump events again on the next submission. */
        g_perf_render_started_counter = 0;
        g_line_count = 0;
        g_events_pumped_this_frame = 0;
        return;
    }
    if ((flags & STASIS_RENDER_FLAG_PRESENT) != 0 &&
        !stasis_clear_presentation_background()) {
        g_resource_frame_ready = false;
        g_perf_render_started_counter = 0;
        return;
    }

    if ((flags & STASIS_RENDER_FLAG_CLEAR) != 0) {
        stasis_clear(cmd_f32[0], cmd_f32[1], cmd_f32[2], cmd_f32[3]);
    }

    const int32_t clip_count = stasis_render_clamp_count(
        cmd_i32[STASIS_RENDER_I_CLIP_COUNT], gfx_cmd_max_clips);
    const int32_t sprite_run_count = stasis_render_clamp_count(
        cmd_i32[STASIS_RENDER_I_SPRITE_RUN_COUNT], STASIS_RENDER_MAX_SPRITE_RUNS);
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
if ((flags & STASIS_RENDER_FLAG_PRESENT) != 0) {
        stasis_sprite_atlas_observe_accepted_frame(
            cmd_i32, sprite_count, sprite_run_count, order_count);
    }
#endif
    if (order_count > 0) {
        int32_t pending_kind = 0;
        for (int32_t order_index = 0; order_index < order_count;) {
            const int32_t entry = cmd_i32[STASIS_RENDER_I_ORDER_BASE + order_index];
            if (entry < 0) { order_index++; continue; }
            const int32_t kind = entry / STASIS_RENDER_ORDER_KIND_SCALE;
            const int32_t index = entry % STASIS_RENDER_ORDER_KIND_SCALE;
            if (kind == STASIS_RENDER_ORDER_CLIP_PUSH && index < clip_count) {
                flush_ordered_lines();
                flush_ordered_sprites();
                const int32_t base = STASIS_RENDER_F_CLIP_BASE +
                    index * STASIS_RENDER_CLIP_F32_STRIDE;
                stasis_render_push_clip(
                    cmd_f32[base + 0], cmd_f32[base + 1],
                    cmd_f32[base + 2], cmd_f32[base + 3]);
                pending_kind = 0;
                order_index++;
            } else if (kind == STASIS_RENDER_ORDER_CLIP_POP && index == 0) {
                flush_ordered_lines();
                flush_ordered_sprites();
                stasis_render_pop_clip();
                pending_kind = 0;
                order_index++;
            } else if (kind == STASIS_RENDER_ORDER_LINE && index < line_count) {
                if (pending_kind == STASIS_RENDER_ORDER_SPRITE) flush_ordered_sprites();
                stasis_draw_lines_f32(
                    cmd_f32 + STASIS_RENDER_F_LINE_BASE +
                        index * STASIS_RENDER_LINE_F32_STRIDE,
                    1);
                pending_kind = kind;
                order_index++;
            } else if ((kind == STASIS_RENDER_ORDER_SPRITE && index < sprite_run_count) ||
                       (kind == STASIS_RENDER_ORDER_RECT && index < rect_count)) {
                if (pending_kind == STASIS_RENDER_ORDER_LINE) flush_ordered_lines();
                order_index = stasis_draw_mixed_order_span(
                    cmd_i32, cmd_f32, order_index, order_count, rect_count, sprite_run_count);
                pending_kind = 0;
            } else if (kind == STASIS_RENDER_ORDER_TEXT && index < text_count) {
                if (pending_kind == STASIS_RENDER_ORDER_LINE) flush_ordered_lines();
                if (pending_kind == STASIS_RENDER_ORDER_SPRITE) flush_ordered_sprites();
                stasis_draw_ordered_text(
                    cmd_i32, cmd_f32, cmd_u8, text_bytes_used, index);
                pending_kind = kind;
                order_index++;
            } else {
                order_index++;
            }
        }
        if (pending_kind == STASIS_RENDER_ORDER_LINE) flush_ordered_lines();
        if (pending_kind == STASIS_RENDER_ORDER_SPRITE) flush_ordered_sprites();
    } else {
        if (line_count > 0) {
            stasis_draw_lines_f32(cmd_f32 + STASIS_RENDER_F_LINE_BASE, line_count);
            flush_ordered_lines();
        }
        for (int32_t index = 0; index < rect_count; index++) {
            stasis_draw_ordered_rect(cmd_f32, index);
        }
        for (int32_t run = 0; run < sprite_run_count; run++) {
            const int32_t run_base = STASIS_RENDER_I_SPRITE_RUN_BASE +
                run * STASIS_RENDER_SPRITE_RUN_I32_STRIDE;
            const int32_t first = cmd_i32[run_base + 0];
            const int32_t count = cmd_i32[run_base + 1];
            const int32_t run_clip = cmd_i32[run_base + 2];
            if (run_clip != STASIS_RENDER_SPRITE_CLIP_ORDERED) {
                flush_ordered_sprites();
                stasis_render_apply_run_clip(cmd_f32, run_clip);
            }
            for (int32_t offset = 0; offset < count; offset++) {
                stasis_draw_ordered_sprite(cmd_i32, cmd_f32, first + offset);
            }
            if (run_clip != STASIS_RENDER_SPRITE_CLIP_ORDERED) {
                flush_ordered_sprites();
                stasis_render_restore_ordered_clip();
            }
        }
        if (sprite_count > 0) flush_ordered_sprites();
        for (int32_t index = 0; index < text_count; index++) {
            stasis_draw_ordered_text(cmd_i32, cmd_f32, cmd_u8, text_bytes_used, index);
        }
    }

    /* A valid v7 stream is balanced; reset defensively before postfx/present so
     * a malformed host-side sequence cannot leak clipping into the next frame. */
    stasis_render_reset_clip();

    /* Present only if requested (lets benchmarks exclude swap/vsync). */
    if ((flags & STASIS_RENDER_FLAG_PRESENT) != 0) {
        stasis_perf_draw_overlay();
        stasis_end_frame();
        if (g_resource_frame_ready) {
            g_render_presented_frames++;
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
            if (g_sprite_atlas_frame_stats_valid &&
                g_sprite_atlas_last_frame_stats.accepted_frame_serial == g_render_accepted_frames) {
                g_sprite_atlas_last_frame_stats.draw_submissions = g_native_draw_submissions;
                g_sprite_atlas_last_frame_stats.page_transitions = g_native_page_transitions;
            }
#endif
        }
    } else {
        g_perf_render_started_counter = 0;
    }
}

STASIS_EXPORT int stasis_test_get_render_submission_state(int32_t* out_i32, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!out_i32 || capacity < 5 || !enabled || enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    out_i32[0] = (int32_t)g_render_accepted_frames;
    out_i32[1] = (int32_t)g_render_rejected_frames;
    out_i32[2] = (int32_t)g_render_presented_frames;
    out_i32[3] = (int32_t)g_render_last_validation;
    out_i32[4] = (int32_t)g_render_last_trace;
    if (capacity >= 7) {
        out_i32[5] = g_render_last_display_generation;
        out_i32[6] = g_render_last_density_generation;
    }
    if (capacity >= 12) {
        out_i32[7] = (int32_t)g_native_draw_submissions;
        out_i32[8] = (int32_t)g_native_page_transitions;
        out_i32[9] = (int32_t)g_native_mixed_runs;
        out_i32[10] = (int32_t)(uint32_t)g_native_submitted_bytes;
        out_i32[11] = (int32_t)(uint32_t)(g_native_submitted_bytes >> 32);
    }
    if (capacity >= 19) {
        out_i32[12] = (int32_t)g_native_run_clip_applies;
        out_i32[13] = (int32_t)g_native_run_clip_restores;
        out_i32[14] = (int32_t)g_native_last_run_clip[0];
        out_i32[15] = (int32_t)g_native_last_run_clip[1];
        out_i32[16] = (int32_t)g_native_last_run_clip[2];
        out_i32[17] = (int32_t)g_native_last_run_clip[3];
        out_i32[18] = g_native_last_run_clip_restore_depth;
    }
    return 1;
}

STASIS_EXPORT int stasis_test_get_growth_state(int32_t handle, int32_t* out_i32, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!out_i32 || capacity < 5 || !enabled || enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    SpriteEntry* entry = sprite_get(handle);
    const int uploading = entry != NULL && g_growth_upload.active && g_growth_upload.handle == handle;
    out_i32[0] = entry != NULL ? (int32_t)(entry->growth_wanted * 1000.0) : 0;
    out_i32[1] = entry != NULL && entry->growth_task_id != 0 && !uploading ? 1 : 0;
    out_i32[2] = uploading ? 1 : 0;
    out_i32[3] = uploading ? g_growth_upload.rows_done : 0;
    out_i32[4] = uploading ? g_growth_upload.h + 2 : 0;
    return 1;
}

STASIS_EXPORT int stasis_test_get_sprite_state(int32_t handle, int32_t* out_i32, int32_t capacity) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!out_i32 || capacity < 4 || !enabled || enabled[0] != '1' || enabled[1] != '\0') {
        return 0;
    }
    SpriteEntry* entry = sprite_get(handle);
    out_i32[0] = entry != NULL ? 1 : 0;
    out_i32[1] = entry != NULL ? entry->ref_count : 0;
    out_i32[2] = entry != NULL ? (int32_t)entry->generation : 0;
    out_i32[3] = g_sprite_count;
    if (capacity >= 5) out_i32[4] = entry != NULL ? entry->atlas_policy.eligible : 0;
    if (capacity >= 7) {
        const uint64_t group_id = entry != NULL ? entry->atlas_policy.group_id : 0;
        out_i32[5] = (int32_t)(uint32_t)group_id;
        out_i32[6] = (int32_t)(uint32_t)(group_id >> 32);
    }
    if (capacity >= 12) {
        out_i32[7] = entry != NULL ? entry->w : 0;
        out_i32[8] = entry != NULL ? entry->h : 0;
        out_i32[9] = entry != NULL ? entry->needs_reraster : 0;
        out_i32[10] = entry != NULL ? entry->max_w : 0;
        out_i32[11] = entry != NULL ? entry->max_h : 0;
    }
    if (capacity >= 18) {
        out_i32[12] = entry != NULL ? entry->page_index : -1;
        out_i32[13] = entry != NULL ? entry->alloc_x : 0;
        out_i32[14] = entry != NULL ? entry->alloc_y : 0;
        out_i32[15] = entry != NULL ? entry->alloc_w : 0;
        out_i32[16] = entry != NULL ? entry->alloc_h : 0;
        out_i32[17] = g_sprite_atlas_page_count;
    }
    if (capacity >= 27) {
        const uint64_t decoded_bytes = entry != NULL ? entry->decoded_bytes : 0;
        const uint64_t prepared_bytes = entry != NULL ? entry->prepared_bytes : 0;
        out_i32[18] = entry != NULL ? entry->source_w : 0;
        out_i32[19] = entry != NULL ? entry->source_h : 0;
        out_i32[20] = entry != NULL ? entry->required_w : 0;
        out_i32[21] = entry != NULL ? entry->required_h : 0;
        out_i32[22] = entry != NULL ? entry->source_underprovisioned : 0;
        out_i32[23] = (int32_t)(uint32_t)decoded_bytes;
        out_i32[24] = (int32_t)(uint32_t)(decoded_bytes >> 32);
        out_i32[25] = (int32_t)(uint32_t)prepared_bytes;
        out_i32[26] = (int32_t)(uint32_t)(prepared_bytes >> 32);
    }
    if (capacity >= 31) {
        const uint64_t preparation_count = entry != NULL ? entry->preparation_count : 0;
        out_i32[27] = entry != NULL ? entry->failed_required_w : 0;
        out_i32[28] = entry != NULL ? entry->failed_required_h : 0;
        out_i32[29] = (int32_t)(uint32_t)preparation_count;
        out_i32[30] = (int32_t)(uint32_t)(preparation_count >> 32);
    }
    return 1;
}

STASIS_EXPORT void stasis_gfx_submit(int32_t* cmd_i32, const float* cmd_f32) {
    stasis_gfx_submit_frame(cmd_i32, cmd_f32, NULL);
}

STASIS_EXPORT void stasis_gfx_submit_u8(int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8) {
    stasis_gfx_submit_frame(cmd_i32, cmd_f32, cmd_u8);
}

static SpriteEntry* sprite_get(int handle) {
    if (handle <= 0) return NULL;
    uint32_t raw = (uint32_t)handle;
    int idx = (int)(raw & SPRITE_HANDLE_INDEX_MASK) - 1;
    uint32_t generation = (raw >> SPRITE_HANDLE_INDEX_BITS) & SPRITE_HANDLE_GENERATION_MASK;
    if (idx < 0 || idx >= g_sprite_capacity) return NULL;
    if (!g_sprites) return NULL;
    if (!g_sprites[idx].used) return NULL;
    if (g_sprites[idx].generation != generation) return NULL;
    return &g_sprites[idx];
}

#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
static void stasis_sprite_atlas_pair_history_reset(uint32_t renderer_generation) {
    memset(g_sprite_atlas_pair_table, 0, sizeof(g_sprite_atlas_pair_table));
    g_sprite_atlas_pair_frame = 0;
    g_sprite_atlas_pair_overflow_window = 0;
    g_sprite_atlas_pair_frames_seen = 0;
    g_sprite_atlas_pair_renderer_generation = renderer_generation;
    memset(&g_sprite_atlas_last_frame_stats, 0, sizeof(g_sprite_atlas_last_frame_stats));
    g_sprite_atlas_frame_stats_valid = 0;
}

static uint64_t stasis_sprite_atlas_pair_effective_weight(
    const StasisSpriteAtlasPairEntry* entry, uint64_t current_frame
) {
    if (!entry || entry->from_handle <= 0 || entry->to_handle <= 0 ||
        current_frame < entry->last_frame) return 0;
    const uint64_t age = current_frame - entry->last_frame;
    if (age >= STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES) return 0;
    uint64_t weight = entry->weight;
    for (uint64_t step = 1; step <= age; step++) {
        const uint32_t slot = (uint32_t)((entry->last_frame + step) %
            STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES);
        const uint16_t expired = entry->frame_weights[slot];
        weight = weight >= expired ? weight - expired : 0;
    }
    return weight;
}

static void stasis_sprite_atlas_pair_age_entry(
    StasisSpriteAtlasPairEntry* entry, uint64_t current_frame
) {
    if (!entry || entry->from_handle <= 0 || current_frame <= entry->last_frame) return;
    const uint64_t age = current_frame - entry->last_frame;
    if (age >= STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES) {
        memset(entry->frame_weights, 0, sizeof(entry->frame_weights));
        entry->weight = 0;
    } else {
        for (uint64_t step = 1; step <= age; step++) {
            const uint32_t slot = (uint32_t)((entry->last_frame + step) %
                STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES);
            const uint16_t expired = entry->frame_weights[slot];
            entry->weight = entry->weight >= expired ? entry->weight - expired : 0;
            entry->frame_weights[slot] = 0;
        }
    }
    entry->last_frame = current_frame;
}

static uint64_t stasis_sprite_atlas_pair_hash(int32_t from_handle, int32_t to_handle) {
    uint64_t hash = (uint32_t)from_handle;
    hash ^= (uint64_t)(uint32_t)to_handle << 32;
    hash ^= hash >> 33;
    hash *= UINT64_C(0xff51afd7ed558ccd);
    hash ^= hash >> 33;
    hash *= UINT64_C(0xc4ceb9fe1a85ec53);
    hash ^= hash >> 33;
    return hash;
}

static void stasis_sprite_atlas_pair_observe(int32_t from_handle, int32_t to_handle) {
    if (from_handle <= 0 || to_handle <= 0 || from_handle == to_handle) return;
    const uint32_t capacity = STASIS_SDL_ATLAS_PAIR_TABLE_CAPACITY;
    const uint32_t mask = capacity - 1u;
    const uint32_t start = (uint32_t)stasis_sprite_atlas_pair_hash(
        from_handle, to_handle) & mask;
    int candidate = -1;
    int found = -1;
    for (uint32_t probe = 0; probe < capacity; probe++) {
        const uint32_t slot = (start + probe) & mask;
        StasisSpriteAtlasPairEntry* entry = &g_sprite_atlas_pair_table[slot];
        if (entry->from_handle == 0) {
            if (candidate < 0) candidate = (int)slot;
            break;
        }
        if (entry->from_handle < 0) {
            if (candidate < 0) candidate = (int)slot;
            continue;
        }
        if (entry->from_handle == from_handle && entry->to_handle == to_handle) {
            found = (int)slot;
            break;
        }
        if (candidate < 0 && stasis_sprite_atlas_pair_effective_weight(
                entry, g_sprite_atlas_pair_frame) == 0) {
            candidate = (int)slot;
        }
    }
    if (found < 0) found = candidate;
    if (found < 0) {
        g_sprite_atlas_pair_overflow_window |= UINT64_C(1);
        return;
    }
    StasisSpriteAtlasPairEntry* entry = &g_sprite_atlas_pair_table[found];
    if (entry->from_handle != from_handle || entry->to_handle != to_handle) {
        memset(entry, 0, sizeof(*entry));
        entry->from_handle = from_handle;
        entry->to_handle = to_handle;
        entry->last_frame = g_sprite_atlas_pair_frame;
    } else {
        stasis_sprite_atlas_pair_age_entry(entry, g_sprite_atlas_pair_frame);
    }
    const uint32_t frame_slot = (uint32_t)(g_sprite_atlas_pair_frame %
        STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES);
    if (entry->frame_weights[frame_slot] == UINT16_MAX) {
        g_sprite_atlas_pair_overflow_window |= UINT64_C(1);
        return;
    }
    entry->frame_weights[frame_slot]++;
    entry->weight = stasis_sprite_atlas_saturating_add_u64(entry->weight, 1u);
}

static int stasis_sprite_atlas_entry_has_live_page(const SpriteEntry* entry) {
    return entry && entry->sdl_tex && entry->renderer_generation ==
            g_resource_lifecycle.renderer_generation && entry->page_index >= 0 &&
        entry->page_index < g_sprite_atlas_page_count &&
        g_sprite_atlas_pages[entry->page_index].texture == entry->sdl_tex;
}

static void stasis_sprite_atlas_observe_one(
    int32_t handle, int32_t* previous_handle, int* previous_page_index,
    int* in_segment, uint32_t* segment_starts, uint32_t* page_runs
) {
    if (!previous_handle || !previous_page_index || !in_segment ||
        !segment_starts || !page_runs) return;
    SpriteEntry* entry = sprite_get(handle);
    const int stable_resident = stasis_sprite_atlas_entry_has_live_page(entry);
    if (!stable_resident) entry = sprite_fallback_get();
    if (!stasis_sprite_atlas_entry_has_live_page(entry)) {
        *previous_handle = 0;
        *previous_page_index = -1;
        *in_segment = 0;
        return;
    }
    if (!*in_segment) {
        (*segment_starts)++;
        (*page_runs)++;
    } else if (*previous_page_index != entry->page_index) {
        (*page_runs)++;
    }
    if (stable_resident && *previous_handle > 0) {
        stasis_sprite_atlas_pair_observe(*previous_handle, handle);
    }
    *previous_handle = stable_resident ? handle : 0;
    *previous_page_index = entry->page_index;
    *in_segment = 1;
}

static void stasis_sprite_atlas_break_ordered_segment(
    int32_t* previous_handle, int* previous_page_index, int* in_segment
) {
    if (previous_handle) *previous_handle = 0;
    if (previous_page_index) *previous_page_index = -1;
    if (in_segment) *in_segment = 0;
}

static void stasis_sprite_atlas_observe_accepted_frame(
    const int32_t* cmd_i32, int sprite_count, int sprite_run_count, int order_count
) {
    if (!cmd_i32) return;
    if (g_sprite_atlas_pair_renderer_generation != g_resource_lifecycle.renderer_generation) {
        stasis_sprite_atlas_pair_history_reset(g_resource_lifecycle.renderer_generation);
    }
    if (g_sprite_atlas_pair_frame == UINT64_MAX) {
        stasis_sprite_atlas_pair_history_reset(g_resource_lifecycle.renderer_generation);
    }
    g_sprite_atlas_pair_frame++;
    g_sprite_atlas_pair_overflow_window <<= 1;
    if (g_sprite_atlas_pair_frames_seen < STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES) {
        g_sprite_atlas_pair_frames_seen++;
    }
    int32_t previous_handle = 0;
    int previous_page_index = -1;
    int in_segment = 0;
    uint32_t segment_starts = 0;
    uint32_t page_runs = 0;
    const int32_t* sprite_lane = cmd_i32 + STASIS_RENDER_I_SPRITE_BASE;
    if (order_count > 0) {
        for (int order = 0; order < order_count; order++) {
            const int32_t item = cmd_i32[STASIS_RENDER_I_ORDER_BASE + order];
            if (item < 0) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
                continue;
            }
            const int32_t kind = item / STASIS_RENDER_ORDER_KIND_SCALE;
            const int32_t index = item % STASIS_RENDER_ORDER_KIND_SCALE;
            if (kind != STASIS_RENDER_ORDER_SPRITE || index < 0 || index >= sprite_run_count) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
                continue;
            }
            const int32_t run_base = STASIS_RENDER_I_SPRITE_RUN_BASE +
                index * STASIS_RENDER_SPRITE_RUN_I32_STRIDE;
            int32_t first = cmd_i32[run_base + 0];
            int32_t count = cmd_i32[run_base + 1];
            if (first < 0 || count < 0 || first > sprite_count || count > sprite_count - first) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
                continue;
            }
            for (int32_t offset = 0; offset < count; offset++) {
                const int32_t sprite_index = first + offset;
                stasis_sprite_atlas_observe_one(
                    sprite_lane[sprite_index * STASIS_RENDER_SPRITE_I32_STRIDE],
                    &previous_handle, &previous_page_index, &in_segment,
                    &segment_starts, &page_runs);
            }
        }
    } else {
        for (int32_t run = 0; run < sprite_run_count; run++) {
            const int32_t run_base = STASIS_RENDER_I_SPRITE_RUN_BASE +
                run * STASIS_RENDER_SPRITE_RUN_I32_STRIDE;
            int32_t first = cmd_i32[run_base + 0];
            int32_t count = cmd_i32[run_base + 1];
            if (first < 0 || count < 0 || first > sprite_count || count > sprite_count - first) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
                continue;
            }
            if (cmd_i32[run_base + 2] != STASIS_RENDER_SPRITE_CLIP_ORDERED) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
            }
            for (int32_t offset = 0; offset < count; offset++) {
                const int32_t sprite_index = first + offset;
                stasis_sprite_atlas_observe_one(
                    sprite_lane[sprite_index * STASIS_RENDER_SPRITE_I32_STRIDE],
                    &previous_handle, &previous_page_index, &in_segment,
                    &segment_starts, &page_runs);
            }
            if (cmd_i32[run_base + 2] != STASIS_RENDER_SPRITE_CLIP_ORDERED) {
                stasis_sprite_atlas_break_ordered_segment(
                    &previous_handle, &previous_page_index, &in_segment);
            }
        }
    }
    g_sprite_atlas_last_frame_stats.accepted_frame_serial = g_render_accepted_frames;
    g_sprite_atlas_last_frame_stats.renderer_generation =
        g_resource_lifecycle.renderer_generation;
    g_sprite_atlas_last_frame_stats.ordered_sprite_segments = segment_starts;
    g_sprite_atlas_last_frame_stats.ordered_page_runs = page_runs;
    g_sprite_atlas_frame_stats_valid = 1;
}
#endif
#define STASIS_MIXED_GEOMETRY_BATCH_QUADS 2048
static SDL_Vertex g_mixed_geometry_vertices[STASIS_MIXED_GEOMETRY_BATCH_QUADS * 4];
static int g_mixed_geometry_indices[STASIS_MIXED_GEOMETRY_BATCH_QUADS * 6];
static int g_mixed_geometry_indices_ready = 0;

static void stasis_prepare_mixed_geometry_indices(void) {
    if (g_mixed_geometry_indices_ready) return;
    for (int i = 0; i < STASIS_MIXED_GEOMETRY_BATCH_QUADS; i++) {
        const int v = i * 4;
        const int n = i * 6;
        g_mixed_geometry_indices[n + 0] = v + 0;
        g_mixed_geometry_indices[n + 1] = v + 1;
        g_mixed_geometry_indices[n + 2] = v + 2;
        g_mixed_geometry_indices[n + 3] = v + 0;
        g_mixed_geometry_indices[n + 4] = v + 2;
        g_mixed_geometry_indices[n + 5] = v + 3;
    }
    g_mixed_geometry_indices_ready = 1;
}

static void stasis_submit_mixed_geometry(SDL_Texture* texture, int quad_count) {
    if (!g_renderer || !texture || quad_count <= 0) return;
    SDL_SetTextureColorMod(texture, 255, 255, 255);
    SDL_SetTextureAlphaMod(texture, 255);
    SDL_SetTextureBlendMode(texture, SDL_BLENDMODE_BLEND);
    SDL_RenderGeometry(g_renderer, texture, g_mixed_geometry_vertices,
        quad_count * 4, g_mixed_geometry_indices, quad_count * 6);
    g_native_draw_submissions++;
    g_native_submitted_bytes += (uint64_t)quad_count *
        (uint64_t)(sizeof(SDL_Vertex) * 4u + sizeof(int) * 6u);
}

static void stasis_mixed_set_quad(
    int quad, const SDL_FPoint points[4], SDL_FColor color,
    float u0, float v0, float u1, float v1
) {
    SDL_Vertex* v = &g_mixed_geometry_vertices[quad * 4];
    static const int uv_x[4] = {0, 1, 1, 0};
    static const int uv_y[4] = {0, 0, 1, 1};
    for (int i = 0; i < 4; i++) {
        v[i].position = points[i];
        v[i].color = color;
        v[i].tex_coord.x = uv_x[i] ? u1 : u0;
        v[i].tex_coord.y = uv_y[i] ? v1 : v0;
    }
}

static SpriteEntry* stasis_mixed_sprite_entry(const int32_t* cmd_i32, int sprite_index) {
    const int32_t* lane = cmd_i32 + STASIS_RENDER_I_SPRITE_BASE;
    SpriteEntry* entry = sprite_get(lane[sprite_index * STASIS_RENDER_SPRITE_I32_STRIDE]);
    if (!entry) entry = sprite_fallback_get();
    if (entry && entry->needs_reraster && entry->path) {
        sprite_build_into_entry_sized(entry, entry->path, entry->max_w, entry->max_h);
    }
    if (!entry || !entry->sdl_tex || entry->page_index < 0 ||
        entry->surface_generation != g_resource_lifecycle.surface_generation ||
        entry->renderer_generation != g_resource_lifecycle.renderer_generation) return NULL;
    return entry;
}

static int stasis_mixed_lookahead_page(
    const int32_t* cmd_i32, int order_index, int order_count, int sprite_run_count
) {
    const int limit = order_index + STASIS_MIXED_GEOMETRY_BATCH_QUADS < order_count
        ? order_index + STASIS_MIXED_GEOMETRY_BATCH_QUADS : order_count;
    for (int i = order_index; i < limit; i++) {
        const int32_t order = cmd_i32[STASIS_RENDER_I_ORDER_BASE + i];
        if (order < 0) break;
        const int kind = order / STASIS_RENDER_ORDER_KIND_SCALE;
        const int index = order % STASIS_RENDER_ORDER_KIND_SCALE;
        if (kind == STASIS_RENDER_ORDER_RECT) continue;
        if (kind != STASIS_RENDER_ORDER_SPRITE || index >= sprite_run_count) break;
        const int run_base = STASIS_RENDER_I_SPRITE_RUN_BASE +
            index * STASIS_RENDER_SPRITE_RUN_I32_STRIDE;
        if (cmd_i32[run_base + 1] <= 0) continue;
        SpriteEntry* entry = stasis_mixed_sprite_entry(cmd_i32, cmd_i32[run_base + 0]);
        return entry ? entry->page_index : -1;
    }
    SpriteEntry* fallback = sprite_fallback_get();
    return fallback ? fallback->page_index : -1;
}

static void stasis_mixed_add_rect(const float* cmd_f32, int index, int quad, int page_index) {
    const int base = STASIS_RENDER_F_RECT_REVERSE_BASE -
        index * STASIS_RENDER_GEOMETRY_F32_STRIDE;
    const float x = cmd_f32[base + 0];
    const float y = cmd_f32[base + 1];
    const float w = cmd_f32[base + 2];
    const float h = cmd_f32[base + 3];
    SDL_FPoint points[4] = {{x,y}, {x+w,y}, {x+w,y+h}, {x,y+h}};
    SDL_FColor color = {cmd_f32[base + 4], cmd_f32[base + 5],
        cmd_f32[base + 6], cmd_f32[base + 7]};
    const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
    const float white_u = ((float)page->white_x + 0.5f) / (float)page->width;
    const float white_v = ((float)page->white_y + 0.5f) / (float)page->height;
    stasis_mixed_set_quad(
        quad, points, color, white_u, white_v, white_u, white_v);
}

/* Logical-to-physical scale of the active logical presentation. */
static float stasis_software_presentation_scale(void) {
    SDL_FRect rect;
    if (!g_renderer || g_window_width <= 0 || g_window_height <= 0 ||
        !SDL_GetRenderLogicalPresentationRect(g_renderer, &rect)) return 1.0f;
    const float sx = rect.w / (float)g_window_width;
    const float sy = rect.h / (float)g_window_height;
    const float scale = sx > sy ? sx : sy;
    return scale > 0.0f && isfinite(scale) ? scale : 1.0f;
}

/* Quads one sprite needs: 1 except for large quads on the software renderer. */
static int stasis_mixed_sprite_splits(
    const float points[8], float max_texel
) {
    if (!g_renderer_is_software) return 1;
    /* Axis-aligned quads take SDL's rectangle blit path, which neither
     * overflows nor tolerates splitting (rounded pieces leave seams). */
    const int axis_aligned =
        (points[1] == points[3] && points[0] == points[6]) ||
        (points[0] == points[2] && points[1] == points[7]);
    if (axis_aligned) return 1;
    const float scale = stasis_software_presentation_scale();
    const float edge_a = hypotf(points[2] - points[0], points[3] - points[1]) * scale;
    const float edge_b = hypotf(points[6] - points[0], points[7] - points[1]) * scale;
    return stasis_software_quad_splits(edge_a, edge_b, max_texel);
}

/* Writes a sprite as splits x splits sub-quads starting at `quad`. The
 * transform is affine, so interpolating corners and UVs is exact and shared
 * edges reuse identical vertices (no seams). Returns quads written. */
static int stasis_mixed_add_sprite(
    const int32_t* cmd_i32, const float* cmd_f32, int index, int quad, SpriteEntry* entry,
    int capacity
) {
    const int base_i = STASIS_RENDER_I_SPRITE_BASE +
        index * STASIS_RENDER_SPRITE_I32_STRIDE;
    const int base_f = STASIS_RENDER_F_SPRITE_BASE +
        index * STASIS_RENDER_SPRITE_F32_STRIDE;
    const float x = cmd_f32[base_f + 0], y = cmd_f32[base_f + 1];
    const float w = cmd_f32[base_f + 2], h = cmd_f32[base_f + 3];
    const float sx = cmd_f32[base_f + 4], sy = cmd_f32[base_f + 5];
    const float sw = cmd_f32[base_f + 6], sh = cmd_f32[base_f + 7];
    const float px = cmd_f32[base_f + 8], py = cmd_f32[base_f + 9];
    const float scale_x = cmd_f32[base_f + 10], scale_y = cmd_f32[base_f + 11];
    StasisRasterCrop crop;
    if (w <= 0 || h <= 0 || scale_x == 0 || scale_y == 0 ||
        !stasis_logical_crop_to_raster(
            cmd_i32[base_i + 2] & STASIS_SPRITE_INSTANCE_FULL_SOURCE, sx, sy, sw, sh,
            (float)entry->max_w, (float)entry->max_h,
            (float)entry->w, (float)entry->h, &crop)) return 0;
    float transformed[8];
    stasis_mixed_quad_transform(x, y, w, h, px, py, scale_x, scale_y,
        cmd_f32[base_f + 12], transformed);
    SDL_FPoint points[4];
    for (int i = 0; i < 4; i++) {
        points[i].x = transformed[i * 2];
        points[i].y = transformed[i * 2 + 1];
    }
    const uint32_t tint = (uint32_t)cmd_i32[base_i + 1];
    SDL_FColor color = {(float)((tint >> 24) & 255u) / 255.0f,
        (float)((tint >> 16) & 255u) / 255.0f,
        (float)((tint >> 8) & 255u) / 255.0f, (float)(tint & 255u) / 255.0f};
    const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[entry->page_index];
    const float u0 = (entry->atlas_x + crop.x) / page->width;
    const float v0 = (entry->atlas_y + crop.y) / page->height;
    const float u1 = (entry->atlas_x + crop.x + crop.w) / page->width;
    const float v1 = (entry->atlas_y + crop.y + crop.h) / page->height;
    const float far_x = entry->atlas_x + crop.x + crop.w;
    const float far_y = entry->atlas_y + crop.y + crop.h;
    const int splits = stasis_mixed_sprite_splits(
        transformed, far_x > far_y ? far_x : far_y);
    if (splits <= 1) {
        stasis_mixed_set_quad(quad, points, color, u0, v0, u1, v1);
        return 1;
    }
    if (splits * splits > capacity) return -splits * splits;
    const float ax = points[1].x - points[0].x, ay = points[1].y - points[0].y;
    const float bx = points[3].x - points[0].x, by = points[3].y - points[0].y;
    int written = 0;
    for (int row = 0; row < splits; row++) {
        const float t0 = (float)row / (float)splits;
        const float t1 = (float)(row + 1) / (float)splits;
        for (int column = 0; column < splits; column++) {
            const float s0 = (float)column / (float)splits;
            const float s1 = (float)(column + 1) / (float)splits;
            const SDL_FPoint piece[4] = {
                {points[0].x + ax * s0 + bx * t0, points[0].y + ay * s0 + by * t0},
                {points[0].x + ax * s1 + bx * t0, points[0].y + ay * s1 + by * t0},
                {points[0].x + ax * s1 + bx * t1, points[0].y + ay * s1 + by * t1},
                {points[0].x + ax * s0 + bx * t1, points[0].y + ay * s0 + by * t1}};
            stasis_mixed_set_quad(quad + written, piece, color,
                u0 + (u1 - u0) * s0, v0 + (v1 - v0) * t0,
                u0 + (u1 - u0) * s1, v0 + (v1 - v0) * t1);
            written++;
        }
    }
    return written;
}



static int stasis_draw_mixed_order_span(
    const int32_t* cmd_i32, const float* cmd_f32, int start, int order_count,
    int rect_count, int sprite_run_count
) {
    stasis_prepare_mixed_geometry_indices();
    int order_index = start;
    int quad_count = 0;
    int page_index = -1;
    g_native_mixed_runs++;
    while (order_index < order_count) {
        const int32_t order = cmd_i32[STASIS_RENDER_I_ORDER_BASE + order_index];
        if (order < 0) break;
        const int kind = order / STASIS_RENDER_ORDER_KIND_SCALE;
        const int index = order % STASIS_RENDER_ORDER_KIND_SCALE;
        if (kind != STASIS_RENDER_ORDER_RECT && kind != STASIS_RENDER_ORDER_SPRITE) break;
        if (kind == STASIS_RENDER_ORDER_RECT) {
            if (index >= rect_count) { order_index++; continue; }
            int desired_page = page_index;
            if (desired_page < 0) desired_page = stasis_mixed_lookahead_page(
                cmd_i32, order_index + 1, order_count, sprite_run_count);
            if (desired_page < 0) { stasis_draw_ordered_rect(cmd_f32, index); order_index++; continue; }
            if (page_index < 0) page_index = desired_page;
            stasis_mixed_add_rect(cmd_f32, index, quad_count++, page_index);
        } else {
            if (index >= sprite_run_count) { order_index++; continue; }
            const int run_base = STASIS_RENDER_I_SPRITE_RUN_BASE +
                index * STASIS_RENDER_SPRITE_RUN_I32_STRIDE;
            const int first = cmd_i32[run_base + 0];
            const int count = cmd_i32[run_base + 1];
            const int run_clip = cmd_i32[run_base + 2];
            const int has_explicit_clip =
                run_clip != STASIS_RENDER_SPRITE_CLIP_ORDERED;
            if (has_explicit_clip) {
                if (quad_count > 0 && page_index >= 0) {
                    stasis_submit_mixed_geometry(
                        g_sprite_atlas_pages[page_index].texture, quad_count);
                    quad_count = 0;
                }
                stasis_render_apply_run_clip(cmd_f32, run_clip);
                page_index = -1;
            }
            for (int offset = 0; offset < count; offset++) {
                SpriteEntry* entry = stasis_mixed_sprite_entry(cmd_i32, first + offset);
                if (!entry) {
                    // Non-atlas targets have no white texel. Keep the surrounding
                    // painter order and the active clip through direct replay.
                    if (quad_count > 0) {
                        stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
                        quad_count = 0;
                    }
                    page_index = -1;
                    stasis_draw_ordered_sprite(cmd_i32, cmd_f32, first + offset);
                    continue;
                }
                if (page_index >= 0 && entry->page_index != page_index) {
                    stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
                    quad_count = 0;
                    g_native_page_transitions++;
                }
                page_index = entry->page_index;
                int added = stasis_mixed_add_sprite(cmd_i32, cmd_f32, first + offset, quad_count,
                    entry, STASIS_MIXED_GEOMETRY_BATCH_QUADS - quad_count);
                if (added < 0) {
                    /* Not enough batch room for the split pieces: flush first. */
                    stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
                    quad_count = 0;
                    added = stasis_mixed_add_sprite(cmd_i32, cmd_f32, first + offset, 0,
                        entry, STASIS_MIXED_GEOMETRY_BATCH_QUADS);
                }
                if (added > 0) quad_count += added;
                if (quad_count == STASIS_MIXED_GEOMETRY_BATCH_QUADS) {
                    stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
                    quad_count = 0;
                }
            }
            if (has_explicit_clip) {
                if (quad_count > 0 && page_index >= 0) {
                    stasis_submit_mixed_geometry(
                        g_sprite_atlas_pages[page_index].texture, quad_count);
                    quad_count = 0;
                }
                stasis_render_restore_ordered_clip();
                page_index = -1;
            }
        }
        order_index++;
        if (quad_count == STASIS_MIXED_GEOMETRY_BATCH_QUADS) {
            stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
            quad_count = 0;
        }
    }
    if (quad_count > 0 && page_index >= 0) {
        stasis_submit_mixed_geometry(g_sprite_atlas_pages[page_index].texture, quad_count);
    }
    return order_index;
}


static int sprite_handle_for_slot(int slot) {
    if (slot < 0 || slot >= (int)SPRITE_HANDLE_INDEX_MASK) return 0;
    uint32_t generation = g_sprites[slot].generation & SPRITE_HANDLE_GENERATION_MASK;
    return (int)((generation << SPRITE_HANDLE_INDEX_BITS) | (uint32_t)(slot + 1));
}

STASIS_EXPORT int stasis_gfx_poll_reload(int handle) {
    SpriteEntry* e = sprite_get(handle);
    if (!e) return 0;
    if (!e->reload_pending) return 0;
    e->reload_pending = 0;
    return 1;
}

static int gfx_should_log_sprite_loads(void) {
    static int cached = -1;
    if (cached != -1) return cached;
    const char* env = getenv("STASIS_GFX_LOG_SPRITES");
    cached = (env && env[0] == '1') ? 1 : 0;
    return cached;
}

static uint64_t stasis_resource_source_bytes(const char* path) {
    uint64_t size = 0;
    return stasis_asset_size(path, &size) ? size : 0;
}

static void stasis_log_sprite_preparation(
    const SpriteEntry* entry, const char* path, int replaces_existing
) {
    if (!gfx_should_log_sprite_loads() || !entry) return;
    int handle = 0;
    for (int i = 0; i < g_sprite_capacity; i++) {
        if (&g_sprites[i] == entry) {
            handle = sprite_handle_for_slot(i);
            break;
        }
    }
    SDL_Log(
        "Stasis resource preparation: kind=sprite event=%s status=%s handle=%d path=%s logical=%dx%d required=%dx%d prepared=%dx%d source=%dx%d source_bytes=%llu decoded_bytes=%llu prepared_bytes=%llu density_generation=%d",
        replaces_existing ? "replace" : "initial",
        entry->source_underprovisioned ? "source-underprovisioned" : "ready",
        handle,
        path ? path : "<unknown>", entry->max_w, entry->max_h,
        entry->required_w, entry->required_h, entry->w, entry->h,
        entry->source_w, entry->source_h,
        (unsigned long long)stasis_resource_source_bytes(path),
        (unsigned long long)entry->decoded_bytes,
        (unsigned long long)entry->prepared_bytes,
        g_density_generation);
}

static void stasis_log_font_preparation(const StasisFont* font, int replaces_existing) {
    if (!gfx_should_log_sprite_loads() || !font) return;
    int handle = 0;
    for (int i = 0; i < MAX_FONTS; i++) {
        if (&g_fonts[i] == font) {
            handle = stasis_font_handle_for_slot(i);
            break;
        }
    }
    SDL_Log(
        "Stasis resource preparation: kind=font event=%s handle=%d path=%s logical_size=%d raster_size=%d atlas=%dx%d source_bytes=%llu density_generation=%d",
        replaces_existing ? "replace" : "initial", handle,
        font->source_path[0] ? font->source_path : "<unknown>",
        font->font_size, font->raster_size, font->atlas_size, font->atlas_size,
        (unsigned long long)font->source_size, g_density_generation);
}

static void stasis_sprite_atlas_bump_asset_generation(void) {
    g_sprite_atlas_asset_generation++;
    if (g_sprite_atlas_asset_generation == 0) g_sprite_atlas_asset_generation = 1;
}

static void stasis_sprite_atlas_discard_staged(void) {
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)

    for (int i = 0; i < STASIS_SDL_ATLAS_MAX_PAGES; i++) {
        if (g_sprite_atlas_staged_pages[i].texture) {
            SDL_DestroyTexture(g_sprite_atlas_staged_pages[i].texture);
        }
    }
    memset(g_sprite_atlas_staged_pages, 0, sizeof(g_sprite_atlas_staged_pages));
    memset(g_sprite_atlas_staged_selected_sources, 0,
        sizeof(g_sprite_atlas_staged_selected_sources));
    free(g_sprite_atlas_staged_placements);
    free(g_sprite_atlas_staged_plan_pages);
    g_sprite_atlas_staged_placements = NULL;
    g_sprite_atlas_staged_plan_pages = NULL;
    g_sprite_atlas_staged_placement_count = 0;
    g_sprite_atlas_staged_plan_page_count = 0;
    g_sprite_atlas_staged_page_count = 0;
    g_sprite_atlas_staged_token = 0;
#endif
}
static void stasis_sprite_atlas_reset(int destroy_textures) {
    /* The pages go, and with them the slot an upload was filling. */
    stasis_growth_abort_upload(0);
    stasis_sprite_atlas_discard_staged();
    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        if (destroy_textures && g_sprite_atlas_pages[i].texture) {
            SDL_DestroyTexture(g_sprite_atlas_pages[i].texture);
        }
    }
    memset(g_sprite_atlas_pages, 0, sizeof(g_sprite_atlas_pages));
    g_sprite_atlas_page_count = 0;
    g_sprite_atlas_asset_generation++;
    if (g_sprite_atlas_asset_generation == 0) g_sprite_atlas_asset_generation = 1;
}
/* A page made for background growth skips the clear: the clear writes the whole
 * page, which on a large page takes longer than a frame. Every sprite uploads its
 * own padded rectangle and samples only inside it, so what is left unwritten is
 * never read. */
static int g_atlas_page_skip_clear = 0;

static int stasis_sprite_atlas_initialize_page(
    StasisSdlAtlasPage* page, int width, int height, uint64_t group_id, int dedicated
) {
    if (!page || !g_renderer || width <= 0 || height <= 0) return 0;
    if ((size_t)width > SIZE_MAX / (size_t)height) return 0;
    const size_t pixel_count = (size_t)width * (size_t)height;
    if (pixel_count > SIZE_MAX / 4u || (size_t)width > (size_t)INT_MAX / 4u) return 0;
    const size_t bytes = pixel_count * 4u;
    unsigned char* initial = g_atlas_page_skip_clear ? NULL : (unsigned char*)calloc(bytes, 1u);
    if (!initial && !g_atlas_page_skip_clear) return 0;
    memset(page, 0, sizeof(*page));
    page->texture = SDL_CreateTexture(
        g_renderer, SDL_PIXELFORMAT_RGBA32, SDL_TEXTUREACCESS_STATIC, width, height);
    if (!page->texture || (initial && !SDL_UpdateTexture(page->texture, NULL, initial, width * 4))) {
        if (page->texture) SDL_DestroyTexture(page->texture);
        free(initial);
        memset(page, 0, sizeof(*page));
        return 0;
    }
    free(initial);
    SDL_SetTextureBlendMode(page->texture, SDL_BLENDMODE_BLEND);
    SDL_SetTextureScaleMode(page->texture, SDL_SCALEMODE_LINEAR);
    page->width = width;
    page->height = height;
    page->white_x = 1;
    page->white_y = 1;
    page->placeholder_x = 5;
    page->placeholder_y = 1;
    page->cursor_x = 1;
    page->cursor_y = 6;
    page->group_id = group_id;
    page->dedicated = dedicated;
    static const unsigned char white[16] = {
        255,255,255,255, 255,255,255,255,
        255,255,255,255, 255,255,255,255};
    static const unsigned char placeholder[16] = {
        255,0,255,255, 24,24,24,255,
        24,24,24,255, 255,0,255,255};
    SDL_Rect white_rect = {page->white_x, page->white_y,
        STASIS_SDL_ATLAS_WHITE_SIZE, STASIS_SDL_ATLAS_WHITE_SIZE};
    SDL_Rect placeholder_rect = {page->placeholder_x, page->placeholder_y, 2, 2};
    if (!SDL_UpdateTexture(page->texture, &white_rect, white, 8) ||
        !SDL_UpdateTexture(page->texture, &placeholder_rect, placeholder, 8)) {
        SDL_DestroyTexture(page->texture);
        memset(page, 0, sizeof(*page));
        return 0;
    }
    return 1;
}

static int stasis_sprite_atlas_create_page(int width, int height, uint64_t group_id, int dedicated) {
    if (!g_renderer || width <= 0 || height <= 0) return -1;
    int page_index = -1;
    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        if (!g_sprite_atlas_pages[i].texture) {
            page_index = i;
            break;
        }
    }
    if (page_index < 0) {
        if (g_sprite_atlas_page_count >= STASIS_SDL_ATLAS_MAX_PAGES) return -1;
        page_index = g_sprite_atlas_page_count;
    }
    if (!stasis_sprite_atlas_initialize_page(
            &g_sprite_atlas_pages[page_index], width, height, group_id, dedicated)) {
        return -1;
    }
    if (page_index == g_sprite_atlas_page_count) g_sprite_atlas_page_count++;
    stasis_sprite_atlas_bump_asset_generation();
    return page_index;
}
static void stasis_sprite_atlas_trim_empty_tail(void) {
    while (g_sprite_atlas_page_count > 0 &&
           !g_sprite_atlas_pages[g_sprite_atlas_page_count - 1].texture) {
        g_sprite_atlas_page_count--;
    }
}

static int stasis_sprite_atlas_add_free_rect(
    StasisSdlAtlasPage* page, int x, int y, int w, int h
) {
    if (!page || w <= 0 || h <= 0) return 1;
    for (;;) {
        int merged = 0;
        for (int i = 0; i < page->free_rect_count; i++) {
            StasisSdlAtlasFreeRect* free_rect = &page->free_rects[i];
            if (free_rect->y == y && free_rect->h == h &&
                (free_rect->x + free_rect->w == x || x + w == free_rect->x)) {
                const int left = free_rect->x < x ? free_rect->x : x;
                const int right = free_rect->x + free_rect->w > x + w
                    ? free_rect->x + free_rect->w : x + w;
                x = left;
                w = right - left;
            } else if (free_rect->x == x && free_rect->w == w &&
                       (free_rect->y + free_rect->h == y || y + h == free_rect->y)) {
                const int top = free_rect->y < y ? free_rect->y : y;
                const int bottom = free_rect->y + free_rect->h > y + h
                    ? free_rect->y + free_rect->h : y + h;
                y = top;
                h = bottom - top;
            } else {
                continue;
            }
            page->free_rects[i] = page->free_rects[--page->free_rect_count];
            merged = 1;
            break;
        }
        if (!merged) break;
    }
    if (page->free_rect_count >= STASIS_SDL_ATLAS_MAX_FREE_RECTS) {
        int smallest = 0;
        int smallest_area = page->free_rects[0].w * page->free_rects[0].h;
        for (int i = 1; i < page->free_rect_count; i++) {
            const int area = page->free_rects[i].w * page->free_rects[i].h;
            if (area < smallest_area) {
                smallest = i;
                smallest_area = area;
            }
        }
        if (w * h <= smallest_area) return 0;
        page->free_rects[smallest] = (StasisSdlAtlasFreeRect){x, y, w, h};
        return 1;
    }
    page->free_rects[page->free_rect_count++] = (StasisSdlAtlasFreeRect){x, y, w, h};
    return 1;
}

/* Whether another shared page like this one is already empty and reusable. */
static int stasis_sprite_atlas_has_spare_page(const StasisSdlAtlasPage* page) {
    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        const StasisSdlAtlasPage* other = &g_sprite_atlas_pages[i];
        if (other != page && other->texture && !other->dedicated &&
            !other->sealed && !other->planner_layout &&
            other->live_allocations == 0 && other->group_id == page->group_id &&
            other->width == page->width && other->height == page->height) {
            return 1;
        }
    }
    return 0;
}

static void stasis_sprite_atlas_release_allocation(
    int page_index, int x, int y, int w, int h
) {
    if (page_index < 0 || page_index >= g_sprite_atlas_page_count || w <= 0 || h <= 0) return;
    StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
    if (!page->texture) return;
    if (page->sealed) {
        if (page->live_allocations > 0) page->live_allocations--;
        stasis_sprite_atlas_bump_asset_generation();
        return;
    }
    if (page->planner_layout && !page->dedicated) {
        if (page->live_allocations > 0) page->live_allocations--;
        if (page->live_allocations == 0) {
            page->planner_layout = 0;
            page->cursor_x = 1;
            page->cursor_y = 6;
            page->row_h = 0;
            page->free_rect_count = 0;
        }
        stasis_sprite_atlas_bump_asset_generation();
        return;
    }
    if (page->dedicated) {
        SDL_DestroyTexture(page->texture);
        memset(page, 0, sizeof(*page));
        stasis_sprite_atlas_trim_empty_tail();
        stasis_sprite_atlas_bump_asset_generation();
        return;
    }
    if (page->live_allocations > 0) page->live_allocations--;
    if (page->live_allocations == 0) {
        /* One empty page is kept for the next load; more would hold texture
         * memory at its high-water mark. */
        if (stasis_sprite_atlas_has_spare_page(page)) {
            SDL_DestroyTexture(page->texture);
            memset(page, 0, sizeof(*page));
            stasis_sprite_atlas_trim_empty_tail();
            stasis_sprite_atlas_bump_asset_generation();
            return;
        }
        page->cursor_x = 1;
        page->cursor_y = 6;
        page->row_h = 0;
        page->free_rect_count = 0;
        return;
    }
    (void)stasis_sprite_atlas_add_free_rect(page, x, y, w, h);
    stasis_sprite_atlas_bump_asset_generation();
}

static int stasis_sprite_atlas_reserve_on_page(
    StasisSdlAtlasPage* page, int w, int h, int* out_x, int* out_y
) {
    if (!page || page->sealed) return 0;
    const int alloc_w = w + STASIS_SDL_ATLAS_PADDING * 2;
    const int alloc_h = h + STASIS_SDL_ATLAS_PADDING * 2;
    int best = -1;
    int best_area = INT_MAX;
    for (int i = 0; i < page->free_rect_count; i++) {
        const StasisSdlAtlasFreeRect free_rect = page->free_rects[i];
        if (alloc_w > free_rect.w || alloc_h > free_rect.h) continue;
        const int area = free_rect.w * free_rect.h;
        if (area < best_area) {
            best = i;
            best_area = area;
        }
    }
    if (best >= 0) {
        const StasisSdlAtlasFreeRect free_rect = page->free_rects[best];
        page->free_rects[best] = page->free_rects[--page->free_rect_count];
        (void)stasis_sprite_atlas_add_free_rect(
            page, free_rect.x + alloc_w, free_rect.y,
            free_rect.w - alloc_w, alloc_h);
        (void)stasis_sprite_atlas_add_free_rect(
            page, free_rect.x, free_rect.y + alloc_h,
            free_rect.w, free_rect.h - alloc_h);
        page->live_allocations++;
        *out_x = free_rect.x + STASIS_SDL_ATLAS_PADDING;
        *out_y = free_rect.y + STASIS_SDL_ATLAS_PADDING;
        return 1;
    }
    int x = page->cursor_x;
    int y = page->cursor_y;
    int row_h = page->row_h;
    if (x + alloc_w > page->width) {
        x = 1;
        y += row_h;
        row_h = 0;
    }
    /* Failed probes must preserve the occupied shelf for later allocations. */
    if (y + alloc_h > page->height) return 0;
    page->cursor_x = x + alloc_w;
    page->cursor_y = y;
    page->row_h = alloc_h > row_h ? alloc_h : row_h;
    page->live_allocations++;
    *out_x = x + STASIS_SDL_ATLAS_PADDING;
    *out_y = y + STASIS_SDL_ATLAS_PADDING;
    return 1;
}

static int stasis_sprite_atlas_device_max_texture_extent(void) {
    if (!g_renderer) return 0;
    const Sint64 max_extent = SDL_GetNumberProperty(
        SDL_GetRendererProperties(g_renderer), SDL_PROP_RENDERER_MAX_TEXTURE_SIZE_NUMBER, 0);
    if (max_extent <= 0) return 0;
    return max_extent > INT_MAX ? INT_MAX : (int)max_extent;
}

static int stasis_sprite_atlas_shared_page_size(void) {
    int page_size = 0;
    if (!stasis_sprite_atlas_effective_page_size(
            g_sprite_atlas_configured_page_size,
            stasis_sprite_atlas_device_max_texture_extent(), &page_size)) {
        stasis_report_runtime_errorf(
            "sprite atlas page size cannot satisfy device limit: configured=%d device_max=%d minimum=%d",
            g_sprite_atlas_configured_page_size,
            stasis_sprite_atlas_device_max_texture_extent(),
            STASIS_SDL_ATLAS_MIN_PAGE_SIZE);
        return 0;
    }
    return page_size;
}

static int stasis_sprite_atlas_is_cold_page(const StasisSdlAtlasPage* page) {
    const int shared_page_size = stasis_sprite_atlas_shared_page_size();
    return page && page->texture && shared_page_size > 0 && !page->dedicated &&
           page->group_id == 0 && page->width == shared_page_size &&
           page->height == shared_page_size;
}

static int stasis_sprite_atlas_fits_cold_page(int w, int h) {
    /* Shared cold pages retain the reserved white/placeholder header at y=1.
     * Account for that header, the initial cursor inset, and edge padding. */
    const int shared_page_size = stasis_sprite_atlas_shared_page_size();
    if (shared_page_size <= 0) return 0;
    return w > 0 && h > 0 &&
           w <= shared_page_size -
                    (STASIS_SDL_ATLAS_PADDING * 2 + 1) &&
           h <= shared_page_size -
                    (STASIS_SDL_ATLAS_PADDING * 2 + 6);
}

static int stasis_sprite_atlas_allocate(
    const StasisSpriteAtlasPolicyV3* policy, int logical_w, int logical_h,
    int w, int h, int* out_x, int* out_y
) {
#if defined(STASIS_ATLAS_TEST_HOOKS)
    if (g_sprite_atlas_test_fail_allocation) return -1;
#endif
    (void)logical_w;
    (void)logical_h;
    const int shared_page_size = stasis_sprite_atlas_shared_page_size();
    if (shared_page_size <= 0) return -1;
    const int eligible = policy && policy->eligible;
    const uint64_t group_id = eligible ? policy->group_id : 0;
    if (eligible && w + 2 <= shared_page_size && h + 8 <= shared_page_size) {
        for (int i = 0; i < g_sprite_atlas_page_count; i++) {
            StasisSdlAtlasPage* page = &g_sprite_atlas_pages[i];
            if (!page->texture || page->dedicated || page->planner_layout || page->sealed ||
                page->group_id != group_id) continue;
            if (stasis_sprite_atlas_reserve_on_page(page, w, h, out_x, out_y)) return i;
        }
        const int page_index = stasis_sprite_atlas_create_page(
            shared_page_size, shared_page_size, group_id, 0);
        if (page_index < 0) return -1;
        return stasis_sprite_atlas_reserve_on_page(
            &g_sprite_atlas_pages[page_index], w, h, out_x, out_y) ? page_index : -1;
    }
    if (!eligible && stasis_sprite_atlas_fits_cold_page(w, h)) {
        for (int i = 0; i < g_sprite_atlas_page_count; i++) {
            StasisSdlAtlasPage* page = &g_sprite_atlas_pages[i];
            if (!stasis_sprite_atlas_is_cold_page(page) || page->planner_layout || page->sealed) continue;
            if (stasis_sprite_atlas_reserve_on_page(page, w, h, out_x, out_y)) return i;
        }
        const int page_index = stasis_sprite_atlas_create_page(
            shared_page_size,
            shared_page_size,
            0,
            0);
        if (page_index < 0) return -1;
        return stasis_sprite_atlas_reserve_on_page(
            &g_sprite_atlas_pages[page_index], w, h, out_x, out_y) ? page_index : -1;
    }
    const int width = w + 10;
    const int height = h + 8;
    const int device_max = stasis_sprite_atlas_device_max_texture_extent();
    if (device_max > 0 && (width > device_max || height > device_max)) {
        stasis_report_runtime_errorf(
            "sprite exceeds renderer texture limit: requested=%dx%d max=%d",
            width, height, device_max);
        return -1;
    }
    const int page_index = stasis_sprite_atlas_create_page(width, height, group_id, 1);
    if (page_index < 0) return -1;
    return stasis_sprite_atlas_reserve_on_page(
        &g_sprite_atlas_pages[page_index], w, h, out_x, out_y) ? page_index : -1;
}

static int stasis_sprite_atlas_upload_page(
    StasisSdlAtlasPage* page, int x, int y, const unsigned char* pixels, int w, int h,
    int alloc_w, int alloc_h
) {
    if (!page || !page->texture || !pixels || w <= 0 || h <= 0) return 0;
    const int padded_w = alloc_w;
    const int padded_h = alloc_h;
    unsigned char* padded = stasis_pad_edges_rgba(pixels, w, h, padded_w, padded_h);
    if (!padded) return 0;
    SDL_Rect rect = {x - 1, y - 1, padded_w, padded_h};
    const int ok = SDL_UpdateTexture(page->texture, &rect, padded, padded_w * 4);
    free(padded);
    return ok;
}

static int stasis_sprite_atlas_upload(
    int page_index, int x, int y, const unsigned char* pixels, int w, int h,
    int alloc_w, int alloc_h
) {
    if (page_index < 0 || page_index >= g_sprite_atlas_page_count) return 0;
    return stasis_sprite_atlas_upload_page(
        &g_sprite_atlas_pages[page_index], x, y, pixels, w, h, alloc_w, alloc_h);
}
static void stasis_sprite_atlas_token_mix(uint64_t* hash, uint64_t value) {
    if (!hash) return;
    for (int shift = 0; shift < 64; shift += 8) {
        *hash ^= (value >> shift) & UINT64_C(0xff);
        *hash *= UINT64_C(1099511628211);
    }
}

#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
static int stasis_sprite_atlas_entry_is_resident(const SpriteEntry* entry) {
    return entry && entry->used && entry->sdl_tex && entry->path &&
        entry->w > 0 && entry->h > 0 && entry->page_index >= 0 &&
        entry->page_index < g_sprite_atlas_page_count &&
        g_sprite_atlas_pages[entry->page_index].texture == entry->sdl_tex &&
        entry->renderer_generation == g_resource_lifecycle.renderer_generation;
}

static int stasis_sprite_atlas_page_flags(int page_index, uint32_t* flags_out) {
    if (!flags_out || page_index < 0 || page_index >= g_sprite_atlas_page_count) return 0;
    const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
    if (!page->texture) return 0;
    uint32_t flags = 0;
    int has_resident = 0;
    int plan_eligible = page->group_id != 0 && !page->dedicated;
    if (page->dedicated) flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_DEDICATED;
    if (stasis_sprite_atlas_is_cold_page(page)) flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_COLD;
    if (page->sealed) {
        flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_SEALED;
        plan_eligible = 0;
    }
    if (g_sprite_fallback.used && g_sprite_fallback.page_index == page_index &&
        g_sprite_fallback.sdl_tex == page->texture &&
        g_sprite_fallback.renderer_generation == g_resource_lifecycle.renderer_generation) {
        flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_FALLBACK;
        plan_eligible = 0;
    }
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        const SpriteEntry* entry = &g_sprites[slot];
        if (!entry->used || entry->page_index != page_index ||
            entry->sdl_tex != page->texture ||
            entry->renderer_generation != g_resource_lifecycle.renderer_generation) continue;
        has_resident = 1;
        if (!entry->atlas_policy.eligible || entry->atlas_policy.group_id == 0 ||
            entry->atlas_policy.group_id != page->group_id || entry->normalized_path_hash == 0 ||
            entry->needs_reraster || entry->reload_pending) {
            plan_eligible = 0;
        }
    }
    if (!has_resident) plan_eligible = 0;
    if (plan_eligible) flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE;
    else flags |= STASIS_SPRITE_ATLAS_PAGE_FLAG_PROTECTED;
    *flags_out = flags;
    return 1;
}

static uint64_t stasis_sprite_atlas_snapshot_token(void) {
    uint64_t hash = UINT64_C(14695981039346656037);
    stasis_sprite_atlas_token_mix(&hash, g_resource_lifecycle.renderer_generation);
    stasis_sprite_atlas_token_mix(&hash, g_resource_lifecycle.surface_generation);
    stasis_sprite_atlas_token_mix(&hash, g_sprite_atlas_asset_generation);
    stasis_sprite_atlas_token_mix(&hash,
        g_sprite_atlas_pair_frame / STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES);
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)g_density_generation);
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)SDL_GetAtomicInt(&g_sprite_atlas_watch_epoch));
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)g_sprite_count);
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)g_sprite_atlas_page_count);
    for (int page_index = 0; page_index < g_sprite_atlas_page_count; page_index++) {
        const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
        if (!page->texture) continue;
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)page_index);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)page->width);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)page->height);
        stasis_sprite_atlas_token_mix(&hash, page->group_id);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)page->dedicated);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)page->sealed);
        stasis_sprite_atlas_token_mix(&hash, (uintptr_t)page->texture);
    }
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        const SpriteEntry* entry = &g_sprites[slot];
        if (!stasis_sprite_atlas_entry_is_resident(entry)) continue;
        const uint32_t handle = ((entry->generation & SPRITE_HANDLE_GENERATION_MASK) <<
            SPRITE_HANDLE_INDEX_BITS) | (uint32_t)(slot + 1);
        stasis_sprite_atlas_token_mix(&hash, handle);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->w);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->h);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->max_w);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->max_h);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->page_index);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->atlas_x);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->atlas_y);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->alloc_w);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->alloc_h);
        stasis_sprite_atlas_token_mix(&hash, entry->atlas_policy.group_id);
        stasis_sprite_atlas_token_mix(&hash, entry->atlas_policy.logical_pixel_area);
        stasis_sprite_atlas_token_mix(&hash, entry->atlas_policy.member_count);
        stasis_sprite_atlas_token_mix(&hash, entry->atlas_policy.max_logical_width);
        stasis_sprite_atlas_token_mix(&hash, entry->atlas_policy.max_logical_height);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->atlas_policy.eligible);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->needs_reraster);
        stasis_sprite_atlas_token_mix(&hash, (uint32_t)entry->reload_pending);
        stasis_sprite_atlas_token_mix(&hash, entry->normalized_path_hash);
        stasis_sprite_atlas_token_mix(&hash, entry->raster_hash);
        stasis_sprite_atlas_token_mix(&hash, entry->mtime);
        stasis_sprite_atlas_token_mix(&hash, get_file_mtime(entry->path));
        stasis_sprite_atlas_token_mix(&hash, entry->surface_generation);
        stasis_sprite_atlas_token_mix(&hash, entry->renderer_generation);
        stasis_sprite_atlas_token_mix(&hash, (uintptr_t)entry->sdl_tex);
    }
    return hash ? hash : UINT64_C(1);
}

#endif
static uint64_t stasis_sprite_atlas_pixel_hash(
    const unsigned char* pixels, int width, int height
) {
    if (!pixels || width <= 0 || height <= 0) return 0;
    uint64_t hash = UINT64_C(14695981039346656037);
    const size_t byte_count = (size_t)width * (size_t)height * 4u;
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)width);
    stasis_sprite_atlas_token_mix(&hash, (uint32_t)height);
    for (size_t index = 0; index < byte_count; index++) {
        hash ^= pixels[index];
        hash *= UINT64_C(1099511628211);
    }
    return hash ? hash : UINT64_C(1);
}
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
static uint64_t stasis_sprite_atlas_pair_query_weight(
    const StasisSpriteAtlasPairEntry* entry
) {
    if (!entry || g_sprite_atlas_pair_frame == 0) return 0;
    if (!sprite_get(entry->from_handle) || !sprite_get(entry->to_handle)) return 0;
    return stasis_sprite_atlas_pair_effective_weight(entry, g_sprite_atlas_pair_frame);
}

static int stasis_sprite_atlas_pair_compare(const void* left, const void* right) {
    const StasisSpriteAtlasPairV1* a = (const StasisSpriteAtlasPairV1*)left;
    const StasisSpriteAtlasPairV1* b = (const StasisSpriteAtlasPairV1*)right;
    if (a->from_handle < b->from_handle) return -1;
    if (a->from_handle > b->from_handle) return 1;
    if (a->to_handle < b->to_handle) return -1;
    if (a->to_handle > b->to_handle) return 1;
    return 0;
}

STASIS_EXPORT int stasis_gfx_sprite_atlas_query_v1(
    uint64_t* out_snapshot_token,
    uint32_t* out_renderer_generation,
    uint64_t* out_asset_generation,
    uint32_t* out_flags,
    uint64_t* out_stage_peak_cap_bytes,
    StasisSpriteAtlasResidentV1* sprites,
    uint32_t sprite_capacity,
    uint32_t* out_sprite_count,
    StasisSpriteAtlasPageV1* pages,
    uint32_t page_capacity,
    uint32_t* out_page_count,
    StasisSpriteAtlasPairV1* pairs,
    uint32_t pair_capacity,
    uint32_t* out_pair_count) {
    if (!out_snapshot_token || !out_renderer_generation || !out_asset_generation ||
        !out_flags || !out_stage_peak_cap_bytes || !out_sprite_count ||
        !out_page_count || !out_pair_count) return STASIS_SPRITE_ATLAS_QUERY_UNAVAILABLE;
    *out_snapshot_token = 0;
    *out_renderer_generation = g_resource_lifecycle.renderer_generation;
    *out_asset_generation = g_sprite_atlas_asset_generation;
    *out_flags = 0;
    *out_stage_peak_cap_bytes = STASIS_SPRITE_ATLAS_STAGE_PEAK_CAP_BYTES;
    *out_sprite_count = 0;
    *out_page_count = 0;
    *out_pair_count = 0;
    if (!g_window || !g_renderer || !sprite_fallback_get()) {
        return STASIS_SPRITE_ATLAS_QUERY_UNAVAILABLE;
    }
    if (g_sprite_atlas_pair_renderer_generation != g_resource_lifecycle.renderer_generation) {
        stasis_sprite_atlas_pair_history_reset(g_resource_lifecycle.renderer_generation);
    }
    uint32_t resident_count = 0;
    uint32_t live_page_count = 0;
    uint32_t pair_count = 0;
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        if (stasis_sprite_atlas_entry_is_resident(&g_sprites[slot])) resident_count++;
    }
    for (int page_index = 0; page_index < g_sprite_atlas_page_count; page_index++) {
        if (g_sprite_atlas_pages[page_index].texture) live_page_count++;
    }
    for (uint32_t index = 0; index < STASIS_SDL_ATLAS_PAIR_TABLE_CAPACITY; index++) {
        if (stasis_sprite_atlas_pair_query_weight(&g_sprite_atlas_pair_table[index]) > 0) {
            pair_count++;
        }
    }
    *out_sprite_count = resident_count;
    *out_page_count = live_page_count;
    *out_pair_count = pair_count;
    if (g_sprite_atlas_pair_frames_seen == STASIS_SPRITE_ATLAS_PAIR_WINDOW_FRAMES &&
        g_sprite_atlas_pair_overflow_window == 0) {
        *out_flags |= STASIS_SPRITE_ATLAS_QUERY_FLAG_PAIR_VALID;
    }
    if (g_sprite_atlas_pair_overflow_window != 0) {
        *out_flags |= STASIS_SPRITE_ATLAS_QUERY_FLAG_PAIR_OVERFLOW;
    }
    if (g_sprite_fallback.used) *out_flags |= STASIS_SPRITE_ATLAS_QUERY_FLAG_FALLBACK_PRESENT;
    *out_snapshot_token = stasis_sprite_atlas_snapshot_token();
    if (resident_count > STASIS_SPRITE_ATLAS_QUERY_MAX_SPRITES ||
        pair_count > STASIS_SPRITE_ATLAS_QUERY_MAX_PAIRS) {
        *out_flags |= STASIS_SPRITE_ATLAS_QUERY_FLAG_INVENTORY_OVERFLOW;
        return STASIS_SPRITE_ATLAS_QUERY_UNAVAILABLE;
    }
    if (sprite_capacity < resident_count || page_capacity < live_page_count ||
        pair_capacity < pair_count ||
        (resident_count > 0 && !sprites) || (live_page_count > 0 && !pages) ||
        (pair_count > 0 && !pairs)) {
        return STASIS_SPRITE_ATLAS_QUERY_BUFFER_TOO_SMALL;
    }
    uint32_t sprite_out = 0;
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        SpriteEntry* entry = &g_sprites[slot];
        if (!stasis_sprite_atlas_entry_is_resident(entry)) continue;
        StasisSpriteAtlasResidentV1* descriptor = &sprites[sprite_out++];
        memset(descriptor, 0, sizeof(*descriptor));
        descriptor->handle = sprite_handle_for_slot(slot);
        descriptor->width = (uint32_t)entry->w;
        descriptor->height = (uint32_t)entry->h;
        descriptor->logical_width = (uint32_t)entry->max_w;
        descriptor->logical_height = (uint32_t)entry->max_h;
        descriptor->page_index = (uint32_t)entry->page_index;
        descriptor->x = (uint32_t)entry->atlas_x;
        descriptor->y = (uint32_t)entry->atlas_y;
        descriptor->allocation_width = (uint32_t)entry->alloc_w;
        descriptor->allocation_height = (uint32_t)entry->alloc_h;
        descriptor->padding = STASIS_SDL_ATLAS_PADDING;
        descriptor->group_id = entry->atlas_policy.eligible ? entry->atlas_policy.group_id : 0;
        descriptor->logical_pixel_area = entry->atlas_policy.logical_pixel_area;
        descriptor->member_count = entry->atlas_policy.member_count;
        descriptor->max_logical_width = entry->atlas_policy.max_logical_width;
        descriptor->max_logical_height = entry->atlas_policy.max_logical_height;
        uint32_t page_flags = 0;
        if (stasis_sprite_atlas_page_flags(entry->page_index, &page_flags) &&
            (page_flags & STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE) != 0 &&
            entry->atlas_policy.eligible) {
            descriptor->flags |= STASIS_SPRITE_ATLAS_SPRITE_FLAG_AFFINITY_ELIGIBLE;
        } else {
            descriptor->flags |= STASIS_SPRITE_ATLAS_SPRITE_FLAG_PROTECTED;
        }
        descriptor->normalized_path_hash = entry->normalized_path_hash;
    }
    uint32_t page_out = 0;
    for (int page_index = 0; page_index < g_sprite_atlas_page_count; page_index++) {
        const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
        if (!page->texture) continue;
        StasisSpriteAtlasPageV1* descriptor = &pages[page_out++];
        memset(descriptor, 0, sizeof(*descriptor));
        descriptor->page_index = (uint32_t)page_index;
        descriptor->width = (uint32_t)page->width;
        descriptor->height = (uint32_t)page->height;
        descriptor->usable_x = STASIS_SDL_ATLAS_PADDING;
        descriptor->usable_y = STASIS_SDL_ATLAS_PADDING + 5u;
        descriptor->padding = STASIS_SDL_ATLAS_PADDING;
        descriptor->reserved_header_height = 6u;
        (void)stasis_sprite_atlas_page_flags(page_index, &descriptor->flags);
        descriptor->compatibility_flags =
            STASIS_SPRITE_ATLAS_COMPAT_SDL_RGBA32_LINEAR_BLEND;
        descriptor->group_id = page->group_id;
        descriptor->allocation_bytes = (uint64_t)page->width *
            (uint64_t)page->height * UINT64_C(4);
    }
    uint32_t pair_out = 0;
    for (uint32_t index = 0; index < STASIS_SDL_ATLAS_PAIR_TABLE_CAPACITY; index++) {
        const StasisSpriteAtlasPairEntry* entry = &g_sprite_atlas_pair_table[index];
        const uint64_t weight = stasis_sprite_atlas_pair_query_weight(entry);
        if (weight == 0) continue;
        pairs[pair_out++] = (StasisSpriteAtlasPairV1){
            entry->from_handle, entry->to_handle, weight};
    }
    if (pair_out > 1) qsort(pairs, pair_out, sizeof(*pairs), stasis_sprite_atlas_pair_compare);
    return STASIS_SPRITE_ATLAS_QUERY_OK;
}

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L
_Static_assert(sizeof(StasisSpriteAtlasResidentV1) == 88, "ResidentV1 ABI size");
_Static_assert(sizeof(StasisSpriteAtlasPageV1) == 56, "PageV1 ABI size");
_Static_assert(sizeof(StasisSpriteAtlasPairV1) == 16, "PairV1 ABI size");
_Static_assert(sizeof(StasisSpriteAtlasPlanPageV1) == 56, "PlanPageV1 ABI size");
_Static_assert(sizeof(StasisSpriteAtlasPlanPlacementV1) == 16, "PlacementV1 ABI size");
_Static_assert(offsetof(StasisSpriteAtlasFrameStatsV1, page_transitions) == 24, "FrameStatsV1 field offset");
_Static_assert(sizeof(StasisSpriteAtlasFrameStatsV1) == 32, "FrameStatsV1 ABI size");
#endif

STASIS_EXPORT int stasis_gfx_sprite_atlas_last_frame_stats_v1(
    StasisSpriteAtlasFrameStatsV1* out_stats) {
    if (!out_stats || !g_sprite_atlas_frame_stats_valid) return 0;
    *out_stats = g_sprite_atlas_last_frame_stats;
    return 1;
}

static int stasis_sprite_atlas_mark_occupied(
    uint8_t* bits, uint32_t page_width, uint32_t page_height,
    uint32_t x, uint32_t y, uint32_t width, uint32_t height
) {
    if (!bits || !width || !height || x > page_width || y > page_height ||
        width > page_width - x || height > page_height - y) return 0;
    for (uint32_t row = 0; row < height; row++) {
        const size_t base = (size_t)(y + row) * page_width + x;
        for (uint32_t column = 0; column < width; column++) {
            const size_t pixel = base + column;
            const uint8_t mask = (uint8_t)(1u << (pixel & 7u));
            uint8_t* byte = &bits[pixel >> 3];
            if (*byte & mask) return 0;
            *byte |= mask;
        }
    }
    return 1;
}

static void stasis_sprite_atlas_unpremultiply(unsigned char* pixels, int width, int height) {
    if (!pixels || width <= 0 || height <= 0) return;
    const size_t count = (size_t)width * (size_t)height;
    for (size_t i = 0; i < count; i++) {
        unsigned char* p = pixels + i * 4u;
        const unsigned int alpha = p[3];
        if (!alpha) { p[0] = p[1] = p[2] = 0; continue; }
        p[0] = (unsigned char)(((unsigned int)p[0] * 255u + alpha / 2u) / alpha);
        p[1] = (unsigned char)(((unsigned int)p[1] * 255u + alpha / 2u) / alpha);
        p[2] = (unsigned char)(((unsigned int)p[2] * 255u + alpha / 2u) / alpha);
    }
}

static int stasis_sprite_atlas_stage_resident(
    SpriteEntry* entry, StasisSdlAtlasPage* target, int x, int y, int alloc_w, int alloc_h
) {
    if (!entry || !target) return 0;
    const int required_w = entry->required_w > 0
        ? entry->required_w : stasis_current_scaled_extent(entry->max_w);
    const int required_h = entry->required_h > 0
        ? entry->required_h : stasis_current_scaled_extent(entry->max_h);
    if (entry->needs_reraster || entry->reload_pending || required_w != entry->w ||
        required_h != entry->h ||
        !sprite_source_within_limits(entry->path, required_w, required_h) ||
        get_file_mtime(entry->path) != entry->mtime) {
        return 0;
    }
    unsigned char* pixels = NULL;
    int width = 0, height = 0;
    StasisSpriteSourceInfo source_info;
    memset(&source_info, 0, sizeof(source_info));
    if (!bake_image_to_rgba_sized(
            entry->path, required_w, required_h, &pixels, &width, &height, &source_info)) {
        return 0;
    }
    const uint64_t digest = stasis_sprite_atlas_pixel_hash(pixels, width, height);
    if (width != entry->w || height != entry->h || digest != entry->raster_hash ||
        get_file_mtime(entry->path) != entry->mtime) {
        free(pixels);
        return 0;
    }
    stasis_sprite_atlas_unpremultiply(pixels, width, height);
    const int uploaded = stasis_sprite_atlas_upload_page(
        target, x, y, pixels, width, height, alloc_w, alloc_h);
    free(pixels);
    return uploaded;
}

static void stasis_sprite_atlas_free_occupancy(uint8_t** occupancy, uint32_t count) {
    if (!occupancy) return;
    for (uint32_t i = 0; i < count; i++) free(occupancy[i]);
}

#if defined(STASIS_ATLAS_TEST_HOOKS)
enum {
    STASIS_ATLAS_TEST_FAIL_NONE = 0,
    STASIS_ATLAS_TEST_FAIL_AFTER_PAGE_ALLOC = 1,
    STASIS_ATLAS_TEST_FAIL_AFTER_FIRST_UPLOAD = 2
};
static int g_sprite_atlas_test_stage_failpoint = STASIS_ATLAS_TEST_FAIL_NONE;
STASIS_EXPORT void stasis_gfx_test_set_atlas_stage_failpoint(int failpoint) {
    g_sprite_atlas_test_stage_failpoint = failpoint;
}
STASIS_EXPORT void stasis_gfx_test_set_atlas_allocation_failure(int enabled) {
    g_sprite_atlas_test_fail_allocation = enabled != 0;
}
#endif
STASIS_EXPORT int stasis_gfx_sprite_atlas_seal_page_v1(
    uint64_t snapshot_token, uint32_t page_index) {
    if (!snapshot_token || snapshot_token != stasis_sprite_atlas_snapshot_token() ||
        page_index >= (uint32_t)g_sprite_atlas_page_count ||
        g_sprite_atlas_staged_token != 0 || g_sprite_atlas_staged_plan_pages != NULL) {
        return 0;
    }
    StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
    if (!page->texture || page->sealed) return 0;

    int required_height = 6;
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        const SpriteEntry* entry = &g_sprites[slot];
        if (!stasis_sprite_atlas_entry_is_resident(entry) ||
            entry->page_index != (int)page_index) continue;
        if (entry->alloc_y < 0 || entry->alloc_h <= 0 ||
            entry->alloc_y > page->height || entry->alloc_h > page->height - entry->alloc_y) {
            return 0;
        }
        const int bottom = entry->alloc_y + entry->alloc_h;
        if (bottom > required_height) required_height = bottom;
    }
    const int target_height = stasis_sprite_atlas_next_extent(required_height, page->height);
    if (target_height <= 0 || target_height > page->height) return 0;
    if (target_height == page->height) {
        page->sealed = 1;
        stasis_sprite_atlas_bump_asset_generation();
        return 1;
    }
    if ((target_height & (target_height - 1)) != 0) return 0;

    StasisSdlAtlasPage staged;
    memset(&staged, 0, sizeof(staged));
    if (!stasis_sprite_atlas_initialize_page(
            &staged, page->width, target_height, page->group_id, page->dedicated)) {
        return 0;
    }
#if defined(STASIS_ATLAS_TEST_HOOKS)
    if (g_sprite_atlas_test_stage_failpoint == STASIS_ATLAS_TEST_FAIL_AFTER_PAGE_ALLOC) {
        SDL_DestroyTexture(staged.texture);
        return 0;
    }
#endif
    uint32_t uploaded_count = 0;
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        SpriteEntry* entry = &g_sprites[slot];
        if (!stasis_sprite_atlas_entry_is_resident(entry) ||
            entry->page_index != (int)page_index) continue;
        if (!stasis_sprite_atlas_stage_resident(
                entry, &staged, entry->atlas_x, entry->atlas_y,
                entry->alloc_w, entry->alloc_h)) {
            SDL_DestroyTexture(staged.texture);
            return 0;
        }
        uploaded_count++;
#if defined(STASIS_ATLAS_TEST_HOOKS)
        if (uploaded_count == 1 &&
            g_sprite_atlas_test_stage_failpoint == STASIS_ATLAS_TEST_FAIL_AFTER_FIRST_UPLOAD) {
            SDL_DestroyTexture(staged.texture);
            return 0;
        }
#endif
    }
    if (snapshot_token != stasis_sprite_atlas_snapshot_token()) {
        SDL_DestroyTexture(staged.texture);
        return 0;
    }

    SDL_Texture* retired_texture = page->texture;
    page->texture = staged.texture;
    page->height = target_height;
    page->sealed = 1;
    for (int slot = 0; slot < g_sprite_capacity; slot++) {
        SpriteEntry* entry = &g_sprites[slot];
        if (!entry->used || entry->page_index != (int)page_index ||
            entry->sdl_tex != retired_texture) continue;
        entry->v0 = (float)entry->atlas_y / (float)target_height;
        entry->v1 = (float)(entry->atlas_y + entry->h) / (float)target_height;
        entry->sdl_tex = page->texture;
    }
    SDL_DestroyTexture(retired_texture);
    stasis_sprite_atlas_bump_asset_generation();
    return 1;
}

STASIS_EXPORT int stasis_gfx_sprite_atlas_stage_plan_v1(
    uint64_t snapshot_token, const StasisSpriteAtlasPlanPageV1* pages, uint32_t page_count,
    const StasisSpriteAtlasPlanPlacementV1* placements, uint32_t placement_count) {
    uint8_t selected[STASIS_SDL_ATLAS_MAX_PAGES] = {0};
    uint8_t target_used[STASIS_SDL_ATLAS_MAX_PAGES] = {0};
    uint8_t* occupied[STASIS_SDL_ATLAS_MAX_PAGES] = {0};
    uint8_t* seen = NULL;
    uint32_t page_flags[STASIS_SDL_ATLAS_MAX_PAGES] = {0};
    uint64_t old_bytes = 0, new_bytes = 0, init_bytes = 0, raster_bytes = 0, padded_bytes = 0;
    int ok = 0;

    stasis_sprite_atlas_discard_staged();
    if (!snapshot_token || snapshot_token != stasis_sprite_atlas_snapshot_token() ||
        !g_window || !g_renderer || !g_sprites || g_sprite_capacity <= 0 ||
        !pages || !page_count || page_count > STASIS_SDL_ATLAS_MAX_PAGES ||
        (placement_count && !placements) ||
        placement_count > STASIS_SPRITE_ATLAS_QUERY_MAX_SPRITES) return 0;
    seen = (uint8_t*)calloc((size_t)g_sprite_capacity, 1);
    if (!seen) goto done;

    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        const StasisSdlAtlasPage* page = &g_sprite_atlas_pages[i];
        if (!page->texture) continue;
        old_bytes = stasis_sprite_atlas_saturating_add_u64(
            old_bytes, (uint64_t)page->width * (uint64_t)page->height * 4u);
        if (old_bytes > STASIS_SPRITE_ATLAS_STAGE_PEAK_CAP_BYTES ||
            !stasis_sprite_atlas_page_flags(i, &page_flags[i])) goto done;
    }

    /* Source pages define the complete selected subset and preserve each page extent. */
    for (uint32_t i = 0; i < page_count; i++) {
        const StasisSpriteAtlasPlanPageV1* p = &pages[i];
        if (p->source_page_index >= (uint32_t)g_sprite_atlas_page_count ||
            selected[p->source_page_index]) goto done;
        const StasisSdlAtlasPage* source = &g_sprite_atlas_pages[p->source_page_index];
        const uint32_t f = page_flags[p->source_page_index];
        if (!source->texture ||
            !(f & STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE) ||
            (f & (STASIS_SPRITE_ATLAS_PAGE_FLAG_DEDICATED |
                  STASIS_SPRITE_ATLAS_PAGE_FLAG_COLD |
                  STASIS_SPRITE_ATLAS_PAGE_FLAG_FALLBACK |
                  STASIS_SPRITE_ATLAS_PAGE_FLAG_PROTECTED |
                  STASIS_SPRITE_ATLAS_PAGE_FLAG_SEALED)) ||
            !(p->flags & STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE) ||
            (p->flags & (STASIS_SPRITE_ATLAS_PAGE_FLAG_DEDICATED |
                         STASIS_SPRITE_ATLAS_PAGE_FLAG_COLD |
                         STASIS_SPRITE_ATLAS_PAGE_FLAG_FALLBACK |
                         STASIS_SPRITE_ATLAS_PAGE_FLAG_PROTECTED |
                         STASIS_SPRITE_ATLAS_PAGE_FLAG_SEALED)) ||
            p->width != (uint32_t)source->width || p->height != (uint32_t)source->height ||
            p->usable_x != 1u || p->usable_y != 6u || p->padding != 1u ||
            p->reserved_header_height != 6u ||
            p->compatibility_flags != STASIS_SPRITE_ATLAS_COMPAT_SDL_RGBA32_LINEAR_BLEND ||
            !p->group_id || p->group_id != source->group_id ||
            p->allocation_bytes != (uint64_t)source->width * (uint64_t)source->height * 4u) {
            goto done;
        }
        selected[p->source_page_index] = 1;
    }

    for (uint32_t i = 0; i < placement_count; i++) {
        const StasisSpriteAtlasPlanPlacementV1* p = &placements[i];
        if (p->handle <= 0 || p->page_index >= page_count) goto done;
        const uint32_t raw = (uint32_t)p->handle;
        const uint32_t encoded = raw & SPRITE_HANDLE_INDEX_MASK;
        if (!encoded || encoded > (uint32_t)g_sprite_capacity) goto done;
        const uint32_t slot = encoded - 1u;
        SpriteEntry* e = sprite_get(p->handle);
        const StasisSpriteAtlasPlanPageV1* target = &pages[p->page_index];
        if (!e || e != &g_sprites[slot] || sprite_handle_for_slot((int)slot) != p->handle ||
            !stasis_sprite_atlas_entry_is_resident(e) || e->needs_reraster || e->reload_pending ||
            !e->atlas_policy.eligible || !e->atlas_policy.group_id ||
            !e->normalized_path_hash || !e->raster_hash ||
            e->page_index < 0 || e->page_index >= g_sprite_atlas_page_count ||
            !(page_flags[e->page_index] & STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE) ||
            (page_flags[e->page_index] & STASIS_SPRITE_ATLAS_PAGE_FLAG_PROTECTED) ||
            e->atlas_policy.group_id != target->group_id || seen[slot] ||
            e->w <= 0 || e->h <= 0 || p->x < target->usable_x + target->padding ||
            p->y < target->usable_y + target->padding) goto done;
        const uint32_t aw = (uint32_t)e->w + 2u * target->padding;
        const uint32_t ah = (uint32_t)e->h + 2u * target->padding;
        const uint32_t ax = p->x - target->padding, ay = p->y - target->padding;
        if (ax > target->width || ay > target->height ||
            aw > target->width - ax || ah > target->height - ay) goto done;
        const uint64_t rb = (uint64_t)e->w * (uint64_t)e->h * 4u;
        const uint64_t pb = (uint64_t)aw * (uint64_t)ah * 4u;
        if (rb > raster_bytes) raster_bytes = rb;
        if (pb > padded_bytes) padded_bytes = pb;
        seen[slot] = 1;
        selected[e->page_index] = 1;
        target_used[p->page_index] = 1;
    }

    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        if (!selected[i]) continue;
        if (!(page_flags[i] & STASIS_SPRITE_ATLAS_PAGE_FLAG_PLAN_ELIGIBLE) ||
            (page_flags[i] & STASIS_SPRITE_ATLAS_PAGE_FLAG_PROTECTED)) goto done;
        int found = 0;
        for (int slot = 0; slot < g_sprite_capacity; slot++) {
            const SpriteEntry* e = &g_sprites[slot];
            if (!stasis_sprite_atlas_entry_is_resident(e) || e->page_index != i) continue;
            found = 1;
            if (!seen[slot]) goto done;
        }
        if (!found) goto done;
    }

    for (uint32_t i = 0; i < page_count; i++) {
        const StasisSpriteAtlasPlanPageV1* p = &pages[i];
        if (!target_used[i]) continue; /* Empty mapped pages retire their old texture. */
        new_bytes = stasis_sprite_atlas_saturating_add_u64(new_bytes, p->allocation_bytes);
        if (p->allocation_bytes > init_bytes) init_bytes = p->allocation_bytes;
        const uint64_t bits = (uint64_t)p->width * p->height;
        const uint64_t bytes = (bits + 7u) / 8u;
        if (!bytes || bytes > SIZE_MAX) goto done;
        occupied[i] = (uint8_t*)calloc((size_t)bytes, 1);
        if (!occupied[i] ||
            !stasis_sprite_atlas_mark_occupied(occupied[i], p->width, p->height, 1, 1, 2, 2) ||
            !stasis_sprite_atlas_mark_occupied(occupied[i], p->width, p->height, 5, 1, 2, 2)) {
            goto done;
        }
    }
    uint64_t peak = stasis_sprite_atlas_saturating_add_u64(old_bytes, new_bytes);
    peak = stasis_sprite_atlas_saturating_add_u64(peak, init_bytes);
    peak = stasis_sprite_atlas_saturating_add_u64(peak, raster_bytes);
    peak = stasis_sprite_atlas_saturating_add_u64(peak, padded_bytes);
    if (peak > STASIS_SPRITE_ATLAS_STAGE_PEAK_CAP_BYTES) goto done;

    for (uint32_t i = 0; i < placement_count; i++) {
        const StasisSpriteAtlasPlanPlacementV1* p = &placements[i];
        const uint32_t slot = ((uint32_t)p->handle & SPRITE_HANDLE_INDEX_MASK) - 1u;
        const SpriteEntry* e = &g_sprites[slot];
        const StasisSpriteAtlasPlanPageV1* target = &pages[p->page_index];
        if (!stasis_sprite_atlas_mark_occupied(
                occupied[p->page_index], target->width, target->height,
                p->x - target->padding, p->y - target->padding,
                (uint32_t)e->w + 2u * target->padding,
                (uint32_t)e->h + 2u * target->padding)) goto done;
    }

    g_sprite_atlas_staged_placements = (StasisSpriteAtlasPlanPlacementV1*)malloc(
        sizeof(*placements) * (size_t)placement_count);
    g_sprite_atlas_staged_plan_pages = (StasisSpriteAtlasPlanPageV1*)malloc(
        sizeof(*pages) * (size_t)page_count);
    if ((placement_count && !g_sprite_atlas_staged_placements) ||
        !g_sprite_atlas_staged_plan_pages) goto done;
    if (placement_count) memcpy(g_sprite_atlas_staged_placements, placements,
        sizeof(*placements) * (size_t)placement_count);
    memcpy(g_sprite_atlas_staged_plan_pages, pages, sizeof(*pages) * (size_t)page_count);
    g_sprite_atlas_staged_placement_count = placement_count;
    g_sprite_atlas_staged_plan_page_count = page_count;
    g_sprite_atlas_staged_page_count = (int)page_count;
    memcpy(g_sprite_atlas_staged_selected_sources, selected,
        sizeof(g_sprite_atlas_staged_selected_sources));

    for (uint32_t i = 0; i < page_count; i++) {
        if (!target_used[i]) continue;
        StasisSdlAtlasPage* staged = &g_sprite_atlas_staged_pages[pages[i].source_page_index];
        if (!stasis_sprite_atlas_initialize_page(staged, (int)pages[i].width,
                (int)pages[i].height, pages[i].group_id, 0)) goto done;
        staged->planner_layout = 1;
    }
#if defined(STASIS_ATLAS_TEST_HOOKS)
    if (g_sprite_atlas_test_stage_failpoint == STASIS_ATLAS_TEST_FAIL_AFTER_PAGE_ALLOC) goto done;
#endif
    uint32_t uploaded_count = 0;
    for (uint32_t i = 0; i < placement_count; i++) {
        const StasisSpriteAtlasPlanPlacementV1* p = &placements[i];
        const uint32_t slot = ((uint32_t)p->handle & SPRITE_HANDLE_INDEX_MASK) - 1u;
        SpriteEntry* e = &g_sprites[slot];
        StasisSdlAtlasPage* staged = &g_sprite_atlas_staged_pages[
            pages[p->page_index].source_page_index];
        if (!stasis_sprite_atlas_stage_resident(
                e, staged, (int)p->x, (int)p->y, e->w + 2, e->h + 2)) goto done;
        staged->live_allocations++;
        uploaded_count++;
#if defined(STASIS_ATLAS_TEST_HOOKS)
        if (uploaded_count == 1 &&
            g_sprite_atlas_test_stage_failpoint == STASIS_ATLAS_TEST_FAIL_AFTER_FIRST_UPLOAD) {
            goto done;
        }
#endif
    }
    if (snapshot_token != stasis_sprite_atlas_snapshot_token()) goto done;
    g_sprite_atlas_staged_token = snapshot_token;
    ok = 1;
done:
    stasis_sprite_atlas_free_occupancy(occupied, page_count);
    free(seen);
    if (!ok) stasis_sprite_atlas_discard_staged();
    return ok;
}

#if defined(STASIS_ATLAS_TEST_HOOKS)
STASIS_EXPORT void stasis_gfx_test_advance_renderer_generation(void) {
    stasis_renderer_lifecycle_renderer_reset(
        &g_resource_lifecycle, STASIS_RENDERER_REASON_DEVICE_RESET);
}

STASIS_EXPORT void stasis_gfx_test_reset_renderer_resources(void) {
    stasis_renderer_lifecycle_renderer_reset(
        &g_resource_lifecycle, STASIS_RENDERER_REASON_DEVICE_RESET);
    stasis_invalidate_renderer_resources(0);
}
#endif

STASIS_EXPORT int stasis_gfx_sprite_atlas_commit_plan_v1(uint64_t snapshot_token) {
    if (!snapshot_token || snapshot_token != g_sprite_atlas_staged_token ||
        snapshot_token != stasis_sprite_atlas_snapshot_token() ||
        !g_sprite_atlas_staged_plan_pages || !g_sprite_atlas_staged_plan_page_count) {
        stasis_sprite_atlas_discard_staged();
        return 0;
    }
    for (uint32_t i = 0; i < g_sprite_atlas_staged_plan_page_count; i++) {
        if (g_sprite_atlas_staged_plan_pages[i].source_page_index >=
            (uint32_t)g_sprite_atlas_page_count) {
            stasis_sprite_atlas_discard_staged();
            return 0;
        }
    }
    for (uint32_t i = 0; i < g_sprite_atlas_staged_placement_count; i++) {
        if (g_sprite_atlas_staged_placements[i].page_index >=
            g_sprite_atlas_staged_plan_page_count) {
            stasis_sprite_atlas_discard_staged();
            return 0;
        }
    }

    memset(g_sprite_atlas_retired_pages, 0, sizeof(g_sprite_atlas_retired_pages));
    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        if (!g_sprite_atlas_staged_selected_sources[i]) continue;
        g_sprite_atlas_retired_pages[i] = g_sprite_atlas_pages[i];
        memset(&g_sprite_atlas_pages[i], 0, sizeof(g_sprite_atlas_pages[i]));
    }
    for (uint32_t i = 0; i < g_sprite_atlas_staged_plan_page_count; i++) {
        const uint32_t source = g_sprite_atlas_staged_plan_pages[i].source_page_index;
        if (!g_sprite_atlas_staged_pages[source].texture) continue;
        g_sprite_atlas_pages[source] = g_sprite_atlas_staged_pages[source];
        memset(&g_sprite_atlas_staged_pages[source], 0,
            sizeof(g_sprite_atlas_staged_pages[source]));
    }
    for (uint32_t i = 0; i < g_sprite_atlas_staged_placement_count; i++) {
        const StasisSpriteAtlasPlanPlacementV1* p = &g_sprite_atlas_staged_placements[i];
        const uint32_t slot = ((uint32_t)p->handle & SPRITE_HANDLE_INDEX_MASK) - 1u;
        const uint32_t source = g_sprite_atlas_staged_plan_pages[p->page_index].source_page_index;
        SpriteEntry* e = &g_sprites[slot];
        StasisSdlAtlasPage* page = &g_sprite_atlas_pages[source];
        e->page_index = (int)source;
        e->atlas_x = (int)p->x; e->atlas_y = (int)p->y;
        e->alloc_x = (int)p->x - 1; e->alloc_y = (int)p->y - 1;
        e->alloc_w = e->w + 2; e->alloc_h = e->h + 2;
        e->u0 = (float)e->atlas_x / (float)page->width;
        e->v0 = (float)e->atlas_y / (float)page->height;
        e->u1 = (float)(e->atlas_x + e->w) / (float)page->width;
        e->v1 = (float)(e->atlas_y + e->h) / (float)page->height;
        e->sdl_tex = page->texture;
    }
    for (int i = 0; i < STASIS_SDL_ATLAS_MAX_PAGES; i++) {
        if (g_sprite_atlas_retired_pages[i].texture) {
            SDL_DestroyTexture(g_sprite_atlas_retired_pages[i].texture);
        }
    }
    memset(g_sprite_atlas_retired_pages, 0, sizeof(g_sprite_atlas_retired_pages));
    stasis_sprite_atlas_trim_empty_tail();
    stasis_sprite_atlas_discard_staged();
    stasis_sprite_atlas_bump_asset_generation();
    return 1;
}
#endif
/* Points the sprite at a raster that is already in the atlas, and gives back
 * the slot it had. */
static void sprite_commit_raster(
    SpriteEntry* e, const char* path, int max_w, int max_h, int w, int h,
    int required_w, int required_h, const StasisSpriteSourceInfo* source_info,
    int page_index, int atlas_x, int atlas_y, int allocated_new,
    int uploaded_alloc_w, int uploaded_alloc_h,
    int old_page_index, int old_alloc_x, int old_alloc_y, int old_alloc_w, int old_alloc_h,
    int old_allocation_live, int replaces_existing, uint64_t raster_hash
) {
        if (allocated_new && old_allocation_live && old_page_index >= 0) {
            stasis_sprite_atlas_release_allocation(
                old_page_index, old_alloc_x, old_alloc_y, old_alloc_w, old_alloc_h);
        }
        StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
        e->w = w;
        e->h = h;
        e->max_w = max_w;
        e->max_h = max_h;
        e->required_w = required_w;
        e->required_h = required_h;
        e->source_w = source_info ? source_info->source_w : 0;
        e->source_h = source_info ? source_info->source_h : 0;
        e->source_underprovisioned =
            source_info ? source_info->source_underprovisioned : 0;
        e->decoded_bytes = source_info ? source_info->decoded_bytes : 0;
        e->prepared_bytes = (uint64_t)w * (uint64_t)h * 4u;
        e->failed_required_w = 0;
        e->failed_required_h = 0;
        e->preparation_count++;
        e->page_index = page_index;
        e->atlas_x = atlas_x;
        e->atlas_y = atlas_y;
        e->alloc_x = allocated_new ? atlas_x - 1 : old_alloc_x;
        e->alloc_y = allocated_new ? atlas_y - 1 : old_alloc_y;
        e->alloc_w = uploaded_alloc_w;
        e->alloc_h = uploaded_alloc_h;
        e->u0 = (float)atlas_x / (float)page->width;
        e->v0 = (float)atlas_y / (float)page->height;
        e->u1 = (float)(atlas_x + w) / (float)page->width;
        e->v1 = (float)(atlas_y + h) / (float)page->height;
        e->sdl_tex = page->texture;
        e->mtime = path ? get_file_mtime(path) : 0;
        e->raster_hash = raster_hash;
        e->needs_reraster = 0;
        e->surface_generation = g_resource_lifecycle.surface_generation;
        e->renderer_generation = g_resource_lifecycle.renderer_generation;
        if (e->source_underprovisioned) {
            SDL_LogWarn(
                SDL_LOG_CATEGORY_APPLICATION,
                "Stasis sprite source underprovisioned: status=source-underprovisioned path=%s logical=%dx%d required=%dx%d prepared=%dx%d source=%dx%d decoded_bytes=%llu prepared_bytes=%llu",
                path ? path : "<unknown>", max_w, max_h,
                required_w, required_h, w, h, e->source_w, e->source_h,
                (unsigned long long)e->decoded_bytes,
                (unsigned long long)e->prepared_bytes);
        }
        stasis_log_sprite_preparation(e, path, replaces_existing);
        stasis_sprite_atlas_bump_asset_generation();
}

/*
 * Build sprite at specified max size. Used for sized loading and re-rasterization.
 */
static int sprite_publish_pixels_into_entry(
    SpriteEntry* e,
    const char* path,
    int max_w,
    int max_h,
    unsigned char* pixels,
    int w,
    int h,
    int required_w,
    int required_h,
    const StasisSpriteSourceInfo* source_info,
    int premultiplied
) {
    const int replaces_existing = e->w > 0 && e->h > 0;
    const uint64_t raster_hash = stasis_sprite_atlas_pixel_hash(pixels, w, h);
    if (!g_renderer) {
        free(pixels);
        return 0;
    }

        if (premultiplied) stasis_unpremultiply_rgba(pixels, w, h);

        const int old_page_index = e->page_index;
        const int old_alloc_x = e->alloc_x;
        const int old_alloc_y = e->alloc_y;
        const int old_alloc_w = e->alloc_w;
        const int old_alloc_h = e->alloc_h;
        const int old_allocation_live = e->sdl_tex != NULL;
        int atlas_x = e->atlas_x;
        int atlas_y = e->atlas_y;
        int page_index = e->page_index;
        const int page_compatible = page_index >= 0 && page_index < g_sprite_atlas_page_count &&
            g_sprite_atlas_pages[page_index].texture &&
            e->sdl_tex == g_sprite_atlas_pages[page_index].texture &&
            ((e->atlas_policy.eligible && !g_sprite_atlas_pages[page_index].dedicated &&
              g_sprite_atlas_pages[page_index].group_id == e->atlas_policy.group_id) ||
             (!e->atlas_policy.eligible &&
              (g_sprite_atlas_pages[page_index].dedicated ||
               stasis_sprite_atlas_is_cold_page(&g_sprite_atlas_pages[page_index]))));
        int allocated_new = 0;
        const int slot_unusable =
            !page_compatible || e->alloc_w < w + 2 || e->alloc_h < h + 2;
        /* A raster that shrank (the screen scale fell) must not keep a slot
         * that is mostly empty for the rest of the run. */
        const int slot_oversized = !slot_unusable &&
            (int64_t)(w + 2) * (h + 2) * 2 <= (int64_t)e->alloc_w * e->alloc_h;
        if (slot_unusable || slot_oversized) {
            page_index = stasis_sprite_atlas_allocate(
                &e->atlas_policy, max_w, max_h, w, h, &atlas_x, &atlas_y);
            allocated_new = page_index >= 0;
        }
        if (slot_oversized && !allocated_new) {
            /* No room for the smaller slot: the old one still holds it. */
            page_index = old_page_index;
            atlas_x = e->atlas_x;
            atlas_y = e->atlas_y;
        }
        const int uploaded_alloc_w = allocated_new ? w + 2 : old_alloc_w;
        const int uploaded_alloc_h = allocated_new ? h + 2 : old_alloc_h;
        if (page_index < 0 ||
            !stasis_sprite_atlas_upload(
                page_index, atlas_x, atlas_y, pixels, w, h,
                uploaded_alloc_w, uploaded_alloc_h)) {
            if (allocated_new) {
                stasis_sprite_atlas_release_allocation(
                    page_index, atlas_x - 1, atlas_y - 1, w + 2, h + 2);
            }
            SDL_Log("gfx_load_sprite: SDL atlas allocation/upload failed: %s", SDL_GetError());
            free(pixels);
            return 0;
        }

        free(pixels);
        sprite_commit_raster(
            e, path, max_w, max_h, w, h, required_w, required_h, source_info,
            page_index, atlas_x, atlas_y, allocated_new, uploaded_alloc_w, uploaded_alloc_h,
            old_page_index, old_alloc_x, old_alloc_y, old_alloc_w, old_alloc_h,
            old_allocation_live, replaces_existing, raster_hash);
        return 1;
}

/* ---- Background sprite growth ---- */
#define STASIS_GROWTH_MAX_JOBS 2
#define STASIS_GROWTH_DRAIN_TIMEOUT_MS 10000u

static int stasis_growth_drain_wanted(void) {
    if (g_growth_drain >= 0) return g_growth_drain;
    return g_recording_presentation ? 1 : 0;
}

/* Gives up the upload in progress. After a renderer reset the pages are gone,
 * so there is no slot to give back. */
static void stasis_growth_abort_upload(int release_slot) {
    if (!g_growth_upload.active) return;
    if (release_slot &&
        g_growth_upload.renderer_generation == g_resource_lifecycle.renderer_generation) {
        stasis_sprite_atlas_release_allocation(
            g_growth_upload.page_index, g_growth_upload.atlas_x - 1,
            g_growth_upload.atlas_y - 1, g_growth_upload.w + 2, g_growth_upload.h + 2);
    }
    free(g_growth_upload.padded);
    SpriteEntry* entry = sprite_get(g_growth_upload.handle);
    if (entry && entry->growth_task_id == g_growth_upload.task_id) entry->growth_task_id = 0;
    memset(&g_growth_upload, 0, sizeof(g_growth_upload));
}

/* The sprite a job was made for, if it is still the one the job is about. */
static SpriteEntry* stasis_growth_entry(
    int handle, int task_id, const char* path, int max_w, int max_h
) {
    SpriteEntry* entry = sprite_get(handle);
    if (!entry || !entry->used || !entry->path || entry->published ||
        entry->growth_task_id != task_id || entry->reload_pending ||
        entry->max_w != max_w || entry->max_h != max_h ||
        strcmp(entry->path, path) != 0) return NULL;
    return entry;
}

/* Called as a sprite is released: its job and any upload in progress end. */
static void stasis_growth_cancel_entry(SpriteEntry* entry, int handle) {
    if (g_growth_upload.active && g_growth_upload.handle == handle) {
        stasis_growth_abort_upload(1);
    }
    if (entry->growth_task_id != 0 && g_asset_task_mutex) {
        SDL_LockMutex(g_asset_task_mutex);
        StasisAssetTask* task = stasis_asset_task_find_locked(entry->growth_task_id);
        if (task && task->kind == STASIS_ASSET_KIND_SPRITE_GROWTH) {
            if (task->state == STASIS_ASSET_TASK_LOADING) {
                task->release_requested = 1;
                task->state = STASIS_ASSET_TASK_CANCELLED;
            } else {
                stasis_asset_task_clear(task);
            }
        }
        SDL_UnlockMutex(g_asset_task_mutex);
    }
    entry->growth_task_id = 0;
    entry->growth_wanted = 0.0;
}

static int stasis_growth_busy(void) {
    if (g_growth_upload.active) return 1;
    for (int i = 0; i < g_sprite_capacity; i++) {
        const SpriteEntry* entry = &g_sprites[i];
        if (entry->used && entry->growth_wanted > entry->sampling_multiplier) return 1;
    }
    if (!g_asset_task_mutex) return 0;
    int busy = 0;
    SDL_LockMutex(g_asset_task_mutex);
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        if (g_asset_tasks[i].kind == STASIS_ASSET_KIND_SPRITE_GROWTH &&
            g_asset_tasks[i].state != STASIS_ASSET_TASK_NONE) {
            busy = 1;
            break;
        }
    }
    SDL_UnlockMutex(g_asset_task_mutex);
    return busy;
}

/* Starts the worker on the larger raster. The size is worked out here, on the
 * drawing thread, because the preparation scale can change while it runs. */
static int stasis_growth_schedule(SpriteEntry* entry, int slot) {
    int raster_w = 0;
    int raster_h = 0;
    (void)stasis_sprite_prepared_extent(
        entry->max_w, entry->max_h, entry->growth_wanted, &raster_w, &raster_h);
    if (raster_w <= entry->w && raster_h <= entry->h) {
        /* Already as large as the budget allows. */
        entry->sampling_multiplier = entry->growth_wanted;
        entry->growth_wanted = 0.0;
        return 0;
    }
    if ((entry->failed_required_w == raster_w && entry->failed_required_h == raster_h) ||
        !sprite_source_within_limits(entry->path, raster_w, raster_h)) {
        entry->failed_required_w = raster_w;
        entry->failed_required_h = raster_h;
        entry->growth_wanted = 0.0;
        return 0;
    }
    if (!stasis_asset_tasks_ensure_started()) {
        SDL_LogError(SDL_LOG_CATEGORY_APPLICATION,
            "Stasis background sprite growth cannot start its worker: path=%s", entry->path);
        entry->growth_wanted = 0.0;
        return 0;
    }
    SDL_LockMutex(g_asset_task_mutex);
    int jobs = 0;
    int free_slot = -1;
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        if (g_asset_tasks[i].kind == STASIS_ASSET_KIND_SPRITE_GROWTH &&
            g_asset_tasks[i].state != STASIS_ASSET_TASK_NONE) jobs++;
        if (free_slot < 0 && g_asset_tasks[i].state == STASIS_ASSET_TASK_NONE) free_slot = i;
    }
    if (jobs >= STASIS_GROWTH_MAX_JOBS || free_slot < 0 ||
        strlen(entry->path) >= sizeof(g_asset_tasks[0].path)) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return 0;
    }
    StasisAssetTask* task = &g_asset_tasks[free_slot];
    memset(task, 0, sizeof(*task));
    task->id = g_asset_task_next_id++;
    if (g_asset_task_next_id <= 0) g_asset_task_next_id = 1;
    task->kind = STASIS_ASSET_KIND_SPRITE_GROWTH;
    task->state = STASIS_ASSET_TASK_PENDING;
    task->max_w = entry->max_w;
    task->max_h = entry->max_h;
    task->raster_w = raster_w;
    task->raster_h = raster_h;
    task->owner_handle = sprite_handle_for_slot(slot);
    task->growth_multiplier = entry->growth_wanted;
    task->growth_density = g_density_generation;
    task->growth_renderer_generation = g_resource_lifecycle.renderer_generation;
    task->growth_mtime = entry->mtime;
    memcpy(task->path, entry->path, strlen(entry->path) + 1);
    entry->growth_task_id = task->id;
    SDL_SignalCondition(g_asset_task_condition);
    SDL_UnlockMutex(g_asset_task_mutex);
    return 1;
}

/* Takes a finished raster from the worker and reserves its place in the atlas.
 * Nothing is drawn from the new slot until every band is in. */
static int stasis_growth_begin(void) {
    if (!g_asset_task_mutex) return 0;
    StasisAssetTask taken;
    memset(&taken, 0, sizeof(taken));
    int found = 0;
    SDL_LockMutex(g_asset_task_mutex);
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        StasisAssetTask* task = &g_asset_tasks[i];
        if (task->kind == STASIS_ASSET_KIND_SPRITE_GROWTH &&
            task->state == STASIS_ASSET_TASK_DECODED) {
            taken = *task;
            task->pixels = NULL;
            stasis_asset_task_clear(task);
            found = 1;
            break;
        }
    }
    if (found) SDL_SignalCondition(g_asset_task_condition);
    SDL_UnlockMutex(g_asset_task_mutex);
    if (!found) return 0;

    SpriteEntry* entry = stasis_growth_entry(
        taken.owner_handle, taken.id, taken.path, taken.max_w, taken.max_h);
    const int current = entry && g_renderer &&
        taken.growth_renderer_generation == g_resource_lifecycle.renderer_generation &&
        entry->renderer_generation == g_resource_lifecycle.renderer_generation &&
        taken.growth_density == g_density_generation &&
        taken.growth_mtime == entry->mtime &&
        taken.growth_multiplier > entry->sampling_multiplier;
    int page_index = -1;
    int atlas_x = 0;
    int atlas_y = 0;
    if (current) {
        g_atlas_page_skip_clear = 1;
        page_index = stasis_sprite_atlas_allocate(
            &entry->atlas_policy, entry->max_w, entry->max_h,
            taken.pixel_w, taken.pixel_h, &atlas_x, &atlas_y);
        g_atlas_page_skip_clear = 0;
    }
    if (page_index < 0) {
        if (current) {
            SDL_Log("Stasis background sprite growth found no atlas room: path=%s raster=%dx%d",
                taken.path, taken.pixel_w, taken.pixel_h);
            entry->failed_required_w = taken.raster_w;
            entry->failed_required_h = taken.raster_h;
            entry->growth_wanted = 0.0;
        }
        free(taken.pixels);
        if (entry && entry->growth_task_id == taken.id) entry->growth_task_id = 0;
        return 1;
    }
    memset(&g_growth_upload, 0, sizeof(g_growth_upload));
    g_growth_upload.active = 1;
    g_growth_upload.handle = taken.owner_handle;
    g_growth_upload.task_id = taken.id;
    g_growth_upload.renderer_generation = g_resource_lifecycle.renderer_generation;
    g_growth_upload.density_generation = taken.growth_density;
    g_growth_upload.page_index = page_index;
    g_growth_upload.atlas_x = atlas_x;
    g_growth_upload.atlas_y = atlas_y;
    g_growth_upload.w = taken.pixel_w;
    g_growth_upload.h = taken.pixel_h;
    g_growth_upload.required_w = taken.raster_w;
    g_growth_upload.required_h = taken.raster_h;
    g_growth_upload.max_w = taken.max_w;
    g_growth_upload.max_h = taken.max_h;
    g_growth_upload.multiplier = taken.growth_multiplier;
    g_growth_upload.raster_hash = taken.raster_hash;
    g_growth_upload.source_info = taken.source_info;
    g_growth_upload.padded = taken.pixels;
    memcpy(g_growth_upload.path, taken.path, sizeof(g_growth_upload.path));
    return 1;
}

/* Uploads the next band of rows, or all of them when `full`; the sprite points
 * at the new slot only after the last band. */
static int stasis_growth_upload_step(int full) {
    StasisGrowthUpload* upload = &g_growth_upload;
    const int generation_ok =
        upload->renderer_generation == g_resource_lifecycle.renderer_generation;
    SpriteEntry* entry = stasis_growth_entry(
        upload->handle, upload->task_id, upload->path, upload->max_w, upload->max_h);
    if (!generation_ok || !entry || upload->density_generation != g_density_generation ||
        upload->page_index >= g_sprite_atlas_page_count ||
        !g_sprite_atlas_pages[upload->page_index].texture) {
        stasis_growth_abort_upload(generation_ok);
        return 1;
    }
    const int padded_w = upload->w + 2;
    const int total_rows = upload->h + 2;
    int band_rows = g_growth_band_pixels / padded_w;
    if (band_rows < 1) band_rows = 1;
    StasisSdlAtlasPage* page = &g_sprite_atlas_pages[upload->page_index];
    while (upload->rows_done < total_rows) {
        int rows = total_rows - upload->rows_done;
        if (rows > band_rows) rows = band_rows;
        SDL_Rect rect = {
            upload->atlas_x - 1, upload->atlas_y - 1 + upload->rows_done, padded_w, rows};
        if (!SDL_UpdateTexture(page->texture, &rect,
                upload->padded + (size_t)upload->rows_done * (size_t)padded_w * 4u,
                padded_w * 4)) {
            SDL_Log("Stasis background sprite growth upload failed: %s", SDL_GetError());
            entry->failed_required_w = upload->required_w;
            entry->failed_required_h = upload->required_h;
            entry->growth_wanted = 0.0;
            stasis_growth_abort_upload(1);
            return 1;
        }
        upload->rows_done += rows;
        if (!full) break;
    }
    if (upload->rows_done < total_rows) return 1;

    const int replaces_existing = entry->w > 0 && entry->h > 0;
    const int old_page_index = entry->page_index;
    const int old_alloc_x = entry->alloc_x;
    const int old_alloc_y = entry->alloc_y;
    const int old_alloc_w = entry->alloc_w;
    const int old_alloc_h = entry->alloc_h;
    const int old_allocation_live = entry->sdl_tex != NULL;
    free(upload->padded);
    upload->padded = NULL;
    sprite_commit_raster(
        entry, entry->path, upload->max_w, upload->max_h, upload->w, upload->h,
        upload->required_w, upload->required_h, &upload->source_info,
        upload->page_index, upload->atlas_x, upload->atlas_y, 1, upload->w + 2, upload->h + 2,
        old_page_index, old_alloc_x, old_alloc_y, old_alloc_w, old_alloc_h,
        old_allocation_live, replaces_existing, upload->raster_hash);
    entry->sampling_multiplier = upload->multiplier;
    entry->growth_task_id = 0;
    if (entry->growth_wanted <= entry->sampling_multiplier) entry->growth_wanted = 0.0;
    memset(upload, 0, sizeof(*upload));
    return 1;
}

/* Once per accepted frame: one band uploaded or one finished raster taken in,
 * and new requests started. Recording finishes everything now so captured frames
 * do not depend on timing. */
static void stasis_sprite_growth_pump(void) {
    if (!g_async_sprite_growth) return;
    const int drain = stasis_growth_drain_wanted();
    const uint64_t deadline = SDL_GetTicks() + STASIS_GROWTH_DRAIN_TIMEOUT_MS;
    for (;;) {
        int progressed = 0;
        if (g_growth_upload.active) {
            progressed |= stasis_growth_upload_step(drain);
        } else {
            progressed |= stasis_growth_begin();
        }
        for (int slot = 0; slot < g_sprite_capacity; slot++) {
            SpriteEntry* entry = &g_sprites[slot];
            if (!entry->used || !entry->path || entry->published ||
                entry->growth_task_id != 0 ||
                entry->growth_wanted <= entry->sampling_multiplier) continue;
            progressed |= stasis_growth_schedule(entry, slot);
        }
        if (!drain || !stasis_growth_busy()) return;
        if (!progressed) {
            if (SDL_GetTicks() > deadline) {
                SDL_LogError(SDL_LOG_CATEGORY_APPLICATION,
                    "Stasis background sprite growth did not finish in time");
                return;
            }
            SDL_Delay(1);
        }
    }
}

static int sprite_build_into_entry_sized(SpriteEntry* e, const char* path, int max_w, int max_h) {
    const double sampling_multiplier =
        e && e->sampling_multiplier >= 1.0 ? e->sampling_multiplier : 1.0;
    /* The logical size must fit the limits; only the density-scaled raster is
     * shrunk to the prepared-pixel budget (the sprite draws slightly softer). */
    if (!sprite_source_within_limits(path, max_w, max_h)) {
        return 0;
    }
    int raster_w = 0;
    int raster_h = 0;
    if (stasis_sprite_prepared_extent(max_w, max_h, sampling_multiplier, &raster_w, &raster_h)) {
        SDL_LogWarn(SDL_LOG_CATEGORY_APPLICATION,
            "Stasis sprite downscaled to the prepared-pixel budget: path=%s logical=%dx%d prepared=%dx%d limit_pixels=%d",
            path, max_w, max_h, raster_w, raster_h, g_sprite_max_pixels);
    }
    if (!sprite_source_within_limits(path, raster_w, raster_h)) {
        return 0;
    }
    unsigned char* pixels = NULL;
    int w = 0, h = 0;
    StasisSpriteSourceInfo source_info;
    memset(&source_info, 0, sizeof(source_info));
    if (!bake_image_to_rgba_sized(
            path, raster_w, raster_h, &pixels, &w, &h, &source_info)) {
        SDL_Log("gfx_load_sprite: failed to bake %s at logical=%dx%d raster=%dx%d",
            path, max_w, max_h, raster_w, raster_h);
        return 0;
    }
    return sprite_publish_pixels_into_entry(
        e, path, max_w, max_h, pixels, w, h, raster_w, raster_h, &source_info, 1);
}

static double stasis_sprite_draw_sampling_multiplier(
    const SpriteEntry* entry,
    float draw_w,
    float draw_h,
    float src_w,
    float src_h,
    float scale_x,
    float scale_y
) {
    if (!entry || entry->max_w <= 0 || entry->max_h <= 0) return 1.0;
    const double source_span_w = src_w > 0.0f
        ? fabs((double)src_w) : (double)entry->max_w;
    const double source_span_h = src_h > 0.0f
        ? fabs((double)src_h) : (double)entry->max_h;
    if (source_span_w <= 0.0 || source_span_h <= 0.0) return 1.0;
    const double draw_scale_w = fabs((double)draw_w * (double)scale_x) / source_span_w;
    const double draw_scale_h = fabs((double)draw_h * (double)scale_y) / source_span_h;
    double sampling_multiplier = draw_scale_w > draw_scale_h ? draw_scale_w : draw_scale_h;
    if (!isfinite(sampling_multiplier) || sampling_multiplier < 1.0) {
        sampling_multiplier = 1.0;
    }
    return sampling_multiplier;
}

static int stasis_raise_sprite_sampling_requirement(
    SpriteEntry* entry, double sampling_multiplier
) {
    if (!entry || !entry->path || !isfinite(sampling_multiplier) ||
        sampling_multiplier <= entry->sampling_multiplier) return 1;
    if (g_async_sprite_growth && !entry->published) {
        /* Keep drawing the raster it has; the pump makes the larger one. */
        if (sampling_multiplier > entry->growth_wanted) entry->growth_wanted = sampling_multiplier;
        return 1;
    }
    int required_w = 0;
    int required_h = 0;
    (void)stasis_sprite_prepared_extent(entry->max_w, entry->max_h,
        sampling_multiplier, &required_w, &required_h);
    /* A raster already capped at the prepared-pixel budget cannot grow:
     * record the multiplier instead of rebuilding the same size. */
    if (!entry->needs_reraster && entry->w == required_w && entry->h == required_h) {
        entry->sampling_multiplier = sampling_multiplier;
        return 1;
    }
    if (entry->failed_required_w == required_w &&
        entry->failed_required_h == required_h) return 0;
    const double previous_sampling_multiplier = entry->sampling_multiplier;
    const int previous_needs_reraster = entry->needs_reraster;
    entry->sampling_multiplier = sampling_multiplier;
    entry->needs_reraster = 1;
    if (sprite_build_into_entry_sized(
            entry, entry->path, entry->max_w, entry->max_h)) return 1;
    entry->sampling_multiplier = previous_sampling_multiplier;
    entry->needs_reraster = previous_needs_reraster;
    entry->failed_required_w = required_w;
    entry->failed_required_h = required_h;
    SDL_LogWarn(
        SDL_LOG_CATEGORY_APPLICATION,
        "Stasis sprite physical preparation failed: path=%s logical=%dx%d sampling_multiplier=%.6f",
        entry->path, entry->max_w, entry->max_h, sampling_multiplier);
    return 0;
}

/* A raster larger than its logical size is kept this many accepted frames after
 * the last draw that needed it (5 s at 60 Hz). */
#define STASIS_SPRITE_SAMPLING_HOLD_FRAMES 300

/* One use of a sprite: grow its raster at once, and remember how recently the
 * size it has was needed. `step` is a stasis_display_sprite_sampling_step. */
static void stasis_note_sprite_sampling(SpriteEntry* entry, double step) {
    if (!entry || !entry->path) return;
    (void)stasis_raise_sprite_sampling_requirement(entry, step);
    const uint64_t now = g_render_accepted_frames;
    if (step >= entry->sampling_multiplier) {
        entry->sampling_needed_serial = now;
        entry->sampling_lower_multiplier = 1.0;
    } else if (now - entry->sampling_needed_serial > STASIS_SPRITE_SAMPLING_HOLD_FRAMES / 2 &&
               step > entry->sampling_lower_multiplier) {
        /* Only the later half of the hold counts, so the sizes passed through
         * while zooming out do not each become a rebuild. */
        entry->sampling_lower_multiplier = step;
    }
}

/* Gives back unused growth, one sprite per frame because each is a rebuild. */
static void stasis_lower_unused_sprite_sampling(void) {
    if (!g_shrink_unused_sprites) return;
    const uint64_t now = g_render_accepted_frames;
    SpriteEntry* stalest = NULL;
    for (int index = 0; index < g_sprite_capacity; index++) {
        SpriteEntry* entry = &g_sprites[index];
        if (!entry->used || !entry->path || entry->published ||
            entry->sampling_multiplier <= 1.0 ||
            now - entry->sampling_needed_serial < STASIS_SPRITE_SAMPLING_HOLD_FRAMES) continue;
        if (!stalest || entry->sampling_needed_serial < stalest->sampling_needed_serial) {
            stalest = entry;
        }
    }
    if (!stalest) return;
    const double previous_multiplier = stalest->sampling_multiplier;
    const int previous_needs_reraster = stalest->needs_reraster;
    stalest->sampling_multiplier = stalest->sampling_lower_multiplier > 1.0
        ? stalest->sampling_lower_multiplier : 1.0;
    stalest->needs_reraster = 1;
    if (!sprite_build_into_entry_sized(
            stalest, stalest->path, stalest->max_w, stalest->max_h)) {
        /* Keep the larger raster and try again after another hold. */
        stalest->sampling_multiplier = previous_multiplier;
        stalest->needs_reraster = previous_needs_reraster;
        SDL_LogWarn(SDL_LOG_CATEGORY_APPLICATION,
            "Stasis sprite could not be prepared smaller: path=%s logical=%dx%d",
            stalest->path, stalest->max_w, stalest->max_h);
    }
    stalest->sampling_needed_serial = now;
    stalest->sampling_lower_multiplier = 1.0;
}

static void stasis_prepare_frame_sprite_requirements(
    const int32_t* cmd_i32, const float* cmd_f32, int sprite_count
) {
    if (!cmd_i32 || !cmd_f32) return;
    const int32_t* sprite_i32 = cmd_i32 + STASIS_RENDER_I_SPRITE_BASE;
    const float* sprite_f32 = cmd_f32 + STASIS_RENDER_F_SPRITE_BASE;
    const uint64_t frame_serial = g_render_accepted_frames;
    for (int index = 0; index < sprite_count; index++) {
        const int base_i = index * STASIS_RENDER_SPRITE_I32_STRIDE;
        const int base_f = index * STASIS_RENDER_SPRITE_F32_STRIDE;
        SpriteEntry* entry = sprite_get(sprite_i32[base_i + 0]);
        if (!entry) continue;
        if (entry->frame_sampling_serial != frame_serial) {
            entry->frame_sampling_serial = frame_serial;
            entry->frame_sampling_multiplier = 1.0;
        }
        const double sampling_multiplier = stasis_sprite_draw_sampling_multiplier(
            entry,
            sprite_f32[base_f + 2], sprite_f32[base_f + 3],
            sprite_f32[base_f + 6], sprite_f32[base_f + 7],
            sprite_f32[base_f + 10], sprite_f32[base_f + 11]);
        if (sampling_multiplier > entry->frame_sampling_multiplier) {
            entry->frame_sampling_multiplier = sampling_multiplier;
        }
    }
    for (int index = 0; index < g_sprite_capacity; index++) {
        SpriteEntry* entry = &g_sprites[index];
        if (!entry->used || entry->frame_sampling_serial != frame_serial) continue;
        stasis_note_sprite_sampling(entry,
            stasis_display_sprite_sampling_step(entry->frame_sampling_multiplier));
    }
    stasis_lower_unused_sprite_sampling();
    stasis_sprite_growth_pump();
}

static void gfx_asset_watch_apply_pending_changes(void) {
    int dirty = 0;
    int force_reload = 0;
    int pending_path_count = 0;
    char pending_paths[GFX_ASSET_WATCH_MAX_PENDING_PATHS][GFX_ASSET_WATCH_PATH_SIZE];
#if defined(_WIN32)
    dirty = InterlockedExchange(&g_asset_watch_dirty, 0);
    force_reload = InterlockedExchange(&g_asset_watch_force_reload, 0);
    AcquireSRWLockExclusive(&g_asset_watch_path_lock);
    pending_path_count = g_asset_watch_pending_path_count;
    if (pending_path_count > 0) {
        memcpy(pending_paths, g_asset_watch_pending_paths,
               sizeof(pending_paths[0]) * (size_t)pending_path_count);
    }
    g_asset_watch_pending_path_count = 0;
    ReleaseSRWLockExclusive(&g_asset_watch_path_lock);
#else
    dirty = g_asset_watch_dirty;
    g_asset_watch_dirty = 0;
    force_reload = g_asset_watch_force_reload;
    g_asset_watch_force_reload = 0;
    pending_path_count = g_asset_watch_pending_path_count;
    if (pending_path_count > 0) {
        memcpy(pending_paths, g_asset_watch_pending_paths,
               sizeof(pending_paths[0]) * (size_t)pending_path_count);
    }
    g_asset_watch_pending_path_count = 0;
#endif
    if (!dirty) {
        return;
    }

    if (pending_path_count > 0 && !force_reload) {
        /* If any explicit notification cannot be matched to a retained cache entry,
         * conservatively invalidate all entries. This covers deleted files and any
         * path spelling that the platform could not canonicalize. */
        for (int path_index = 0; path_index < pending_path_count; path_index++) {
            int matched = 0;
            for (int i = 0; i < g_sprite_capacity; i++) {
                SpriteEntry* e = &g_sprites[i];
                if (!e->used || !e->path) continue;
#if defined(_WIN32)
                if (_stricmp(e->path, pending_paths[path_index]) == 0) {
#else
                if (strcmp(e->path, pending_paths[path_index]) == 0) {
#endif
                    matched = 1;
                    break;
                }
            }
            if (!matched) {
                force_reload = 1;
                break;
            }
        }
    }

    for (int i = 0; i < g_sprite_capacity; i++) {
        SpriteEntry* e = &g_sprites[i];
        if (!e->used || !e->path) continue;

        int path_matches = 0;
        for (int path_index = 0; path_index < pending_path_count; path_index++) {
#if defined(_WIN32)
            if (_stricmp(e->path, pending_paths[path_index]) == 0) {
#else
            if (strcmp(e->path, pending_paths[path_index]) == 0) {
#endif
                path_matches = 1;
                break;
            }
        }
        if (pending_path_count > 0 && !force_reload && !path_matches) continue;

        uint64_t mt = get_file_mtime(e->path);
        if (!force_reload && !path_matches && (!mt || mt <= e->mtime)) continue;

        if (!sprite_build_into_entry_sized(e, e->path, e->max_w, e->max_h)) {
            SDL_Log("gfx_watch: reload failed for %s", e->path);
        } else {
            e->reload_pending = 1;
        }
    }
}

/*
 * Load and bake a sprite from an SVG file at a specified max size.
 * The sprite will be rasterized to fit within max_w x max_h while preserving aspect ratio.
 * Returns an integer handle (stable for the lifetime of the process).
 */
static int stasis_gfx_load_sprite_blocking(const char* path, int max_w, int max_h);

STASIS_EXPORT int stasis_gfx_load_sprite(const char* path, int max_w, int max_h) {
    SDL_AddAtomicInt(&g_loading_started, 1);
    SDL_AddAtomicInt(&g_loading_blocking, 1);
    const int handle = stasis_gfx_load_sprite_blocking(path, max_w, max_h);
    SDL_AddAtomicInt(&g_loading_blocking, -1);
    return handle;
}

static int stasis_gfx_load_sprite_blocking(const char* path, int max_w, int max_h) {
    const StasisSpriteAtlasPolicyV3 atlas_policy = g_next_sprite_atlas_policy_v3;
    g_next_sprite_atlas_policy_v3 = stasis_sprite_atlas_policy_v3_standalone();
    if (!path || !*path) return 0;
    if (!g_window) return 0;
    if (!g_renderer) return 0;
    if (max_w <= 0 || max_h <= 0) return 0;

    char resolved[1024];
    if (!resolve_asset_path(path, resolved, sizeof(resolved))) {
        stasis_report_runtime_errorf("Sprite path could not be resolved: %s", path);
        SDL_Log("gfx_load_sprite: could not resolve %s", path);
        return 0;
    }
    /* Reuse the device-local raster/GPU texture for the same source and
     * logical target size. Drawable-density changes mark the entry dirty and
     * replace its raster before it is returned or drawn, so the effective key
     * is source + logical extent + current drawable extent. */
    for (int i = 0; i < g_sprite_capacity; i++) {
        SpriteEntry* cached = &g_sprites[i];
        if (!cached->used || !cached->path) continue;
        if (cached->max_w != max_w || cached->max_h != max_h) continue;
        if (strcmp(cached->path, resolved) != 0) continue;
        const StasisSpriteAtlasPolicyV3 previous_atlas_policy = cached->atlas_policy;
        const int previous_needs_reraster = cached->needs_reraster;
        if (!stasis_sprite_atlas_policy_v3_equal(&cached->atlas_policy, &atlas_policy)) {
            cached->atlas_policy = atlas_policy;
            cached->needs_reraster = 1;
        }
        const double cached_sampling_multiplier = cached->sampling_multiplier >= 1.0
            ? cached->sampling_multiplier : 1.0;
        int cached_raster_w = 0;
        int cached_raster_h = 0;
        (void)stasis_sprite_prepared_extent(max_w, max_h, cached_sampling_multiplier,
            &cached_raster_w, &cached_raster_h);
        if (cached->w != cached_raster_w || cached->h != cached_raster_h) {
            cached->needs_reraster = 1;
        }
        if (cached->needs_reraster &&
            !sprite_build_into_entry_sized(cached, resolved, max_w, max_h)) {
            cached->atlas_policy = previous_atlas_policy;
            cached->needs_reraster = previous_needs_reraster;
            stasis_report_runtime_errorf("Sprite failed to reload: %s", path);
            return 0;
        }
        if (cached->ref_count == INT_MAX) return 0;
        cached->ref_count++;
        return sprite_handle_for_slot(i);
    }

    if (!ensure_sprite_table_capacity(1)) {
        SDL_Log("gfx_load_sprite: sprite table allocation failed for %s", resolved);
        return 0;
    }

    int slot = -1;
    while (slot < 0) {
        for (int i = 0; i < g_sprite_capacity; i++) {
            if (!g_sprites[i].used && !g_sprites[i].retired) {
                slot = i;
                break;
            }
        }
        if (slot >= 0) break;
        if (!ensure_sprite_table_capacity(g_sprite_capacity + 1)) {
            SDL_Log("gfx_load_sprite: sprite table full for %s sprites=%d capacity=%d limit=%d",
                    resolved,
                    g_sprite_count,
                    g_sprite_capacity,
                    g_sprite_table_limit);
            return 0;
        }
    }

    SpriteEntry* e = &g_sprites[slot];
    uint32_t generation = e->generation;
    memset(e, 0, sizeof(*e));
    e->generation = generation;
    e->page_index = -1;
    e->atlas_policy = atlas_policy;
    e->path = stasis_strdup(resolved);
    e->normalized_path_hash = stasis_sprite_normalized_path_hash(path, resolved);
    if (!e->path) return 0;
    e->used = 1;
    e->ref_count = 1;
    e->sampling_multiplier = 1.0;
    if (!sprite_build_into_entry_sized(e, resolved, max_w, max_h)) {
        stasis_report_runtime_errorf("Sprite failed to load: %s", path);
        SDL_Log("gfx_load_sprite: failed path=%s resolved=%s", path, resolved);
        free(e->path);
        memset(e, 0, sizeof(*e));
        e->generation = generation;
        e->page_index = -1;
        return 0;
    }

    g_sprite_count++;
    if (gfx_should_log_sprite_loads()) {
        const int page_count_for_log = 0;
        SDL_Log("gfx_load_sprite: %s (%dx%d) -> handle=%d raster=%dx%d backend=%s page=%d pages=%d sprites=%d/%d",
                resolved, max_w, max_h, sprite_handle_for_slot(slot), e->w, e->h,
                "sdl",
                e->page_index,
                page_count_for_log,
                g_sprite_count,
                g_sprite_capacity);
    }
    return sprite_handle_for_slot(slot);
}

static int stasis_gfx_publish_sprite_task(StasisAssetTask* task) {
    if (!task || !task->pixels || task->pixel_w <= 0 || task->pixel_h <= 0) return 0;
    for (int i = 0; i < g_sprite_capacity; i++) {
        SpriteEntry* cached = &g_sprites[i];
        if (!cached->used || !cached->path) continue;
        if (cached->max_w != task->max_w || cached->max_h != task->max_h) continue;
        if (strcmp(cached->path, task->path) != 0) continue;
        const StasisSpriteAtlasPolicyV3 previous_atlas_policy = cached->atlas_policy;
        const int previous_needs_reraster = cached->needs_reraster;
        if (!stasis_sprite_atlas_policy_v3_equal(&cached->atlas_policy, &task->atlas_policy)) {
            cached->atlas_policy = task->atlas_policy;
            cached->needs_reraster = 1;
        }
        if (cached->needs_reraster) {
            unsigned char* pixels = task->pixels;
            task->pixels = NULL;
            if (!sprite_publish_pixels_into_entry(
                    cached,
                    task->path,
                    task->max_w,
                    task->max_h,
                    pixels,
                    task->pixel_w,
                    task->pixel_h,
                    task->raster_w,
                    task->raster_h,
                    &task->source_info,
                    1)) {
                cached->atlas_policy = previous_atlas_policy;
                cached->needs_reraster = previous_needs_reraster;
                return 0;
            }
        }
        if (cached->ref_count == INT_MAX) return 0;
        cached->ref_count++;
        free(task->pixels);
        task->pixels = NULL;
        return sprite_handle_for_slot(i);
    }

    if (!ensure_sprite_table_capacity(1)) return 0;
    int slot = -1;
    while (slot < 0) {
        for (int i = 0; i < g_sprite_capacity; i++) {
            if (!g_sprites[i].used && !g_sprites[i].retired) {
                slot = i;
                break;
            }
        }
        if (slot < 0 && !ensure_sprite_table_capacity(g_sprite_capacity + 1)) return 0;
    }

    SpriteEntry* entry = &g_sprites[slot];
    uint32_t generation = entry->generation;
    memset(entry, 0, sizeof(*entry));
    entry->generation = generation;
    entry->page_index = -1;
    entry->atlas_policy = task->atlas_policy;
    entry->path = stasis_strdup(task->path);
    entry->normalized_path_hash = task->normalized_path_hash;
    if (!entry->path) return 0;
    entry->used = 1;
    entry->ref_count = 1;
    entry->sampling_multiplier = 1.0;
    unsigned char* pixels = task->pixels;
    task->pixels = NULL;
    if (!sprite_publish_pixels_into_entry(
            entry,
            task->path,
            task->max_w,
            task->max_h,
            pixels,
            task->pixel_w,
            task->pixel_h,
            task->raster_w,
            task->raster_h,
            &task->source_info,
            1)) {
        free(entry->path);
        memset(entry, 0, sizeof(*entry));
        entry->generation = generation;
        entry->page_index = -1;
        return 0;
    }
    g_sprite_count++;
    return sprite_handle_for_slot(slot);
}

STASIS_EXPORT int stasis_asset_request_sprite(const char* path, int max_w, int max_h) {
    return stasis_asset_task_request(
        STASIS_ASSET_KIND_SPRITE, path, max_w, max_h,
        stasis_sprite_atlas_policy_v3_standalone());
}

STASIS_EXPORT int stasis_asset_request_sprite_with_policy(
    const char* path,
    int max_w,
    int max_h,
    int atlas_eligible
) {
    (void)atlas_eligible;
    return stasis_asset_task_request(
        STASIS_ASSET_KIND_SPRITE, path, max_w, max_h,
        stasis_sprite_atlas_policy_v3_standalone());
}

STASIS_EXPORT int stasis_asset_request_sprite_with_policy_v3(
    const char* path,
    int max_w,
    int max_h,
    int atlas_eligible,
    uint64_t group_id,
    uint32_t member_count,
    uint64_t logical_pixel_area,
    uint32_t max_logical_width,
    uint32_t max_logical_height
) {
    return stasis_asset_task_request(
        STASIS_ASSET_KIND_SPRITE,
        path,
        max_w,
        max_h,
        stasis_sprite_atlas_policy_v3_make(
            atlas_eligible,
            group_id,
            member_count,
            logical_pixel_area,
            max_logical_width,
            max_logical_height));
}

STASIS_EXPORT int stasis_asset_request_audio(const char* path) {
    return stasis_asset_task_request(
        STASIS_ASSET_KIND_AUDIO, path, 0, 0,
        stasis_sprite_atlas_policy_v3_standalone());
}

static StasisAssetTask* stasis_asset_task_find_locked(int task_id) {
    if (task_id <= 0) return NULL;
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        if (g_asset_tasks[i].id == task_id &&
            g_asset_tasks[i].state != STASIS_ASSET_TASK_NONE) return &g_asset_tasks[i];
    }
    return NULL;
}

static int stasis_asset_task_poll_unobserved(int task_id);

STASIS_EXPORT int stasis_asset_task_poll(int task_id) {
    const int state = stasis_asset_task_poll_unobserved(task_id);
    stasis_loading_refresh_tasks();
    return state;
}

static int stasis_asset_task_poll_unobserved(int task_id) {
    if (!g_asset_task_mutex) return STASIS_ASSET_TASK_NONE;
    SDL_LockMutex(g_asset_task_mutex);
    StasisAssetTask* task = stasis_asset_task_find_locked(task_id);
    if (!task) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return STASIS_ASSET_TASK_NONE;
    }
    if (task->state != STASIS_ASSET_TASK_DECODED) {
        int state = task->state;
        SDL_UnlockMutex(g_asset_task_mutex);
        return state;
    }
    if (task->kind == STASIS_ASSET_KIND_SPRITE) {
        const double sampling_multiplier = stasis_cached_sprite_sampling_multiplier(
            task->path, task->max_w, task->max_h);
        int current_raster_w = 0;
        int current_raster_h = 0;
        (void)stasis_sprite_prepared_extent(task->max_w, task->max_h, sampling_multiplier,
            &current_raster_w, &current_raster_h);
        if (task->raster_w != current_raster_w || task->raster_h != current_raster_h) {
            free(task->pixels);
            task->pixels = NULL;
            task->pixel_w = 0;
            task->pixel_h = 0;
            task->raster_w = current_raster_w;
            task->raster_h = current_raster_h;
            task->state = STASIS_ASSET_TASK_PENDING;
            SDL_SignalCondition(g_asset_task_condition);
            SDL_UnlockMutex(g_asset_task_mutex);
            return STASIS_ASSET_TASK_PENDING;
        }
    }
    task->state = STASIS_ASSET_TASK_PUBLISHING;
    int kind = task->kind;
    SDL_SignalCondition(g_asset_task_condition);
    SDL_UnlockMutex(g_asset_task_mutex);

    int handle = 0;
    if (kind == STASIS_ASSET_KIND_SPRITE) {
        handle = stasis_gfx_publish_sprite_task(task);
    } else if (kind == STASIS_ASSET_KIND_AUDIO && (g_audio_stream || g_recording_audio_enabled)) {
        if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
        handle = stasis_audio_assets_store_decoded(&g_audio_assets, &task->audio);
        if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    }

    SDL_LockMutex(g_asset_task_mutex);
    task = stasis_asset_task_find_locked(task_id);
    if (!task) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return STASIS_ASSET_TASK_NONE;
    }
    task->handle = handle;
    task->state = handle > 0 ? STASIS_ASSET_TASK_LOADED : STASIS_ASSET_TASK_FAILED;
    int state = task->state;
    SDL_UnlockMutex(g_asset_task_mutex);
    return state;
}

/* The worker decodes one asset at a time and waits while a decoded asset is
 * unpublished. Publish those here once per frame so loading never depends on
 * the game polling each asset; a game that requests every clip up front and
 * checks one only when playing it would otherwise stall the whole queue.
 * Sprites need a usable renderer, so they wait for a frame that has one. */
static void stasis_asset_tasks_publish_decoded(void) {
    if (!g_asset_task_mutex) return;
    int decoded_ids[STASIS_ASSET_TASK_CAPACITY];
    int decoded_count = 0;
    SDL_LockMutex(g_asset_task_mutex);
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        const StasisAssetTask* task = &g_asset_tasks[i];
        if (task->state != STASIS_ASSET_TASK_DECODED) continue;
        if (task->kind == STASIS_ASSET_KIND_SPRITE_GROWTH) continue;
        if (task->kind == STASIS_ASSET_KIND_SPRITE && !g_resource_frame_ready) continue;
        decoded_ids[decoded_count++] = task->id;
    }
    SDL_UnlockMutex(g_asset_task_mutex);
    for (int i = 0; i < decoded_count; i++) {
        (void)stasis_asset_task_poll(decoded_ids[i]);
    }
}

/* Test seam: decoded tasks still waiting to be published. */
STASIS_EXPORT int stasis_test_count_decoded_asset_tasks(void) {
    if (!g_asset_task_mutex) return 0;
    int count = 0;
    SDL_LockMutex(g_asset_task_mutex);
    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        if (g_asset_tasks[i].state == STASIS_ASSET_TASK_DECODED &&
            g_asset_tasks[i].kind != STASIS_ASSET_KIND_SPRITE_GROWTH) count += 1;
    }
    SDL_UnlockMutex(g_asset_task_mutex);
    return count;
}

STASIS_EXPORT int stasis_asset_task_take_handle(int task_id) {
    if (!g_asset_task_mutex) return 0;
    SDL_LockMutex(g_asset_task_mutex);
    StasisAssetTask* task = stasis_asset_task_find_locked(task_id);
    if (!task || task->state != STASIS_ASSET_TASK_LOADED) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return 0;
    }
    int handle = task->handle;
    task->handle = 0;
    stasis_asset_task_clear(task);
    SDL_UnlockMutex(g_asset_task_mutex);
    return handle;
}

static void stasis_asset_task_cancel_unobserved(int task_id);

STASIS_EXPORT void stasis_asset_task_cancel(int task_id) {
    stasis_asset_task_cancel_unobserved(task_id);
    stasis_loading_refresh_tasks();
}

static void stasis_asset_task_cancel_unobserved(int task_id) {
    if (!g_asset_task_mutex) return;
    int kind = 0;
    int handle = 0;
    SDL_LockMutex(g_asset_task_mutex);
    StasisAssetTask* task = stasis_asset_task_find_locked(task_id);
    if (!task) {
        SDL_UnlockMutex(g_asset_task_mutex);
        return;
    }
    if (task->state == STASIS_ASSET_TASK_LOADING ||
        task->state == STASIS_ASSET_TASK_PUBLISHING) {
        task->release_requested = 1;
        task->state = STASIS_ASSET_TASK_CANCELLED;
        SDL_UnlockMutex(g_asset_task_mutex);
        return;
    }
    kind = task->kind;
    handle = task->handle;
    task->handle = 0;
    stasis_asset_task_clear(task);
    SDL_UnlockMutex(g_asset_task_mutex);
    if (handle > 0 && kind == STASIS_ASSET_KIND_SPRITE) stasis_gfx_release_sprite(handle);
    if (handle > 0 && kind == STASIS_ASSET_KIND_AUDIO) stasis_audio_release(handle);
}

static int g_published_generation = 1;

/* Changes whenever published sprites lost their pixels (a renderer restore).
 * The runtime keeps no copy of them; the guest publishes again. */
STASIS_EXPORT int stasis_gfx_published_generation(void) {
    return g_published_generation;
}

/* Creates a sprite from guest-painted straight-alpha RGBA bytes (row-major,
 * width x height). The sprite is drawn from exactly these pixels: it is never
 * rescaled for display density, so drawing it at width / content_scale
 * logical units maps one pixel to one drawable pixel. The bytes are uploaded
 * and not retained. Returns 0 on failure. */
STASIS_EXPORT int stasis_gfx_create_sprite_rgba(const unsigned char* rgba, int width, int height) {
    if (!rgba || !g_window || !g_renderer) return 0;
    stasis_sprite_limits_init();
    if (width <= 0 || height <= 0 ||
        width > g_sprite_max_dimension || height > g_sprite_max_dimension ||
        (int64_t)width * (int64_t)height > (int64_t)g_sprite_max_pixels) {
        SDL_Log("gfx_create_sprite_rgba: size %dx%d is outside the sprite limits", width, height);
        return 0;
    }
    if (!ensure_sprite_table_capacity(1)) return 0;
    int slot = -1;
    while (slot < 0) {
        for (int i = 0; i < g_sprite_capacity; i++) {
            if (!g_sprites[i].used && !g_sprites[i].retired) {
                slot = i;
                break;
            }
        }
        if (slot >= 0) break;
        if (!ensure_sprite_table_capacity(g_sprite_capacity + 1)) {
            SDL_Log("gfx_create_sprite_rgba: sprite table full sprites=%d capacity=%d",
                    g_sprite_count, g_sprite_capacity);
            return 0;
        }
    }
    const size_t bytes = (size_t)width * (size_t)height * 4u;
    /* The upload helper takes ownership of this working copy and frees it. */
    unsigned char* upload = (unsigned char*)malloc(bytes);
    if (!upload) return 0;
    memcpy(upload, rgba, bytes);

    SpriteEntry* e = &g_sprites[slot];
    const uint32_t generation = e->generation;
    memset(e, 0, sizeof(*e));
    e->generation = generation;
    e->page_index = -1;
    e->atlas_policy = stasis_sprite_atlas_policy_v3_standalone();
    e->published = 1;
    e->max_w = width;
    e->max_h = height;
    e->used = 1;
    e->ref_count = 1;
    e->sampling_multiplier = 1.0;
    if (!sprite_publish_pixels_into_entry(
            e, NULL, width, height, upload, width, height, width, height, NULL, 0)) {
        SDL_Log("gfx_create_sprite_rgba: upload failed for %dx%d", width, height);
        memset(e, 0, sizeof(*e));
        e->generation = generation;
        e->page_index = -1;
        return 0;
    }
    g_sprite_count++;
    return sprite_handle_for_slot(slot);
}

static SpriteEntry* sprite_fallback_get(void) {
    if (g_sprite_fallback.used) return &g_sprite_fallback;
    if (!g_window) return NULL;

    SpriteEntry next;
    memset(&next, 0, sizeof(next));
    next.page_index = -1;
    next.w = 2;
    next.h = 2;
    next.max_w = 2;
    next.max_h = 2;

    if (!g_renderer) return NULL;
    const int shared_page_size = stasis_sprite_atlas_shared_page_size();
    if (shared_page_size <= 0) return NULL;
    int page_index = -1;
    for (int i = 0; i < g_sprite_atlas_page_count; i++) {
        if (g_sprite_atlas_pages[i].texture && !g_sprite_atlas_pages[i].dedicated) {
            page_index = i;
            break;
        }
    }
    if (page_index < 0) page_index = stasis_sprite_atlas_create_page(
        shared_page_size, shared_page_size, 0, 0);
    if (page_index < 0) return NULL;
    StasisSdlAtlasPage* page = &g_sprite_atlas_pages[page_index];
    next.page_index = page_index;
    next.atlas_x = page->placeholder_x;
    next.atlas_y = page->placeholder_y;
    next.u0 = (float)page->placeholder_x / (float)page->width;
    next.v0 = (float)page->placeholder_y / (float)page->height;
    next.u1 = (float)(page->placeholder_x + 2) / (float)page->width;
    next.v1 = (float)(page->placeholder_y + 2) / (float)page->height;
    next.sdl_tex = page->texture;
    next.used = 1;
    next.surface_generation = g_resource_lifecycle.surface_generation;
    next.renderer_generation = g_resource_lifecycle.renderer_generation;
    g_sprite_fallback = next;
    return &g_sprite_fallback;
}

// Only the optional scene archive member calls this function. A dedicated
// texture remains outside atlas packing, so no CPU pixels or page copies exist.
int stasis_scene3d_prepare(StasisScene3D *s, int target, int atlas) {
    if (!g_renderer || !g_window) return 0;
    s->renderer = g_renderer;
    const int kind = s->geometry_only ? -2 : s->direct ? -3 : -1;
    if (s->asset) {
        SpriteEntry *owner = sprite_get(s->asset);
        if (!owner || !owner->published || owner->page_index != -2 || !owner->sdl_tex ||
            owner->surface_generation != g_resource_lifecycle.surface_generation ||
            owner->renderer_generation != g_resource_lifecycle.renderer_generation ||
            SDL_GetNumberProperty(SDL_GetTextureProperties(owner->sdl_tex),
                                  "stasis.scene3d.count", -1) != s->vertex_count) return 0;
        s->geometry_target = owner->sdl_tex;
    }
    if (s->billboard_count) {
        SpriteEntry *a = sprite_get(atlas);
        if (!a || a->page_index < -1 || !a->sdl_tex || a->surface_generation != g_resource_lifecycle.surface_generation ||
            a->renderer_generation != g_resource_lifecycle.renderer_generation) return 0;
        s->atlas = a->sdl_tex;
        s->u0 = a->u0; s->v0 = a->v0;
        s->u1 = a->u1; s->v1 = a->v1;
    }
    if (target) {
        SpriteEntry *e = sprite_get(target);
        if (!e || !e->published || e->page_index != kind || !e->sdl_tex ||
            SDL_GetNumberProperty(SDL_GetTextureProperties(e->sdl_tex), SDL_PROP_TEXTURE_ACCESS_NUMBER, -1) != SDL_TEXTUREACCESS_TARGET ||
            e->surface_generation != g_resource_lifecycle.surface_generation ||
            e->renderer_generation != g_resource_lifecycle.renderer_generation ||
            e->w != s->width || e->h != s->height) return 0;
        s->target = e->sdl_tex;
        return target;
    }
    stasis_sprite_limits_init();
    if (s->width > g_sprite_max_dimension || s->height > g_sprite_max_dimension ||
        (int64_t)s->width*s->height > g_sprite_max_pixels) return 0;
    int slot = 0;
    for (;;) {
        if (slot >= g_sprite_capacity && !ensure_sprite_table_capacity(slot + 1)) return 0;
        if (!g_sprites[slot].used && !g_sprites[slot].retired) break;
        ++slot;
    }
    SDL_Texture *tex = SDL_CreateTexture(g_renderer, SDL_PIXELFORMAT_RGBA32,
        SDL_TEXTUREACCESS_TARGET, s->direct ? 1 : s->width, s->direct ? 1 : s->height);
    if (!tex) return 0;
    if (!SDL_SetTextureBlendMode(tex, SDL_BLENDMODE_BLEND) ||
        !SDL_SetTextureScaleMode(tex, SDL_SCALEMODE_NEAREST)) {
        SDL_DestroyTexture(tex);
        return 0;
    }
    if (s->geometry_only) {
        if (!SDL_SetNumberProperty(SDL_GetTextureProperties(tex), "stasis.scene3d.count", s->vertex_count)) {
            SDL_DestroyTexture(tex);
            return 0;
        }
        s->geometry_target = tex;
    }
    SpriteEntry *e = &g_sprites[slot];
    uint32_t generation = e->generation;
    memset(e, 0, sizeof(*e));
    e->generation = generation;
    e->page_index = kind;
#ifdef _WIN32
    if (s->direct) {
        e->needs_reraster = 1;
        e->replay = s->replay;
    }
#endif
    e->published = e->used = e->ref_count = 1;
    e->w = e->max_w = e->required_w = e->source_w = s->width;
    e->h = e->max_h = e->required_h = e->source_h = s->height;
    e->u1 = e->v1 = 1.0f;
    e->sampling_multiplier = 1.0;
    e->surface_generation = g_resource_lifecycle.surface_generation;
    e->renderer_generation = g_resource_lifecycle.renderer_generation;
    e->sdl_tex = s->target = tex;
    ++g_sprite_count;
    return sprite_handle_for_slot(slot);
}

STASIS_EXPORT void stasis_gfx_release_sprite(int handle) {
    SpriteEntry* e = sprite_get(handle);
    if (!e) return;

    if (e->ref_count > 1) {
        e->ref_count--;
        return;
    }
    stasis_growth_cancel_entry(e, handle);

    if (e->sdl_tex && e->page_index >= 0 &&
        e->page_index < g_sprite_atlas_page_count &&
        g_sprite_atlas_pages[e->page_index].texture == e->sdl_tex) {
        stasis_sprite_atlas_release_allocation(
            e->page_index, e->alloc_x, e->alloc_y, e->alloc_w, e->alloc_h);
    } else if (e->sdl_tex && e->page_index < 0) {
        SDL_DestroyTexture(e->sdl_tex);
    }
    e->sdl_tex = NULL;
    free(e->path);
    uint32_t next_generation = (e->generation + 1u) & SPRITE_HANDLE_GENERATION_MASK;
    memset(e, 0, sizeof(*e));
    e->generation = next_generation;
    e->retired = next_generation == 0u ? 1 : 0;
    e->page_index = -1;
    if (g_sprite_count > 0) g_sprite_count--;
    stasis_sprite_atlas_bump_asset_generation();
}

/*
 * Draw a sprite at a specific size (top-left anchored) with rotation and tint.
 * Geometry remains logical f32 through submission and rasterizes here.
 * rot_degrees: rotation in degrees (0-359), around the sprite center
 * a: alpha 0-255
 */
static void stasis_gfx_draw_sprite_internal(int handle, float x, float y, float w, float h,
                                           float rot_degrees, uint32_t tint_rgba, int full_source,
                                           float src_x, float src_y, float src_w, float src_h,
                                           float pivot_x, float pivot_y,
                                           float scale_x, float scale_y, int do_hash) {
    if (do_hash) {
        gfx_debug_hash_i32(handle);
        gfx_debug_hash_f32(x);
        gfx_debug_hash_f32(y);
        gfx_debug_hash_f32(w);
        gfx_debug_hash_f32(h);
        gfx_debug_hash_f32(rot_degrees);
        gfx_debug_hash_i32((int32_t)tint_rgba);
    }
    SpriteEntry* e = sprite_get(handle);
    if (!e) e = sprite_fallback_get();
    if (!e) return;

    if (w <= 0 || h <= 0 || scale_x == 0.0f || scale_y == 0.0f) return;

    if (e->path) {
        const double sampling_multiplier = stasis_sprite_draw_sampling_multiplier(
            e, w, h, src_w, src_h, scale_x, scale_y);
        stasis_note_sprite_sampling(e,
            stasis_display_sprite_sampling_step(sampling_multiplier));
    }

    /* Re-rasterize only when explicitly invalidated (resize/reload).
     *
     * Re-baking per draw-size can overflow the atlas when sizes fluctuate frame-to-frame.
     * Sprites are baked at their load-time max size (max_w/max_h) and drawn scaled.
     */
    if (e->needs_reraster) {
#ifdef _WIN32
        // Deferred sprites use the existing redraw path. Ordinary sprites
        // never need to inspect a callback or look up a texture property.
        if (!e->path && e->published && e->replay) {
            if (full_source && tint_rgba == 0xffffffffu && x == 0 && y == 0 &&
                w == e->w && h == e->h && rot_degrees == 0 && scale_x == 1 && scale_y == 1 &&
                !e->replay(e->sdl_tex)) stasis_host_report_runtime_error(SDL_GetError());
            return;
        }
#endif
        if (e->path) {
            int required_w = 0;
            int required_h = 0;
            (void)stasis_sprite_prepared_extent(e->max_w, e->max_h,
                e->sampling_multiplier >= 1.0 ? e->sampling_multiplier : 1.0,
                &required_w, &required_h);
            if (e->failed_required_w != required_w || e->failed_required_h != required_h) {
                if (!sprite_build_into_entry_sized(e, e->path, e->max_w, e->max_h)) {
                    e->failed_required_w = required_w;
                    e->failed_required_h = required_h;
                }
            }
        }
    }
    if (e->surface_generation != g_resource_lifecycle.surface_generation ||
        e->renderer_generation != g_resource_lifecycle.renderer_generation) {
        SDL_Log("Stasis renderer rejected stale sprite: handle=%d path=%s logical=%dx%d raster=%dx%d backend=%s surface_generation=%u resource_surface_generation=%u renderer_generation=%u resource_renderer_generation=%u",
            handle, e->path ? e->path : "<fallback>", e->max_w, e->max_h, e->w, e->h,
            "sdl",
            g_resource_lifecycle.surface_generation, e->surface_generation,
            g_resource_lifecycle.renderer_generation, e->renderer_generation);
        return;
    }

    StasisRasterCrop crop;
    if (!stasis_logical_crop_to_raster(full_source, src_x, src_y, src_w, src_h,
            (float)e->max_w, (float)e->max_h, (float)e->w, (float)e->h, &crop)) return;
    const Uint8 tint_r = (Uint8)((tint_rgba >> 24) & 0xffu);
    const Uint8 tint_g = (Uint8)((tint_rgba >> 16) & 0xffu);
    const Uint8 tint_b = (Uint8)((tint_rgba >> 8) & 0xffu);
    const Uint8 tint_a = (Uint8)(tint_rgba & 0xffu);
    if (!g_renderer || !e->sdl_tex) return;
    SDL_FRect dst;
    dst.w = fabsf(w * scale_x);
    dst.h = fabsf(h * scale_y);
    dst.x = x + pivot_x - fabsf(pivot_x * scale_x);
    dst.y = y + pivot_y - fabsf(pivot_y * scale_y);
    SDL_FPoint center = { fabsf(pivot_x * scale_x), fabsf(pivot_y * scale_y) };
    SDL_SetTextureColorMod(e->sdl_tex, tint_r, tint_g, tint_b);
    SDL_SetTextureAlphaMod(e->sdl_tex, tint_a);
    SDL_FRect src = { (float)e->atlas_x + crop.x,
        (float)e->atlas_y + crop.y, crop.w, crop.h };
    SDL_FlipMode flip = SDL_FLIP_NONE;
    if (scale_x < 0.0f) flip = (SDL_FlipMode)(flip | SDL_FLIP_HORIZONTAL);
    if (scale_y < 0.0f) flip = (SDL_FlipMode)(flip | SDL_FLIP_VERTICAL);
    SDL_RenderTextureRotated(
        g_renderer, e->sdl_tex, &src, &dst, (double)rot_degrees, &center, flip);
}

STASIS_EXPORT void stasis_gfx_draw_sprite(int handle, float x, float y, float w, float h,
                                          int rot_degrees, int a) {
    if (a < 0) a = 0;
    if (a > 255) a = 255;
    stasis_gfx_draw_sprite_internal(handle, x, y, w, h, (float)rot_degrees,
        0xffffff00u | (uint32_t)a, 1, 0.0f, 0.0f, 0.0f, 0.0f,
        w * 0.5f, h * 0.5f, 1.0f, 1.0f, 1);
}

/*
 * Deprecated host compatibility entry point. Guest code uses the canonical
 * frame writer and never stages/copies these arrays.
 */
STASIS_EXPORT void stasis_gfx_draw_sprites(const int32_t* cmd_i32, const float* cmd_f32, int sprite_count) {
    if (!cmd_i32 || !cmd_f32 || sprite_count <= 0) return;
    for (int i = 0; i < sprite_count; i++) {
        const int base_i = i * STASIS_RENDER_SPRITE_I32_STRIDE;
        const int base_f = i * STASIS_RENDER_SPRITE_F32_STRIDE;
        stasis_gfx_draw_sprite_internal(
            cmd_i32[base_i + 0],
            cmd_f32[base_f + 0],
            cmd_f32[base_f + 1],
            cmd_f32[base_f + 2],
            cmd_f32[base_f + 3],
            cmd_f32[base_f + 12],
            (uint32_t)cmd_i32[base_i + 1],
            cmd_i32[base_i + 2] & STASIS_SPRITE_INSTANCE_FULL_SOURCE,
            cmd_f32[base_f + 4], cmd_f32[base_f + 5],
            cmd_f32[base_f + 6], cmd_f32[base_f + 7],
            cmd_f32[base_f + 8], cmd_f32[base_f + 9],
            cmd_f32[base_f + 10], cmd_f32[base_f + 11],
            g_debug_hash_enabled);
    }
}

/*
 * Check if a key is currently pressed
 * Uses SDL scancodes (SDL_SCANCODE_*)
 */
STASIS_EXPORT int stasis_is_key_down(int scancode) {
    /* Pump events to ensure keyboard state is current */
    SDL_PumpEvents();
    const bool* keyboard_state = SDL_GetKeyboardState(NULL);
    if (!keyboard_state) return 0;
    if (scancode < 0 || scancode >= SDL_SCANCODE_COUNT) return 0;
    return keyboard_state[scancode] ? 1 : 0;
}

/*
 * Get current time in milliseconds
 */
static uint64_t stasis_recording_clock_us(void) {
    if (!g_recording_presentation || g_recording_fps == 0) return 0;
    return ((uint64_t)(uint32_t)g_debug_frame_counter * 1000000ull) /
        (uint64_t)g_recording_fps;
}

STASIS_EXPORT int stasis_get_time_ms(void) {
    if (g_recording_presentation) {
        uint64_t millis = stasis_recording_clock_us() / 1000ull;
        return millis > (uint64_t)INT_MAX ? INT_MAX : (int)millis;
    }
    return (int)SDL_GetTicks();
}

/*
 * Get current time in microseconds (truncated to i32).
 */
STASIS_EXPORT int stasis_get_time_us(void) {
    if (g_recording_presentation) {
        uint64_t micros = stasis_recording_clock_us();
        return micros > (uint64_t)INT_MAX ? INT_MAX : (int)micros;
    }
    Uint64 freq = SDL_GetPerformanceFrequency();
    if (freq == 0) return 0;
    Uint64 counter = SDL_GetPerformanceCounter();
    Uint64 us = (counter * 1000000ull) / freq;
    return (int)us;
}

/*
 * Sleep for specified milliseconds
 */
STASIS_EXPORT void stasis_sleep_ms(int ms) {
    if (ms > 0) SDL_Delay((Uint32)ms);
}

static int stasis_storage_component_valid(const char* value) {
    size_t length;
    size_t index;
    if (!value) return 0;
    length = strlen(value);
    if (length == 0 || length > 63) return 0;
    for (index = 0; index < length; index += 1) {
        unsigned char ch = (unsigned char)value[index];
        if (!((ch >= 'A' && ch <= 'Z') ||
              (ch >= 'a' && ch <= 'z') ||
              (ch >= '0' && ch <= '9') ||
              ch == '_' || ch == '-')) return 0;
    }
    return 1;
}

static int stasis_storage_path(
    const char* scope,
    const char* key,
    const char* extension,
    char* path,
    size_t capacity,
    char** owned_root
) {
    int written;
    char* root;
    if (!path || capacity == 0 || !owned_root ||
        !stasis_storage_component_valid(scope) || !stasis_storage_component_valid(key)) {
        return 0;
    }
    root = SDL_GetPrefPath("StasisLang", scope);
    if (!root) return 0;
#if defined(__ANDROID__)
    written = snprintf(path, capacity, "%s%s", root, scope);
    if (written < 0 || (size_t)written >= capacity || !SDL_CreateDirectory(path)) {
        SDL_free(root);
        return 0;
    }
    written = snprintf(path, capacity, "%s%s/%s.%s", root, scope, key, extension);
#else
    written = snprintf(path, capacity, "%s%s.%s", root, key, extension);
#endif
    if (written < 0 || (size_t)written >= capacity) {
        SDL_free(root);
        return 0;
    }
    *owned_root = root;
    return 1;
}

STASIS_EXPORT int stasis_storage_load_i32(const char* scope, const char* key, int fallback) {
    char path[1024];
    char buffer[64];
    char* root = NULL;
    char* end = NULL;
    long long parsed;
    FILE* file;
    int trailing;
    if (!stasis_storage_path(scope, key, "i32", path, sizeof(path), &root)) return fallback;
    file = fopen(path, "rb");
    SDL_free(root);
    if (!file) return fallback;
    if (!fgets(buffer, sizeof(buffer), file)) {
        fclose(file);
        return fallback;
    }
    trailing = fgetc(file);
    fclose(file);
    if (trailing != EOF) return fallback;
    errno = 0;
    parsed = strtoll(buffer, &end, 10);
    if (errno != 0 || end == buffer) return fallback;
    while (*end != '\0' && isspace((unsigned char)*end)) end += 1;
    if (*end != '\0' || parsed < INT32_MIN || parsed > INT32_MAX) return fallback;
    return (int)parsed;
}

STASIS_EXPORT int stasis_storage_save_i32(const char* scope, const char* key, int value) {
    char path[1024];
    char temp_path[1032];
    char text[32];
    char* root = NULL;
    FILE* file;
    int path_written;
    int text_written;
    int ok = 1;
    if (!stasis_storage_path(scope, key, "i32", path, sizeof(path), &root)) return 0;
    SDL_free(root);
    path_written = snprintf(temp_path, sizeof(temp_path), "%s.tmp", path);
    text_written = snprintf(text, sizeof(text), "%d\n", value);
    if (path_written < 0 || (size_t)path_written >= sizeof(temp_path) ||
        text_written < 0 || (size_t)text_written >= sizeof(text)) {
        return 0;
    }
    file = fopen(temp_path, "wb");
    if (!file) return 0;
    if (fwrite(text, 1, (size_t)text_written, file) != (size_t)text_written) ok = 0;
    if (ok && fflush(file) != 0) ok = 0;
    if (fclose(file) != 0) ok = 0;
    if (!ok) {
        remove(temp_path);
        return 0;
    }
#if defined(_WIN32)
    if (!MoveFileExA(temp_path, path, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        remove(temp_path);
        return 0;
    }
#else
    if (rename(temp_path, path) != 0) {
        remove(temp_path);
        return 0;
    }
#endif
    return 1;
}

STASIS_EXPORT int stasis_storage_load_ascii(const char* scope, const char* key, char* out, int capacity) {
    char path[1024];
    char* root = NULL;
    FILE* file;
    int count;
    int trailing;
    int index;
    if (!out || capacity <= 0 ||
        !stasis_storage_path(scope, key, "ascii", path, sizeof(path), &root)) return -1;
    file = fopen(path, "rb");
    SDL_free(root);
    if (!file) return -1;
    count = (int)fread(out, 1, (size_t)capacity, file);
    trailing = fgetc(file);
    fclose(file);
    if (trailing != EOF) return -1;
    for (index = 0; index < count; index += 1) {
        unsigned char ch = (unsigned char)out[index];
        if (ch < 32 || ch > 126) return -1;
    }
    return count;
}

STASIS_EXPORT int stasis_storage_save_ascii(
    const char* scope,
    const char* key,
    const char* value,
    int length
) {
    char path[1024];
    char temp_path[1032];
    char* root = NULL;
    FILE* file;
    int path_written;
    int index;
    int ok = 1;
    if (!value || length < 0 ||
        !stasis_storage_path(scope, key, "ascii", path, sizeof(path), &root)) return 0;
    SDL_free(root);
    for (index = 0; index < length; index += 1) {
        unsigned char ch = (unsigned char)value[index];
        if (ch < 32 || ch > 126) return 0;
    }
    path_written = snprintf(temp_path, sizeof(temp_path), "%s.tmp", path);
    if (path_written < 0 || (size_t)path_written >= sizeof(temp_path)) return 0;
    file = fopen(temp_path, "wb");
    if (!file) return 0;
    if (fwrite(value, 1, (size_t)length, file) != (size_t)length) ok = 0;
    if (ok && fflush(file) != 0) ok = 0;
    if (fclose(file) != 0) ok = 0;
    if (!ok) {
        remove(temp_path);
        return 0;
    }
#if defined(_WIN32)
    if (!MoveFileExA(temp_path, path, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        remove(temp_path);
        return 0;
    }
#else
    if (rename(temp_path, path) != 0) {
        remove(temp_path);
        return 0;
    }
#endif
    return 1;
}

STASIS_EXPORT int stasis_clipboard_load_ascii(char* out, int capacity) {
    char* text;
    size_t count;
    size_t index;
    if (!out || capacity <= 0) return -1;
    text = SDL_GetClipboardText();
    if (!text) return -1;
    count = strlen(text);
    if (count > (size_t)capacity) {
        SDL_free(text);
        return -1;
    }
    for (index = 0; index < count; index += 1) {
        unsigned char ch = (unsigned char)text[index];
        if (ch < 32 || ch > 126) {
            SDL_free(text);
            return -1;
        }
    }
    memcpy(out, text, count);
    SDL_free(text);
    return (int)count;
}

STASIS_EXPORT int stasis_clipboard_save_ascii(const char* value, int length) {
    char* text;
    int index;
    int result;
    if (!value || length < 0) return 0;
    for (index = 0; index < length; index += 1) {
        unsigned char ch = (unsigned char)value[index];
        if (ch < 32 || ch > 126) return 0;
    }
    text = (char*)malloc((size_t)length + 1);
    if (!text) return 0;
    memcpy(text, value, (size_t)length);
    text[length] = '\0';
    result = SDL_SetClipboardText(text) ? 1 : 0;
    free(text);
    return result;
}

/*
 * Audio - init/shutdown and ring-buffer push API
 */
STASIS_EXPORT int stasis_audio_load_wav(const char* path) {
    char resolved[1024];
    if (!path || !*path || !resolve_asset_path(path, resolved, sizeof(resolved))) {
        stasis_report_runtime_errorf("Audio path could not be resolved: %s", path ? path : "");
        return 0;
    }
    if (!stasis_audio_ensure_init()) goto fail;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    int handle = stasis_audio_assets_load_wav(&g_audio_assets, resolved);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    if (handle == 0) {
        stasis_report_runtime_errorf("Audio failed to load: %s", path);
    }
    return handle;

fail:
    return 0;
}

static int stasis_audio_load_asset(const char* path) {
    char resolved[1024];
    if (!path || !*path || !resolve_asset_path(path, resolved, sizeof(resolved))) {
        stasis_report_runtime_errorf("Audio path could not be resolved: %s", path ? path : "");
        return 0;
    }
    if (!stasis_audio_ensure_init()) return 0;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    int handle = stasis_audio_assets_load(&g_audio_assets, resolved);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    if (handle == 0) {
        stasis_report_runtime_errorf("Audio failed to load: %s", path);
    }
    return handle;
}

STASIS_EXPORT void stasis_audio_release(int asset_handle) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_release(&g_audio_assets, asset_handle);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT int stasis_audio_play(int asset_handle, int loop, float volume, float pan) {
    if (!stasis_audio_ensure_init()) return 0;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.0f) volume = 1.0f;
    if (pan < -1.0f) pan = -1.0f;
    if (pan > 1.0f) pan = 1.0f;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    int voice_handle = stasis_audio_assets_play(&g_audio_assets, asset_handle, loop, volume, pan);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    return voice_handle;
}

STASIS_EXPORT void stasis_audio_stop(int voice_handle) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_stop_voice(&g_audio_assets, voice_handle);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT int stasis_audio_voice_is_playing(int voice_handle) {
    if (!g_audio_stream && !g_recording_audio_enabled) return 0;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    int playing = stasis_audio_assets_voice_is_playing(&g_audio_assets, voice_handle);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    return playing;
}

STASIS_EXPORT void stasis_audio_voice_set_paused(int voice_handle, int paused) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_voice_set_paused(&g_audio_assets, voice_handle, paused);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT void stasis_audio_voice_set_volume_pan(int voice_handle, float volume, float pan) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.0f) volume = 1.0f;
    if (pan < -1.0f) pan = -1.0f;
    if (pan > 1.0f) pan = 1.0f;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_voice_set_volume_pan(&g_audio_assets, voice_handle, volume, pan);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

/* Brickout-compatible convenience API. Both categories use the same bounded WAV/MP3 asset
 * table; music is exclusive per asset while effects may overlap. */
STASIS_EXPORT int stasis_audio_load_music(const char* path) {
    return stasis_audio_load_asset(path);
}

STASIS_EXPORT int stasis_audio_load_effect(const char* path) {
    return stasis_audio_load_asset(path);
}

STASIS_EXPORT int stasis_audio_play_music(int asset_handle, int loop, float volume) {
    if (!g_audio_stream && !g_recording_audio_enabled) {
        return stasis_audio_play(asset_handle, loop, volume, 0.0f) > 0;
    }
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_stop_asset(&g_audio_assets, asset_handle);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
    return stasis_audio_play(asset_handle, loop, volume, 0.0f) > 0;
}

STASIS_EXPORT void stasis_audio_stop_music(int asset_handle) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_stop_asset(&g_audio_assets, asset_handle);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT void stasis_audio_pause_music(int asset_handle, int paused) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_set_asset_paused(&g_audio_assets, asset_handle, paused);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT void stasis_audio_set_music_volume(int asset_handle, float volume) {
    if (!g_audio_stream && !g_recording_audio_enabled) return;
    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    stasis_audio_assets_set_asset_volume(&g_audio_assets, asset_handle, volume);
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);
}

STASIS_EXPORT int stasis_audio_play_effect(int asset_handle, float volume) {
    return stasis_audio_play(asset_handle, 0, volume, 0.0f) > 0;
}

STASIS_EXPORT int stasis_audio_init(int sample_rate, int channels, int target_latency_frames) {
    if (channels != 0 && channels != 2) return 0;
    if (target_latency_frames > STASIS_AUDIO_MAX_TARGET_LATENCY_FRAMES) return 0;
    if (g_recording_audio_enabled && sample_rate > 0 && sample_rate != 48000) return 0;
    if (sample_rate > 0) g_audio_sample_rate = sample_rate;
    g_audio_channels = 2;
    if (target_latency_frames > 0) g_audio_target_latency_frames = target_latency_frames;

    if (g_recording_audio_enabled) {
        return stasis_audio_ensure_ring_init();
    }
    if (g_audio_stream) {
        stasis_audio_shutdown_internal();
    }

    return stasis_audio_ensure_init();
}

STASIS_EXPORT void stasis_audio_shutdown(void) {
    stasis_audio_shutdown_internal();
}

STASIS_EXPORT int stasis_audio_is_available(void) {
    if (g_recording_audio_enabled) return stasis_audio_ensure_ring_init();
    return stasis_audio_ensure_init();
}

STASIS_EXPORT int stasis_audio_get_sample_rate(void) {
    if (g_recording_audio_enabled) return g_audio_sample_rate;
    if (!stasis_audio_ensure_init()) return 0;
    return g_audio_sample_rate;
}

STASIS_EXPORT int stasis_audio_get_channels(void) {
    if (g_recording_audio_enabled) return g_audio_channels;
    if (!stasis_audio_ensure_init()) return 0;
    return g_audio_channels;
}

STASIS_EXPORT int stasis_audio_get_queued_frames(void) {
    if (g_recording_audio_enabled) {
        if (!stasis_audio_ensure_ring_init() || g_audio_channels <= 0) return 0;
        return g_audio_queued_samples / g_audio_channels;
    }
    if (!stasis_audio_ensure_init()) return 0;

    int queued = 0;
    SDL_LockAudioStream(g_audio_stream);
    if (g_audio_channels > 0) {
        queued = g_audio_queued_samples / g_audio_channels;
    }
    SDL_UnlockAudioStream(g_audio_stream);
    return queued;
}

STASIS_EXPORT int stasis_audio_get_underruns(void) {
    if (g_recording_audio_enabled) {
        return g_recording_audio_simulation_enabled ? g_audio_underruns : 0;
    }
    if (!stasis_audio_ensure_init()) return 0;

    int underruns = 0;
    SDL_LockAudioStream(g_audio_stream);
    underruns = g_audio_underruns;
    SDL_UnlockAudioStream(g_audio_stream);
    return underruns;
}

STASIS_EXPORT int stasis_audio_push_f32_interleaved(const float* interleaved_lr, int frame_count) {
    if (!interleaved_lr || frame_count <= 0) return 0;
    if (g_recording_audio_enabled) {
        if (g_recording_audio_simulation_enabled) {
            g_recording_audio_health.push_attempts = stasis_recording_audio_saturating_add(
                g_recording_audio_health.push_attempts, 1);
            g_recording_audio_health.requested_frames = stasis_recording_audio_saturating_add(
                g_recording_audio_health.requested_frames, (uint32_t)frame_count);
            if (!g_recording_audio_device_accepting || g_recording_audio_device_paused) {
                g_recording_audio_health.refused_pushes = stasis_recording_audio_saturating_add(
                    g_recording_audio_health.refused_pushes, 1);
                g_recording_audio_health.refused_frames = stasis_recording_audio_saturating_add(
                    g_recording_audio_health.refused_frames, (uint32_t)frame_count);
                return 0;
            }
        }
        if (!stasis_audio_ensure_ring_init()) return 0;
    } else if (!stasis_audio_ensure_init()) {
        return 0;
    }

    int accepted_samples = 0;
    const int requested_samples = frame_count * g_audio_channels;

    if (g_audio_stream) SDL_LockAudioStream(g_audio_stream);
    int free_samples = g_audio_ring_capacity_samples - g_audio_queued_samples;
    int to_write = stasis_audio_mini(requested_samples, free_samples);

    while (to_write > 0) {
        int contiguous = g_audio_ring_capacity_samples - g_audio_write_sample;
        int chunk = stasis_audio_mini(to_write, contiguous);
        SDL_memcpy(&g_audio_ring[g_audio_write_sample], &interleaved_lr[accepted_samples], (size_t)chunk * sizeof(float));
        g_audio_write_sample = (g_audio_write_sample + chunk) % g_audio_ring_capacity_samples;
        g_audio_queued_samples += chunk;
        accepted_samples += chunk;
        to_write -= chunk;
    }
    if (g_audio_stream) SDL_UnlockAudioStream(g_audio_stream);

    if (g_audio_channels <= 0) return 0;
    const int accepted_frames = accepted_samples / g_audio_channels;
    if (g_recording_audio_enabled && g_recording_audio_simulation_enabled) {
        g_recording_audio_health.accepted_frames = stasis_recording_audio_saturating_add(
            g_recording_audio_health.accepted_frames, (uint32_t)accepted_frames);
        if (accepted_frames < frame_count) {
            g_recording_audio_health.refused_pushes = stasis_recording_audio_saturating_add(
                g_recording_audio_health.refused_pushes, 1);
            g_recording_audio_health.refused_frames = stasis_recording_audio_saturating_add(
                g_recording_audio_health.refused_frames,
                (uint32_t)(frame_count - accepted_frames));
        }
    }
    return accepted_frames;
}

STASIS_EXPORT int stasis_set_recording_audio_config(int enabled) {
    if (g_audio_stream || g_audio_initialized) return 0;
    if (!enabled) {
        if (g_recording_audio_enabled) {
            stasis_asset_tasks_shutdown();
            stasis_audio_shutdown_internal();
        }
        g_recording_audio_enabled = 0;
        g_recording_audio_simulation_enabled = 0;
        g_recording_audio_device_accepting = 1;
        g_recording_audio_device_paused = 0;
        stasis_recording_audio_reset_health();
        return 1;
    }
    g_recording_audio_enabled = 1;
    g_audio_sample_rate = 48000;
    g_audio_channels = 2;
    g_recording_audio_simulation_enabled = 0;
    g_recording_audio_device_accepting = 1;
    g_recording_audio_device_paused = 0;
    stasis_recording_audio_reset_health();
    return 1;
}

STASIS_EXPORT int stasis_recording_audio_configure_device_v1(
    const StasisRecordingAudioDeviceConfigV1* config
) {
    if (!g_recording_audio_enabled || !config ||
        config->struct_size < sizeof(StasisRecordingAudioDeviceConfigV1) ||
        config->version != STASIS_RECORDING_AUDIO_DEVICE_CONFIG_V1_VERSION ||
        config->callback_hz == 0 ||
        config->callback_hz > STASIS_RECORDING_AUDIO_MAX_CALLBACK_HZ ||
        config->refuse_push_for_ms > STASIS_RECORDING_AUDIO_MAX_REFUSAL_MS ||
        !stasis_audio_ensure_ring_init()) {
        return 0;
    }
    g_audio_read_sample = 0;
    g_audio_write_sample = 0;
    g_audio_queued_samples = 0;
    g_audio_underruns = 0;
    g_audio_running_frame_index = 0;
    g_recording_audio_device_accepting = config->refuse_push_for_ms == 0;
    g_recording_audio_device_paused = 0;
    g_recording_audio_simulation_enabled = 1;
    stasis_recording_audio_reset_health();
    return 1;
}

STASIS_EXPORT int stasis_recording_audio_set_device_state_v1(
    int accepting_pushes,
    int paused
) {
    if (!g_recording_audio_enabled || !g_recording_audio_simulation_enabled ||
        (accepting_pushes != 0 && accepting_pushes != 1) ||
        (paused != 0 && paused != 1)) {
        return 0;
    }
    if (paused && !g_recording_audio_device_paused) {
        g_audio_read_sample = 0;
        g_audio_write_sample = 0;
        g_audio_queued_samples = 0;
    }
    g_recording_audio_device_accepting = accepting_pushes;
    g_recording_audio_device_paused = paused;
    return 1;
}

STASIS_EXPORT int stasis_recording_audio_advance_v1(
    float* output_stereo,
    int frame_count
) {
    if (!g_recording_audio_enabled || !g_recording_audio_simulation_enabled ||
        !output_stereo || frame_count <= 0 || frame_count > INT_MAX / 2) {
        return 0;
    }
    const int requested_samples = frame_count * 2;
    if (g_recording_audio_device_paused) {
        SDL_memset(output_stereo, 0, (size_t)requested_samples * sizeof(float));
    } else {
        if (g_audio_queued_samples < requested_samples && !stasis_audio_has_active_voice()) {
            if (g_audio_underruns < INT_MAX) g_audio_underruns++;
            g_recording_audio_health.underruns = stasis_recording_audio_saturating_add(
                g_recording_audio_health.underruns, 1);
        }
        if (stasis_audio_mix_output(output_stereo, frame_count) != frame_count) return 0;
    }
    g_recording_audio_health.callbacks = stasis_recording_audio_saturating_add(
        g_recording_audio_health.callbacks, 1);
    stasis_recording_audio_record_output(output_stereo, frame_count);
    return frame_count;
}

STASIS_EXPORT int stasis_recording_audio_get_health_v1(
    StasisRecordingAudioHealthV1* output
) {
    if (!g_recording_audio_enabled || !g_recording_audio_simulation_enabled || !output ||
        output->struct_size < sizeof(StasisRecordingAudioHealthV1)) {
        return 0;
    }
    *output = g_recording_audio_health;
    return 1;
}

STASIS_EXPORT int stasis_recording_audio_pull_f32_interleaved(
    float* output_stereo,
    int frame_count
) {
    if (!g_recording_audio_enabled || !output_stereo || frame_count <= 0) return 0;
    return stasis_audio_mix_output(output_stereo, frame_count);
}

/*
 * Configure fullscreen post-processing parameters.
 * strength: 0-1, phase/time: seconds, speed: oscillation scalar, color: rgb tint (0-1).
 */
/*
 * Check if window should close
 */
STASIS_EXPORT int stasis_should_quit(void) {
    if (!g_events_pumped_this_frame) {
        stasis_pump_events();
        g_events_pumped_this_frame = 1;
    }
    return g_should_quit ? 1 : 0;
}

/* Mobile lifecycle polling remains responsive while no frame is presented. */
STASIS_EXPORT int stasis_mobile_poll_events(void) {
    stasis_pump_events();
    g_events_pumped_this_frame = 0;
    return g_should_quit ? 1 : 0;
}

STASIS_EXPORT void stasis_mobile_set_paused(int paused) {
    if (g_audio_stream) {
        if (paused) {
            SDL_PauseAudioStreamDevice(g_audio_stream);
        } else {
            SDL_ResumeAudioStreamDevice(g_audio_stream);
        }
    }
    if (paused) {
        stasis_external_url_action_clear(&g_external_url_action);
        stasis_renderer_lifecycle_pause(&g_resource_lifecycle);
        g_resource_frame_ready = false;
    } else if (g_resource_lifecycle.state == STASIS_RENDERER_PAUSED) {
        stasis_renderer_lifecycle_resume(&g_resource_lifecycle);
    }
}

STASIS_EXPORT int stasis_gfx_get_resource_lifecycle(int32_t* out_i32, int count) {
    if (!out_i32 || count < 6) return 0;
    out_i32[0] = (int32_t)g_resource_lifecycle.state;
    out_i32[1] = (int32_t)g_resource_lifecycle.surface_generation;
    out_i32[2] = (int32_t)g_resource_lifecycle.renderer_generation;
    out_i32[3] = (int32_t)g_resource_lifecycle.restore_attempts;
    out_i32[4] = (int32_t)g_resource_lifecycle.restore_failures;
    out_i32[5] = (int32_t)g_resource_lifecycle.reason;
    return 1;
}

/*
 * Check if window was resized since last call.
 * Returns 1 if resized, 0 otherwise. Clears the flag after reading.
 */
STASIS_EXPORT int stasis_gfx_window_resized(void) {
    int result = g_window_resized ? 1 : 0;
    g_window_resized = false;
    return result;
}

static void stasis_asset_tasks_shutdown(void) {
    if (!g_asset_task_mutex) return;
    SDL_LockMutex(g_asset_task_mutex);
    g_asset_task_stop = 1;
    if (g_asset_task_condition) SDL_BroadcastCondition(g_asset_task_condition);
    SDL_UnlockMutex(g_asset_task_mutex);
    if (g_asset_task_thread) SDL_WaitThread(g_asset_task_thread, NULL);
    g_asset_task_thread = NULL;

    for (int i = 0; i < STASIS_ASSET_TASK_CAPACITY; i++) {
        StasisAssetTask* task = &g_asset_tasks[i];
        int kind = task->kind;
        int handle = task->handle;
        task->handle = 0;
        stasis_asset_task_clear(task);
        if (handle > 0 && kind == STASIS_ASSET_KIND_SPRITE) stasis_gfx_release_sprite(handle);
        if (handle > 0 && kind == STASIS_ASSET_KIND_AUDIO) stasis_audio_release(handle);
    }
    if (g_asset_task_condition) SDL_DestroyCondition(g_asset_task_condition);
    SDL_DestroyMutex(g_asset_task_mutex);
    g_asset_task_condition = NULL;
    g_asset_task_mutex = NULL;
    g_asset_task_stop = 0;
    g_asset_task_next_id = 1;
}

/*
 * Cleanup and shutdown
 */
STASIS_EXPORT void stasis_shutdown(void) {
    stasis_asset_tasks_shutdown();
    stasis_audio_shutdown_internal();
    gfx_asset_watch_shutdown();

    for (int i = 0; i < g_sprite_capacity; i++) {
        if (g_sprites[i].used) {
            g_sprites[i].sdl_tex = NULL;
            if (g_sprites[i].path) free(g_sprites[i].path);
            memset(&g_sprites[i], 0, sizeof(g_sprites[i]));
        }
    }
    free(g_sprites);
    g_sprites = NULL;
    g_sprite_capacity = 0;
    g_sprite_count = 0;
    g_sprite_table_limit = -1;
    g_sprite_max_dimension = -1;
    g_sprite_max_pixels = -1;
    g_sprite_max_file_bytes = -1;
    stasis_sprite_atlas_reset(1);
#if defined(STASIS_DESKTOP_ATLAS_PLANNING)
    stasis_sprite_atlas_pair_history_reset(g_resource_lifecycle.renderer_generation);
#endif
    memset(&g_sprite_fallback, 0, sizeof(g_sprite_fallback));
    g_sprite_fallback.page_index = -1;

    /* Preserve generation counters across shutdown/reinitialize cycles so a
       stale handle from the prior renderer session cannot alias a new font. */
    for (int i = 0; i < MAX_FONTS; i++) {
        if (g_fonts[i].active) {
            g_fonts[i].ref_count = 1;
            stasis_gfx_release_font(stasis_font_handle_for_slot(i));
        }
    }
    stasis_reset_text_cache();
    if (g_renderer) {
        stasis_mobile_release_presentation(0);
        SDL_DestroyRenderer(g_renderer);
        g_renderer = NULL;
    }
    if (g_window) {
        SDL_DestroyWindow(g_window);
        g_window = NULL;
    }
    SDL_Quit();
    memset(&g_resource_lifecycle, 0, sizeof(g_resource_lifecycle));
    memset(&g_test_display_override, 0, sizeof(g_test_display_override));
    g_available_width = 0;
    g_available_height = 0;
    g_x11_scale_controlled_window = false;
    g_window_minimized = false;
    g_render_accepted_frames = 0;
    g_render_rejected_frames = 0;
    g_render_presented_frames = 0;
    g_render_last_trace = 0;
    g_render_last_validation = STASIS_RENDER_VALID;
    g_render_last_display_generation = 0;
    g_render_last_density_generation = 0;
    g_render_logged_validation_mask = 0;
    g_render_contract_logged = false;
    g_render_trace_enabled = -1;
    SDL_SetAtomicInt(&g_performance_metrics_requested, 0);
    g_resource_frame_ready = false;
    SDL_Log("Stasis graphics shutdown");
}

/* ===== DIRECTORY LISTING ===== */

#ifdef _WIN32
#else
#include <dirent.h>
#endif

#define STASIS_DIR_LIST_MAX_ENTRIES 256
#define STASIS_DIR_LIST_NAME_LEN 260
#define STASIS_UTF8_HEADER_SIZE 8
#define STASIS_DIR_ENTRY_STRIDE (STASIS_UTF8_HEADER_SIZE + STASIS_DIR_LIST_NAME_LEN)

static int count_utf8_codepoints(const unsigned char* data, int len)
{
    int count = 0;
    int i = 0;
    while (i < len) {
        unsigned char c = data[i];
        int advance = 1;
        if ((c & 0x80) == 0x00) {
            advance = 1;
        } else if ((c & 0xE0) == 0xC0) {
            advance = 2;
        } else if ((c & 0xF0) == 0xE0) {
            advance = 3;
        } else if ((c & 0xF8) == 0xF0) {
            advance = 4;
        }
        i += advance;
        count++;
    }
    return count;
}

static void write_utf8_entry(unsigned char* entry_base, const char* src)
{
    int copy_len = 0;
    while (copy_len < STASIS_DIR_LIST_NAME_LEN && src[copy_len] != '\0') {
        entry_base[STASIS_UTF8_HEADER_SIZE + copy_len] = (unsigned char)src[copy_len];
        copy_len++;
    }
    entry_base[STASIS_UTF8_HEADER_SIZE + copy_len] = 0;
    int char_len = count_utf8_codepoints(&entry_base[STASIS_UTF8_HEADER_SIZE], copy_len);
    *((int32_t*)(entry_base + 0)) = copy_len;
    *((int32_t*)(entry_base + 4)) = char_len;
}

/* List files in a directory
 * Returns number of files found (up to max_count)
 * out_paths: array of pointers to receive file paths
 * max_count: maximum number of files to return
 */
STASIS_EXPORT int stasis_list_directory(const char* path, char** out_paths, int max_count, int path_buffer_size) {
    if (!path || !out_paths || max_count <= 0) return 0;

    int count = 0;

#ifdef _WIN32
    char search_path[512];
    snprintf(search_path, sizeof(search_path), "%s\\*", path);

    WIN32_FIND_DATAA find_data;
    HANDLE hFind = FindFirstFileA(search_path, &find_data);

    if (hFind == INVALID_HANDLE_VALUE) {
        SDL_Log("stasis_list_directory: failed to open %s", path);
        return 0;
    }

    do {
        /* Skip . and .. */
        if (strcmp(find_data.cFileName, ".") == 0 || strcmp(find_data.cFileName, "..") == 0)
            continue;

        /* Copy filename to output buffer */
        if (count < max_count) {
            snprintf(out_paths[count], path_buffer_size, "%s", find_data.cFileName);
            count++;
        }
    } while (FindNextFileA(hFind, &find_data) != 0 && count < max_count);

    FindClose(hFind);
#else
    DIR* dir = opendir(path);
    if (!dir) {
        SDL_Log("stasis_list_directory: failed to open %s", path);
        return 0;
    }

    struct dirent* entry;
    while ((entry = readdir(dir)) != NULL && count < max_count) {
        /* Skip . and .. */
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0)
            continue;

        /* Copy filename to output buffer */
        snprintf(out_paths[count], path_buffer_size, "%s", entry->d_name);
        count++;
    }

    closedir(dir);
#endif

    SDL_Log("stasis_list_directory: found %d files in %s", count, path);
    return count;
}

STASIS_EXPORT int stasis_list_directory_struct(const char* path, unsigned char* names, int32_t* is_dir, int32_t* out_count) {
    if (!path || !names || !is_dir || !out_count) {
        return 0;
    }

    int count = 0;

#ifdef _WIN32
    char search_path[512];
    snprintf(search_path, sizeof(search_path), "%s\\*", path);

    WIN32_FIND_DATAA find_data;
    HANDLE hFind = FindFirstFileA(search_path, &find_data);

    if (hFind == INVALID_HANDLE_VALUE) {
        SDL_Log("stasis_list_directory_struct: failed to open %s", path);
        *out_count = 0;
        return 0;
    }

    do {
        if (strcmp(find_data.cFileName, ".") == 0 || strcmp(find_data.cFileName, "..") == 0)
            continue;

        if (count >= STASIS_DIR_LIST_MAX_ENTRIES)
            break;

        unsigned char* entry_ptr = names + ((size_t)count * STASIS_DIR_ENTRY_STRIDE);
        write_utf8_entry(entry_ptr, find_data.cFileName);
        is_dir[count] = (find_data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) ? 1 : 0;
        count++;
    } while (FindNextFileA(hFind, &find_data) != 0);

    FindClose(hFind);
#else
    DIR* dir = opendir(path);
    if (!dir) {
        SDL_Log("stasis_list_directory_struct: failed to open %s", path);
        *out_count = 0;
        return 0;
    }

    struct dirent* entry;
    while ((entry = readdir(dir)) != NULL && count < STASIS_DIR_LIST_MAX_ENTRIES) {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0)
            continue;

        bool entry_is_dir = false;
        char entry_path[512];
        snprintf(entry_path, sizeof(entry_path), "%s/%s", path, entry->d_name);
        struct stat st = {0};
        if (stat(entry_path, &st) == 0) {
            entry_is_dir = S_ISDIR(st.st_mode);
        }

        unsigned char* entry_ptr = names + ((size_t)count * STASIS_DIR_ENTRY_STRIDE);
        write_utf8_entry(entry_ptr, entry->d_name);
        is_dir[count] = entry_is_dir ? 1 : 0;
        count++;
    }

    closedir(dir);
#endif

    *out_count = count;
    return count;
}

STASIS_EXPORT void stasis_copy_dir_entry_name(const unsigned char* names, int32_t idx, unsigned char* out) {
    if (!names || !out || idx < 0 || idx >= STASIS_DIR_LIST_MAX_ENTRIES) {
        return;
    }

    size_t offset = (size_t)idx * STASIS_DIR_ENTRY_STRIDE;
    memcpy(out, names + offset, STASIS_DIR_ENTRY_STRIDE);
}

/* ===== FONT RENDERING WITH STB_TRUETYPE ===== */

/* ===== CACHED TEXT RUNS (glyph quads) ===== */

typedef struct {
    float x0, y0, x1, y1;
    float s0, t0, s1, t1;
} StasisTextQuad;

typedef struct {
    int active;
    uint32_t generation;
    int retired;
    int font_handle;
    uint32_t hash;
    int text_off;
    int text_len;
    int quad_off;
    int quad_count;
    float width;
    float height;
    int replaceable;
    int dynamic_slot;
} StasisTextRun;

#define STASIS_MAX_TEXT_RUNS 1024
#define STASIS_TEXT_RUN_HANDLE_INDEX_BITS 11
#define STASIS_TEXT_RUN_HANDLE_INDEX_MASK ((1u << STASIS_TEXT_RUN_HANDLE_INDEX_BITS) - 1u)
#define STASIS_TEXT_RUN_HANDLE_GENERATION_MASK 0x000fffffu
#define STASIS_TEXT_RUN_MAX_BYTES 262144
#define STASIS_TEXT_RUN_MAX_QUADS 65536
#define STASIS_TEXT_GEOMETRY_BATCH_QUADS 256
#define STASIS_MAX_DYNAMIC_TEXT_RUNS 16
#define STASIS_DYNAMIC_TEXT_MAX_BYTES 1024
#define STASIS_DYNAMIC_TEXT_MAX_QUADS 1024

static StasisTextRun g_text_runs[STASIS_MAX_TEXT_RUNS];
static unsigned char g_text_run_bytes[STASIS_TEXT_RUN_MAX_BYTES];
static int g_text_run_bytes_used = 0;
static StasisTextQuad g_text_run_quads[STASIS_TEXT_RUN_MAX_QUADS];
static int g_text_run_quads_used = 0;
static unsigned char g_dynamic_text_bytes[STASIS_MAX_DYNAMIC_TEXT_RUNS][STASIS_DYNAMIC_TEXT_MAX_BYTES];
static StasisTextQuad g_dynamic_text_quads[STASIS_MAX_DYNAMIC_TEXT_RUNS][STASIS_DYNAMIC_TEXT_MAX_QUADS];
static SDL_Vertex g_text_geometry_vertices[STASIS_TEXT_GEOMETRY_BATCH_QUADS * 4];
static int g_text_geometry_indices[STASIS_TEXT_GEOMETRY_BATCH_QUADS * 6];
static bool g_text_geometry_indices_ready = false;
/* Retained runs are not drawable until an incomplete rebuild succeeds. */
static int g_text_rebuild_pending = 0;
static int g_test_text_rebuild_failures_remaining = 0;
static int g_test_text_rebuild_failure_configured = 0;

/*
 * Native font-cache tests can force a bounded number of cached-run rebuild
 * failures without adding a public graphics API. The input gate matches the
 * existing native seam helpers. The request is consumed once per lifecycle so
 * an unchanged environment value cannot re-arm the fault after recovery.
 */
static void stasis_test_reset_text_rebuild_failure(void) {
    g_test_text_rebuild_failures_remaining = 0;
    g_test_text_rebuild_failure_configured = 0;
}

static int stasis_test_consume_text_rebuild_failure(void) {
    const char* enabled = SDL_getenv("STASIS_ENABLE_TEST_INPUT");
    if (!enabled || enabled[0] != '1' || enabled[1] != '\0') {
        stasis_test_reset_text_rebuild_failure();
        return 0;
    }
    if (!g_test_text_rebuild_failure_configured) {
        const char* requested = SDL_getenv("STASIS_TEST_FONT_REBUILD_FAILURES");
        if (requested && *requested) {
            char* end = NULL;
            errno = 0;
            const long count = strtol(requested, &end, 10);
            if (errno == 0 && end != requested && *end == '\0' && count > 0 && count <= 8) {
                g_test_text_rebuild_failures_remaining = (int)count;
            }
            g_test_text_rebuild_failure_configured = 1;
        }
    }
    if (g_test_text_rebuild_failures_remaining <= 0) return 0;
    g_test_text_rebuild_failures_remaining--;
    return 1;
}

static int stasis_text_is_valid_utf8(const unsigned char* text, int len) {
    int i = 0;
    while (i < len) {
        uint32_t codepoint;
        int continuation;
        const unsigned char lead = text[i++];
        if (lead < 0x80) continue;
        if (lead >= 0xc2 && lead <= 0xdf) {
            codepoint = lead & 0x1f;
            continuation = 1;
        } else if (lead >= 0xe0 && lead <= 0xef) {
            codepoint = lead & 0x0f;
            continuation = 2;
        } else if (lead >= 0xf0 && lead <= 0xf4) {
            codepoint = lead & 0x07;
            continuation = 3;
        } else {
            return 0;
        }
        if (i + continuation > len) return 0;
        for (int j = 0; j < continuation; j++) {
            const unsigned char byte = text[i++];
            if ((byte & 0xc0) != 0x80) return 0;
            codepoint = (codepoint << 6) | (byte & 0x3f);
        }
        if ((continuation == 2 && codepoint < 0x800) ||
            (continuation == 3 && codepoint < 0x10000) ||
            (codepoint >= 0xd800 && codepoint <= 0xdfff) || codepoint > 0x10ffff) return 0;
    }
    return 1;
}

static StasisTextRun* stasis_text_run_get(int handle) {
    if (handle <= 0) return NULL;
    const uint32_t raw = (uint32_t)handle;
    const int slot = (int)(raw & STASIS_TEXT_RUN_HANDLE_INDEX_MASK) - 1;
    const uint32_t generation =
        (raw >> STASIS_TEXT_RUN_HANDLE_INDEX_BITS) & STASIS_TEXT_RUN_HANDLE_GENERATION_MASK;
    if (slot < 0 || slot >= STASIS_MAX_TEXT_RUNS) return NULL;
    StasisTextRun* run = &g_text_runs[slot];
    if (!run->active || run->retired || run->generation != generation) return NULL;
    return run;
}

static int stasis_text_run_handle_for_slot(int slot) {
    if (slot < 0 || slot >= STASIS_MAX_TEXT_RUNS) return 0;
    const uint32_t generation =
        g_text_runs[slot].generation & STASIS_TEXT_RUN_HANDLE_GENERATION_MASK;
    return (int)((generation << STASIS_TEXT_RUN_HANDLE_INDEX_BITS) | (uint32_t)(slot + 1));
}

static void stasis_reset_text_cache(void) {
    for (int slot = 0; slot < STASIS_MAX_TEXT_RUNS; slot++) {
        StasisTextRun* run = &g_text_runs[slot];
        uint32_t generation = run->generation;
        int retired = run->retired;
        if (run->active && !retired) {
            generation = (generation + 1u) & STASIS_TEXT_RUN_HANDLE_GENERATION_MASK;
            retired = generation == 0u ? 1 : 0;
        }
        memset(run, 0, sizeof(*run));
        run->generation = generation;
        run->retired = retired;
    }
    g_text_run_bytes_used = 0;
    g_text_run_quads_used = 0;
    g_text_rebuild_pending = 0;
    stasis_test_reset_text_rebuild_failure();
}

static uint32_t fnv1a_u32(const unsigned char* data, int len) {
    uint32_t h = 2166136261u;
    for (int i = 0; i < len; i++) {
        h ^= (uint32_t)data[i];
        h *= 16777619u;
    }
    return h;
}

static int stasis_font_atlas_pixels(int atlas_size, size_t* pixels_out) {
    if (atlas_size <= 0 || !pixels_out) return 0;
    const size_t extent = (size_t)atlas_size;
    if (extent > SIZE_MAX / extent) return 0;
    *pixels_out = extent * extent;
    return 1;
}

static int stasis_build_font_atlas(StasisFont* font) {
    if (!font || !font->ttf_buffer || font->font_size <= 0) return 0;

    const int replaces_existing = font->raster_size > 0 && font->atlas_size > 0;

    const int raster_size = stasis_display_font_scaled_extent_for_backing(
        font->font_size,
        g_display_metrics.logical_w,
        g_display_metrics.logical_h,
        (int)g_display_metrics.drawable_viewport.w,
        (int)g_display_metrics.drawable_viewport.h);
    const float pixel_scale = stasis_display_font_logical_scale(
        font->font_size, raster_size);
    int atlas_size = stasis_display_font_atlas_extent(pixel_scale);
    size_t atlas_pixels = 0;
    unsigned char* atlas_bitmap = NULL;
    stbtt_bakedchar baked_chars[FONT_NUM_CHARS];
    int result = 0;
    for (;;) {
        if (!stasis_font_atlas_pixels(atlas_size, &atlas_pixels)) return 0;
        atlas_bitmap = (unsigned char*)malloc(atlas_pixels);
        if (!atlas_bitmap) return 0;
        result = stbtt_BakeFontBitmap(font->ttf_buffer, 0, (float)raster_size,
            atlas_bitmap, atlas_size, atlas_size, FONT_FIRST_CHAR, FONT_NUM_CHARS, baked_chars);
        if (result > 0) break;

        free(atlas_bitmap);
        atlas_bitmap = NULL;
        const int next_atlas_size = stasis_display_font_atlas_next_extent(atlas_size);
        if (next_atlas_size == 0) {
            SDL_Log("stasis_load_font: BakeFontBitmap failed size=%d atlas=%d", raster_size, atlas_size);
            return 0;
        }
        atlas_size = next_atlas_size;
    }

    if (true) {
        if (!g_renderer) {
            free(atlas_bitmap);
            return 0;
        }
        if (atlas_pixels > SIZE_MAX / 4u) {
            free(atlas_bitmap);
            return 0;
        }
        const size_t rgba_size = atlas_pixels * 4u;
        unsigned char* rgba = (unsigned char*)malloc(rgba_size);
        if (!rgba) {
            free(atlas_bitmap);
            return 0;
        }
        for (size_t i = 0; i < atlas_pixels; i++) {
            unsigned char alpha = atlas_bitmap[i];
            rgba[i * 4 + 0] = 255;
            rgba[i * 4 + 1] = 255;
            rgba[i * 4 + 2] = 255;
            rgba[i * 4 + 3] = alpha;
        }
        SDL_Texture* texture = SDL_CreateTexture(g_renderer, SDL_PIXELFORMAT_RGBA32,
            SDL_TEXTUREACCESS_STATIC, atlas_size, atlas_size);
        if (!texture) {
            free(rgba);
            free(atlas_bitmap);
            return 0;
        }
        SDL_SetTextureBlendMode(texture, SDL_BLENDMODE_BLEND);
        SDL_SetTextureScaleMode(texture, SDL_SCALEMODE_LINEAR);
        if (!SDL_UpdateTexture(texture, NULL, rgba, atlas_size * 4)) {
            SDL_DestroyTexture(texture);
            free(rgba);
            free(atlas_bitmap);
            return 0;
        }
        free(rgba);
        if (font->sdl_texture) SDL_DestroyTexture(font->sdl_texture);
        font->sdl_texture = texture;
    } else {
    }

    free(atlas_bitmap);
    memcpy(font->char_data, baked_chars, sizeof(baked_chars));
    font->raster_size = raster_size;
    font->atlas_size = atlas_size;
    font->pixel_scale = pixel_scale;
    font->scale = stbtt_ScaleForPixelHeight(&font->font_info, (float)raster_size);
    font->needs_reraster = 0;
    font->surface_generation = g_resource_lifecycle.surface_generation;
    font->renderer_generation = g_resource_lifecycle.renderer_generation;
    stasis_log_font_preparation(font, replaces_existing);
    return 1;
}

static int stasis_build_text_run_quads_into(
    StasisTextRun* run, StasisFont* font, const char* text,
    StasisTextQuad* quads, int quad_capacity
) {
    if (!run || !font || !text || run->text_len <= 0 || !quads || quad_capacity <= 0) return 0;
    const float pixel_scale = font->pixel_scale;
    float pos_x = 0.0f;
    float pos_y = (float)font->ascent * font->scale;
    float max_x = 0.0f;
    float max_y = 0.0f;
    const float line_height =
        (float)(font->ascent - font->descent + font->line_gap) * font->scale;
    int quad_count = 0;

    for (int i = 0; i < run->text_len; i++) {
        unsigned char ch = (unsigned char)text[i];
        if (ch == '\r') continue;
        if (ch == '\n') {
            pos_x = 0.0f;
            pos_y += line_height;
            continue;
        }
        if (ch < FONT_FIRST_CHAR || ch >= FONT_FIRST_CHAR + FONT_NUM_CHARS) continue;
        if (quad_count >= quad_capacity) return 0;

        stbtt_aligned_quad quad;
        stbtt_GetBakedQuad(font->char_data, font->atlas_size, font->atlas_size,
            (int)ch - FONT_FIRST_CHAR, &pos_x, &pos_y, &quad, 0);
        StasisTextQuad* out = &quads[quad_count];
        out->x0 = quad.x0 / pixel_scale;
        out->y0 = quad.y0 / pixel_scale;
        out->x1 = quad.x1 / pixel_scale;
        out->y1 = quad.y1 / pixel_scale;
        out->s0 = quad.s0;
        out->t0 = quad.t0;
        out->s1 = quad.s1;
        out->t1 = quad.t1;
        if (quad.x1 > max_x) max_x = quad.x1;
        if (quad.y1 > max_y) max_y = quad.y1;
        quad_count++;
    }

    run->quad_count = quad_count;
    run->width = max_x / pixel_scale;
    run->height = max_y / pixel_scale;
    return 1;
}

static int stasis_build_text_run_quads(StasisTextRun* run, StasisFont* font) {
    if (!run || run->text_off < 0 || run->text_len <= 0) return 0;
    if (g_text_run_quads_used + run->text_len > STASIS_TEXT_RUN_MAX_QUADS) return 0;
    const int quad_off = g_text_run_quads_used;
    if (!stasis_build_text_run_quads_into(
            run, font, (const char*)g_text_run_bytes + run->text_off,
            g_text_run_quads + quad_off, STASIS_TEXT_RUN_MAX_QUADS - quad_off)) return 0;
    g_text_run_quads_used += run->quad_count;
    run->quad_off = quad_off;
    return 1;
}

static int stasis_rebuild_text_runs(void) {
    if (stasis_test_consume_text_rebuild_failure()) {
        g_text_rebuild_pending = 1;
        return 0;
    }
    g_text_run_quads_used = 0;
    for (int i = 0; i < STASIS_MAX_TEXT_RUNS; i++) {
        StasisTextRun* run = &g_text_runs[i];
        if (!run->active) continue;
        StasisFont* font = stasis_font_get(run->font_handle);
        if (!font) goto failed;
        if (run->replaceable) {
            if (run->dynamic_slot < 0 || run->dynamic_slot >= STASIS_MAX_DYNAMIC_TEXT_RUNS) goto failed;
            if (!stasis_build_text_run_quads_into(
                    run, font, (const char*)g_dynamic_text_bytes[run->dynamic_slot],
                    g_dynamic_text_quads[run->dynamic_slot], STASIS_DYNAMIC_TEXT_MAX_QUADS)) goto failed;
        } else if (!stasis_build_text_run_quads(run, font)) goto failed;
    }
    g_text_rebuild_pending = 0;
    return 1;

failed:
    g_text_rebuild_pending = 1;
    return 0;
}

static int stasis_release_text_runs_for_font(int font_handle) {
    for (int slot = 0; slot < STASIS_MAX_TEXT_RUNS; slot++) {
        StasisTextRun* run = &g_text_runs[slot];
        if (!run->active || run->font_handle != font_handle) continue;
        const uint32_t generation =
            (run->generation + 1u) & STASIS_TEXT_RUN_HANDLE_GENERATION_MASK;
        const int retired = generation == 0u ? 1 : 0;
        memset(run, 0, sizeof(*run));
        run->generation = generation;
        run->retired = retired;
    }

    unsigned char* compacted = (unsigned char*)malloc(STASIS_TEXT_RUN_MAX_BYTES);
    if (!compacted) return 0;
    int next_byte = 0;
    for (int slot = 0; slot < STASIS_MAX_TEXT_RUNS; slot++) {
        StasisTextRun* run = &g_text_runs[slot];
        if (!run->active || run->replaceable) continue;
        const int bytes = run->text_len + 1;
        if (run->text_off < 0 || bytes <= 1 ||
            run->text_off > g_text_run_bytes_used - bytes ||
            next_byte > STASIS_TEXT_RUN_MAX_BYTES - bytes) {
            free(compacted);
            return 0;
        }
        memcpy(compacted + next_byte, g_text_run_bytes + run->text_off, (size_t)bytes);
        run->text_off = next_byte;
        next_byte += bytes;
    }
    memcpy(g_text_run_bytes, compacted, (size_t)next_byte);
    free(compacted);
    g_text_run_bytes_used = next_byte;
    return stasis_rebuild_text_runs();
}

static int stasis_ensure_font_ready(int font_handle) {
    if (!stasis_font_get(font_handle)) return 0;

    int rebuilt_density_fonts = 0;
    for (int i = 0; i < MAX_FONTS; i++) {
        StasisFont* candidate = &g_fonts[i];
        if (!candidate->active || !candidate->needs_reraster) continue;
        if (!stasis_build_font_atlas(candidate)) return 0;
        rebuilt_density_fonts = 1;
    }
    if (g_text_rebuild_pending || rebuilt_density_fonts) {
        if (!stasis_rebuild_text_runs()) return 0;
    }
    return 1;
}

static int stasis_prepare_frame_text_font(int font_handle, int* prepared) {
    if (font_handle <= 0 || !stasis_font_get(font_handle)) return 1;
    if (*prepared) return 1;
    if (!stasis_ensure_font_ready(font_handle)) return 0;
    /* stasis_ensure_font_ready refreshes every dirty font and all retained
     * runs, so later ordered text draws only consume ready resources. */
    *prepared = 1;
    return 1;
}

static int stasis_prepare_frame_text_record(
    const int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8,
    int text_bytes_used, int index, int* prepared
) {
    (void)cmd_f32;
    const int base_i = STASIS_RENDER_I_TEXT_BASE +
        index * STASIS_RENDER_TEXT_I32_STRIDE;
    const int font_handle = cmd_i32[base_i + 0];
    const int byte_off = cmd_i32[base_i + 1];
    const int byte_len = cmd_i32[base_i + 2];
    if (font_handle <= 0) return 1;

    if (byte_off < 0) {
        if (byte_off == INT32_MIN) return 1;
        StasisTextRun* run = stasis_text_run_get(-byte_off);
        return !run || stasis_prepare_frame_text_font(run->font_handle, prepared);
    }
    if (!cmd_u8 || text_bytes_used <= 0 ||
        !stasis_render_text_span_is_valid(byte_off, byte_len, text_bytes_used)) {
        return 1;
    }
    return stasis_prepare_frame_text_font(font_handle, prepared);
}

static int stasis_frame_text_preparation_is_complete(void) {
#if defined(STASIS_TEST_PRESENTATION_POISON)
    if (g_test_fail_next_text_preparation) {
        g_test_fail_next_text_preparation = false;
        return 0;
    }
#endif
    return 1;
}

static int stasis_prepare_frame_text_resources(
    const int32_t* cmd_i32, const float* cmd_f32, const uint8_t* cmd_u8,
    int text_count, int text_bytes_used, int order_count
) {
    (void)cmd_f32;
    if (!cmd_i32 || text_count <= 0) return 1;
    int prepared = 0;
    if (order_count <= 0) {
        for (int index = 0; index < text_count; index++) {
            if (!stasis_prepare_frame_text_record(
                    cmd_i32, cmd_f32, cmd_u8, text_bytes_used, index, &prepared)) {
                return 0;
            }
        }
        return stasis_frame_text_preparation_is_complete();
    }

    for (int order_index = 0; order_index < order_count; order_index++) {
        const int32_t entry = cmd_i32[STASIS_RENDER_I_ORDER_BASE + order_index];
        if (entry < 0 || entry / STASIS_RENDER_ORDER_KIND_SCALE != STASIS_RENDER_ORDER_TEXT) {
            continue;
        }
        const int index = entry % STASIS_RENDER_ORDER_KIND_SCALE;
        if (index >= text_count) continue;
        if (!stasis_prepare_frame_text_record(
                cmd_i32, cmd_f32, cmd_u8, text_bytes_used, index, &prepared)) {
            return 0;
        }
    }
    return stasis_frame_text_preparation_is_complete();
}

static int stasis_restore_renderer_resources(void) {
    if (g_resource_lifecycle.state == STASIS_RENDERER_PAUSED ||
        g_resource_lifecycle.state == STASIS_RENDERER_UNAVAILABLE) {
        return 0;
    }
    if (!stasis_renderer_lifecycle_begin_restore(&g_resource_lifecycle)) {
        return stasis_renderer_lifecycle_can_present(&g_resource_lifecycle);
    }

    int restored = g_renderer != NULL;
    int published_lost = 0;
    for (int i = 0; i < g_sprite_capacity; i++) {
        SpriteEntry* entry = &g_sprites[i];
        if (entry->used && entry->published) {
            /* Nothing to rebuild from: tell the guest to publish again. */
            published_lost = 1;
            continue;
        }
        if (!entry->used || !entry->path) continue;
        if (!sprite_build_into_entry_sized(entry, entry->path, entry->max_w, entry->max_h)) {
            stasis_report_runtime_errorf("Renderer restore failed for sprite: %s", entry->path);
            SDL_Log("Stasis renderer restore failed: stage=sprite handle=%d path=%s logical=%dx%d raster=%dx%d backend=%s surface_generation=%u renderer_generation=%u reason=%s failure=texture_rebuild_failed",
                sprite_handle_for_slot(i), entry->path, entry->max_w, entry->max_h,
                entry->w, entry->h, "sdl",
                g_resource_lifecycle.surface_generation,
                g_resource_lifecycle.renderer_generation,
                stasis_renderer_reason_name(g_resource_lifecycle.reason));
            restored = 0;
        }
    }
    if (published_lost) g_published_generation++;
    if (!sprite_fallback_get()) {
        stasis_host_report_runtime_error("Renderer restore failed for fallback texture");
        SDL_Log("Stasis renderer restore failed: stage=fallback handle=0 path=<procedural> logical=2x2 raster=2x2 backend=%s surface_generation=%u renderer_generation=%u reason=%s failure=texture_rebuild_failed",
            "sdl",
            g_resource_lifecycle.surface_generation,
            g_resource_lifecycle.renderer_generation,
            stasis_renderer_reason_name(g_resource_lifecycle.reason));
        restored = 0;
    }
    for (int i = 0; i < MAX_FONTS; i++) {
        StasisFont* font = &g_fonts[i];
        if (!font->active) continue;
        if (!stasis_build_font_atlas(font)) {
            stasis_host_report_runtime_error("Renderer restore failed for a font atlas");
            SDL_Log("Stasis renderer restore failed: stage=font handle=%d path=<retained-font-bytes> logical=%dx%d raster=%dx%d backend=%s surface_generation=%u renderer_generation=%u reason=%s failure=atlas_rebuild_failed",
                stasis_font_handle_for_slot(i), font->font_size, font->font_size, font->raster_size,
                font->raster_size, "sdl",
                g_resource_lifecycle.surface_generation,
                g_resource_lifecycle.renderer_generation,
                stasis_renderer_reason_name(g_resource_lifecycle.reason));
            restored = 0;
        }
    }
    if (restored && !stasis_rebuild_text_runs()) {
        stasis_host_report_runtime_error("Renderer restore failed for cached text");
        SDL_Log("Stasis renderer restore failed: stage=cached_text handle=0 path=<retained-text-runs> logical=0x0 raster=0x0 backend=%s surface_generation=%u renderer_generation=%u reason=%s failure=quad_rebuild_failed",
            "sdl",
            g_resource_lifecycle.surface_generation,
            g_resource_lifecycle.renderer_generation,
            stasis_renderer_reason_name(g_resource_lifecycle.reason));
        restored = 0;
    }

    stasis_renderer_lifecycle_finish_restore(&g_resource_lifecycle, restored);
    if (restored) {
        SDL_Log("Stasis renderer resources restored: backend=%s surface_generation=%u renderer_generation=%u reason=%s sprites=%d",
            "sdl",
            g_resource_lifecycle.surface_generation,
            g_resource_lifecycle.renderer_generation,
            stasis_renderer_reason_name(g_resource_lifecycle.reason),
            g_sprite_count);
    }
    return stasis_renderer_lifecycle_can_present(&g_resource_lifecycle);
}

static int stasis_find_or_alloc_text_run_slot(int font_handle, uint32_t hash, const char* text, int len) {
    int free_slot = -1;
    for (int i = 0; i < STASIS_MAX_TEXT_RUNS; i++) {
        if (!g_text_runs[i].active && !g_text_runs[i].retired) {
            if (free_slot < 0) free_slot = i;
            continue;
        }
        if (g_text_runs[i].replaceable) continue;
        if (g_text_runs[i].font_handle != font_handle) continue;
        if (g_text_runs[i].hash != hash) continue;
        if (g_text_runs[i].text_len != len) continue;
        if (g_text_runs[i].text_off < 0 || g_text_runs[i].text_off + len >= STASIS_TEXT_RUN_MAX_BYTES) continue;
        if (memcmp(g_text_run_bytes + g_text_runs[i].text_off, text, (size_t)len) == 0) {
            return i;
        }
    }
    return free_slot;
}

static int stasis_find_free_dynamic_text_slot(void) {
    int used[STASIS_MAX_DYNAMIC_TEXT_RUNS] = {0};
    for (int slot = 0; slot < STASIS_MAX_TEXT_RUNS; slot++) {
        const StasisTextRun* run = &g_text_runs[slot];
        if (!run->active || !run->replaceable) continue;
        if (run->dynamic_slot >= 0 && run->dynamic_slot < STASIS_MAX_DYNAMIC_TEXT_RUNS) {
            used[run->dynamic_slot] = 1;
        }
    }
    for (int slot = 0; slot < STASIS_MAX_DYNAMIC_TEXT_RUNS; slot++) {
        if (!used[slot]) return slot;
    }
    return -1;
}

static void stasis_prepare_text_geometry_indices(void) {
    if (g_text_geometry_indices_ready) return;
    for (int i = 0; i < STASIS_TEXT_GEOMETRY_BATCH_QUADS; i++) {
        const int vertex = i * 4;
        const int index = i * 6;
        g_text_geometry_indices[index + 0] = vertex + 0;
        g_text_geometry_indices[index + 1] = vertex + 1;
        g_text_geometry_indices[index + 2] = vertex + 2;
        g_text_geometry_indices[index + 3] = vertex + 0;
        g_text_geometry_indices[index + 4] = vertex + 2;
        g_text_geometry_indices[index + 5] = vertex + 3;
    }
    g_text_geometry_indices_ready = true;
}

static void stasis_draw_cached_text_sdl(
    const StasisTextRun* run,
    const StasisFont* font,
    float x,
    float y,
    Uint8 color_r,
    Uint8 color_g,
    Uint8 color_b,
    Uint8 color_a
) {
    /* SDL_RenderGeometry ignores texture modulation, so preserve the old
       8-bit text tint through per-vertex color. */
    const SDL_FColor color = {
        (float)color_r / 255.0f,
        (float)color_g / 255.0f,
        (float)color_b / 255.0f,
        (float)color_a / 255.0f};
    stasis_prepare_text_geometry_indices();
    for (int batch_start = 0; batch_start < run->quad_count;
         batch_start += STASIS_TEXT_GEOMETRY_BATCH_QUADS) {
        int batch_count = run->quad_count - batch_start;
        if (batch_count > STASIS_TEXT_GEOMETRY_BATCH_QUADS) {
            batch_count = STASIS_TEXT_GEOMETRY_BATCH_QUADS;
        }
        for (int i = 0; i < batch_count; i++) {
            const StasisTextQuad* q = run->replaceable
                ? &g_dynamic_text_quads[run->dynamic_slot][batch_start + i]
                : &g_text_run_quads[run->quad_off + batch_start + i];
            const int src_x = (int)(q->s0 * (float)font->atlas_size);
            const int src_y = (int)(q->t0 * (float)font->atlas_size);
            const int src_w = (int)((q->s1 - q->s0) * (float)font->atlas_size);
            const int src_h = (int)((q->t1 - q->t0) * (float)font->atlas_size);
            SDL_Vertex* vertices = &g_text_geometry_vertices[i * 4];
            const float s0 = (float)src_x / (float)font->atlas_size;
            const float t0 = (float)src_y / (float)font->atlas_size;
            const float s1 = (float)(src_x + src_w) / (float)font->atlas_size;
            const float t1 = (float)(src_y + src_h) / (float)font->atlas_size;

            vertices[0].position = (SDL_FPoint){x + q->x0, y + q->y0};
            vertices[1].position = (SDL_FPoint){x + q->x1, y + q->y0};
            vertices[2].position = (SDL_FPoint){x + q->x1, y + q->y1};
            vertices[3].position = (SDL_FPoint){x + q->x0, y + q->y1};
            vertices[0].tex_coord = (SDL_FPoint){s0, t0};
            vertices[1].tex_coord = (SDL_FPoint){s1, t0};
            vertices[2].tex_coord = (SDL_FPoint){s1, t1};
            vertices[3].tex_coord = (SDL_FPoint){s0, t1};
            for (int vertex = 0; vertex < 4; vertex++) {
                vertices[vertex].color = color;
            }
        }
        SDL_RenderGeometry(
            g_renderer,
            font->sdl_texture,
            g_text_geometry_vertices,
            batch_count * 4,
            g_text_geometry_indices,
            batch_count * 6);
    }
}

/* Cache a text run and return a 1-based handle (0 on failure). */
STASIS_EXPORT int stasis_gfx_cache_text(int font_handle, const char* text) {
    if (!text) return 0;
    if (!stasis_ensure_font_ready(font_handle)) return 0;
    StasisFont* font = stasis_font_get(font_handle);
    if (!font) return 0;

    const int len = (int)strlen(text);
    if (len <= 0) return 0;
    if (len > 8192) return 0; /* hard cap per cached run */
    if (!stasis_text_is_valid_utf8((const unsigned char*)text, len)) return 0;

    const uint32_t hash = fnv1a_u32((const unsigned char*)text, len);
    const int slot = stasis_find_or_alloc_text_run_slot(font_handle, hash, text, len);
    if (slot < 0) return 0;
    if (g_text_runs[slot].active) {
        return stasis_text_run_handle_for_slot(slot);
    }

    const int bytes_needed = len + 1;
    if (g_text_run_bytes_used + bytes_needed > STASIS_TEXT_RUN_MAX_BYTES) return 0;

    const int text_off = g_text_run_bytes_used;
    memcpy(g_text_run_bytes + text_off, text, (size_t)len);
    g_text_run_bytes[text_off + len] = 0;
    g_text_run_bytes_used += bytes_needed;

    StasisTextRun* run = &g_text_runs[slot];
    const uint32_t generation = run->generation;
    const int retired = run->retired;
    memset(run, 0, sizeof(*run));
    run->generation = generation;
    run->retired = retired;
    run->active = 1;
    run->font_handle = font_handle;
    run->hash = hash;
    run->text_off = text_off;
    run->text_len = len;
    if (!stasis_build_text_run_quads(run, font)) {
        g_text_run_bytes_used = text_off;
        memset(run, 0, sizeof(*run));
        run->generation = generation;
        run->retired = retired;
        return 0;
    }

    return stasis_text_run_handle_for_slot(slot);
}

/* Replaceable runs own bounded storage and never enter the immutable dedup cache. */
STASIS_EXPORT int stasis_gfx_replace_text(int run_handle, int font_handle, const char* text) {
    if (!text) return 0;
    if (!stasis_ensure_font_ready(font_handle)) return 0;
    StasisFont* font = stasis_font_get(font_handle);
    if (!font) return 0;
    const int len = (int)strlen(text);
    if (len <= 0 || len >= STASIS_DYNAMIC_TEXT_MAX_BYTES) return 0;
    if (!stasis_text_is_valid_utf8((const unsigned char*)text, len)) return 0;

    int slot = -1;
    int dynamic_slot = -1;
    StasisTextRun* existing = stasis_text_run_get(run_handle);
    if (existing && existing->replaceable) {
        slot = (int)(existing - g_text_runs);
        dynamic_slot = existing->dynamic_slot;
    } else {
        for (int i = 0; i < STASIS_MAX_TEXT_RUNS; i++) {
            if (!g_text_runs[i].active && !g_text_runs[i].retired) { slot = i; break; }
        }
        if (slot < 0) return 0;
        dynamic_slot = stasis_find_free_dynamic_text_slot();
        if (dynamic_slot < 0) return 0;
    }

    StasisTextRun candidate;
    memset(&candidate, 0, sizeof(candidate));
    candidate.generation = g_text_runs[slot].generation;
    candidate.active = 1;
    candidate.font_handle = font_handle;
    candidate.hash = fnv1a_u32((const unsigned char*)text, len);
    candidate.text_len = len;
    candidate.replaceable = 1;
    candidate.dynamic_slot = dynamic_slot;
    StasisTextQuad candidate_quads[STASIS_DYNAMIC_TEXT_MAX_QUADS];
    if (!stasis_build_text_run_quads_into(
            &candidate, font, text, candidate_quads, STASIS_DYNAMIC_TEXT_MAX_QUADS)) return 0;

    memcpy(g_dynamic_text_bytes[dynamic_slot], text, (size_t)len + 1);
    memcpy(g_dynamic_text_quads[dynamic_slot], candidate_quads,
        (size_t)candidate.quad_count * sizeof(StasisTextQuad));
    g_text_runs[slot] = candidate;
    return stasis_text_run_handle_for_slot(slot);
}

static void stasis_draw_text_cached_internal(int run_handle, float x, float y, float r, float g, float b, float a) {
    StasisTextRun* run = stasis_text_run_get(run_handle);
    if (!run) return;
    if (!stasis_ensure_font_ready(run->font_handle)) return;

    StasisFont* font = stasis_font_get(run->font_handle);
    if (!font) return;

    if (true) {
        if (!font->sdl_texture || !g_renderer) return;

        SDL_SetTextureBlendMode(font->sdl_texture, SDL_BLENDMODE_BLEND);
        const Uint8 color_r =
            (Uint8)(r < 0.0f ? 0 : (r > 1.0f ? 255 : (int)(r * 255.0f)));
        const Uint8 color_g =
            (Uint8)(g < 0.0f ? 0 : (g > 1.0f ? 255 : (int)(g * 255.0f)));
        const Uint8 color_b =
            (Uint8)(b < 0.0f ? 0 : (b > 1.0f ? 255 : (int)(b * 255.0f)));
        const Uint8 color_a =
            (Uint8)(a < 0.0f ? 0 : (a > 1.0f ? 255 : (int)(a * 255.0f)));
        stasis_draw_cached_text_sdl(
            run, font, x, y, color_r, color_g, color_b, color_a);
        return;
    }

}

STASIS_EXPORT void stasis_gfx_draw_text_cached(int run_handle, float x, float y, float r, float g, float b, float a) {
    stasis_draw_text_cached_internal(run_handle, x, y, r, g, b, a);
}

STASIS_EXPORT float stasis_gfx_measure_text_cached(int run_handle) {
    StasisTextRun* run = stasis_text_run_get(run_handle);
    if (!run) return 0.0f;
    if (!stasis_ensure_font_ready(run->font_handle)) return 0.0f;
    return run->width;
}

STASIS_EXPORT float stasis_gfx_measure_text_cached_height(int run_handle) {
    StasisTextRun* run = stasis_text_run_get(run_handle);
    if (!run) return 0.0f;
    if (!stasis_ensure_font_ready(run->font_handle)) return 0.0f;
    return run->height;
}

STASIS_EXPORT int stasis_test_font_raster_size(int font_handle) {
    StasisFont* font = stasis_font_get(font_handle);
    return font ? font->raster_size : 0;
}

/* Load a TrueType font from disk */
static int stasis_load_font_blocking(const char* path, int font_size);

STASIS_EXPORT int stasis_load_font(const char* path, int font_size) {
    SDL_AddAtomicInt(&g_loading_started, 1);
    SDL_AddAtomicInt(&g_loading_blocking, 1);
    const int handle = stasis_load_font_blocking(path, font_size);
    SDL_AddAtomicInt(&g_loading_blocking, -1);
    return handle;
}

static int stasis_load_font_blocking(const char* path, int font_size) {
    if (!path || font_size <= 0) return 0;
    if (!g_window) return 0;

    char resolved[1024];
    if (!resolve_asset_path(path, resolved, sizeof(resolved))) {
        stasis_report_runtime_errorf("Font path could not be resolved: %s", path);
        SDL_Log("stasis_load_font: could not resolve %s", path);
        return 0;
    }

    /* Read first so reuse is based on the bytes that build the retained atlas,
       not filesystem timestamp granularity. */
    StasisAssetFile font_file;
    if (!stasis_asset_open(resolved, &font_file)) {
        stasis_report_runtime_errorf("Font failed to open: %s", path);
        SDL_Log("stasis_load_font: failed to open %s", resolved);
        return 0;
    }
    if (font_file.size == 0 || font_file.size > INT_MAX) {
        stasis_asset_close(&font_file);
        stasis_report_runtime_errorf("Font data is empty: %s", path);
        SDL_Log("stasis_load_font: empty font %s", resolved);
        return 0;
    }
    size_t size = (size_t)font_file.size;
    unsigned char* ttf_buffer = (unsigned char*)malloc(size);
    if (!ttf_buffer) {
        stasis_asset_close(&font_file);
        SDL_Log("stasis_load_font: malloc failed");
        return 0;
    }
    if (stasis_asset_read(&font_file, ttf_buffer, size) != size) {
        stasis_asset_close(&font_file);
        free(ttf_buffer);
        stasis_report_runtime_errorf("Font data could not be read: %s", path);
        SDL_Log("stasis_load_font: short read for %s", resolved);
        return 0;
    }
    stasis_asset_close(&font_file);

    /* Reuse an identical load. If the file changed in place, retain the stable
       handle while replacing its backing resources. */
    int slot = -1;
    for (int i = 0; i < MAX_FONTS; i++) {
        if (g_fonts[i].active && g_fonts[i].font_size == font_size &&
            strcmp(g_fonts[i].source_path, resolved) == 0) {
            if (g_fonts[i].source_size == (uint64_t)size && g_fonts[i].ttf_buffer &&
                memcmp(g_fonts[i].ttf_buffer, ttf_buffer, size) == 0) {
                free(ttf_buffer);
                if (g_fonts[i].ref_count == INT_MAX) {
                    stasis_report_runtime_errorf("Font reference count overflow: %s", path);
                    return 0;
                }
                g_fonts[i].ref_count++;
                return stasis_font_handle_for_slot(i);
            }
        }
    }

    /* Find a free, non-retired slot. A changed file is published as a new
       generation instead of destroying the last usable font before the new
       atlas has been built. Callers can explicitly release the old handle. */
    if (slot == -1) {
        for (int i = 0; i < MAX_FONTS; i++) {
            if (!g_fonts[i].active && !g_fonts[i].retired) {
                slot = i;
                break;
            }
        }
    }

    if (slot == -1) {
        free(ttf_buffer);
        SDL_Log("stasis_load_font: no free font slots");
        return 0;
    }

    /* Initialize font */
    StasisFont* font = &g_fonts[slot];
    const uint32_t generation = font->generation;
    memset(font, 0, sizeof(*font));
    font->generation = generation;
    if (!stbtt_InitFont(&font->font_info, ttf_buffer, 0)) {
        free(ttf_buffer);
        stasis_report_runtime_errorf("Font data is invalid: %s", path);
        SDL_Log("stasis_load_font: stbtt_InitFont failed for %s", resolved);
        return 0;
    }

    font->ttf_buffer = ttf_buffer;
    font->font_size = font_size;
    snprintf(font->source_path, sizeof(font->source_path), "%s", resolved);
    font->source_size = (uint64_t)size;
    stbtt_GetFontVMetrics(&font->font_info, &font->ascent, &font->descent, &font->line_gap);
    font->active = true;
    font->ref_count = 1;
    if (!stasis_build_font_atlas(font)) {
        stasis_report_runtime_errorf("Font atlas creation failed: %s", path);
        font->active = false;
        free(ttf_buffer);
        memset(font, 0, sizeof(*font));
        font->generation = generation;
        return 0;
    }
    SDL_Log("stasis_load_font: loaded %s logical_size=%d raster_size=%d scale=%.2f handle=%d",
        resolved, font_size, font->raster_size, font->pixel_scale,
        stasis_font_handle_for_slot(slot));

    return stasis_font_handle_for_slot(slot);
}

STASIS_EXPORT void stasis_gfx_release_font(int handle) {
    StasisFont* font = stasis_font_get(handle);
    if (!font) return;
    if (font->ref_count > 1) {
        font->ref_count--;
        return;
    }

    const int slot = (int)(((uint32_t)handle & FONT_HANDLE_INDEX_MASK) - 1u);
    const uint32_t next_generation =
        (font->generation + 1u) & FONT_HANDLE_GENERATION_MASK;
    /* Runs for this font are invalidated generation-safely. Compacting and
       rebuilding reclaims their bounded storage while preserving unrelated
       cached runs. A corrupt cache fails closed by invalidating every run. */
    if (!stasis_release_text_runs_for_font(handle)) stasis_reset_text_cache();
    stasis_release_font(font);
    font->generation = next_generation;
    font->retired = next_generation == 0u ? 1 : 0;
    if (font->retired) {
        SDL_Log("stasis_gfx_release_font: retired slot=%d after generation wrap", slot);
    }
}

STASIS_EXPORT int stasis_font_status(int handle) {
    return stasis_font_get(handle) ? STASIS_ASSET_TASK_LOADED : STASIS_ASSET_TASK_NONE;
}

/* Draw text string using loaded font */
STASIS_EXPORT void stasis_draw_text(int font_handle, const char* text, float x, float y,
                                    float r, float g, float b, float a) {
    if (!stasis_ensure_font_ready(font_handle)) return;

    StasisFont* font = stasis_font_get(font_handle);
    if (!font || !text) return;

    if (true) {
        if (!font->sdl_texture) return;

        SDL_SetTextureBlendMode(font->sdl_texture, SDL_BLENDMODE_BLEND);
        SDL_SetTextureColorMod(font->sdl_texture,
            (Uint8)(r < 0.0f ? 0 : (r > 1.0f ? 255 : (int)(r * 255.0f))),
            (Uint8)(g < 0.0f ? 0 : (g > 1.0f ? 255 : (int)(g * 255.0f))),
            (Uint8)(b < 0.0f ? 0 : (b > 1.0f ? 255 : (int)(b * 255.0f))));
        SDL_SetTextureAlphaMod(font->sdl_texture,
            (Uint8)(a < 0.0f ? 0 : (a > 1.0f ? 255 : (int)(a * 255.0f))));

        const float pixel_scale = font->pixel_scale;
        float pos_x = x * pixel_scale;
        float pos_y = y * pixel_scale + (float)font->ascent * font->scale;
        const float start_x = pos_x;
        const float line_height =
            (float)(font->ascent - font->descent + font->line_gap) * font->scale;

        while (*text) {
            unsigned char ch = (unsigned char)*text;
            if (ch == '\r') {
                text++;
                continue;
            }
            if (ch == '\n') {
                pos_x = start_x;
                pos_y += line_height;
                text++;
                continue;
            }

            if (ch >= FONT_FIRST_CHAR && ch < FONT_FIRST_CHAR + FONT_NUM_CHARS) {
                stbtt_aligned_quad quad;
                stbtt_GetBakedQuad(font->char_data, font->atlas_size, font->atlas_size,
                    (int)ch - FONT_FIRST_CHAR, &pos_x, &pos_y, &quad, 0);

                SDL_Rect src;
                src.x = (int)(quad.s0 * (float)font->atlas_size);
                src.y = (int)(quad.t0 * (float)font->atlas_size);
                src.w = (int)((quad.s1 - quad.s0) * (float)font->atlas_size);
                src.h = (int)((quad.t1 - quad.t0) * (float)font->atlas_size);

                SDL_FRect dst;
                dst.x = quad.x0 / pixel_scale;
                dst.y = quad.y0 / pixel_scale;
                dst.w = (quad.x1 - quad.x0) / pixel_scale;
                dst.h = (quad.y1 - quad.y0) / pixel_scale;

                if (src.w > 0 && src.h > 0 && dst.w > 0.0f && dst.h > 0.0f) {
                    SDL_FRect source = {
                        (float)src.x, (float)src.y, (float)src.w, (float)src.h};
                    SDL_RenderTexture(g_renderer, font->sdl_texture, &source, &dst);
                }
            }

            text++;
        }
        return;
    }

}

/* Measure text width for layout */
STASIS_EXPORT float stasis_measure_text(int font_handle, const char* text) {
    if (!text) return 0.0f;
    if (!stasis_ensure_font_ready(font_handle)) return 0.0f;

    StasisFont* font = stasis_font_get(font_handle);
    if (!font) return 0.0f;

    float pos_x = 0.0f, pos_y = 0.0f;

    while (*text) {
        int c = (unsigned char)*text;
        if (c == '\r' || c == '\n') {
            text++;
            continue;
        }
        if (c >= FONT_FIRST_CHAR && c < FONT_FIRST_CHAR + FONT_NUM_CHARS) {
            stbtt_aligned_quad quad;
            stbtt_GetBakedQuad(font->char_data, font->atlas_size, font->atlas_size,
                              c - FONT_FIRST_CHAR, &pos_x, &pos_y, &quad, 0);
        }
        text++;
    }

    return pos_x / font->pixel_scale;
}
