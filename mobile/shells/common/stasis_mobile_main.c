#define SDL_MAIN_HANDLED
#include <SDL3/SDL.h>
#include <SDL3/SDL_main.h>

#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
#if defined(__ANDROID__)
#include <android/log.h>
#endif
#if defined(_WIN32)
#include <io.h>
#endif

#include "published_aot_symbols.h"
#include "stasis_mobile_aot_runtime.h"
#if defined(__has_include)
#if __has_include("stasis_package_provenance.h")
#include "stasis_package_provenance.h"
#else
#define STASIS_PACKAGE_BUILD_LABEL "production-monolith"
#define STASIS_PACKAGE_RELEASE_TAG "direct-bound"
#define STASIS_PACKAGE_SOURCE_COMMIT "unknown"
#endif
#else
#include "stasis_package_provenance.h"
#endif
int stasis_open_external_url(const char *url, int length);
#if defined(STASIS_ENABLE_SEAM_TESTS)
int stasis_set_recording_audio_config(int enabled);
int stasis_audio_get_queued_frames(void);
int stasis_recording_audio_pull_f32_interleaved(float *output_stereo, int frame_count);
int stasis_audio_play(int asset_handle, int loop, float volume, float pan);
void stasis_audio_stop(int voice_handle);
int stasis_audio_voice_is_playing(int voice_handle);
#endif
#include "stasis_mobile_runtime.h"
#include "stasis_network_join_card.h"
#if defined(STASIS_LINK_IMAGE_JPG) || defined(STASIS_LINK_IMAGE_WEBP)
#include "stasis_image_formats.h"
#endif
#if defined(STASIS_LINK_IMAGE_JPG)
int stasis_image_decode_jpg(const unsigned char *, size_t, unsigned char *, size_t, int *, int *);
#endif
#if defined(STASIS_LINK_IMAGE_WEBP)
int stasis_image_decode_webp(const unsigned char *, size_t, unsigned char *, size_t, int *, int *);
#endif
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
#include "stasis_desktop_adapter.h"
#endif

#define STASIS_SPRITE_ATLAS_PAGE_SIZE @STASIS_SPRITE_ATLAS_PAGE_SIZE@
int stasis_gfx_set_sprite_atlas_page_size(int page_size);
#define STASIS_SHRINK_UNUSED_SPRITES @STASIS_SHRINK_UNUSED_SPRITES@
#if STASIS_SHRINK_UNUSED_SPRITES
int stasis_gfx_set_shrink_unused_sprites(int enabled);
#endif
#if defined(__has_include)
#if __has_include("published_replay_identity.h")
#include "published_replay_identity.h"
#define STASIS_HAS_PUBLISHED_REPLAY_IDENTITY 1
void stasis_host_set_input_usage_v1(
    const uint16_t *scancodes, int count, const uint16_t *pointer_fields);

static void configure_game_input(void) {
    const StasisReplayCompatibility *usage = stasis_published_replay_compatibility();
    if (!usage || usage->host_schema_version != 4 || usage->host_i32_count != 768) return;

    uint16_t scancodes[512];
    uint16_t pointer_fields[8] = {0};
    int count = 0;
    for (size_t i = 0; i < usage->observed_i32_count; ++i) {
        const uint32_t index = usage->observed_i32[i].index;
        if (index >= 32 && index < 544 && count < 512) {
            scancodes[count++] = (uint16_t)(index - 32);
        } else if (index >= 544 && index < 576) {
            const uint32_t offset = index - 544;
            pointer_fields[offset / 4] |= (uint16_t)(1u << (offset % 4));
        }
    }
    for (size_t i = 0; i < usage->observed_f32_count; ++i) {
        const uint32_t index = usage->observed_f32[i].index;
        if (index < 48) pointer_fields[index / 6] |= (uint16_t)(1u << (4 + index % 6));
    }
    stasis_host_set_input_usage_v1(scancodes, count, pointer_fields);
}
#endif
#endif

void stasis_host_report_runtime_error(const char *message);

static void stasis_pregraphics_info_log(const char *format, ...) {
    va_list args;
    va_start(args, format);
#if defined(__ANDROID__)
    __android_log_vprint(ANDROID_LOG_INFO, "Stasis", format, args);
#else
    SDL_LogMessageV(SDL_LOG_CATEGORY_APPLICATION, SDL_LOG_PRIORITY_INFO, format, args);
#endif
    va_end(args);
}

#if defined(__APPLE__) && !defined(__ANDROID__) && defined(STASIS_NETWORK_ENABLED)
void stasis_mobile_network_present_join_url(void);
#endif

#if defined(STASIS_DESKTOP_MONOLITH) && defined(STASIS_NETWORK_ENABLED)
int32_t stasis_mobile_network_copy_join_card(char *out, size_t capacity);
int32_t stasis_mobile_network_copy_join_url(char *out, size_t capacity);

static int stasis_desktop_network_write_clipboard(const char *text) {
    return SDL_SetClipboardText(text) ? 1 : 0;
}

static void stasis_desktop_network_present_join_card(void) {
    static const SDL_MessageBoxButtonData buttons[] = {
        {SDL_MESSAGEBOX_BUTTON_RETURNKEY_DEFAULT, 1, "Copy private join link"},
        {SDL_MESSAGEBOX_BUTTON_ESCAPEKEY_DEFAULT, 0, "Dismiss"},
    };
    char address[256] = {0};
    char message[512];
    int32_t address_length = stasis_mobile_network_copy_join_card(
        address, sizeof(address));
    if (address_length <= 0 || (size_t)address_length >= sizeof(address)) {
        memcpy(address, "LAN host ready", sizeof("LAN host ready"));
    }
    snprintf(
        message,
        sizeof(message),
        "%s\n\nCopy the private join link and send it only to players you trust. Press F1 to reopen this card.",
        address
    );
    const SDL_MessageBoxData card = {
        SDL_MESSAGEBOX_INFORMATION,
        NULL,
        "@STASIS_APP_NAME@ browser guest",
        message,
        (int)(sizeof(buttons) / sizeof(buttons[0])),
        buttons,
        NULL,
    };
    int button = 0;
    if (SDL_ShowMessageBox(&card, &button) && button == 1) {
        stasis_network_copy_private_join_url(
            stasis_mobile_network_copy_join_url,
            stasis_desktop_network_write_clipboard
        );
    }
    memset(address, 0, sizeof(address));
    memset(message, 0, sizeof(message));
}
#endif
#if defined(STASIS_ENABLE_SEAM_TESTS)
int stasis_test_get_render_submission_state(int32_t *out_i32, int32_t capacity);
int stasis_gfx_get_resource_lifecycle(int32_t *out_i32, int count);
int stasis_test_get_display_presentation(float *out_f32, int32_t capacity);
#if defined(STASIS_TEST_PRESENTATION_POISON)
int stasis_test_get_presentation_baseline_state(int32_t *out_state, int32_t capacity);
int stasis_test_poison_physical_target(int32_t *out_state, int32_t capacity);
int stasis_test_presentation_poison_target_kind(void);
#if defined(__APPLE__) && !defined(__ANDROID__)
int stasis_mobile_poll_events(void);
#endif
#endif

/* The acceptance sample's own globals, read by the receipts below. A game
 * without one of them gets this unused zero instead. */
#define seam_global(name) stasis_state_scalar__##name
#define SEAM_GLOBAL(type, name) __attribute__((weak)) type seam_global(name)
SEAM_GLOBAL(int32_t, generics_collections_digest_value);
SEAM_GLOBAL(int32_t, math_oracle_raw_digest_value);
SEAM_GLOBAL(int32_t, numeric_text_negative_zero_verified);
SEAM_GLOBAL(int32_t, numeric_text_receipt__length);
SEAM_GLOBAL(int32_t, numeric_text_receipt__max_length);
SEAM_GLOBAL(int32_t, seam_audio_handle);
SEAM_GLOBAL(int32_t, seam_cached_text_handle);
SEAM_GLOBAL(int32_t, seam_density_generation);
SEAM_GLOBAL(int32_t, seam_display_generation);
SEAM_GLOBAL(int32_t, seam_down_count);
SEAM_GLOBAL(int32_t, seam_drawable_h);
SEAM_GLOBAL(int32_t, seam_drawable_w);
SEAM_GLOBAL(int32_t, seam_font_handle);
SEAM_GLOBAL(int32_t, seam_input_phase);
SEAM_GLOBAL(int32_t, seam_main_calls);
SEAM_GLOBAL(int32_t, seam_move_count);
SEAM_GLOBAL(int32_t, seam_native_h);
SEAM_GLOBAL(int32_t, seam_native_w);
SEAM_GLOBAL(int32_t, seam_pointer_count);
SEAM_GLOBAL(int32_t, seam_pointer_id);
SEAM_GLOBAL(int32_t, seam_pointer_is_down);
SEAM_GLOBAL(int32_t, seam_pointer_went_down);
SEAM_GLOBAL(int32_t, seam_pointer_went_up);
SEAM_GLOBAL(int32_t, seam_probe_kind);
SEAM_GLOBAL(int32_t, seam_probe_sequence);
SEAM_GLOBAL(int32_t, seam_probe_tick);
SEAM_GLOBAL(int32_t, seam_render_calls);
SEAM_GLOBAL(int32_t, seam_sprite_handle);
SEAM_GLOBAL(int32_t, seam_state_checksum);
SEAM_GLOBAL(int32_t, seam_state_transitions);
SEAM_GLOBAL(int32_t, seam_storage_checksum);
SEAM_GLOBAL(int32_t, seam_storage_loaded_value);
SEAM_GLOBAL(int32_t, seam_storage_phase);
SEAM_GLOBAL(int32_t, seam_storage_traversal_rejected);
SEAM_GLOBAL(int32_t, seam_storage_unrelated_key);
SEAM_GLOBAL(int32_t, seam_storage_unrelated_scope);
SEAM_GLOBAL(int32_t, seam_tick_calls);
SEAM_GLOBAL(int32_t, seam_up_count);
SEAM_GLOBAL(int32_t, seam_voice_handle);
SEAM_GLOBAL(int32_t, web_bounds_probe_index);
SEAM_GLOBAL(float, seam_cached_text_width);
SEAM_GLOBAL(float, seam_content_scale);
SEAM_GLOBAL(float, seam_direct_text_width);
SEAM_GLOBAL(float, seam_logical_h);
SEAM_GLOBAL(float, seam_logical_w);
SEAM_GLOBAL(float, seam_pointer_dx);
SEAM_GLOBAL(float, seam_pointer_dy);
SEAM_GLOBAL(float, seam_pointer_x);
SEAM_GLOBAL(float, seam_pointer_x_n);
SEAM_GLOBAL(float, seam_pointer_y);
SEAM_GLOBAL(float, seam_pointer_y_n);
SEAM_GLOBAL(float, seam_raster_scale);
SEAM_GLOBAL(float, seam_safe_h);
SEAM_GLOBAL(float, seam_safe_w);
SEAM_GLOBAL(float, seam_safe_x);
SEAM_GLOBAL(float, seam_safe_y);
__attribute__((weak)) uint8_t stasis_state_array__numeric_text_receipt[4096];

static int log_android_numeric_text_receipt(void) {
    enum { NUMERIC_TEXT_RECEIPT_CAPACITY = 4096 };
    int32_t length = seam_global(numeric_text_receipt__length);
    int32_t capacity = seam_global(numeric_text_receipt__max_length);
    if (seam_global(numeric_text_negative_zero_verified) != 1) {
        SDL_Log("Stasis Android numeric text negative-zero input was not preserved");
        return 0;
    }
    if (length < 0 || length >= NUMERIC_TEXT_RECEIPT_CAPACITY ||
            capacity != NUMERIC_TEXT_RECEIPT_CAPACITY) {
        SDL_Log(
            "Stasis Android numeric text invalid header length=%d capacity=%d",
            length,
            capacity);
        return 0;
    }
    const uint8_t *bytes = stasis_state_array__numeric_text_receipt;
    if (bytes[length] != 0) {
        SDL_Log("Stasis Android numeric text receipt is missing or unterminated");
        return 0;
    }
    char receipt[NUMERIC_TEXT_RECEIPT_CAPACITY];
    for (int32_t index = 0; index < length; index++) {
        if (bytes[index] < 32 || bytes[index] > 126) {
            SDL_Log(
                "Stasis Android numeric text receipt byte %d is not printable ASCII",
                index);
            return 0;
        }
        receipt[index] = (char)bytes[index];
    }
    receipt[length] = '\0';
    SDL_Log("Stasis Android numeric text: %s", receipt);
    return 1;
}

static int write_ios_generics_receipt(int frame) {
#if defined(__APPLE__) && !defined(__ANDROID__)
    const char *home = SDL_getenv("HOME");
    if (home == NULL || home[0] == '\0') return 0;
    char path[1024];
    int written = snprintf(
        path, sizeof(path), "%s/Documents/stasis-ios-generics-result.json", home);
    if (written < 0 || (size_t)written >= sizeof(path)) return 0;
    char temporary_path[1060];
    written = snprintf(temporary_path, sizeof(temporary_path), "%s.tmp", path);
    if (written < 0 || (size_t)written >= sizeof(temporary_path)) return 0;
    FILE *file = fopen(temporary_path, "wb");
    if (file == NULL) return 0;
    int32_t digest = seam_global(generics_collections_digest_value);
    int32_t math_raw_digest = seam_global(math_oracle_raw_digest_value);
    int ok = fprintf(
        file,
        "{\"schema\":\"stasis.ios.generics.v2\","
        "\"main_result\":0,\"tick_result\":0,\"render_result\":0,"
        "\"digest\":%d,\"math_raw_digest\":%d,\"frame\":%d}\n",
        digest,
        math_raw_digest,
        frame) > 0;
    ok = fclose(file) == 0 && ok;
    if (ok) ok = rename(temporary_path, path) == 0;
    if (!ok) remove(temporary_path);
    if (ok) {
        SDL_Log(
            "Stasis iOS generics acceptance digest=%d math_raw_digest=%d frame=%d receipt=%s",
            digest, math_raw_digest, frame, path);
    }
    return ok;
#else
    (void)frame;
    return 0;
#endif
}

#if defined(STASIS_TEST_PRESENTATION_POISON)
static int state_halves_match(const int32_t *state) {
    return memcmp(state, state + 20, 20 * sizeof(int32_t)) == 0;
}

static int write_ios_presentation_receipt(
    const char *phase,
    int frame,
    const int32_t *poison_state
) {
#if defined(__APPLE__) && !defined(__ANDROID__)
    if (phase == NULL ||
            (strcmp(phase, "initial") != 0 && strcmp(phase, "relaunch") != 0)) {
        return 0;
    }
    int32_t render[7] = {0};
    int32_t lifecycle[6] = {0};
    int32_t baseline_state[40] = {0};
    float presentation[14] = {0};
    if (!poison_state || !state_halves_match(poison_state) ||
            stasis_test_presentation_poison_target_kind() != 1 ||
            !stasis_test_get_render_submission_state(render, 7) ||
            !stasis_gfx_get_resource_lifecycle(lifecycle, 6) ||
            !stasis_test_get_display_presentation(presentation, 14) ||
            !stasis_test_get_presentation_baseline_state(baseline_state, 40) ||
            !state_halves_match(baseline_state)) {
        return 0;
    }
    const char *home = SDL_getenv("HOME");
    if (home == NULL || home[0] == '\0') return 0;
    char path[1024];
    int written = snprintf(
        path,
        sizeof(path),
        "%s/Documents/stasis-ios-presentation-%s.json",
        home,
        phase);
    if (written < 0 || (size_t)written >= sizeof(path)) return 0;
    char temporary_path[1060];
    written = snprintf(temporary_path, sizeof(temporary_path), "%s.tmp", path);
    if (written < 0 || (size_t)written >= sizeof(temporary_path)) return 0;
    FILE *file = fopen(temporary_path, "wb");
    if (file == NULL) return 0;
    int ok = fprintf(
        file,
        "{\"schema\":\"stasis.ios.presentation_baseline.v1\","
        "\"phase\":\"%s\",\"frame\":%d,\"logical\":[640,360],"
        "\"poison_target\":\"physical-window\","
        "\"poison_state_restored\":true,\"baseline_state_restored\":true,"
        "\"render\":{\"accepted\":%d,\"rejected\":%d,\"presented\":%d,"
        "\"validation\":%d,\"command_trace\":%u,"
        "\"display_generation\":%d,\"density_generation\":%d},"
        "\"resource\":{\"state\":%d,\"surface_generation\":%d,"
        "\"renderer_generation\":%d,\"restore_attempts\":%d,"
        "\"restore_failures\":%d,\"restore_reason\":%d},"
        "\"native_viewport\":[%.3f,%.3f,%.3f,%.3f],"
        "\"drawable_viewport\":[%.3f,%.3f,%.3f,%.3f],"
        "\"safe_drawable\":[%.3f,%.3f,%.3f,%.3f],"
        "\"content_scale\":%.4f,\"raster_scale\":%.4f,"
        "\"poison_selected_target_state\":[",
        phase,
        frame,
        render[0], render[1], render[2], render[3], (uint32_t)render[4],
        render[5], render[6],
        lifecycle[0], lifecycle[1], lifecycle[2], lifecycle[3],
        lifecycle[4], lifecycle[5],
        presentation[0], presentation[1], presentation[2], presentation[3],
        presentation[4], presentation[5], presentation[6], presentation[7],
        presentation[8], presentation[9], presentation[10], presentation[11],
        presentation[12], presentation[13]) > 0;
    for (int index = 0; ok && index < 40; index++) {
        ok = fprintf(file, "%s%d", index == 0 ? "" : ",", poison_state[index]) > 0;
    }
    if (ok) ok = fputs("],\"baseline_selected_target_state\":[", file) >= 0;
    for (int index = 0; ok && index < 40; index++) {
        ok = fprintf(file, "%s%d", index == 0 ? "" : ",", baseline_state[index]) > 0;
    }
    if (ok) ok = fputs("]}\n", file) >= 0;
    ok = fclose(file) == 0 && ok;
    if (ok) ok = rename(temporary_path, path) == 0;
    if (!ok) remove(temporary_path);
    if (ok) {
        SDL_Log(
            "Stasis iOS presentation baseline phase=%s frame=%d receipt=%s",
            phase,
            frame,
            path);
    }
    return ok;
#else
    (void)phase;
    (void)frame;
    (void)poison_state;
    return 0;
#endif
}

#if defined(__APPLE__) && !defined(__ANDROID__)
static int hold_ios_presentation_frame_for_capture(const char *phase) {
    const char *home = SDL_getenv("HOME");
    if (home == NULL || home[0] == '\0' || phase == NULL) {
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
    char marker_path[1024];
    int written = snprintf(
        marker_path,
        sizeof(marker_path),
        "%s/Documents/stasis-ios-presentation-%s.captured",
        home,
        phase);
    if (written < 0 || (size_t)written >= sizeof(marker_path)) {
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }

    const uint64_t started_ns = SDL_GetTicksNS();
    SDL_Log(
        "Stasis iOS presentation capture barrier phase=%s state=holding",
        phase);
    for (;;) {
        FILE *marker = fopen(marker_path, "rb");
        if (marker != NULL) {
            int closed = fclose(marker) == 0;
            int removed = remove(marker_path) == 0;
            if (!closed || !removed) {
                SDL_Log(
                    "Stasis iOS presentation capture barrier could not consume %s",
                    marker_path);
                return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            }
            SDL_Log(
                "Stasis iOS presentation capture barrier phase=%s state=released",
                phase);
            return STASIS_MOBILE_RUNTIME_OK;
        }
        if (stasis_mobile_poll_events()) {
            return STASIS_MOBILE_RUNTIME_STOP_REQUESTED;
        }
        if (SDL_GetTicksNS() - started_ns >= 180000000000ULL) {
            SDL_Log(
                "Stasis iOS presentation capture barrier phase=%s timed out after 180 seconds",
                phase);
            return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
        }
        SDL_Delay(10);
    }
}
#endif
#endif

static int seam_it021_audio = 0;
static int seam_it021_audio_collected = 0;
static int seam_audio_queued_before = 0;
static int seam_audio_queued_after = 0;
static int seam_audio_frames_mixed = 0;
static int seam_audio_nonzero_after_prefix = 0;
static int seam_audio_voice_state = 0;
static uint32_t seam_audio_sample_checksum = 0;
static uint32_t seam_audio_replay_checksum = 0;
static int seam_audio_replay_matches = 0;

static uint32_t checksum_audio(
    const float *output,
    int first_frame,
    int frame_count,
    int *nonzero_samples
) {
    uint32_t checksum = 2166136261U;
    *nonzero_samples = 0;
    for (int frame = first_frame; frame < frame_count; frame++) {
        for (int channel = 0; channel < 2; channel++) {
            float sample = output[frame * 2 + channel];
            if (sample > 0.0001f || sample < -0.0001f) (*nonzero_samples)++;
            int32_t quantized = (int32_t)(sample * 100000.0f);
            checksum ^= (uint32_t)quantized;
            checksum *= 16777619U;
        }
    }
    return checksum;
}

static void collect_it021_audio_telemetry(void) {
    float output[64] = {0};
    float replay_output[64] = {0};
    const int frame_count = 32;
    int asset_handle = seam_global(seam_audio_handle);
    int voice_handle = seam_global(seam_voice_handle);
    seam_audio_queued_before = stasis_audio_get_queued_frames();
    seam_audio_frames_mixed = stasis_recording_audio_pull_f32_interleaved(output, frame_count);
    seam_audio_queued_after = stasis_audio_get_queued_frames();
    int direct_prefix = seam_audio_queued_before;
    if (direct_prefix < 0) direct_prefix = 0;
    if (direct_prefix > seam_audio_frames_mixed) direct_prefix = seam_audio_frames_mixed;
    seam_audio_sample_checksum = checksum_audio(
        output,
        direct_prefix,
        seam_audio_frames_mixed,
        &seam_audio_nonzero_after_prefix
    );
    seam_audio_voice_state = stasis_audio_voice_is_playing(voice_handle);
    stasis_audio_stop(voice_handle);
    int replay_voice = stasis_audio_play(asset_handle, 0, 0.5f, 0.0f);
    int replay_frames = stasis_recording_audio_pull_f32_interleaved(replay_output, frame_count);
    int replay_nonzero = 0;
    seam_audio_replay_checksum = checksum_audio(
        replay_output,
        direct_prefix,
        replay_frames,
        &replay_nonzero
    );
    seam_audio_replay_matches = replay_voice > 0 && replay_frames == seam_audio_frames_mixed &&
        replay_nonzero == seam_audio_nonzero_after_prefix &&
        seam_audio_replay_checksum == seam_audio_sample_checksum;
    stasis_audio_stop(replay_voice);
}

static void log_seam_marker(const char *test_id, const char *event, int32_t frame) {
    int32_t render[7] = {0};
    int32_t lifecycle[6] = {0};
    float presentation[14] = {0};
    int has_render = stasis_test_get_render_submission_state(render, 7);
    int has_lifecycle = stasis_gfx_get_resource_lifecycle(lifecycle, 6);
    int has_presentation = stasis_test_get_display_presentation(presentation, 14);
    int32_t checksum = seam_global(seam_state_checksum);
    char input_presentation[192] = "null";
    if (has_presentation) {
        snprintf(
            input_presentation,
            sizeof(input_presentation),
            "{\"native_viewport\":[%.3f,%.3f,%.3f,%.3f]}",
            presentation[0],
            presentation[1],
            presentation[2],
            presentation[3]
        );
    }
    SDL_Log(
        "Stasis seam: {\"schema\":\"stasis.seam_test.v1\",\"test_id\":\"%s\","
        "\"event\":\"%s\",\"frame\":%d,\"state_checksum\":%d,"
        "\"accepted\":%d,\"rejected\":%d,\"presented\":%d,"
        "\"validation\":%d,\"command_trace\":%u,"
        "\"probe_sequence\":%d,\"probe_kind\":%d,\"probe_tick\":%d,"
        "\"pointer_id\":%d,\"pointer_count\":%d,\"is_down\":%d,"
        "\"went_down\":%d,\"went_up\":%d,\"down_count\":%d,"
        "\"move_count\":%d,\"up_count\":%d,\"state_transitions\":%d,"
        "\"input_phase\":%d,\"x\":%.3f,\"y\":%.3f,"
        "\"dx\":%.3f,\"dy\":%.3f,\"x_n\":%.4f,\"y_n\":%.4f,"
        "\"safe_x\":%.3f,\"safe_y\":%.3f,\"safe_w\":%.3f,\"safe_h\":%.3f,"
        "\"input_presentation\":%s,"
        "\"logical_w\":%.3f,\"logical_h\":%.3f,"
        "\"native_w\":%d,\"native_h\":%d,"
        "\"drawable_w\":%d,\"drawable_h\":%d,"
        "\"display_generation\":%d,\"density_generation\":%d,"
        "\"frame_display_generation\":%d,\"frame_density_generation\":%d,"
        "\"content_scale\":%.4f,\"raster_scale\":%.4f,"
        "\"resource_state\":%d,\"surface_generation\":%d,"
        "\"renderer_generation\":%d,\"restore_attempts\":%d,"
        "\"restore_failures\":%d,\"restore_reason\":%d,"
        "\"asset_root\":\"%s\",\"asset_manifest_sha256\":\"%s\","
        "\"sprite_handle\":%d,\"font_handle\":%d,\"cached_text_handle\":%d,"
        "\"audio_handle\":%d,\"voice_handle\":%d,"
        "\"direct_text_width\":%.3f,\"cached_text_width\":%.3f,"
        "\"audio_queued_before\":%d,\"audio_queued_after\":%d,"
        "\"audio_frames_mixed\":%d,\"audio_nonzero_after_prefix\":%d,"
        "\"audio_voice_state\":%d,\"audio_sample_checksum\":%u,"
        "\"audio_replay_checksum\":%u,\"audio_replay_matches\":%d,"
        "\"storage_phase\":%d,\"storage_loaded_value\":%d,"
        "\"storage_unrelated_scope\":%d,\"storage_unrelated_key\":%d,"
        "\"storage_traversal_rejected\":%d,\"storage_checksum\":%d}",
        test_id,
        event,
        frame,
        checksum,
        has_render ? render[0] : 0,
        has_render ? render[1] : 0,
        has_render ? render[2] : 0,
        has_render ? render[3] : 0,
        has_render ? (uint32_t)render[4] : 0U,
        seam_global(seam_probe_sequence),
        seam_global(seam_probe_kind),
        seam_global(seam_probe_tick),
        seam_global(seam_pointer_id),
        seam_global(seam_pointer_count),
        seam_global(seam_pointer_is_down),
        seam_global(seam_pointer_went_down),
        seam_global(seam_pointer_went_up),
        seam_global(seam_down_count),
        seam_global(seam_move_count),
        seam_global(seam_up_count),
        seam_global(seam_state_transitions),
        seam_global(seam_input_phase),
        seam_global(seam_pointer_x),
        seam_global(seam_pointer_y),
        seam_global(seam_pointer_dx),
        seam_global(seam_pointer_dy),
        seam_global(seam_pointer_x_n),
        seam_global(seam_pointer_y_n),
        seam_global(seam_safe_x),
        seam_global(seam_safe_y),
        seam_global(seam_safe_w),
        seam_global(seam_safe_h),
        input_presentation,
        seam_global(seam_logical_w),
        seam_global(seam_logical_h),
        seam_global(seam_native_w),
        seam_global(seam_native_h),
        seam_global(seam_drawable_w),
        seam_global(seam_drawable_h),
        seam_global(seam_display_generation),
        seam_global(seam_density_generation),
        has_render ? render[5] : 0,
        has_render ? render[6] : 0,
        seam_global(seam_content_scale),
        seam_global(seam_raster_scale),
        has_lifecycle ? lifecycle[0] : 0,
        has_lifecycle ? lifecycle[1] : 0,
        has_lifecycle ? lifecycle[2] : 0,
        has_lifecycle ? lifecycle[3] : 0,
        has_lifecycle ? lifecycle[4] : 0,
        has_lifecycle ? lifecycle[5] : 0,
        SDL_getenv("STASIS_ASSET_ROOT") ? SDL_getenv("STASIS_ASSET_ROOT") : "",
        SDL_getenv("STASIS_ASSET_MANIFEST_SHA256") ? SDL_getenv("STASIS_ASSET_MANIFEST_SHA256") : "",
        seam_global(seam_sprite_handle),
        seam_global(seam_font_handle),
        seam_global(seam_cached_text_handle),
        seam_global(seam_audio_handle),
        seam_global(seam_voice_handle),
        seam_global(seam_direct_text_width),
        seam_global(seam_cached_text_width),
        seam_audio_queued_before,
        seam_audio_queued_after,
        seam_audio_frames_mixed,
        seam_audio_nonzero_after_prefix,
        seam_audio_voice_state,
        seam_audio_sample_checksum,
        seam_audio_replay_checksum,
        seam_audio_replay_matches,
        seam_global(seam_storage_phase),
        seam_global(seam_storage_loaded_value),
        seam_global(seam_storage_unrelated_scope),
        seam_global(seam_storage_unrelated_key),
        seam_global(seam_storage_traversal_rejected),
        seam_global(seam_storage_checksum)
    );
}
#endif

static void report_runtime_status(const char *stage, int status) {
    char message[256];
    snprintf(message, sizeof(message), "%s stopped with status %d", stage, status);
    stasis_host_report_runtime_error(message);
}

static void stasis_network_client_provision_from_shell(void) {
#if defined(STASIS_DESKTOP_MONOLITH) && defined(STASIS_NETWORK_CLIENT_ENABLED)
    const char *join_url = SDL_getenv("STASIS_NETWORK_JOIN_URL");
    if (join_url != NULL && join_url[0] != '\0') {
        size_t length = strlen(join_url);
        if (length <= 512) {
            (void)stasis_mobile_network_client_provision(join_url, length);
        }
        SDL_Environment *environment = SDL_GetEnvironment();
        if (environment != NULL) {
            (void)SDL_UnsetEnvironmentVariable(environment, "STASIS_NETWORK_JOIN_URL");
        }
        (void)SDL_unsetenv_unsafe("STASIS_NETWORK_JOIN_URL");
    }
#endif
}

static void stasis_mobile_wait_for_error_surface_quit(void) {
#if defined(__ANDROID__)
    SDL_Event event;
    if (!SDL_InitSubSystem(SDL_INIT_EVENTS) && !SDL_Init(SDL_INIT_EVENTS)) {
        stasis_pregraphics_info_log(
            "Stasis error surface could not initialize events: %s", SDL_GetError()
        );
        return;
    }
    stasis_pregraphics_info_log("Stasis error surface waiting for quit");
    while (SDL_WaitEvent(&event)) {
        if (event.type == SDL_EVENT_QUIT) {
            break;
        }
    }
#endif
}

static const char *mobile_entry_name(int32_t entry) {
    switch (entry) {
        case STASIS_MOBILE_RUNTIME_ENTRY_MAIN: return "main";
        case STASIS_MOBILE_RUNTIME_ENTRY_TICK: return "tick";
        case STASIS_MOBILE_RUNTIME_ENTRY_RENDER: return "render";
        default: return "unknown";
    }
}

#if defined(STASIS_ENABLE_SEAM_TESTS)
static void log_asset_rejection_marker(const char *test_id, const char *diagnostic) {
    char escaped[512];
    size_t output = 0;
    for (size_t index = 0; diagnostic[index] != '\0' && output + 2 < sizeof(escaped); index++) {
        unsigned char byte = (unsigned char)diagnostic[index];
        if (byte == '"' || byte == '\\') {
            escaped[output++] = '\\';
            escaped[output++] = (char)byte;
        } else if (byte == '\n') {
            escaped[output++] = '\\';
            escaped[output++] = 'n';
        } else if (byte == '\r') {
            escaped[output++] = '\\';
            escaped[output++] = 'r';
        } else if (byte == '\t') {
            escaped[output++] = '\\';
            escaped[output++] = 't';
        } else if (byte < 0x20) {
            escaped[output++] = '?';
        } else {
            escaped[output++] = (char)byte;
        }
    }
    escaped[output] = '\0';
    stasis_pregraphics_info_log(
        "Stasis seam: {\"schema\":\"stasis.seam_test.v1\","
        "\"test_id\":\"%s\",\"event\":\"asset_rejected\","
        "\"frame\":0,\"initialized\":0,\"accepted\":0,"
        "\"rejected\":1,\"presented\":0,\"validation\":0,"
        "\"asset_error\":\"%s\"}",
        test_id,
        escaped
    );
}

static void log_entry_failure_marker(
    const char *test_id,
    const char *entry,
    int32_t code
) {
    int32_t render[7] = {0};
    int has_render = stasis_test_get_render_submission_state(render, 7);
    stasis_pregraphics_info_log(
        "Stasis seam: {\"schema\":\"stasis.seam_test.v1\","
        "\"test_id\":\"%s\",\"event\":\"entry_failure\",\"frame\":0,"
        "\"entry\":\"%s\",\"code\":%d,\"main_calls\":%d,"
        "\"tick_calls\":%d,\"render_calls\":%d,\"accepted\":%d,"
        "\"rejected\":%d,\"presented\":%d,\"validation\":%d}",
        test_id,
        entry,
        code,
        seam_global(seam_main_calls),
        seam_global(seam_tick_calls),
        seam_global(seam_render_calls),
        has_render ? render[0] : 0,
        has_render ? render[1] : 0,
        has_render ? render[2] : 0,
        has_render ? render[3] : 0
    );
}
#endif

static int configure_asset_root(void) {
#if defined(STASIS_DESKTOP_MONOLITH)
    const char *base = SDL_GetBasePath();
    char path[1024];
    int written;
    if (base == NULL) {
        return -1;
    }
#if defined(_WIN32)
    written = snprintf(path, sizeof(path), "%sapp", base);
    if (written < 0 || (size_t)written >= sizeof(path)) {
        return -1;
    }
    return _putenv_s("STASIS_ASSET_ROOT", _access(path, 0) == 0 ? path : ".");
#else
#if defined(__APPLE__)
    written = snprintf(path, sizeof(path), "%s../../../", base);
#else
    written = snprintf(path, sizeof(path), "%s", base);
#endif
    if (written < 0 || (size_t)written >= sizeof(path)) {
        return -1;
    }
    return setenv("STASIS_ASSET_ROOT", path, 1);
#endif
#elif defined(__APPLE__) && !defined(__ANDROID__)
    const char *base = SDL_GetBasePath();
    if (base == NULL) {
        return -1;
    }
    char path[1024];
    int written = snprintf(
        path,
        sizeof(path),
        "%sstasis_game/@STASIS_ASSET_BASE@",
        base
    );
    if (written < 0 || (size_t)written >= sizeof(path)) {
        return -1;
    }
    return setenv("STASIS_ASSET_ROOT", path, 1);
#else
    return 0;
#endif
}

static int load_replay_argument(
    int argc,
    char **argv,
    uint8_t **output,
    size_t *output_size,
    const char **error
) {
    const char *import_error = SDL_getenv("STASIS_REPLAY_IMPORT_ERROR");
    if (import_error != NULL && import_error[0] != '\0') {
        *error = import_error;
        return 0;
    }
    const char *path = NULL;
    for (int index = 1; index < argc; ++index) {
        if (strcmp(argv[index], "--replay") == 0) {
            if (path != NULL || index + 1 >= argc || argv[index + 1][0] == '\0') {
                *error = "Stasis packaged --replay requires exactly one file path";
                return 0;
            }
            path = argv[++index];
        } else if (strncmp(argv[index], "--replay=", 9) == 0) {
            if (path != NULL || argv[index][9] == '\0') {
                *error = "Stasis packaged --replay requires exactly one file path";
                return 0;
            }
            path = argv[index] + 9;
        }
    }
    if (path == NULL) path = SDL_getenv("STASIS_REPLAY_PATH");
    if (path == NULL || path[0] == '\0') return 1;
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        *error = "Stasis could not open the packaged replay file";
        return 0;
    }
    if (fseek(file, 0, SEEK_END) != 0) {
        fclose(file);
        *error = "Stasis could not seek the packaged replay file";
        return 0;
    }
    long length = ftell(file);
    if (length <= 0 || (uint64_t)length > STASIS_REPLAY_MAX_FILE_BYTES) {
        fclose(file);
        *error = "Stasis packaged replay exceeds its bounded file limit";
        return 0;
    }
    if (fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        *error = "Stasis could not rewind the packaged replay file";
        return 0;
    }
    uint8_t *bytes = (uint8_t *)malloc((size_t)length);
    if (bytes == NULL) {
        fclose(file);
        *error = "Stasis could not allocate the packaged replay file";
        return 0;
    }
    size_t read_bytes = fread(bytes, 1U, (size_t)length, file);
    int close_result = fclose(file);
    if (read_bytes != (size_t)length || close_result != 0) {
        free(bytes);
        *error = "Stasis could not read the packaged replay file";
        return 0;
    }
    *output = bytes;
    *output_size = read_bytes;
    return 1;
}

#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
static uint32_t stasis_desktop_adapter_platform(void) {
#if defined(_WIN32)
    return STASIS_DESKTOP_ADAPTER_PLATFORM_WINDOWS;
#elif defined(__APPLE__) && !defined(__ANDROID__)
    return STASIS_DESKTOP_ADAPTER_PLATFORM_MACOS;
#else
    return STASIS_DESKTOP_ADAPTER_PLATFORM_LINUX;
#endif
}

static int stasis_desktop_adapter_failed(const char *hook, int32_t result) {
    char message[192];
    snprintf(
        message,
        sizeof(message),
        "Stasis desktop native adapter %s failed with code %d",
        hook,
        result
    );
    stasis_host_report_runtime_error(message);
    SDL_Log("%s", message);
    return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
}
#endif

int SDL_main(int argc, char **argv) {
#if defined(__ANDROID__) && defined(STASIS_ANDROID_SCENE3D)
    if (!SDL_SetHintWithPriority("STASIS_ANDROID_SCENE3D", "1", SDL_HINT_OVERRIDE)) {
        stasis_host_report_runtime_error("Stasis could not select the Android Scene3D renderer");
        SDL_Log("Scene3D renderer selection failed: %s", SDL_GetError());
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
#endif
    /* Only the decoders this game's assets need are linked into the build. */
#if defined(STASIS_LINK_IMAGE_JPG)
    stasis_image_register_decoder(STASIS_IMAGE_FORMAT_JPG, stasis_image_decode_jpg);
#endif
#if defined(STASIS_LINK_IMAGE_WEBP)
    stasis_image_register_decoder(STASIS_IMAGE_FORMAT_WEBP, stasis_image_decode_webp);
#endif
    stasis_mobile_set_external_url_opener(stasis_open_external_url);
    uint8_t *replay_bytes = NULL;
    size_t replay_byte_count = 0U;
    const char *replay_error = NULL;
    if (!load_replay_argument(
            argc, argv, &replay_bytes, &replay_byte_count, &replay_error)) {
        stasis_host_report_runtime_error(replay_error);
        SDL_Log("%s", replay_error);
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
#if !defined(STASIS_HAS_PUBLISHED_REPLAY_IDENTITY)
    if (replay_bytes != NULL) {
        free(replay_bytes);
        stasis_host_report_runtime_error(
            "Stasis packaged replay metadata is unavailable in this build");
        SDL_Log("Stasis packaged replay metadata is unavailable in this build");
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
#endif
    stasis_network_client_provision_from_shell();
    if (configure_asset_root() != 0) {
        stasis_host_report_runtime_error("Stasis could not configure the bundled asset root");
        SDL_Log("Stasis could not configure the bundled asset root");
        free(replay_bytes);
        stasis_mobile_network_client_shutdown();
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
    const char *asset_error = SDL_getenv("STASIS_ASSET_VERIFICATION_ERROR");
    if (asset_error != NULL && asset_error[0] != '\0') {
        stasis_host_report_runtime_error(asset_error);
        stasis_pregraphics_info_log(
            "Stasis IT-022 asset verification rejected package: %s", asset_error
        );
#if defined(STASIS_ENABLE_SEAM_TESTS)
        const char *seam_test_id = SDL_getenv("STASIS_SEAM_TEST_ID");
        if (seam_test_id != NULL && strcmp(seam_test_id, "IT-022") == 0) {
            log_asset_rejection_marker(seam_test_id, asset_error);
        }
#endif
        free(replay_bytes);
        stasis_mobile_network_client_shutdown();
        stasis_mobile_wait_for_error_surface_quit();
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
    SDL_Log(
        "Stasis provenance: %s tag=%s commit=%s renderer=gfx_cmd schema=7",
        STASIS_PACKAGE_BUILD_LABEL,
        STASIS_PACKAGE_RELEASE_TAG,
        STASIS_PACKAGE_SOURCE_COMMIT
    );
    StasisMobileGameEntries game = {
        STASIS_AOT_BIND_RUNTIME_GLOBALS,
        STASIS_AOT_MAIN,
        STASIS_AOT_TICK,
        STASIS_AOT_RENDER,
    };
    StasisMobileRuntimeConfig config = {
        1280,
        720,
        "@STASIS_APP_NAME@",
        replay_bytes,
        replay_byte_count,
#if defined(STASIS_HAS_PUBLISHED_REPLAY_IDENTITY)
        replay_bytes == NULL ? NULL : stasis_published_replay_compatibility(),
        replay_bytes == NULL ? NULL : stasis_published_replay_state_descriptor(),
        replay_bytes == NULL ? (StasisReplayStateOps){0}
                             : stasis_published_replay_state_ops(),
#else
        NULL,
        NULL,
        {0},
#endif
    };
#if defined(STASIS_HAS_PUBLISHED_REPLAY_IDENTITY)
    configure_game_input();
#endif
    if (!stasis_gfx_set_sprite_atlas_page_size(STASIS_SPRITE_ATLAS_PAGE_SIZE)) {
        stasis_host_report_runtime_error("Stasis rejected graphics.sprite_atlas_page_size");
        SDL_Log("Stasis rejected graphics.sprite_atlas_page_size");
        free(replay_bytes);
        stasis_mobile_network_client_shutdown();
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
#if STASIS_SHRINK_UNUSED_SPRITES
    if (!stasis_gfx_set_shrink_unused_sprites(1)) {
        stasis_host_report_runtime_error("Stasis rejected graphics.shrink_unused_sprites");
        SDL_Log("Stasis rejected graphics.shrink_unused_sprites");
        free(replay_bytes);
        stasis_mobile_network_client_shutdown();
        return STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
    }
#endif
#if defined(STASIS_ENABLE_SEAM_TESTS)
    const char *seam_test_id = SDL_getenv("STASIS_SEAM_TEST_ID");
    seam_it021_audio = seam_test_id != NULL && strcmp(seam_test_id, "IT-021") == 0;
    if (seam_it021_audio && !stasis_set_recording_audio_config(1)) {
        SDL_Log("Stasis IT-021 failed to enable recording audio configuration");
    }
#endif
    int status = stasis_mobile_runtime_initialize(&config, &game);
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
    StasisDesktopAdapterContext desktop_adapter_context = {0};
    int desktop_adapter_initialized = 0;
    int desktop_adapter_was_foreground = 0;
#endif
    if (status != STASIS_MOBILE_RUNTIME_OK) {
        if (stasis_mobile_runtime_last_entry_result() == 0) {
            report_runtime_status("Stasis mobile initialization", status);
            SDL_Log("Stasis mobile initialization stopped with status %d", status);
        }
    } else {
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
        uint32_t native_window_kind = STASIS_DESKTOP_ADAPTER_WINDOW_NONE;
        uintptr_t native_window =
            stasis_mobile_runtime_native_window(&native_window_kind);
        if (native_window == (uintptr_t)0 ||
                native_window_kind == STASIS_DESKTOP_ADAPTER_WINDOW_NONE) {
            status = stasis_desktop_adapter_failed("native window", -1);
        } else {
            desktop_adapter_context = (StasisDesktopAdapterContext){
                sizeof(StasisDesktopAdapterContext),
                STASIS_DESKTOP_ADAPTER_ABI_VERSION,
                stasis_desktop_adapter_platform(),
                native_window_kind,
                STASIS_DESKTOP_ADAPTER_WINDOW_BORROWED_RUNTIME,
                0,
                native_window,
            };
            int32_t adapter_result =
                stasis_desktop_adapter_initialize(&desktop_adapter_context);
            if (adapter_result != 0) {
                status = stasis_desktop_adapter_failed(
                    "initialize", adapter_result);
            } else {
                desktop_adapter_initialized = 1;
                desktop_adapter_was_foreground =
                    stasis_mobile_runtime_window_is_foreground();
            }
        }
#endif
#if defined(STASIS_MOBILE_LAN_CHOOSER)
        if (status == STASIS_MOBILE_RUNTIME_OK && replay_bytes == NULL) {
            stasis_mobile_lan_begin();
            stasis_mobile_lan_present();
        }
#elif defined(STASIS_NETWORK_CLIENT_ENABLED)
        if (status == STASIS_MOBILE_RUNTIME_OK && stasis_web_network_supported()) {
            (void)stasis_mobile_network_client_connect();
        }
#endif
#if defined(STASIS_DESKTOP_MONOLITH) && defined(STASIS_NETWORK_ENABLED)
        if (status == STASIS_MOBILE_RUNTIME_OK) {
            int32_t supervision = stasis_mobile_network_publish_supervision_join_url();
            if (supervision < 0) {
                SDL_Log("Stasis network supervision readiness failed");
                status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            } else if (supervision == 0) {
                stasis_desktop_network_present_join_card();
            }
        }
#elif defined(__APPLE__) && !defined(__ANDROID__) && defined(STASIS_NETWORK_ENABLED) && !defined(STASIS_MOBILE_LAN_CHOOSER)
        if (status == STASIS_MOBILE_RUNTIME_OK) {
            stasis_mobile_network_present_join_url();
        }
#endif
#if defined(STASIS_ENABLE_SEAM_TESTS)
        if (seam_test_id != NULL && seam_test_id[0] != '\0') {
            log_seam_marker(seam_test_id, "initialized", 0);
        }
#endif
    }
    StasisMobileFramePacer frame_pacer;
#if defined(STASIS_DESKTOP_MONOLITH) && defined(STASIS_NETWORK_ENABLED)
    int network_join_shortcut_down = 0;
#endif
#if defined(STASIS_ENABLE_SEAM_TESTS)
    int32_t frame = 0;
    int32_t last_probe_sequence = 0;
    int32_t last_lifecycle[6] = {-1, -1, -1, -1, -1, -1};
    int ios_generics_acceptance =
        seam_test_id != NULL && strcmp(seam_test_id, "IOS-GENERICS") == 0;
    int android_generics_acceptance =
        seam_test_id != NULL && strcmp(seam_test_id, "ANDROID-GENERICS") == 0;
    int android_numeric_text_acceptance =
        seam_test_id != NULL && strcmp(seam_test_id, "ANDROID-NUMERIC-TEXT") == 0;
#if defined(STASIS_TEST_PRESENTATION_POISON)
    int ios_presentation_acceptance =
        seam_test_id != NULL &&
        strcmp(seam_test_id, "IOS-PRESENTATION-BASELINE") == 0;
    const char *ios_presentation_phase = NULL;
    int32_t ios_presentation_poison_state[40] = {0};
    if (ios_presentation_acceptance) {
        ios_presentation_phase = SDL_getenv("STASIS_PRESENTATION_PHASE");
        if (status != STASIS_MOBILE_RUNTIME_OK || ios_presentation_phase == NULL ||
                (strcmp(ios_presentation_phase, "initial") != 0 &&
                 strcmp(ios_presentation_phase, "relaunch") != 0) ||
                !stasis_test_poison_physical_target(
                    ios_presentation_poison_state, 40) ||
                stasis_test_presentation_poison_target_kind() != 1 ||
                !state_halves_match(ios_presentation_poison_state)) {
            SDL_Log("Stasis iOS presentation baseline could not poison and restore the physical window target");
            status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
        }
    }
#endif
    if (ios_generics_acceptance) {
        const char *bounds_index = SDL_getenv("STASIS_IOS_GENERICS_BOUNDS_INDEX");
        if (bounds_index != NULL && bounds_index[0] != '\0') {
            char *end = NULL;
            long parsed = strtol(bounds_index, &end, 10);
            if (end == bounds_index || *end != '\0' || parsed < INT32_MIN ||
                    parsed > INT32_MAX) {
                SDL_Log("Stasis iOS generics invalid bounds index: %s", bounds_index);
                status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            } else {
                seam_global(web_bounds_probe_index) = (int32_t)parsed;
                SDL_Log("Stasis iOS generics bounds probe index=%ld", parsed);
            }
        }
    }
    if (android_generics_acceptance) {
        const char *bounds_index = SDL_getenv("STASIS_ANDROID_GENERICS_BOUNDS_INDEX");
        if (bounds_index != NULL && bounds_index[0] != '\0') {
            char *end = NULL;
            long parsed = strtol(bounds_index, &end, 10);
            if (end == bounds_index || *end != '\0' ||
                    (parsed != -1 && parsed != 2)) {
                SDL_Log("Stasis Android generics invalid bounds index: %s", bounds_index);
                status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            } else {
                seam_global(web_bounds_probe_index) = (int32_t)parsed;
                SDL_Log("Stasis Android generics bounds probe index=%ld", parsed);
            }
        }
    }
#endif
    stasis_mobile_frame_pacer_reset(&frame_pacer, SDL_GetTicksNS());
    while (status == STASIS_MOBILE_RUNTIME_OK) {
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
        int32_t adapter_result =
            stasis_desktop_adapter_pump(&desktop_adapter_context);
        if (adapter_result == STASIS_DESKTOP_ADAPTER_PUMP_REQUEST_EXIT) {
            break;
        }
        if (adapter_result != STASIS_DESKTOP_ADAPTER_PUMP_CONTINUE) {
            status = stasis_desktop_adapter_failed("pump", adapter_result);
            break;
        }
#endif
        status = stasis_mobile_runtime_step();
        if (status == STASIS_MOBILE_RUNTIME_OK) {
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
            int desktop_adapter_is_foreground =
                stasis_mobile_runtime_window_is_foreground();
            if (desktop_adapter_is_foreground && !desktop_adapter_was_foreground) {
                adapter_result = stasis_desktop_adapter_on_foreground(
                    &desktop_adapter_context);
                if (adapter_result != 0) {
                    status = stasis_desktop_adapter_failed(
                        "on_foreground", adapter_result);
                }
            }
            desktop_adapter_was_foreground = desktop_adapter_is_foreground;
            if (status != STASIS_MOBILE_RUNTIME_OK) break;
#endif
#if defined(STASIS_DESKTOP_MONOLITH) && defined(STASIS_NETWORK_ENABLED)
            const bool *keys = SDL_GetKeyboardState(NULL);
            int shortcut_down = keys != NULL && keys[SDL_SCANCODE_F1];
            if (shortcut_down && !network_join_shortcut_down) {
                stasis_desktop_network_present_join_card();
            }
            network_join_shortcut_down = shortcut_down;
#endif
#if defined(STASIS_ENABLE_SEAM_TESTS)
            frame++;
            if (ios_generics_acceptance && frame == 1 &&
                    !write_ios_generics_receipt(frame)) {
                SDL_Log("Stasis iOS generics acceptance could not write its receipt");
                status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            }
#if defined(STASIS_TEST_PRESENTATION_POISON)
            if (ios_presentation_acceptance && frame == 1) {
                if (!write_ios_presentation_receipt(
                            ios_presentation_phase,
                            frame,
                            ios_presentation_poison_state)) {
                    SDL_Log("Stasis iOS presentation baseline could not write its receipt");
                    status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
                }
#if defined(__APPLE__) && !defined(__ANDROID__)
                else {
                    status = hold_ios_presentation_frame_for_capture(
                        ios_presentation_phase);
                }
#endif
            }
#endif
            if (android_generics_acceptance && frame == 1) {
                SDL_Log(
                    "Stasis Android generics: {\"schema\":\"stasis.android.generics.v2\","
                    "\"test_id\":\"ANDROID-GENERICS\",\"event\":\"oracle\","
                    "\"digest\":%d,\"math_raw_digest\":%d,\"frame\":%d}",
                    seam_global(generics_collections_digest_value),
                    seam_global(math_oracle_raw_digest_value),
                    frame);
            }
            if (android_numeric_text_acceptance && frame == 1 &&
                    !log_android_numeric_text_receipt()) {
                status = STASIS_MOBILE_RUNTIME_INVALID_ARGUMENT;
            }
            if (seam_it021_audio && !seam_it021_audio_collected &&
                    seam_global(seam_audio_handle) > 0 &&
                    seam_global(seam_voice_handle) > 0) {
                collect_it021_audio_telemetry();
                seam_it021_audio_collected = 1;
            }
            if (seam_test_id != NULL && (frame == 1 || (frame > 0 && frame % 30 == 0))) {
                log_seam_marker(seam_test_id, frame == 1 ? "frame" : "stable", frame);
            }
            if (seam_test_id != NULL) {
                int32_t lifecycle[6] = {0};
                if (stasis_gfx_get_resource_lifecycle(lifecycle, 6)) {
                    int changed = 0;
                    for (int index = 0; index < 6; index++) {
                        if (lifecycle[index] != last_lifecycle[index]) {
                            changed = 1;
                            last_lifecycle[index] = lifecycle[index];
                        }
                    }
                    if (changed) {
                        log_seam_marker(seam_test_id, "lifecycle", frame);
                    }
                }
                int32_t probe_sequence = seam_global(seam_probe_sequence);
                if (probe_sequence != last_probe_sequence) {
                    log_seam_marker(seam_test_id, "probe", frame);
                    last_probe_sequence = probe_sequence;
                }
            }
#endif
            uint64_t wait_ns = stasis_mobile_frame_pacer_wait_ns(
                &frame_pacer,
                SDL_GetTicksNS()
            );
            if (wait_ns > 0) {
                SDL_DelayPrecise(wait_ns);
            }
        }
    }
    SDL_Log("Stasis mobile loop stopped with status %d", status);
    int32_t game_result = stasis_mobile_runtime_last_entry_result();
    int32_t game_entry = stasis_mobile_runtime_last_entry();
    if (game_result != 0) {
        const char *entry_name = mobile_entry_name(game_entry);
        char message[256];
        snprintf(
            message,
            sizeof(message),
            "Stasis %s entry failed with code %d",
            entry_name,
            game_result
        );
        stasis_host_report_runtime_error(message);
        stasis_pregraphics_info_log("%s", message);
#if defined(STASIS_ENABLE_SEAM_TESTS)
        if (seam_test_id != NULL && strcmp(seam_test_id, "IT-024") == 0) {
            log_entry_failure_marker(seam_test_id, entry_name, game_result);
        }
#endif
    }
    if (replay_bytes != NULL) {
        const StasisReplayReceipt *receipt = stasis_mobile_runtime_replay_receipt();
        if (receipt != NULL) {
            SDL_Log(
                "Stasis replay receipt: code=%s tick=%llu interval_start=%llu verified=%u completed=%u diagnostic=%s",
                receipt->code,
                (unsigned long long)receipt->tick,
                (unsigned long long)receipt->interval_start,
                (unsigned)receipt->verified,
                (unsigned)receipt->completed,
                receipt->diagnostic
            );
        }
        if (receipt == NULL || receipt->result != STASIS_REPLAY_COMPLETE ||
                receipt->verified == 0 || receipt->completed == 0) {
            char message[640];
            const char *code = receipt != NULL && receipt->code[0] != '\0'
                ? receipt->code : "replay_incomplete";
            unsigned long long tick = receipt != NULL
                ? (unsigned long long)receipt->tick : 0ULL;
            const char *diagnostic = receipt != NULL && receipt->diagnostic[0] != '\0'
                ? receipt->diagnostic : "recording ended before final-state verification";
            snprintf(message, sizeof(message),
                "Stasis replay %s at tick %llu: %s", code, tick, diagnostic);
            stasis_host_report_runtime_error(message);
            stasis_pregraphics_info_log("%s", message);
            if (status == STASIS_MOBILE_RUNTIME_STOP_REQUESTED && game_result == 0) {
                status = STASIS_MOBILE_RUNTIME_REPLAY_INCOMPLETE;
            }
        }
    }
#if defined(STASIS_DESKTOP_NATIVE_ADAPTER)
    if (desktop_adapter_initialized) {
        stasis_desktop_adapter_shutdown(&desktop_adapter_context);
        desktop_adapter_initialized = 0;
    }
#endif
#if !defined(STASIS_MOBILE_LAN_CHOOSER)
    stasis_mobile_network_client_shutdown();
#endif
    stasis_mobile_runtime_shutdown();
    free(replay_bytes);
    if (game_result != 0) {
#if defined(__ANDROID__)
        stasis_mobile_wait_for_error_surface_quit();
#endif
        return game_result;
    }
    if (status != STASIS_MOBILE_RUNTIME_STOP_REQUESTED) {
        report_runtime_status("Stasis mobile loop", status);
    }
    return status == STASIS_MOBILE_RUNTIME_STOP_REQUESTED ? 0 : status;
}

#if defined(STASIS_DESKTOP_MONOLITH)
int main(int argc, char **argv) {
    SDL_SetMainReady();
    return SDL_main(argc, argv);
}
#endif
