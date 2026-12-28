#include "stasis_mobile_aot_runtime.h"
#include "stasis_platform_services.h"
#define STASIS_ASSET_PATH_READERS
#include "stasis_asset_path.h"

#include <math.h>
#include <inttypes.h>
#include <limits.h>
#include <stddef.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#if defined(_WIN32)
#include <windows.h>
#endif

#define STASIS_MOBILE_MAX_FUNCTIONS 1024
#define STASIS_MOBILE_MAX_PROFILE_FUNCTIONS 64
#define STASIS_MOBILE_MAX_PROFILE_DEPTH 256

int stasis_audio_init(int sample_rate, int channels, int target_latency_frames);
void stasis_audio_shutdown(void);
int stasis_audio_is_available(void);
int stasis_audio_get_sample_rate(void);
int stasis_audio_get_channels(void);
int stasis_audio_get_queued_frames(void);
int stasis_audio_get_underruns(void);
int stasis_audio_push_f32_interleaved(const float *samples, int frames);
int stasis_audio_load_wav(const char *path);
void stasis_audio_release(int asset_handle);
int stasis_audio_play(int asset_handle, int loop, float volume, float pan);
void stasis_audio_stop(int voice_handle);
int stasis_audio_voice_is_playing(int voice_handle);
void stasis_audio_voice_set_paused(int voice_handle, int paused);
void stasis_audio_voice_set_volume_pan(int voice_handle, float volume, float pan);
int stasis_audio_load_music(const char *path);
int stasis_audio_load_effect(const char *path);
int stasis_audio_play_music(int asset_handle, int loop, float volume);
void stasis_audio_stop_music(int asset_handle);
void stasis_audio_pause_music(int asset_handle, int paused);
void stasis_audio_set_music_volume(int asset_handle, float volume);
int stasis_audio_play_effect(int asset_handle, float volume);
int stasis_gfx_load_sprite(const char *path, int max_w, int max_h);
int stasis_gfx_create_sprite_rgba(const unsigned char *rgba, int width, int height);
int stasis_gfx_published_generation(void);
int stasis_asset_request_sprite(const char *path, int max_w, int max_h);
int stasis_asset_request_audio(const char *path);
int stasis_asset_task_poll(int task);
int stasis_asset_task_take_handle(int task);
void stasis_asset_task_cancel(int task);
void stasis_gfx_release_sprite(int handle);
void stasis_gfx_release_font(int handle);
int stasis_gfx_dump_bmp(const char *path);
int stasis_gfx_dump_png(const char *path);
int stasis_gfx_cache_text(int font, const char *text);
int stasis_gfx_replace_text(int handle, int font, const char *text);
int stasis_gfx_poll_reload(int handle);
float stasis_gfx_measure_text_cached(int handle);
float stasis_gfx_measure_text_cached_height(int handle);
int stasis_load_font(const char *path, int size);
int stasis_font_status(int handle);
float stasis_measure_text(int font, const char *text);
void stasis_sleep_ms(int ms);
int stasis_storage_load_i32(const char *scope, const char *key, int fallback);
int stasis_storage_save_i32(const char *scope, const char *key, int value);
int stasis_storage_load_ascii(const char *scope, const char *key, char *out, int capacity);
int stasis_storage_save_ascii(const char *scope, const char *key, const char *value, int length);
int stasis_clipboard_load_ascii(char *out, int capacity);
int stasis_clipboard_save_ascii(const char *value, int length);
void stasis_host_log_message(const char *message);

#if defined(STASIS_NETWORK_ENABLED) && defined(STASIS_NETWORK_CLIENT_ENABLED) && !defined(STASIS_MOBILE_LAN_CHOOSER)
#error "Host and client networking capabilities are mutually exclusive"
#endif
#if defined(STASIS_NETWORK_ENABLED) || defined(STASIS_NETWORK_CLIENT_ENABLED)
#include <stasis_network.h>
#endif

typedef union StasisScalarValue {
    int32_t i32_value;
    float f32_value;
    double f64_value;
    void *ptr;
} StasisScalarValue;

typedef struct StasisCodePtr {
    int32_t fn_id;
    int64_t code_ptr;
} StasisCodePtr;

static StasisCodePtr code_ptrs[STASIS_MOBILE_MAX_FUNCTIONS];
static size_t code_ptr_count;

typedef struct StasisProfileAggregate {
    int32_t function_id;
    const char *name;
    _Atomic uint64_t calls;
    _Atomic uint64_t inclusive_ns;
    _Atomic uint64_t exclusive_ns;
    _Atomic uint64_t max_inclusive_ns;
} StasisProfileAggregate;

typedef struct StasisProfileFrame {
    size_t aggregate_index;
    uint64_t started_ns;
    uint64_t child_ns;
} StasisProfileFrame;

static StasisProfileAggregate profile_aggregates[STASIS_MOBILE_MAX_PROFILE_FUNCTIONS];
static size_t profile_aggregate_count;
static int32_t profile_warmup_frames;
static int32_t profile_sample_frames;
static int32_t profile_frame_index;
static _Atomic int profile_enabled;
static _Thread_local StasisProfileFrame profile_stack[STASIS_MOBILE_MAX_PROFILE_DEPTH];
static _Thread_local size_t profile_stack_depth;

static uint64_t stasis_profile_now_ns(void) {
#if defined(_WIN32)
    LARGE_INTEGER counter;
    LARGE_INTEGER frequency;
    if (!QueryPerformanceCounter(&counter) || !QueryPerformanceFrequency(&frequency) ||
        frequency.QuadPart <= 0) return 0;
    return (uint64_t)(counter.QuadPart / frequency.QuadPart) * UINT64_C(1000000000) +
        (uint64_t)((counter.QuadPart % frequency.QuadPart) * UINT64_C(1000000000) /
            frequency.QuadPart);
#else
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return 0;
    return (uint64_t)now.tv_sec * UINT64_C(1000000000) + (uint64_t)now.tv_nsec;
#endif
}

static void stasis_profile_reset_samples(void) {
    size_t index;
    for (index = 0; index < profile_aggregate_count; index += 1) {
        atomic_store_explicit(&profile_aggregates[index].calls, 0, memory_order_relaxed);
        atomic_store_explicit(&profile_aggregates[index].inclusive_ns, 0, memory_order_relaxed);
        atomic_store_explicit(&profile_aggregates[index].exclusive_ns, 0, memory_order_relaxed);
        atomic_store_explicit(&profile_aggregates[index].max_inclusive_ns, 0, memory_order_relaxed);
    }
}

static void stasis_profile_reset(void) {
    atomic_store_explicit(&profile_enabled, 0, memory_order_release);
    memset(profile_aggregates, 0, sizeof(profile_aggregates));
    profile_aggregate_count = 0;
    profile_warmup_frames = 0;
    profile_sample_frames = 0;
    profile_frame_index = 0;
    profile_stack_depth = 0;
}

static size_t stasis_profile_find(int32_t function_id) {
    size_t index;
    for (index = 0; index < profile_aggregate_count; index += 1) {
        if (profile_aggregates[index].function_id == function_id) return index;
    }
    return STASIS_MOBILE_MAX_PROFILE_FUNCTIONS;
}

void stasis_jit_profile_register_function(int32_t function_id, const char *name) {
    StasisProfileAggregate *aggregate;
    if (name == NULL || stasis_profile_find(function_id) < profile_aggregate_count ||
        profile_aggregate_count >= STASIS_MOBILE_MAX_PROFILE_FUNCTIONS) return;
    aggregate = &profile_aggregates[profile_aggregate_count++];
    aggregate->function_id = function_id;
    aggregate->name = name;
}

void stasis_jit_profile_configure(int32_t warmup_frames, int32_t sample_frames) {
    profile_warmup_frames = warmup_frames < 0 ? 0 : warmup_frames;
    profile_sample_frames = sample_frames < 0 ? 0 : sample_frames;
    profile_frame_index = 0;
    profile_stack_depth = 0;
    stasis_profile_reset_samples();
    atomic_store_explicit(&profile_enabled, 0, memory_order_release);
}

void stasis_jit_profile_frame_begin(void) {
    char line[160];
    if (profile_aggregate_count == 0 || profile_sample_frames <= 0) return;
    if (profile_frame_index == profile_warmup_frames) {
        profile_stack_depth = 0;
        stasis_profile_reset_samples();
        atomic_store_explicit(&profile_enabled, 1, memory_order_release);
        snprintf(line, sizeof(line),
            "STASIS_PROFILE_START|warmup_frames=%d|sample_frames=%d|functions=%zu",
            profile_warmup_frames, profile_sample_frames, profile_aggregate_count);
        stasis_host_log_message(line);
    }
}

static void stasis_profile_report(void) {
    size_t index;
    char line[512];
    for (index = 0; index < profile_aggregate_count; index += 1) {
        StasisProfileAggregate *aggregate = &profile_aggregates[index];
        snprintf(line, sizeof(line),
            "STASIS_PROFILE|%s|%" PRIu64 "|%" PRIu64 "|%" PRIu64 "|%" PRIu64,
            aggregate->name,
            atomic_load_explicit(&aggregate->calls, memory_order_relaxed),
            atomic_load_explicit(&aggregate->inclusive_ns, memory_order_relaxed),
            atomic_load_explicit(&aggregate->exclusive_ns, memory_order_relaxed),
            atomic_load_explicit(&aggregate->max_inclusive_ns, memory_order_relaxed));
        stasis_host_log_message(line);
    }
    snprintf(line, sizeof(line), "STASIS_PROFILE_DONE|frames=%d", profile_sample_frames);
    stasis_host_log_message(line);
}

void stasis_jit_profile_frame_end(void) {
    if (profile_aggregate_count == 0 || profile_sample_frames <= 0) return;
    profile_frame_index += 1;
    if (profile_frame_index == profile_warmup_frames + profile_sample_frames) {
        atomic_store_explicit(&profile_enabled, 0, memory_order_release);
        profile_stack_depth = 0;
        stasis_profile_report();
    }
}

void stasis_jit_profile_frame_enter(int32_t function_id) {
    size_t aggregate_index;
    StasisProfileFrame *frame;
    if (!atomic_load_explicit(&profile_enabled, memory_order_acquire) ||
        profile_stack_depth >= STASIS_MOBILE_MAX_PROFILE_DEPTH) return;
    aggregate_index = stasis_profile_find(function_id);
    if (aggregate_index >= profile_aggregate_count) return;
    frame = &profile_stack[profile_stack_depth++];
    frame->aggregate_index = aggregate_index;
    frame->started_ns = stasis_profile_now_ns();
    frame->child_ns = 0;
}

void stasis_jit_profile_frame_leave(int32_t function_id) {
    StasisProfileFrame frame;
    StasisProfileAggregate *aggregate;
    uint64_t finished_ns;
    uint64_t inclusive_ns;
    uint64_t exclusive_ns;
    uint64_t observed_max;
    if (!atomic_load_explicit(&profile_enabled, memory_order_acquire) ||
        profile_stack_depth == 0) return;
    frame = profile_stack[--profile_stack_depth];
    aggregate = &profile_aggregates[frame.aggregate_index];
    if (aggregate->function_id != function_id) {
        profile_stack_depth = 0;
        return;
    }
    finished_ns = stasis_profile_now_ns();
    inclusive_ns = finished_ns >= frame.started_ns ? finished_ns - frame.started_ns : 0;
    exclusive_ns = inclusive_ns >= frame.child_ns ? inclusive_ns - frame.child_ns : 0;
    if (profile_stack_depth > 0) {
        profile_stack[profile_stack_depth - 1].child_ns += inclusive_ns;
    }
    atomic_fetch_add_explicit(&aggregate->calls, 1, memory_order_relaxed);
    atomic_fetch_add_explicit(&aggregate->inclusive_ns, inclusive_ns, memory_order_relaxed);
    atomic_fetch_add_explicit(&aggregate->exclusive_ns, exclusive_ns, memory_order_relaxed);
    observed_max = atomic_load_explicit(&aggregate->max_inclusive_ns, memory_order_relaxed);
    while (observed_max < inclusive_ns &&
        !atomic_compare_exchange_weak_explicit(
            &aggregate->max_inclusive_ns, &observed_max, inclusive_ns,
            memory_order_relaxed, memory_order_relaxed)) {}
}

int stasis_mobile_json_escape(const char *input, char *output, size_t capacity) {
    static const char hex[] = "0123456789abcdef";
    size_t out = 0;
    if (input == NULL || output == NULL || capacity == 0) return 0;
    output[0] = '\0';
    while (*input != '\0') {
        unsigned char value = (unsigned char)*input++;
        const char *escape = NULL;
        size_t escape_length = 0;
        switch (value) {
            case '"': escape = "\\\""; escape_length = 2; break;
            case '\\': escape = "\\\\"; escape_length = 2; break;
            case '\b': escape = "\\b"; escape_length = 2; break;
            case '\f': escape = "\\f"; escape_length = 2; break;
            case '\n': escape = "\\n"; escape_length = 2; break;
            case '\r': escape = "\\r"; escape_length = 2; break;
            case '\t': escape = "\\t"; escape_length = 2; break;
            default: break;
        }
        if (escape != NULL) {
            if (out + escape_length >= capacity) {
                output[0] = '\0';
                return 0;
            }
            memcpy(output + out, escape, escape_length);
            out += escape_length;
        } else if (value < 0x20) {
            if (out + 6 >= capacity) {
                output[0] = '\0';
                return 0;
            }
            output[out++] = '\\';
            output[out++] = 'u';
            output[out++] = '0';
            output[out++] = '0';
            output[out++] = hex[value >> 4];
            output[out++] = hex[value & 0x0f];
        } else {
            if (out + 1 >= capacity) {
                output[0] = '\0';
                return 0;
            }
            output[out++] = (char)value;
        }
    }
    output[out] = '\0';
    return 1;
}

static StasisHostGlobals host_globals;

void stasis_mobile_bind_host_globals(const StasisHostGlobals *globals) {
    host_globals = *globals;
}

const StasisHostGlobals *stasis_mobile_host_globals(void) {
    return &host_globals;
}

void stasis_mobile_aot_reset(void) {
    host_globals = (StasisHostGlobals){0};
    stasis_profile_reset();
    memset(code_ptrs, 0, sizeof(code_ptrs));
    code_ptr_count = 0;
    stasis_platform_service_reset();
}

void stasis_jit_register_code_ptr(int32_t fn_id, int64_t code_ptr) {
    size_t index;
    for (index = 0; index < code_ptr_count; index += 1) {
        if (code_ptrs[index].fn_id == fn_id) {
            code_ptrs[index].code_ptr = code_ptr;
            return;
        }
    }
    if (code_ptr_count >= STASIS_MOBILE_MAX_FUNCTIONS) return;
    code_ptrs[code_ptr_count++] = (StasisCodePtr){fn_id, code_ptr};
}

int64_t stasis_jit_lookup_code_ptr(int32_t fn_id) {
    size_t index;
    for (index = 0; index < code_ptr_count; index += 1) {
        if (code_ptrs[index].fn_id == fn_id) return code_ptrs[index].code_ptr;
    }
    return 0;
}

#define DECLARE_I32_CALL_TYPE(name, ...) typedef int32_t (*name)(__VA_ARGS__)
#define DECLARE_F32_CALL_TYPE(name, ...) typedef float (*name)(__VA_ARGS__)
DECLARE_I32_CALL_TYPE(I32Call0, void);
DECLARE_I32_CALL_TYPE(I32Call1, int32_t);
DECLARE_I32_CALL_TYPE(I32Call2, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call3, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call4, int32_t, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call5, int32_t, int32_t, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call6, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call7, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32Call8, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t, int32_t);
DECLARE_I32_CALL_TYPE(I32F32Call1, float);
DECLARE_I32_CALL_TYPE(I32F32Call2, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call3, float, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call4, float, float, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call5, float, float, float, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call6, float, float, float, float, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call7, float, float, float, float, float, float, float);
DECLARE_I32_CALL_TYPE(I32F32Call8, float, float, float, float, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call0, void);
DECLARE_F32_CALL_TYPE(F32Call1, float);
DECLARE_F32_CALL_TYPE(F32Call2, float, float);
DECLARE_F32_CALL_TYPE(F32Call3, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call4, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call5, float, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call6, float, float, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call7, float, float, float, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32Call8, float, float, float, float, float, float, float, float);
DECLARE_F32_CALL_TYPE(F32I32Call1, int32_t);

#define STASIS_CALL_PTR(fn, type) ((type)(uintptr_t)stasis_jit_lookup_code_ptr(fn))
#define CALL_OR_ZERO(fn, type, call) do { type target = STASIS_CALL_PTR(fn, type); return target ? (call) : 0; } while (0)

int32_t stasis_jit_call_i32_0(int32_t fn) { CALL_OR_ZERO(fn, I32Call0, target()); }
int32_t stasis_jit_call_i32_1(int32_t fn, int32_t a0) { CALL_OR_ZERO(fn, I32Call1, target(a0)); }
int32_t stasis_jit_call_i32_2(int32_t fn, int32_t a0, int32_t a1) { CALL_OR_ZERO(fn, I32Call2, target(a0,a1)); }
int32_t stasis_jit_call_i32_3(int32_t fn, int32_t a0, int32_t a1, int32_t a2) { CALL_OR_ZERO(fn, I32Call3, target(a0,a1,a2)); }
int32_t stasis_jit_call_i32_4(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3) { CALL_OR_ZERO(fn, I32Call4, target(a0,a1,a2,a3)); }
int32_t stasis_jit_call_i32_5(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4) { CALL_OR_ZERO(fn, I32Call5, target(a0,a1,a2,a3,a4)); }
int32_t stasis_jit_call_i32_6(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5) { CALL_OR_ZERO(fn, I32Call6, target(a0,a1,a2,a3,a4,a5)); }
int32_t stasis_jit_call_i32_7(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5, int32_t a6) { CALL_OR_ZERO(fn, I32Call7, target(a0,a1,a2,a3,a4,a5,a6)); }
int32_t stasis_jit_call_i32_8(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5, int32_t a6, int32_t a7) { CALL_OR_ZERO(fn, I32Call8, target(a0,a1,a2,a3,a4,a5,a6,a7)); }

int32_t stasis_jit_call_i32_f32_1(int32_t fn, float a0) { CALL_OR_ZERO(fn, I32F32Call1, target(a0)); }
int32_t stasis_jit_call_i32_f32_2(int32_t fn, float a0, float a1) { CALL_OR_ZERO(fn, I32F32Call2, target(a0,a1)); }
int32_t stasis_jit_call_i32_f32_3(int32_t fn, float a0, float a1, float a2) { CALL_OR_ZERO(fn, I32F32Call3, target(a0,a1,a2)); }
int32_t stasis_jit_call_i32_f32_4(int32_t fn, float a0, float a1, float a2, float a3) { CALL_OR_ZERO(fn, I32F32Call4, target(a0,a1,a2,a3)); }
int32_t stasis_jit_call_i32_f32_5(int32_t fn, float a0, float a1, float a2, float a3, float a4) { CALL_OR_ZERO(fn, I32F32Call5, target(a0,a1,a2,a3,a4)); }
int32_t stasis_jit_call_i32_f32_6(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5) { CALL_OR_ZERO(fn, I32F32Call6, target(a0,a1,a2,a3,a4,a5)); }
int32_t stasis_jit_call_i32_f32_7(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6) { CALL_OR_ZERO(fn, I32F32Call7, target(a0,a1,a2,a3,a4,a5,a6)); }
int32_t stasis_jit_call_i32_f32_8(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6, float a7) { CALL_OR_ZERO(fn, I32F32Call8, target(a0,a1,a2,a3,a4,a5,a6,a7)); }

float stasis_jit_call_f32_0(int32_t fn) { CALL_OR_ZERO(fn, F32Call0, target()); }
float stasis_jit_call_f32_1(int32_t fn, float a0) { CALL_OR_ZERO(fn, F32Call1, target(a0)); }
float stasis_jit_call_f32_2(int32_t fn, float a0, float a1) { CALL_OR_ZERO(fn, F32Call2, target(a0,a1)); }
float stasis_jit_call_f32_3(int32_t fn, float a0, float a1, float a2) { CALL_OR_ZERO(fn, F32Call3, target(a0,a1,a2)); }
float stasis_jit_call_f32_4(int32_t fn, float a0, float a1, float a2, float a3) { CALL_OR_ZERO(fn, F32Call4, target(a0,a1,a2,a3)); }
float stasis_jit_call_f32_5(int32_t fn, float a0, float a1, float a2, float a3, float a4) { CALL_OR_ZERO(fn, F32Call5, target(a0,a1,a2,a3,a4)); }
float stasis_jit_call_f32_6(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5) { CALL_OR_ZERO(fn, F32Call6, target(a0,a1,a2,a3,a4,a5)); }
float stasis_jit_call_f32_7(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6) { CALL_OR_ZERO(fn, F32Call7, target(a0,a1,a2,a3,a4,a5,a6)); }
float stasis_jit_call_f32_8(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6, float a7) { CALL_OR_ZERO(fn, F32Call8, target(a0,a1,a2,a3,a4,a5,a6,a7)); }
float stasis_jit_call_f32_i32_1(int32_t fn, int32_t a0) { CALL_OR_ZERO(fn, F32I32Call1, target(a0)); }

/* Text and array arguments of host externs arrive as four words
 * (data, len, length, chars); see docs/host_extern_arrays.md. */
static int stasis_text_view(const uint8_t *data, int32_t len, const int32_t *length, int32_t *out_length) {
    int32_t count;
    if (length == NULL || len < 0) return 0;
    count = *length;
    if (count < 0 || count > len || (count > 0 && data == NULL)) return 0;
    *out_length = count;
    return 1;
}

static char *stasis_text_copy(const uint8_t *data, int32_t len, const int32_t *length) {
    int32_t count;
    char *text;
    int32_t index;
    if (!stasis_text_view(data, len, length, &count)) return NULL;
    text = (char *)malloc((size_t)count + 1);
    if (text == NULL) return NULL;
    for (index = 0; index < count; index += 1) {
        if (data[index] == 0) {
            free(text);
            return NULL;
        }
        text[index] = (char)data[index];
    }
    text[count] = '\0';
    return text;
}

static int stasis_text_write(
    uint8_t *data, int32_t len, int32_t *length, int32_t *chars,
    const char *value, int32_t count, int32_t char_count
) {
    if (data == NULL || length == NULL || len < 0 || count < 0 || count > len) return 0;
    if (count > 0) memcpy(data, value, (size_t)count);
    *length = count;
    if (chars != NULL && chars != length) *chars = char_count;
    return 1;
}

static StasisMobileExternalUrlOpener external_url_opener;

void stasis_mobile_set_external_url_opener(StasisMobileExternalUrlOpener opener) {
    external_url_opener = opener;
}

int32_t stasis_jit_open_external_url(uint8_t *url, int32_t url_len, int32_t *url_length, int32_t *url_chars) {
    int32_t length;
    char *value;
    int32_t result;
    if (!stasis_text_view(url, url_len, url_length, &length)) return -1;
    if (length <= 0 || length > STASIS_EXTERNAL_URL_MAX_BYTES) return -1;
    (void)url_chars;
    value = stasis_text_copy(url, url_len, url_length);
    if (value == NULL) return -1;
    if (!stasis_external_url_validate(value, length)) {
        free(value);
        return -1;
    }
    if (external_url_opener == NULL) {
        free(value);
        return 0;
    }
    result = external_url_opener(value, length);
    free(value);
    return result < 0 ? -1 : (result > 0 ? 1 : 0);
}


static int stasis_valid_utf8(const unsigned char *text) {
    const unsigned char *cursor = text;
    if (cursor == NULL) return 0;
    while (*cursor != 0) {
        uint32_t codepoint;
        uint32_t minimum;
        int remaining;
        if (*cursor <= 0x7f) {
            cursor += 1;
            continue;
        }
        if (*cursor >= 0xc2 && *cursor <= 0xdf) {
            codepoint = (uint32_t)(*cursor & 0x1f);
            minimum = 0x80;
            remaining = 1;
        } else if (*cursor >= 0xe0 && *cursor <= 0xef) {
            codepoint = (uint32_t)(*cursor & 0x0f);
            minimum = 0x800;
            remaining = 2;
        } else if (*cursor >= 0xf0 && *cursor <= 0xf4) {
            codepoint = (uint32_t)(*cursor & 0x07);
            minimum = 0x10000;
            remaining = 3;
        } else {
            return 0;
        }
        cursor += 1;
        while (remaining > 0) {
            if (*cursor < 0x80 || *cursor > 0xbf) return 0;
            codepoint = (codepoint << 6) | (uint32_t)(*cursor & 0x3f);
            cursor += 1;
            remaining -= 1;
        }
        if (codepoint < minimum || (codepoint >= 0xd800 && codepoint <= 0xdfff) ||
            codepoint > 0x10ffff) return 0;
    }
    return 1;
}

int stasis_jit_audio_init(int32_t rate, int32_t channels, int32_t latency) {
    return stasis_audio_init(rate, channels, latency);
}
void stasis_jit_audio_shutdown(void) { stasis_audio_shutdown(); }
int stasis_jit_audio_is_available(void) { return stasis_audio_is_available(); }
int stasis_jit_audio_get_sample_rate(void) { return stasis_audio_get_sample_rate(); }
int stasis_jit_audio_get_channels(void) { return stasis_audio_get_channels(); }
int stasis_jit_audio_get_queued_frames(void) { return stasis_audio_get_queued_frames(); }
int stasis_jit_audio_get_underruns(void) { return stasis_audio_get_underruns(); }
int stasis_jit_audio_push_f32_interleaved(uint8_t *samples, int32_t samples_len, int32_t *samples_length, int32_t *samples_chars, int32_t frames) {
    int32_t channels = stasis_audio_get_channels();
    (void)samples_length;
    (void)samples_chars;
    if (frames <= 0 || channels <= 0 || samples == NULL) return 0;
    if ((int64_t)frames * (int64_t)channels > (int64_t)samples_len) return 0;
    return stasis_audio_push_f32_interleaved((const float *)samples, frames);
}
int stasis_jit_audio_load_wav(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_audio_load_wav(value);
    free(value);
    (void)path_chars;
    return result;
}
void stasis_jit_audio_release(int32_t asset_handle) { stasis_audio_release(asset_handle); }
int stasis_jit_audio_play(int32_t asset_handle, int32_t loop, float volume, float pan) {
    return stasis_audio_play(asset_handle, loop, volume, pan);
}
void stasis_jit_audio_stop(int32_t voice_handle) { stasis_audio_stop(voice_handle); }
int stasis_jit_audio_voice_is_playing(int32_t voice_handle) {
    return stasis_audio_voice_is_playing(voice_handle);
}
void stasis_jit_audio_voice_set_paused(int32_t voice_handle, int32_t paused) {
    stasis_audio_voice_set_paused(voice_handle, paused);
}
void stasis_jit_audio_voice_set_volume_pan(int32_t voice_handle, float volume, float pan) {
    stasis_audio_voice_set_volume_pan(voice_handle, volume, pan);
}
int stasis_jit_audio_load_music(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_audio_load_music(value);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_audio_load_effect(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_audio_load_effect(value);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_audio_play_music(int32_t asset_handle, int32_t loop, float volume) {
    return stasis_audio_play_music(asset_handle, loop, volume);
}
void stasis_jit_audio_stop_music(int32_t asset_handle) { stasis_audio_stop_music(asset_handle); }
void stasis_jit_audio_pause_music(int32_t asset_handle, int32_t paused) {
    stasis_audio_pause_music(asset_handle, paused);
}
void stasis_jit_audio_set_music_volume(int32_t asset_handle, float volume) {
    stasis_audio_set_music_volume(asset_handle, volume);
}
int stasis_jit_audio_play_effect(int32_t asset_handle, float volume) {
    return stasis_audio_play_effect(asset_handle, volume);
}

int stasis_jit_gfx_load_sprite(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t max_w, int32_t max_h) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_gfx_load_sprite(value, max_w, max_h);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_asset_request_sprite(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t max_w, int32_t max_h) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_asset_request_sprite(value, max_w, max_h);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_asset_request_audio(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_asset_request_audio(value);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_asset_task_poll(int32_t task) { return stasis_asset_task_poll(task); }
int stasis_jit_asset_task_take_handle(int32_t task) {
    return stasis_asset_task_take_handle(task);
}
void stasis_jit_asset_task_cancel(int32_t task) { stasis_asset_task_cancel(task); }
int32_t stasis_jit_ad_request(int32_t kind) {
    (void)kind;
    return 0;
}
int32_t stasis_jit_ad_poll(int32_t handle) {
    (void)handle;
    return 4;
}
int32_t stasis_jit_ad_gameplay_blocked(void) { return 0; }
int32_t stasis_jit_ad_take_reward(int32_t handle) {
    (void)handle;
    return 0;
}
void stasis_jit_ad_release(int32_t handle) { (void)handle; }
void stasis_jit_portal_lifecycle(int32_t event) { (void)event; }
void stasis_jit_gfx_release_sprite(int32_t handle) { stasis_gfx_release_sprite(handle); }
void stasis_jit_gfx_release_font(int32_t handle) { stasis_gfx_release_font(handle); }
int stasis_jit_gfx_dump_bmp(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_gfx_dump_bmp(value);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_gfx_dump_png(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_gfx_dump_png(value);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_gfx_cache_text(int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars) {
    char *value = stasis_text_copy(text, text_len, text_length);
    int result = value == NULL || !stasis_valid_utf8((const unsigned char *)value)
        ? 0
        : stasis_gfx_cache_text(font, value);
    (void)text_chars;
    free(value);
    return result;
}
int stasis_jit_platform_service_submit(int32_t service, int32_t action, int32_t request_id, uint8_t *key_text, int32_t key_text_len, int32_t *key_text_length, int32_t *key_text_chars, int32_t key_length) {
    char *value;
    int result;
    if (key_length <= 0) return STASIS_PLATFORM_SERVICE_SUBMIT_INVALID;
    (void)key_text_chars;
    value = stasis_text_copy(key_text, key_text_len, key_text_length);
    if (value == NULL || (int32_t)strlen(value) < key_length) {
        free(value);
        return STASIS_PLATFORM_SERVICE_SUBMIT_INVALID;
    }
    result = stasis_platform_service_submit(
        service, action, request_id, value, key_length);
    free(value);
    return result;
}
int stasis_jit_platform_service_poll(uint8_t *out_fields, int32_t out_fields_len, int32_t *out_fields_length, int32_t *out_fields_chars, int32_t out_field_capacity, uint8_t *out_text, int32_t out_text_len, int32_t *out_text_length, int32_t *out_text_chars, int32_t out_text_capacity) {
    StasisPlatformServiceResponse response;
    int result;
    int32_t *fields = (int32_t *)out_fields;
    (void)out_fields_length;
    (void)out_fields_chars;
    if (out_field_capacity < 5 || out_text_capacity <= 0) return -1;
    if (fields == NULL || out_fields_len < out_field_capacity || out_text_len < out_text_capacity) return -1;
    if (!stasis_text_write(out_text, out_text_len, out_text_length, out_text_chars, "", 0, 0)) return -1;
    memset(&response, 0, sizeof(response));
    result = stasis_platform_service_poll(&response, out_text_capacity);
    if (result != 1) return result;
    fields[0] = response.service;
    fields[1] = response.action;
    fields[2] = response.request_id;
    fields[3] = response.status;
    fields[4] = response.value;
    if (!stasis_text_write(out_text, out_text_len, out_text_length, out_text_chars,
            response.text, (int32_t)response.text_length, (int32_t)response.text_char_length)) return -1;
    return 1;
}
int stasis_jit_gfx_poll_reload(int32_t handle) { return stasis_gfx_poll_reload(handle); }
float stasis_jit_gfx_measure_text_cached(int32_t handle) {
    return stasis_gfx_measure_text_cached(handle);
}

float stasis_jit_gfx_measure_text_cached_height(int32_t handle) {
    return stasis_gfx_measure_text_cached_height(handle);
}

/* Sprite loads and publishes return the new sprite handle, or 0; the guest
 * stores it and releases the sprite it replaces. */
int32_t stasis_jit_sprite_load_path(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t width, int32_t height) {
    if (width <= 0 || height <= 0) return 0;
    return stasis_jit_gfx_load_sprite(path, path_len, path_length, path_chars, width, height);
}

/* Published pixels: sources must be global storage and every palette index
 * must be inside the palette, otherwise the call fails and the sprite keeps
 * its previous image. Colors are packed 0xRRGGBBAA. */
static size_t published_pixel_count(int32_t width, int32_t height) {
    if (width <= 0 || height <= 0) return 0;
    if ((uint64_t)width * (uint64_t)height > (uint64_t)(SIZE_MAX / 4u)) return 0;
    return (size_t)width * (size_t)height;
}

static const void *published_range(const uint8_t *data, int32_t len, int32_t at, size_t count, size_t element) {
    if (data == NULL || len < 0 || at < 0 || (size_t)at > (size_t)len || count > (size_t)len - (size_t)at) {
        return NULL;
    }
    return data + (size_t)at * element;
}

static void put_packed_rgba(unsigned char *out, int32_t color) {
    uint32_t value = (uint32_t)color;
    out[0] = (unsigned char)(value >> 24);
    out[1] = (unsigned char)(value >> 16);
    out[2] = (unsigned char)(value >> 8);
    out[3] = (unsigned char)value;
}

static int32_t publish_sprite_rgba(unsigned char *rgba, int32_t width, int32_t height) {
    int32_t handle = rgba != NULL ? stasis_gfx_create_sprite_rgba(rgba, width, height) : 0;
    free(rgba);
    return handle;
}

int32_t stasis_jit_gfx_published_generation(void) {
    return stasis_gfx_published_generation();
}

int32_t stasis_jit_sprite_from_indexed(
    uint8_t *indices, int32_t indices_len, int32_t *indices_length, int32_t *indices_chars, int32_t at,
    int32_t width, int32_t height, uint8_t *palette, int32_t palette_len, int32_t *palette_length, int32_t *palette_chars
) {
    size_t count = published_pixel_count(width, height);
    const int32_t *colors = (const int32_t *)palette;
    const uint8_t *source;
    unsigned char *rgba;
    size_t i;
    (void)indices_length; (void)indices_chars; (void)palette_length; (void)palette_chars;
    if (count == 0) return 0;
    source = (const uint8_t *)published_range(indices, indices_len, at, count, 1);
    if (source == NULL || colors == NULL || palette_len < 0) return 0;
    rgba = (unsigned char *)malloc(count * 4u);
    if (rgba == NULL) return 0;
    for (i = 0; i < count; i += 1) {
        if (source[i] >= (size_t)palette_len) {
            free(rgba);
            return 0;
        }
        put_packed_rgba(rgba + i * 4u, colors[source[i]]);
    }
    return publish_sprite_rgba(rgba, width, height);
}

int32_t stasis_jit_sprite_from_rgba(
    uint8_t *pixels, int32_t pixels_len, int32_t *pixels_length, int32_t *pixels_chars, int32_t at, int32_t width, int32_t height
) {
    size_t count = published_pixel_count(width, height);
    const int32_t *source;
    unsigned char *rgba;
    size_t i;
    (void)pixels_length; (void)pixels_chars;
    if (count == 0) return 0;
    source = (const int32_t *)published_range(pixels, pixels_len, at, count, sizeof(int32_t));
    if (source == NULL) return 0;
    rgba = (unsigned char *)malloc(count * 4u);
    if (rgba == NULL) return 0;
    for (i = 0; i < count; i += 1) put_packed_rgba(rgba + i * 4u, source[i]);
    return publish_sprite_rgba(rgba, width, height);
}

/* A TextRun arrives as its field cells in field-name order: font, handle,
 * height, width (docs/host_extern_arrays.md). */
static void stasis_store_text_run(int32_t *font_cell, int32_t *handle_cell, float *height_cell, float *width_cell, int32_t font, int32_t handle) {
    *font_cell = font;
    *handle_cell = handle;
    *width_cell = stasis_jit_gfx_measure_text_cached(handle);
    *height_cell = stasis_jit_gfx_measure_text_cached_height(handle);
}
int stasis_jit_text_run_load(int32_t *font_cell, int32_t *handle_cell, float *height_cell, float *width_cell, int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars) {
    int32_t loaded_handle;
    if (font <= 0 || font_cell == NULL || handle_cell == NULL || height_cell == NULL || width_cell == NULL) return 0;
    loaded_handle = stasis_jit_gfx_cache_text(font, text, text_len, text_length, text_chars);
    if (loaded_handle <= 0) return 0;
    stasis_store_text_run(font_cell, handle_cell, height_cell, width_cell, font, loaded_handle);
    return 1;
}
int stasis_jit_text_run_replace(int32_t *font_cell, int32_t *handle_cell, float *height_cell, float *width_cell, int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars) {
    int32_t loaded_handle;
    char *value;
    if (font <= 0 || font_cell == NULL || handle_cell == NULL || height_cell == NULL || width_cell == NULL) return 0;
    (void)text_chars;
    value = stasis_text_copy(text, text_len, text_length);
    if (value == NULL) return 0;
    loaded_handle = stasis_gfx_replace_text(*handle_cell, font, value);
    free(value);
    if (loaded_handle <= 0) return 0;
    stasis_store_text_run(font_cell, handle_cell, height_cell, width_cell, font, loaded_handle);
    return 1;
}
int stasis_jit_load_font(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t size) {
    char *value = stasis_text_copy(path, path_len, path_length);
    int result = value == NULL ? 0 : stasis_load_font(value, size);
    free(value);
    (void)path_chars;
    return result;
}
int stasis_jit_font_status(int32_t handle) { return stasis_font_status(handle); }
float stasis_jit_measure_text(int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars) {
    char *value = stasis_text_copy(text, text_len, text_length);
    float result = value == NULL ? 0.0f : stasis_measure_text(font, value);
    (void)text_chars;
    free(value);
    return result;
}
void stasis_jit_sleep_ms(int32_t ms) { stasis_sleep_ms(ms); }
static int stasis_ascii_result(
    const char *value, int length, int capacity,
    uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars
) {
    int index;
    if (length < 0 || length > capacity) return -1;
    for (index = 0; index < length; index += 1) {
        unsigned char ch = (unsigned char)value[index];
        if (ch < 32 || ch > 126) return -1;
    }
    return stasis_text_write(out, out_len, out_length, out_chars, value, length, length) ? length : -1;
}
int stasis_jit_storage_load_ascii(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity) {
    char *scope_value;
    char *key_value;
    char *buffer;
    int loaded;
    if (capacity <= 0) return -1;
    if (capacity > out_len) capacity = out_len;
    if (capacity <= 0) return -1;
    (void)scope_chars; (void)key_chars;
    scope_value = stasis_text_copy(scope, scope_len, scope_length);
    key_value = stasis_text_copy(key, key_len, key_length);
    buffer = (char *)malloc((size_t)capacity);
    if (scope_value == NULL || key_value == NULL || buffer == NULL) {
        free(scope_value);
        free(key_value);
        free(buffer);
        return -1;
    }
    loaded = stasis_storage_load_ascii(scope_value, key_value, buffer, capacity);
    loaded = stasis_ascii_result(buffer, loaded, capacity, out, out_len, out_length, out_chars);
    free(scope_value);
    free(key_value);
    free(buffer);
    return loaded;
}
int stasis_jit_storage_save_ascii(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, uint8_t *value, int32_t value_len, int32_t *value_length, int32_t *value_chars, int32_t length) {
    char *scope_value;
    char *key_value;
    char *text_value;
    int result;
    int32_t value_count;
    (void)scope_chars; (void)key_chars; (void)value_chars;
    scope_value = stasis_text_copy(scope, scope_len, scope_length);
    key_value = stasis_text_copy(key, key_len, key_length);
    text_value = stasis_text_copy(value, value_len, value_length);
    result = scope_value == NULL || key_value == NULL || text_value == NULL || length < 0 ||
            !stasis_text_view(value, value_len, value_length, &value_count) || length > value_count
        ? 0
        : stasis_storage_save_ascii(scope_value, key_value, text_value, length);
    free(scope_value);
    free(key_value);
    free(text_value);
    return result;
}
int stasis_jit_clipboard_load_ascii(uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity) {
    char *buffer;
    int loaded;
    if (capacity <= 0) return -1;
    if (capacity > out_len) capacity = out_len;
    if (capacity <= 0) return -1;
    buffer = (char *)malloc((size_t)capacity);
    if (buffer == NULL) return -1;
    loaded = stasis_clipboard_load_ascii(buffer, capacity);
    loaded = stasis_ascii_result(buffer, loaded, capacity, out, out_len, out_length, out_chars);
    free(buffer);
    return loaded;
}
int stasis_jit_clipboard_save_ascii(uint8_t *value, int32_t value_len, int32_t *value_length, int32_t *value_chars, int32_t length) {
    char *text_value = stasis_text_copy(value, value_len, value_length);
    int result = text_value == NULL || length < 0 || length > *value_length
        ? 0
        : stasis_clipboard_save_ascii(text_value, length);
    (void)value_chars;
    free(text_value);
    return result;
}
int stasis_jit_storage_load_i32(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, int32_t fallback) {
    char *scope_value = stasis_text_copy(scope, scope_len, scope_length);
    char *key_value = stasis_text_copy(key, key_len, key_length);
    int result = scope_value == NULL || key_value == NULL
        ? fallback
        : stasis_storage_load_i32(scope_value, key_value, fallback);
    (void)scope_chars; (void)key_chars;
    free(scope_value);
    free(key_value);
    return result;
}
int stasis_jit_storage_save_i32(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, int32_t value) {
    char *scope_value = stasis_text_copy(scope, scope_len, scope_length);
    char *key_value = stasis_text_copy(key, key_len, key_length);
    int result = scope_value == NULL || key_value == NULL
        ? 0
        : stasis_storage_save_i32(scope_value, key_value, value);
    (void)scope_chars; (void)key_chars;
    free(scope_value);
    free(key_value);
    return result;
}

/* Optional network capability. The mobile AOT runtime owns this handle; the
 * Rust library remains absent from ordinary builds and every operation then
 * returns the explicit unsupported result. */
#if defined(STASIS_NETWORK_ENABLED)
static stasis_network_host *stasis_network_handle;
#endif

int32_t stasis_jit_network_supported(void) {
#if defined(STASIS_NETWORK_ENABLED)
#if defined(STASIS_MOBILE_LAN_CHOOSER)
    if (stasis_network_handle == NULL) return 0;
#endif
    return stasis_network_supported();
#else
    return 0;
#endif
}
int32_t stasis_jit_network_host_random_seed(void) {
#if defined(STASIS_NETWORK_ENABLED)
    return stasis_network_random_seed();
#else
    return 0;
#endif
}
int32_t stasis_jit_network_host_start(uint8_t *content_bytes, int32_t content_bytes_len, int32_t *content_bytes_length, int32_t *content_bytes_chars, int32_t content_length) {
    return stasis_jit_network_host_start_bind(content_bytes, content_bytes_len, content_bytes_length, content_bytes_chars, content_length, 0);
}
static int32_t stasis_jit_network_host_start_bytes(const uint8_t *bundle, size_t length, int32_t bind_ipv4) {
#if defined(STASIS_NETWORK_ENABLED) && !defined(STASIS_MOBILE_LAN_CHOOSER)
    if (stasis_network_handle != NULL || bundle == NULL || length == 0 || length > 32 * 1024 * 1024) return -1;
    uint16_t port = 0;
    stasis_network_host *host = stasis_network_host_start_bind(0, (uint32_t)bind_ipv4, bundle, length, &port);
    if (host == NULL) return -3;
    stasis_network_handle = host;
    return (int32_t)port;
#else
    (void)bundle; (void)length; (void)bind_ipv4; return -4;
#endif
}
int32_t stasis_jit_network_host_start_bind(uint8_t *content_bytes, int32_t content_bytes_len, int32_t *content_bytes_length, int32_t *content_bytes_chars, int32_t content_length, int32_t bind_ipv4) {
#if defined(STASIS_NETWORK_ENABLED) && !defined(STASIS_MOBILE_LAN_CHOOSER)
    if (stasis_network_handle != NULL || content_length <= 0 || content_length > 32 * 1024 * 1024) return -1;
    if (content_bytes == NULL || content_length > content_bytes_len) return -1;
    uint16_t port = 0;
    stasis_network_host *host = stasis_network_host_start_bind(0, (uint32_t)bind_ipv4, content_bytes, (size_t)content_length, &port);
    if (host == NULL) return -3;
    stasis_network_handle = host;
    return (int32_t)port;
#else
    (void)content_bytes; (void)content_bytes_len; (void)content_bytes_length; (void)content_bytes_chars;
    (void)content_length; (void)bind_ipv4; return -4;
#endif
}
int32_t stasis_jit_network_host_start_text(uint8_t *content, int32_t content_len, int32_t *content_length, int32_t *content_chars) {
#if defined(STASIS_NETWORK_ENABLED)
    int32_t count;
    if (!stasis_text_view(content, content_len, content_length, &count)) return -1;
    (void)content_chars;
    return stasis_jit_network_host_start_bytes(content, (size_t)count, 0x7f000001);
#else
    (void)content; (void)content_len; (void)content_length; (void)content_chars; return -4;
#endif
}
int32_t stasis_jit_network_host_start_bind_text(uint8_t *content, int32_t content_len, int32_t *content_length, int32_t *content_chars, int32_t bind_ipv4) {
#if defined(STASIS_NETWORK_ENABLED)
    int32_t count;
    if (!stasis_text_view(content, content_len, content_length, &count)) return -1;
    (void)content_chars;
    return stasis_jit_network_host_start_bytes(content, (size_t)count, bind_ipv4);
#else
    (void)content; (void)content_len; (void)content_length; (void)content_chars;
    (void)bind_ipv4; return -4;
#endif
}
int32_t stasis_jit_network_host_status(void) {
#if defined(STASIS_NETWORK_ENABLED)
    return stasis_network_handle == NULL ? 0 : stasis_network_host_status(stasis_network_handle);
#else
    return 0;
#endif
}
int32_t stasis_jit_network_host_overflow_count(void) {
#if defined(STASIS_NETWORK_ENABLED)
    return stasis_network_handle == NULL ? 0 : (int32_t)stasis_network_host_overflow_count(stasis_network_handle);
#else
    return 0;
#endif
}
int32_t stasis_jit_network_host_port(void) {
#if defined(STASIS_NETWORK_ENABLED)
    return stasis_network_handle == NULL ? 0 : (int32_t)stasis_network_host_port(stasis_network_handle);
#else
    return 0;
#endif
}
int32_t stasis_jit_network_host_poll(uint8_t *fields, int32_t fields_len, int32_t *fields_length, int32_t *fields_chars, int32_t field_capacity, uint8_t *payload, int32_t payload_len, int32_t *payload_length, int32_t *payload_chars, int32_t payload_capacity) {
#if defined(STASIS_NETWORK_ENABLED)
    int32_t *field_values = (int32_t *)fields;
    int32_t *payload_values = (int32_t *)payload;
    if (stasis_network_handle == NULL || field_capacity < 3 || payload_capacity < 0) return -1;
    if (field_values == NULL || fields_len < field_capacity || payload_len < payload_capacity) return -1;
    if (payload_capacity > 0 && payload_values == NULL) return -1;
    stasis_network_event event;
    int32_t result = stasis_network_host_poll(stasis_network_handle, &event);
    if (result <= 0) return result;
    if ((int32_t)event.length > payload_capacity) return -1;
    field_values[0] = (int32_t)event.kind;
    field_values[1] = (int32_t)event.connection;
    field_values[2] = (int32_t)event.length;
    for (uint32_t index = 0; index < event.length; index += 1) payload_values[index] = (int32_t)event.payload[index];
    return result;
#else
    (void)fields; (void)fields_len; (void)fields_length; (void)fields_chars; (void)field_capacity;
    (void)payload; (void)payload_len; (void)payload_length; (void)payload_chars; (void)payload_capacity; return -4;
#endif
}
int32_t stasis_mobile_network_copy_i32_payload(
    const int32_t *payload,
    int32_t payload_length,
    uint8_t *out,
    int32_t out_capacity
) {
    if (payload_length < 0 || out == NULL || out_capacity < payload_length ||
        (payload_length > 0 && payload == NULL)) return -1;
    /* Validate the complete source first so a malformed i32 mailbox never
     * produces a partially narrowed network frame. */
    for (int32_t index = 0; index < payload_length; index += 1) {
        int32_t value = payload[index];
        if (value < 0 || value > 255) return -1;
    }
    for (int32_t index = 0; index < payload_length; index += 1) {
        out[index] = (uint8_t)payload[index];
    }
    return payload_length;
}
int32_t stasis_jit_network_host_send(int32_t connection, uint8_t *packet, int32_t packet_len, int32_t *packet_length, int32_t *packet_chars, int32_t payload_length) {
#if defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle == NULL || connection <= 0 || payload_length < 0 || payload_length > 64 * 1024) return -1;
    if (payload_length > packet_len) return -1;
    /* The host mailbox contract uses i32[] so poll and send share one Stasis
     * buffer type. Match the desktop/JIT bridge by validating and narrowing
     * every element at this native boundary. */
    size_t allocation = payload_length == 0 ? 1u : (size_t)payload_length;
    uint8_t *payload = (uint8_t *)malloc(allocation);
    if (payload == NULL) return -1;
    if (stasis_mobile_network_copy_i32_payload(
        (const int32_t *)packet, payload_length, payload, payload_length
    ) != payload_length) {
        free(payload);
        return -1;
    }
    int32_t result = stasis_network_host_send(
        stasis_network_handle,
        (uint32_t)connection,
        payload,
        (size_t)payload_length
    );
    free(payload);
    return result;
#else
    (void)connection; (void)packet; (void)packet_len; (void)packet_length; (void)packet_chars;
    (void)payload_length; return -4;
#endif
}
void stasis_mobile_network_stop(void) {
#if defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle != NULL) {
        stasis_network_host_stop(stasis_network_handle);
        stasis_network_handle = NULL;
    }
#endif
}
void stasis_jit_network_host_stop(void) {
#if defined(STASIS_MOBILE_LAN_CHOOSER) && defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle == NULL) return;
    stasis_mobile_network_stop();
    /* A game-initiated stop must also withdraw the native advertisement. */
    stasis_mobile_lan_result(STASIS_LAN_OFFLINE, 0, NULL);
#else
    stasis_mobile_network_stop();
#endif
}

static int32_t stasis_mobile_network_start_on_address(uint32_t bind_ipv4) {
#if defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle != NULL) return -2;
    const char *root = getenv("STASIS_ASSET_ROOT");
    if (root == NULL || root[0] == '\0') return -1;
    char path[2048];
    int written = snprintf(path, sizeof(path), "%s/network_guest.bundle", root);
    if (written < 0 || (size_t)written >= sizeof(path)) return -1;
    size_t size = 0;
    unsigned char *bundle = stasis_asset_read_all(path, 32U * 1024U * 1024U, &size);
    if (bundle == NULL || size == 0) { free(bundle); return -1; }
    uint16_t port = 0;
    stasis_network_host *host = stasis_network_host_start_bind(0, bind_ipv4, bundle, (size_t)size, &port);
    free(bundle);
    if (host == NULL) return -3;
    stasis_network_handle = host;
    return (int32_t)port;
#else
    (void)bind_ipv4;
    return -4;
#endif
}

int32_t stasis_mobile_network_start_from_asset_root(void) {
    return stasis_mobile_network_start_on_address(0);
}

int32_t stasis_mobile_network_copy_join_url(char *out, size_t capacity) {
    if (out == NULL || capacity == 0) return -1;
#if defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle == NULL) { out[0] = '\0'; return -3; }
    size_t length = 0;
    int32_t result = stasis_network_host_copy_join_url(stasis_network_handle, out, capacity, &length);
    if (result != 0) { out[0] = '\0'; return result; }
    return (int32_t)length;
#else
    out[0] = '\0';
    return -4;
#endif
}

int32_t stasis_mobile_network_publish_supervision_join_url(void) {
#if defined(_WIN32) && defined(STASIS_NETWORK_ENABLED)
    return stasis_network_host_publish_supervision_join_url(stasis_network_handle);
#else
    return 0;
#endif
}

int32_t stasis_mobile_network_copy_join_card(char *out, size_t capacity) {
    if (out == NULL || capacity == 0) return -1;
#if defined(STASIS_NETWORK_ENABLED)
    if (stasis_network_handle == NULL) { out[0] = '\0'; return -3; }
    size_t length = 0;
    int32_t result = stasis_network_host_copy_join_card(
        stasis_network_handle, out, capacity, &length);
    if (result != 0) { out[0] = '\0'; return result; }
    return (int32_t)length;
#else
    out[0] = '\0';
    return -4;
#endif
}

/* The shell owns provisioning and lifecycle. Only payload bytes and numeric
 * mailbox state are visible through the Stasis extern imports. */
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
static stasis_network_client *stasis_network_client_handle;
static atomic_flag stasis_network_client_lock = ATOMIC_FLAG_INIT;
static int32_t stasis_network_client_background;

static uint8_t *stasis_mobile_registered_u8(uint8_t *data, int32_t len, int32_t length) {
    if (length < 0 || length > 64 * 1024 || length > len || data == NULL) return NULL;
    return data;
}

static void stasis_mobile_network_client_lock(void) {
    while (atomic_flag_test_and_set_explicit(
            &stasis_network_client_lock, memory_order_acquire)) {}
}

static void stasis_mobile_network_client_unlock(void) {
    atomic_flag_clear_explicit(&stasis_network_client_lock, memory_order_release);
}
#endif

int32_t stasis_mobile_network_client_provision(const char *join_url, size_t length) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    stasis_network_client *replacement;
    stasis_network_client *previous;
    if (join_url == NULL || length == 0 || length > 512) return -1;
    if (stasis_network_client_abi_version() != STASIS_NETWORK_CLIENT_ABI_VERSION) return -4;
    replacement = stasis_network_client_create(join_url, length);
    if (replacement == NULL) return -4;
    stasis_mobile_network_client_lock();
    if (stasis_network_client_background &&
            stasis_network_client_set_background(replacement, 1) != 0) {
        stasis_mobile_network_client_unlock();
        stasis_network_client_destroy(replacement);
        return -2;
    }
    previous = stasis_network_client_handle;
    stasis_network_client_handle = replacement;
    stasis_mobile_network_client_unlock();
    if (previous != NULL) stasis_network_client_destroy(previous);
    return 0;
#else
    (void)join_url; (void)length;
    return -4;
#endif
}

int32_t stasis_mobile_network_client_connect(void) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_abi_version() != STASIS_NETWORK_CLIENT_ABI_VERSION
        ? -4 : stasis_network_client_handle == NULL
        ? -4 : stasis_network_client_connect(stasis_network_client_handle);
    stasis_mobile_network_client_unlock();
    return result;
#else
    return -4;
#endif
}

int32_t stasis_mobile_network_client_set_background(int32_t background) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    stasis_network_client_background = background != 0;
    result = stasis_network_client_handle == NULL ? 0
        : stasis_network_client_set_background(
            stasis_network_client_handle, stasis_network_client_background);
    stasis_mobile_network_client_unlock();
    return result;
#else
    (void)background;
    return -4;
#endif
}

void stasis_mobile_network_client_shutdown(void) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    stasis_network_client *client;
    stasis_mobile_network_client_lock();
    client = stasis_network_client_handle;
    stasis_network_client_handle = NULL;
    stasis_mobile_network_client_unlock();
    if (client != NULL) stasis_network_client_destroy(client);
#endif
}

#if defined(STASIS_MOBILE_LAN_CHOOSER)
/* A single outstanding operation. The UI only copies a request. The game
 * thread exclusively owns the handles and delivers the result. */
typedef struct {
    int32_t role;
    uint32_t bind_ipv4;
    size_t length;
    char url[513];
} StasisLanRequest;
static StasisLanRequest lan_request;
enum { LAN_CLOSED, LAN_READY, LAN_PENDING, LAN_BUSY };
static atomic_int lan_state = LAN_CLOSED;

static void stasis_lan_clear_url(volatile char *bytes) {
    for (size_t i = 0; i < sizeof(lan_request.url); ++i) bytes[i] = 0;
}

void stasis_mobile_lan_begin(void) {
    atomic_store(&lan_state, LAN_READY);
}

static int32_t stasis_lan_queue_request(int32_t role, const char *url, size_t length, uint32_t bind_ipv4) {
    if (role == STASIS_LAN_JOIN) {
        if (url == NULL || length == 0 || length >= sizeof(lan_request.url) ||
                memchr(url, 0, length) != NULL) return -1;
    } else if ((role != STASIS_LAN_HOST && role != STASIS_LAN_OFFLINE) ||
            url != NULL || length != 0) return -1;
#if !defined(STASIS_NETWORK_ENABLED)
    if (role == STASIS_LAN_HOST) return -4;
#endif
    int expected = LAN_READY;
    if (!atomic_compare_exchange_strong(&lan_state, &expected, LAN_BUSY)) return -2;
    lan_request.role = role;
    lan_request.bind_ipv4 = bind_ipv4;
    lan_request.length = length;
    if (length != 0) memcpy(lan_request.url, url, length);
    atomic_store(&lan_state, LAN_PENDING);
    return 0;
}

int32_t stasis_mobile_lan_request(int32_t role, const char *url, size_t length) {
    return stasis_lan_queue_request(role, url, length, 0);
}

int32_t stasis_mobile_lan_request_host(uint32_t bind_ipv4) {
    if ((bind_ipv4 >> 24) != 10 && (bind_ipv4 >> 20) != 0xac1 &&
            (bind_ipv4 >> 16) != 0xc0a8) return -1;
    return stasis_lan_queue_request(STASIS_LAN_HOST, NULL, 0, bind_ipv4);
}

void stasis_mobile_lan_pump(void) {
    if (atomic_load(&lan_state) != LAN_PENDING) return;
    stasis_mobile_network_client_lock();
    int background = stasis_network_client_background;
    stasis_mobile_network_client_unlock();
    if (background) return;
    atomic_store(&lan_state, LAN_BUSY);
    char host_url[sizeof(lan_request.url)];
    int32_t role = lan_request.role;
    int32_t status = 0;
    stasis_mobile_network_client_shutdown();
    if (role == STASIS_LAN_HOST) {
        status = stasis_jit_network_host_port();
        if (status == 0) status = stasis_mobile_network_start_on_address(lan_request.bind_ipv4);
        if (status > 0) {
            status = stasis_mobile_network_copy_join_url(host_url, sizeof(host_url));
        }
        if (status <= 0 || (size_t)status >= sizeof(host_url)) {
            stasis_mobile_network_stop();
            if (status >= 0) status = -3;
        } else {
            host_url[status] = 0;
            status = 0;
        }
    } else {
        stasis_mobile_network_stop();
        if (role == STASIS_LAN_JOIN) {
            status = stasis_mobile_network_client_provision(lan_request.url, lan_request.length);
            if (status == 0) status = stasis_mobile_network_client_connect();
            if (status != 0) stasis_mobile_network_client_shutdown();
        }
    }
    stasis_lan_clear_url(lan_request.url);
    atomic_store(&lan_state, LAN_READY);
    stasis_mobile_lan_result(role, status,
        role == STASIS_LAN_HOST && status == 0 ? host_url : NULL);
    if (role == STASIS_LAN_HOST) stasis_lan_clear_url(host_url);
}

void stasis_mobile_lan_end(void) {
    /* Only the bounded UI copy can be in progress on another thread. */
    int state = atomic_load(&lan_state);
    while (state == LAN_BUSY || !atomic_compare_exchange_weak(&lan_state, &state, LAN_CLOSED)) {
        state = atomic_load(&lan_state);
    }
    stasis_lan_clear_url(lan_request.url);
    stasis_mobile_network_client_shutdown();
    stasis_mobile_network_stop();
}
#endif

int32_t stasis_web_network_supported(void) {
#if defined(STASIS_MOBILE_LAN_CHOOSER)
    /* A dual-capability game can branch on the selected role before the
     * connection completes. A live host instead reports a nonzero port. */
    stasis_mobile_network_client_lock();
    int32_t active = stasis_network_client_handle != NULL;
    stasis_mobile_network_client_unlock();
    return active;
#elif defined(STASIS_NETWORK_CLIENT_ENABLED)
    return stasis_network_client_abi_version() == STASIS_NETWORK_CLIENT_ABI_VERSION;
#else
    return 0;
#endif
}

int32_t stasis_web_network_connect(void) {
    return stasis_mobile_network_client_connect();
}

int32_t stasis_web_network_status(void) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL
        ? STASIS_NETWORK_CLIENT_STATUS_DISCONNECTED
        : stasis_network_client_status(stasis_network_client_handle);
    stasis_mobile_network_client_unlock();
    return result;
#else
    return 0;
#endif
}

int32_t stasis_web_network_poll(uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    uint8_t *buffer;
    int32_t result;
    (void)out_length; (void)out_chars;
    buffer = stasis_mobile_registered_u8(out, out_len, capacity);
    if (buffer == NULL) return -1;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL ? -4
        : stasis_network_client_poll(
            stasis_network_client_handle, buffer, (size_t)capacity);
    stasis_mobile_network_client_unlock();
    return result;
#else
    (void)out; (void)out_len; (void)out_length; (void)out_chars; (void)capacity;
    return -4;
#endif
}

int32_t stasis_web_network_send(uint8_t *packet, int32_t packet_len, int32_t *packet_length, int32_t *packet_chars, int32_t length) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    static const uint8_t empty_payload = 0;
    uint8_t *payload;
    int32_t result;
    (void)packet_length; (void)packet_chars;
    if (length == 0) {
        payload = (uint8_t *)&empty_payload;
    } else {
        payload = stasis_mobile_registered_u8(packet, packet_len, length);
        if (payload == NULL) return -1;
    }
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL ? -4
        : stasis_network_client_send(
            stasis_network_client_handle, payload, (size_t)length);
    stasis_mobile_network_client_unlock();
    return result;
#else
    (void)packet; (void)packet_len; (void)packet_length; (void)packet_chars; (void)length;
    return -4;
#endif
}

int32_t stasis_web_network_checkpoint(int32_t seat, int32_t last_sequence) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL ? -4
        : stasis_network_client_checkpoint(
            stasis_network_client_handle, seat, last_sequence);
    stasis_mobile_network_client_unlock();
    return result;
#else
    (void)seat; (void)last_sequence;
    return -4;
#endif
}

int32_t stasis_web_network_resume_seat(void) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL ? -1
        : stasis_network_client_resume_seat(stasis_network_client_handle);
    stasis_mobile_network_client_unlock();
    return result;
#else
    return -1;
#endif
}

int32_t stasis_web_network_last_sequence(void) {
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    int32_t result;
    stasis_mobile_network_client_lock();
    result = stasis_network_client_handle == NULL ? 0
        : stasis_network_client_last_sequence(stasis_network_client_handle);
    stasis_mobile_network_client_unlock();
    return result;
#else
    return 0;
#endif
}

void stasis_jit_print_i32(int32_t value) { printf("%d", value); }
void stasis_jit_print_string(uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars) {
    int32_t count;
    (void)text_chars;
    if (!stasis_text_view(text, text_len, text_length, &count)) return;
    if (count > 0) fwrite(text, 1, (size_t)count, stdout);
}
float stasis_jit_sin_fast(float value) { return sinf(value); }
float stasis_jit_cos_fast(float value) { return cosf(value); }

/* Bulk element copies. `len` is the element count of each array. A source
 * read outside its array yields 0 and a store outside its array is dropped;
 * fully in-range copies use memmove. */
static void copy_elements(
    uint8_t *dst, int32_t dst_len, int32_t di,
    const uint8_t *src, int32_t src_len, int32_t si,
    int32_t count, size_t element, int reject_negative
) {
    int32_t offset;
    uint8_t *values;
    if (count <= 0 || dst == NULL || src == NULL) return;
    if (reject_negative && (di < 0 || si < 0)) return;
    if (di >= 0 && si >= 0 && di <= dst_len && si <= src_len &&
        count <= dst_len - di && count <= src_len - si) {
        memmove(dst + (size_t)di * element, src + (size_t)si * element, (size_t)count * element);
        return;
    }
    if ((size_t)count > SIZE_MAX / element) return;
    values = (uint8_t *)calloc((size_t)count, element);
    if (values == NULL) return;
    for (offset = 0; offset < count; offset += 1) {
        int64_t from = (int64_t)si + offset;
        if (from >= 0 && from < src_len) {
            memcpy(values + (size_t)offset * element, src + (size_t)from * element, element);
        }
    }
    for (offset = 0; offset < count; offset += 1) {
        int64_t to = (int64_t)di + offset;
        if (to >= 0 && to < dst_len) {
            memcpy(dst + (size_t)to * element, values + (size_t)offset * element, element);
        }
    }
    free(values);
}

/* Bulk byte operations: the range must lie inside the byte array, or the
 * call is fatal before any byte is touched. */
static uint8_t *global_byte_range(uint8_t *data, int32_t len, int32_t at, int32_t count) {
    if (len < 0 || at < 0 || count < 0 || at > len || count > len - at ||
        (count > 0 && data == NULL)) {
        fprintf(stderr,
            "stasis: fatal: bulk byte operation needs a range inside a byte array "
            "(index %" PRId32 ", count %" PRId32 ")\n", at, count);
        abort();
    }
    return data + at;
}

int32_t stasis_jit_sys_index_of_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count, int32_t value) {
    const uint8_t *start = global_byte_range(data, data_len, at, count);
    const uint8_t *match = count == 0 ? NULL : memchr(start, (uint8_t)value, (size_t)count);
    (void)data_length; (void)data_chars;
    return match == NULL ? -1 : at + (int32_t)(match - start);
}

int32_t stasis_jit_sys_index_of_non_ascii_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count) {
    const uint8_t *start = global_byte_range(data, data_len, at, count);
    int32_t index;
    (void)data_length; (void)data_chars;
    for (index = 0; index < count; index += 1) {
        if (start[index] >= 128) return at + index;
    }
    return -1;
}

void stasis_jit_sys_copy_u8(uint8_t *dst, int32_t dst_len, int32_t *dst_length, int32_t *dst_chars, int32_t at, uint8_t *src, int32_t src_len, int32_t *src_length, int32_t *src_chars, int32_t src_at, int32_t count) {
    /* Both ranges are checked before anything is written. */
    uint8_t *to = global_byte_range(dst, dst_len, at, count);
    const uint8_t *from = global_byte_range(src, src_len, src_at, count);
    (void)dst_length; (void)dst_chars; (void)src_length; (void)src_chars;
    if (count > 0) memmove(to, from, (size_t)count);
}

void stasis_jit_sys_fill_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count, int32_t value) {
    (void)data_length; (void)data_chars;
    if (count > 0) memset(global_byte_range(data, data_len, at, count), (uint8_t)value, (size_t)count);
    else (void)global_byte_range(data, data_len, at, count);
}

/* Mobile AOT has no live swap coordinator; retain the shared import contract as a no-op. */
void stasis_jit_reject_code_swap(void) {}

void stasis_jit_sys_memcpy_u8(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 1, 0);
}
void stasis_jit_sys_memmove_u8(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 1, 0);
}
void stasis_jit_sys_memcpy_i32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 4, 1);
}
void stasis_jit_sys_memmove_i32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 4, 1);
}
void stasis_jit_sys_memcpy_f32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 4, 1);
}
void stasis_jit_sys_memmove_f32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n) {
    (void)d_length; (void)d_chars; (void)s_length; (void)s_chars;
    copy_elements(d, d_len, di, s, s_len, si, n, 4, 1);
}
