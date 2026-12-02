#include "stasis_mobile_aot_runtime.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
#include "stasis_network.h"
#endif

#define CHECK(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "check failed at %s:%d: %s\n", __FILE__, __LINE__, #condition); \
        exit(1); \
    } \
} while (0)

#define STRESS_SCALAR_COUNT 2100

/* Host extern array words: data, len, length cell, char_length cell. */
#define TXT(buf) (uint8_t *)(buf), (int32_t)sizeof(buf), &buf##_n, NULL
#define BYTES(buf, count) (uint8_t *)(buf), (int32_t)(count), NULL, NULL

static int32_t add_two(int32_t left, int32_t right) {
    return left + right;
}

static int32_t hash_text(const char *text) {
    uint32_t hash = 2166136261u;
    const unsigned char *cursor = (const unsigned char *)text;
    while (*cursor != 0) {
        hash ^= (uint32_t)*cursor++;
        hash *= 16777619u;
    }
    return (int32_t)hash;
}

static char last_sprite_path[64];
static float last_audio_samples[4];
static int last_audio_frames;
static int sprite_handle_to_load = 1;
static int released_sprite_handle;
static char last_cached_text[64];
static int released_sprite_count;
static unsigned char last_published_rgba[16];
static int last_published_width;
static int last_published_height;
static char saved_scope[64];
static char saved_key[64];
static int saved_value;
static int has_saved_value;
static char saved_ascii[64];
static int saved_ascii_length;
static char clipboard_ascii[64] = "GG1-clipboard";
static int profile_start_logs;
static int profile_row_logs;
static int profile_done_logs;
static char profile_row[256];
static int external_url_calls;

static int open_external_url(const char *url, int32_t length) {
    CHECK(length == 27);
    CHECK(memcmp(url, "https://www.maddoxlabs.com/", 27) == 0);
    external_url_calls += 1;
    return 1;
}

#if defined(STASIS_NETWORK_CLIENT_ENABLED)
struct stasis_network_client {
    int32_t connected;
    int32_t background;
    int32_t seat;
    int32_t sequence;
    unsigned char queued[16];
    size_t queued_length;
    unsigned char sent[16];
    size_t sent_length;
};
static int client_destroy_count;

uint32_t stasis_network_client_abi_version(void) { return 1; }
stasis_network_client *stasis_network_client_create(const char *url, size_t length) {
    stasis_network_client *client;
    if (url == NULL || length < 8 || memcmp(url, "http://", 7) != 0) return NULL;
    client = (stasis_network_client *)calloc(1, sizeof(*client));
    if (client != NULL) client->seat = -1;
    return client;
}
int32_t stasis_network_client_connect(stasis_network_client *client) {
    if (client == NULL) return -1;
    client->connected = 1;
    return 0;
}
int32_t stasis_network_client_disconnect(stasis_network_client *client) {
    if (client == NULL) return -1;
    client->connected = 0;
    return 0;
}
int32_t stasis_network_client_set_background(stasis_network_client *client, int32_t value) {
    if (client == NULL) return -1;
    client->background = value != 0;
    return 0;
}
int32_t stasis_network_client_status(stasis_network_client *client) {
    return client != NULL && client->connected && !client->background
        ? STASIS_NETWORK_CLIENT_STATUS_CONNECTED
        : STASIS_NETWORK_CLIENT_STATUS_DISCONNECTED;
}
int32_t stasis_network_client_poll(stasis_network_client *client, unsigned char *out,
        size_t capacity) {
    if (client == NULL || out == NULL) return -1;
    if (client->queued_length == 0) return 0;
    if (capacity < client->queued_length) return -1;
    memcpy(out, client->queued, client->queued_length);
    int32_t length = (int32_t)client->queued_length;
    client->queued_length = 0;
    return length;
}
int32_t stasis_network_client_send(stasis_network_client *client,
        const unsigned char *payload, size_t length) {
    if (client == NULL || payload == NULL || length > sizeof(client->sent)) return -1;
    memcpy(client->sent, payload, length);
    client->sent_length = length;
    memcpy(client->queued, payload, length);
    client->queued_length = length;
    return 0;
}
int32_t stasis_network_client_checkpoint(stasis_network_client *client, int32_t seat,
        int32_t sequence) {
    if (client == NULL) return -1;
    client->seat = seat;
    client->sequence = sequence;
    return 0;
}
int32_t stasis_network_client_resume_seat(stasis_network_client *client) {
    return client == NULL ? -1 : client->seat;
}
int32_t stasis_network_client_last_sequence(stasis_network_client *client) {
    return client == NULL ? 0 : client->sequence;
}
void stasis_network_client_destroy(stasis_network_client *client) {
    if (client != NULL) client_destroy_count += 1;
    free(client);
}
#endif

void stasis_host_log_message(const char *message) {
    if (message == NULL) return;
    if (strncmp(message, "STASIS_PROFILE_START|", 21) == 0) profile_start_logs += 1;
    if (strncmp(message, "STASIS_PROFILE|", 15) == 0) {
        profile_row_logs += 1;
        snprintf(profile_row, sizeof(profile_row), "%s", message);
    }
    if (strncmp(message, "STASIS_PROFILE_DONE|", 20) == 0) profile_done_logs += 1;
}

int stasis_audio_init(int rate, int channels, int latency) {
    return rate > 0 && channels == 2 && latency > 0;
}
void stasis_audio_shutdown(void) {}
int stasis_audio_is_available(void) { return 1; }
int stasis_audio_get_sample_rate(void) { return 48000; }
int stasis_audio_get_channels(void) { return 2; }
int stasis_audio_get_queued_frames(void) { return 0; }
int stasis_audio_get_underruns(void) { return 0; }
int stasis_audio_push_f32_interleaved(const float *samples, int frames) {
    int index;
    if (samples == NULL || frames <= 0) return 0;
    last_audio_frames = frames;
    for (index = 0; index < 4 && index < frames * 2; index += 1) {
        last_audio_samples[index] = samples[index];
    }
    return frames;
}
int stasis_audio_load_wav(const char *path) { return path ? 1 : 0; }
void stasis_audio_release(int asset_handle) { (void)asset_handle; }
int stasis_audio_play(int asset_handle, int loop, float volume, float pan) {
    return asset_handle + loop + (int)volume + (int)pan;
}
void stasis_audio_stop(int voice_handle) { (void)voice_handle; }
int stasis_audio_voice_is_playing(int voice_handle) { return voice_handle > 0; }
void stasis_audio_voice_set_paused(int voice_handle, int paused) { (void)voice_handle; (void)paused; }
void stasis_audio_voice_set_volume_pan(int voice_handle, float volume, float pan) {
    (void)voice_handle; (void)volume; (void)pan;
}
int stasis_audio_load_music(const char *path) { return path ? 2 : 0; }
int stasis_audio_load_effect(const char *path) { return path ? 3 : 0; }
int stasis_audio_play_music(int asset_handle, int loop, float volume) {
    return asset_handle + loop + (int)volume;
}
void stasis_audio_stop_music(int asset_handle) { (void)asset_handle; }
void stasis_audio_pause_music(int asset_handle, int paused) { (void)asset_handle; (void)paused; }
void stasis_audio_set_music_volume(int asset_handle, float volume) {
    (void)asset_handle; (void)volume;
}
int stasis_audio_play_effect(int asset_handle, float volume) {
    return asset_handle + (int)volume;
}
int stasis_gfx_load_sprite(const char *path, int max_w, int max_h) {
    if (path != NULL) {
        strncpy(last_sprite_path, path, sizeof(last_sprite_path) - 1);
        last_sprite_path[sizeof(last_sprite_path) - 1] = '\0';
    }
    return path != NULL && max_w > 0 && max_h > 0 ? sprite_handle_to_load : 0;
}
int stasis_gfx_create_sprite_rgba(const unsigned char *rgba, int width, int height) {
    if (rgba == NULL || width <= 0 || height <= 0) return 0;
    if (width * height <= 4) memcpy(last_published_rgba, rgba, (size_t)(width * height * 4));
    last_published_width = width;
    last_published_height = height;
    return 77;
}
int stasis_gfx_published_generation(void) { return 3; }
int stasis_asset_request_sprite(const char *path, int max_w, int max_h) { return path && max_w && max_h ? 31 : 0; }
int stasis_asset_request_audio(const char *path) { return path ? 32 : 0; }
int stasis_asset_task_poll(int task) { return task > 0 ? 3 : 0; }
int stasis_asset_task_take_handle(int task) { return task > 0 ? 33 : 0; }
void stasis_asset_task_cancel(int task) { (void)task; }
void stasis_gfx_release_sprite(int handle) {
    released_sprite_handle = handle;
    released_sprite_count += 1;
}
void stasis_gfx_release_font(int handle) { (void)handle; }
int stasis_gfx_dump_bmp(const char *path) { return path != NULL; }
int stasis_gfx_dump_png(const char *path) { return path != NULL; }
int stasis_gfx_cache_text(int font, const char *text) {
    if (text != NULL) {
        strncpy(last_cached_text, text, sizeof(last_cached_text) - 1);
        last_cached_text[sizeof(last_cached_text) - 1] = '\0';
    }
    return font + (text != NULL);
}
int stasis_gfx_replace_text(int handle, int font, const char *text) { return handle > 0 ? handle : font + (text != NULL); }
int stasis_gfx_poll_reload(int handle) { return handle; }
float stasis_gfx_measure_text_cached(int handle) { return (float)handle; }
float stasis_gfx_measure_text_cached_height(int handle) { return (float)handle + 1.0f; }
int stasis_load_font(const char *path, int size) { return path != NULL ? size : 0; }
int stasis_font_status(int handle) { return handle > 0 ? 3 : 0; }
float stasis_measure_text(int font, const char *text) {
    return text != NULL ? (float)font : 0.0f;
}
void stasis_sleep_ms(int ms) { (void)ms; }
int stasis_storage_load_i32(const char *scope, const char *key, int fallback) {
    if (has_saved_value && scope != NULL && key != NULL &&
        strcmp(scope, saved_scope) == 0 && strcmp(key, saved_key) == 0) {
        return saved_value;
    }
    return fallback;
}
int stasis_storage_save_i32(const char *scope, const char *key, int value) {
    if (scope == NULL || key == NULL) return 0;
    strncpy(saved_scope, scope, sizeof(saved_scope) - 1);
    saved_scope[sizeof(saved_scope) - 1] = '\0';
    strncpy(saved_key, key, sizeof(saved_key) - 1);
    saved_key[sizeof(saved_key) - 1] = '\0';
    saved_value = value;
    has_saved_value = 1;
    return 1;
}
int stasis_storage_load_ascii(const char *scope, const char *key, char *out, int capacity) {
    int count = saved_ascii_length;
    if (scope == NULL || key == NULL || count > capacity) return -1;
    memcpy(out, saved_ascii, (size_t)count);
    return count;
}
int stasis_storage_save_ascii(const char *scope, const char *key, const char *value, int length) {
    if (scope == NULL || key == NULL || value == NULL || length < 0 || length > 63) return 0;
    memcpy(saved_ascii, value, (size_t)length);
    saved_ascii_length = length;
    return 1;
}
int stasis_clipboard_load_ascii(char *out, int capacity) {
    int count = (int)strlen(clipboard_ascii);
    if (out == NULL || count > capacity) return -1;
    memcpy(out, clipboard_ascii, (size_t)count);
    return count;
}
int stasis_clipboard_save_ascii(const char *value, int length) {
    if (value == NULL || length < 0 || length > 63) return 0;
    memcpy(clipboard_ascii, value, (size_t)length);
    clipboard_ascii[length] = '\0';
    return 1;
}

int main(void) {
    enum { STRESS_LITERAL_COUNT = 640 };
    int32_t external = 4;
    uint8_t url_ok[27];
    uint8_t url_bad[19];
    int32_t url_ok_n = 27;
    int32_t url_bad_n = 19;
    uint8_t aot_text_src[8];
    uint8_t field_src[5] = {'f', 'i', 'e', 'l', 'd'};
    uint8_t scope_text[11];
    uint8_t key_text[13];
    int32_t scope_text_n = 11;
    int32_t key_text_n = 13;
    uint8_t font_path[] = "asset/path/rebound.ttf";
    int32_t font_path_n = (int32_t)sizeof(font_path) - 1;
    int32_t dynamic_path_n = 10;
    int32_t dynamic_price_n = 7;
    int32_t malformed_utf8_n = 2;
    int32_t ascii_value_n = 8;
    int32_t ascii_out_n = 0;
    int32_t platform_key_n = 8;
    int32_t platform_text_n = 0;
    int32_t platform_text_chars = 0;
    int32_t external_array[3] = {7, 8, 9};
    float external_audio[4] = {0.1f, -0.1f, 0.2f, -0.2f};
    int32_t overlapping_i32[5] = {1, 2, 3, 4, 5};
    float overlapping_f32[5] = {1, 2, 3, 4, 5};
    uint8_t external_u8[4] = {1, 2, 3, 4};
    uint16_t external_u16[2] = {0x1234, 0x2345};
    uint8_t aot_text_out[16] = {0};
    uint8_t dynamic_path[] = "sprite.bmp";
    uint8_t dynamic_price[] = {0xe2, 0x82, 0xac, '2', '.', '9', '9'};
    uint8_t malformed_utf8[] = {0xc3, 0x28};
    uint8_t ascii_value[] = "GG1-test";
    uint8_t ascii_out[32] = {0};
    uint8_t platform_key[] = "power_up";
    int32_t platform_fields[5] = {0};
    uint8_t platform_text[32] = {0};
    uint8_t literal_out[8] = {0};
    uint8_t utf8_out[16] = {0};
    uint8_t raw_out[4] = {0};
#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    uint8_t client_payload[4] = {9, 8, 7, 6};
    uint8_t client_out[4] = {0};
#endif
    int32_t sprite_handle[1] = {0};
    int32_t sprite_width[1] = {0};
    int32_t sprite_height[1] = {0};
    int32_t text_font[1] = {0};
    int32_t text_handle[1] = {0};
    float text_width[1] = {0};
    float text_height[1] = {0};
    int32_t *owned;
    char stress_literals[STRESS_LITERAL_COUNT][32];
    int stress_index;
    char escaped_json[64];
    const char json_controls[] = {'"', '\\', '\b', '\f', '\n', '\r', '\t', 1, 'A', 0};
    int32_t stress_i32[STRESS_SCALAR_COUNT / 3] = {0};
    float stress_f32[STRESS_SCALAR_COUNT / 3] = {0};
    double stress_f64[STRESS_SCALAR_COUNT / 3] = {0};

    CHECK(stasis_mobile_json_escape(json_controls, escaped_json, sizeof(escaped_json)) == 1);
    CHECK(strcmp(escaped_json, "\\\"\\\\\\b\\f\\n\\r\\t\\u0001A") == 0);
    CHECK(stasis_mobile_json_escape("too long", escaped_json, 2) == 0);
    CHECK(escaped_json[0] == '\0');

    stasis_mobile_aot_reset();
    memcpy(url_ok, "https://www.maddoxlabs.com/", 27);
    memcpy(url_bad, "file:///not-allowed", 19);
    CHECK(stasis_jit_open_external_url(TXT(url_bad)) == -1);
    CHECK(stasis_jit_open_external_url(TXT(url_ok)) == 0);
    stasis_mobile_set_external_url_opener(open_external_url);
    CHECK(stasis_jit_open_external_url(TXT(url_ok)) == 1);
    url_ok_n = 28;
    CHECK(stasis_jit_open_external_url(TXT(url_ok)) == -1);
    url_ok_n = 27;
    CHECK(external_url_calls == 1);
    stasis_jit_global_i32_store(10, 42);
    CHECK(stasis_jit_global_i32_load(10) == 42);

    stasis_jit_register_global_i32_ptr(11, &external);
    stasis_jit_global_i32_store(11, 6);
    CHECK(external == 6);

    stasis_mobile_aot_reset();
    for (stress_index = 0; stress_index < STRESS_SCALAR_COUNT; stress_index += 1) {
        int lane = stress_index / 3;
        int32_t hash = 100000 + stress_index;
        if (stress_index % 3 == 0) {
            stasis_jit_register_global_i32_ptr(hash, &stress_i32[lane]);
        } else if (stress_index % 3 == 1) {
            stasis_jit_register_global_f32_ptr(hash, &stress_f32[lane]);
        } else {
            stasis_jit_register_global_f64_ptr(hash, &stress_f64[lane]);
        }
    }
    CHECK(stasis_mobile_aot_registration_succeeded());
    stasis_jit_global_i32_store(100000, 17);
    stasis_jit_global_f32_store(100001, 18.5f);
    stasis_jit_global_f64_store(100000 + STRESS_SCALAR_COUNT - 1, 19.5);
    CHECK(stress_i32[0] == 17);
    CHECK(stress_f32[0] == 18.5f);
    CHECK(stress_f64[(STRESS_SCALAR_COUNT - 1) / 3] == 19.5);
    CHECK(stasis_jit_global_i32_load(100000) == 17);
    CHECK(stasis_jit_global_f32_load(100001) == 18.5f);
    CHECK(stasis_jit_global_f64_load(100000 + STRESS_SCALAR_COUNT - 1) == 19.5);

    stasis_mobile_aot_reset();
    CHECK(stasis_mobile_aot_registration_succeeded());
    CHECK(stasis_jit_global_i32_load(100000) == 0);
    CHECK(stasis_jit_global_f64_load(100000 + STRESS_SCALAR_COUNT - 1) == 0.0);
    stress_f64[(STRESS_SCALAR_COUNT - 1) / 3] = 21.5;
    stasis_jit_register_global_f64_ptr(
        100000 + STRESS_SCALAR_COUNT - 1,
        &stress_f64[(STRESS_SCALAR_COUNT - 1) / 3]);
    CHECK(stasis_jit_global_f64_load(100000 + STRESS_SCALAR_COUNT - 1) == 21.5);

    stasis_mobile_aot_reset();
    stasis_jit_global_i32_store(10, 42);
    stasis_jit_register_global_i32_ptr(11, &external);

    stasis_jit_register_global_i32_array(20, 0, external_array, 3);
    CHECK(stasis_jit_global_i32_array_load(20, 0, 1) == 8);
    stasis_jit_global_i32_array_store(20, 0, 2, 12);
    CHECK(external_array[2] == 12);

    stasis_jit_register_global_f32_array(24, 0, external_audio, 4);
    CHECK(stasis_jit_global_f32_array_ptr(24, 0, 4) == external_audio);
    CHECK(stasis_jit_audio_push_f32_interleaved(BYTES(external_audio, 4), 2) == 2);
    CHECK(stasis_jit_audio_push_f32_interleaved(BYTES(external_audio, 3), 2) == 0);
    CHECK(last_audio_frames == 2);
    CHECK(last_audio_samples[0] == 0.1f && last_audio_samples[1] == -0.1f);
    CHECK(last_audio_samples[2] == 0.2f && last_audio_samples[3] == -0.2f);

    stasis_jit_register_global_u8_array(22, 0, external_u8, 4);
    CHECK(stasis_jit_global_u8_array_ptr(22, 0, 4) == external_u8);
    stasis_jit_global_i32_array_store(22, 0, 1, 258);
    CHECK(external_u8[1] == 2);
    CHECK(stasis_jit_global_i32_array_load(22, 0, 1) == 2);
    stasis_jit_sys_memcpy_u8(BYTES(external_u8, 4), 2, BYTES(external_u8, 4), 0, 2);
    CHECK(external_u8[2] == 1 && external_u8[3] == 2);
    CHECK(stasis_jit_sys_index_of_u8(BYTES(external_u8, 4), 0, 4, 2) == 1);
    CHECK(stasis_jit_sys_index_of_u8(BYTES(external_u8, 4), 2, 2, 2) == 3);
    CHECK(stasis_jit_sys_index_of_u8(BYTES(external_u8, 4), 0, 4, 99) == -1);
    CHECK(stasis_jit_sys_index_of_u8(BYTES(external_u8, 4), 4, 0, 2) == -1);
    CHECK(stasis_jit_sys_index_of_non_ascii_u8(BYTES(external_u8, 4), 0, 4) == -1);
    stasis_jit_sys_fill_u8(BYTES(external_u8, 4), 3, 1, 200);
    CHECK(external_u8[2] == 1 && external_u8[3] == 200);
    CHECK(stasis_jit_sys_index_of_non_ascii_u8(BYTES(external_u8, 4), 0, 4) == 3);
    stasis_jit_sys_fill_u8(BYTES(external_u8, 4), 3, 1, 2);
    stasis_jit_sys_copy_u8(BYTES(external_u8, 4), 1, BYTES(external_u8, 4), 0, 3);
    CHECK(external_u8[0] == 1 && external_u8[1] == 1 && external_u8[2] == 2 && external_u8[3] == 1);
    stasis_jit_sys_copy_u8(BYTES(external_u8, 4), 0, BYTES(external_u8, 4), 1, 3);
    CHECK(external_u8[0] == 1 && external_u8[1] == 2 && external_u8[2] == 1 && external_u8[3] == 1);
    stasis_jit_sys_fill_u8(BYTES(external_u8, 4), 3, 1, 2);
    stasis_jit_upsert_string_literal(22, "literal-must-not-win");
    CHECK(stasis_jit_global_i32_array_load(22, 0, 4) == 0);
    stasis_jit_register_global_u8_array(54, 0, raw_out, sizeof(raw_out));
    stasis_jit_sys_memcpy_u8(BYTES(raw_out, 4), 0, BYTES(external_u8, 4), 0, 4);
    CHECK(memcmp(raw_out, external_u8, sizeof(raw_out)) == 0);

    stasis_jit_register_global_u8_array(26, 0, aot_text_out, sizeof(aot_text_out));
    stasis_jit_upsert_string_literal(27, "AOT text");
    memcpy(aot_text_src, "AOT text", 8);
    CHECK(stasis_jit_collection_i32_load(27, 1) == 8);
    CHECK(stasis_jit_collection_i32_load(27, 2) == 8);
    CHECK(stasis_jit_collection_i32_load(27, 3) == 8);
    stasis_jit_sys_memcpy_u8(BYTES(aot_text_out, 16), 0, BYTES(aot_text_src, 8), 0, 8);
    CHECK(memcmp(aot_text_out, "AOT text", 8) == 0);

    stasis_jit_register_global_i32_array(24, 0, overlapping_i32, 5);
    stasis_jit_upsert_string_literal(24, "i32-array-must-win");
    CHECK(stasis_jit_global_i32_array_load(24, 0, 5) == 0);
    memset(raw_out, 0, sizeof(raw_out));
    stasis_jit_sys_memmove_i32(BYTES(overlapping_i32, 5), 1, BYTES(overlapping_i32, 5), 0, 4);
    CHECK(overlapping_i32[0] == 1 && overlapping_i32[1] == 1 &&
            overlapping_i32[2] == 2 && overlapping_i32[3] == 3 && overlapping_i32[4] == 4);
    stasis_jit_register_global_u16_array(70, 0, external_u16, 2);
    stasis_jit_upsert_string_literal(70, "u16-array-must-win");
    CHECK(stasis_jit_global_i32_array_load(70, 0, 1) == 0x2345);
    CHECK(stasis_jit_global_i32_array_load(70, 0, 2) == 0);
    stasis_jit_upsert_string_literal(90, "A\xC3\xA9");
    CHECK(stasis_jit_global_i32_array_load(90, 0, 0) == 'A');
    CHECK(stasis_jit_global_i32_array_load(90, 0, 1) == 0xC3);
    CHECK(stasis_jit_global_i32_array_load(90, 0, 2) == 0xA9);
    CHECK(stasis_jit_global_i32_array_load(90, 0, 3) == 0);
    CHECK(stasis_jit_global_i32_array_load(90, 0, 64) == 0);
    CHECK(stasis_jit_global_i32_array_load(90, 0, -1) == 0);
    CHECK(stasis_jit_global_i32_array_load(90, 1, 0) == 0);
    stasis_jit_register_global_f32_array(25, 0, overlapping_f32, 5);
    stasis_jit_sys_memmove_f32(BYTES(overlapping_f32, 5), 1, BYTES(overlapping_f32, 5), 0, 4);
    CHECK(overlapping_f32[0] == 1 && overlapping_f32[1] == 1 &&
            overlapping_f32[2] == 2 && overlapping_f32[3] == 3 && overlapping_f32[4] == 4);

    stasis_jit_register_global_u8_array(23, 0, dynamic_path, sizeof(dynamic_path) - 1);
    CHECK(stasis_jit_gfx_load_sprite(TXT(dynamic_path), 32, 32) == 1);
    CHECK(strcmp(last_sprite_path, "sprite.bmp") == 0);
    CHECK(stasis_jit_gfx_dump_png(TXT(dynamic_path)) == 1);

    stasis_jit_register_global_i32_array(100, hash_text("sprite_ref"), sprite_handle, 1);
    stasis_jit_register_global_i32_array(100, hash_text("width"), sprite_width, 1);
    stasis_jit_register_global_i32_array(100, hash_text("height"), sprite_height, 1);
    CHECK(stasis_jit_sprite_load_from(100, 0, 1, TXT(dynamic_path), 48, 24) == 1);
    CHECK(sprite_handle[0] == 1 && sprite_width[0] == 48 && sprite_height[0] == 24);
    sprite_handle_to_load = 1;
    CHECK(stasis_jit_sprite_load_from(100, 0, 1, TXT(dynamic_path), 56, 28) == 1);
    CHECK(sprite_handle[0] == 1 && sprite_width[0] == 56 && sprite_height[0] == 28);
    CHECK(released_sprite_count == 1 && released_sprite_handle == 1);
    sprite_handle_to_load = -1520461853;
    CHECK(stasis_jit_sprite_load_from(100, 0, 1, TXT(dynamic_path), 64, 32) == 1);
    CHECK(sprite_handle[0] == -1520461853 && sprite_width[0] == 64 && sprite_height[0] == 32);
    CHECK(released_sprite_count == 2 && released_sprite_handle == 1);

    {
        uint8_t indices[5] = {9, 0, 1, 2, 1};
        int32_t palette[3] = {(int32_t)0x0B0A12FFu, (int32_t)0xF5B043FFu, 0};
        int32_t packed[2] = {(int32_t)0x11223344u, (int32_t)0xAABBCCDDu};
        const unsigned char expected[16] = {
            0x0B, 0x0A, 0x12, 0xFF, 0xF5, 0xB0, 0x43, 0xFF,
            0x00, 0x00, 0x00, 0x00, 0xF5, 0xB0, 0x43, 0xFF,
        };
        const unsigned char expected_packed[8] = {
            0x11, 0x22, 0x33, 0x44, 0xAA, 0xBB, 0xCC, 0xDD,
        };
        CHECK(stasis_jit_sprite_publish_indexed(100, 0, 1, BYTES(indices, 5), 1, 2, 2, BYTES(palette, 3)) == 1);
        CHECK(memcmp(last_published_rgba, expected, sizeof(expected)) == 0);
        CHECK(last_published_width == 2 && last_published_height == 2);
        CHECK(sprite_handle[0] == 77 && sprite_width[0] == 2 && sprite_height[0] == 2);
        CHECK(released_sprite_count == 3 && released_sprite_handle == -1520461853);
        /* Index 9 is outside the palette; a range past the array end fails too. */
        CHECK(stasis_jit_sprite_publish_indexed(100, 0, 1, BYTES(indices, 5), 0, 2, 2, BYTES(palette, 3)) == 0);
        CHECK(stasis_jit_sprite_publish_indexed(100, 0, 1, BYTES(indices, 5), 2, 2, 2, BYTES(palette, 3)) == 0);
        CHECK(stasis_jit_sprite_publish_indexed(100, 0, 1, NULL, 0, NULL, NULL, 0, 1, 1, BYTES(palette, 3)) == 0);
        CHECK(sprite_handle[0] == 77 && released_sprite_count == 3);
        CHECK(stasis_jit_sprite_publish_rgba(100, 0, 1, BYTES(packed, 2), 0, 2, 1) == 1);
        CHECK(memcmp(last_published_rgba, expected_packed, sizeof(expected_packed)) == 0);
        CHECK(released_sprite_count == 4 && released_sprite_handle == 77);
        CHECK(stasis_jit_sprite_publish_rgba(100, 0, 1, BYTES(packed, 2), 1, 2, 1) == 0);
        CHECK(stasis_jit_gfx_published_generation() == 3);
    }

    stasis_jit_register_global_i32_array(101, hash_text("font"), text_font, 1);
    stasis_jit_register_global_i32_array(101, hash_text("handle"), text_handle, 1);
    stasis_jit_register_global_f32_array(101, hash_text("width"), text_width, 1);
    stasis_jit_register_global_f32_array(101, hash_text("height"), text_height, 1);
    CHECK(stasis_jit_text_run_load_from(101, 0, 1, 7, TXT(dynamic_path)) == 1);
    CHECK(text_font[0] == 7 && text_handle[0] == 8);
    CHECK(text_width[0] == 8.0f && text_height[0] == 9.0f);
    CHECK(stasis_jit_text_run_replace_from(101, 0, 1, 9, TXT(dynamic_path)) == 1);
    CHECK(text_font[0] == 9 && text_handle[0] == 8);
    CHECK(text_width[0] == 8.0f && text_height[0] == 9.0f);
    CHECK(stasis_jit_text_run_replace_from(101, 0, 1, 0, TXT(dynamic_path)) == 0);
    CHECK(text_font[0] == 9 && text_handle[0] == 8);

    CHECK(stasis_jit_text_run_load_from(101, 0, 1, 7, TXT(dynamic_price)) == 1);
    CHECK(memcmp(last_cached_text, dynamic_price, sizeof(dynamic_price)) == 0);
    CHECK(last_cached_text[sizeof(dynamic_price)] == '\0');

    CHECK(stasis_jit_text_run_load_from(101, 0, 1, 7, TXT(malformed_utf8)) == 0);
    CHECK(stasis_jit_measure_text(5, TXT(dynamic_path)) == 5.0f);
    dynamic_path_n = 99;
    CHECK(stasis_jit_measure_text(5, TXT(dynamic_path)) == 0.0f);
    dynamic_path_n = (int32_t)sizeof(dynamic_path) - 1;
    CHECK(text_font[0] == 7 && text_handle[0] == 8);

    stasis_jit_upsert_string_literal(40, "sample_game");
    memcpy(scope_text, "sample_game", 11);
    memcpy(key_text, "unlocked_tier", 13);
    stasis_jit_upsert_string_literal(41, "unlocked_tier");
    CHECK(stasis_jit_collection_i32_load(40, 1) == 11);
    CHECK(stasis_jit_collection_i32_load(40, 2) == 11);
    CHECK(stasis_jit_collection_i32_load(40, 3) == 11);
    {
        const char utf8_literal[] = {
            'h', (char)0xc3, (char)0xa9, 'l', 'l', 'o', ' ',
            (char)0xf0, (char)0x9f, (char)0x8c, (char)0x8d, 0};
        stasis_jit_upsert_string_literal(45, utf8_literal);
        CHECK(stasis_jit_collection_i32_load(45, 1) == 11);
        CHECK(stasis_jit_collection_i32_load(45, 2) == 11);
        CHECK(stasis_jit_collection_i32_load(45, 3) == 7);
        stasis_jit_register_global_u8_array(53, 0, utf8_out, sizeof(utf8_out));
        stasis_jit_sys_memcpy_u8(BYTES(utf8_out, 16), 0, BYTES(utf8_literal, 11), 0, 11);
        CHECK(memcmp(utf8_out, utf8_literal, 11) == 0);
    }
    stasis_jit_upsert_string_literal(50, "field");
    stasis_jit_register_global_u8_array(52, 0, literal_out, sizeof(literal_out));
    stasis_jit_sys_memcpy_u8(BYTES(literal_out, 8), 1, BYTES(field_src, 5), 1, 3);
    CHECK(memcmp(literal_out, "\0iel\0\0\0\0", sizeof(literal_out)) == 0);
    stasis_jit_sys_memmove_u8(BYTES(literal_out, 8), 0, BYTES(field_src, 5), 0, 5);
    CHECK(memcmp(literal_out, "field", 5) == 0);
    memset(literal_out, 0x7f, sizeof(literal_out));
    stasis_jit_sys_memcpy_u8(BYTES(literal_out, 8), 0, BYTES(field_src, 5), 99, 2);
    CHECK(literal_out[0] == 0 && literal_out[1] == 0);
    {
        const char truncated_literal[] = {'x', (char)0xc3, 0};
        stasis_jit_upsert_string_literal(46, truncated_literal);
        CHECK(stasis_jit_collection_i32_load(46, 1) == 2);
        CHECK(stasis_jit_collection_i32_load(46, 3) == 2);
    }
    CHECK(stasis_jit_collection_i32_load(404, 1) == 0);
    CHECK(stasis_jit_collection_i32_load(40, 0) == 0);
    CHECK(stasis_jit_collection_i32_load(40, 4) == 0);
    stasis_jit_collection_i32_store(45, 1, 23);
    CHECK(stasis_jit_collection_i32_load(45, 1) == 23);
    CHECK(stasis_jit_storage_load_i32(TXT(scope_text), TXT(key_text), 1) == 1);
    CHECK(stasis_jit_storage_save_i32(TXT(scope_text), TXT(key_text), 4) == 1);
    CHECK(stasis_jit_storage_load_i32(TXT(scope_text), TXT(key_text), 1) == 4);
    CHECK(strcmp(saved_scope, "sample_game") == 0);
    CHECK(strcmp(saved_key, "unlocked_tier") == 0);
    CHECK(stasis_jit_storage_save_ascii(TXT(scope_text), TXT(key_text), TXT(ascii_value), sizeof(ascii_value) - 1) == 1);
    CHECK(stasis_jit_storage_load_ascii(TXT(scope_text), TXT(key_text), TXT(ascii_out), sizeof(ascii_out)) == 8);
    CHECK(ascii_out_n == 8);
    CHECK(memcmp(ascii_out, "GG1-test", 8) == 0);
    CHECK(stasis_jit_clipboard_save_ascii(TXT(ascii_value), sizeof(ascii_value) - 1) == 1);
    memset(ascii_out, 0, sizeof(ascii_out));
    CHECK(stasis_jit_clipboard_load_ascii(TXT(ascii_out), sizeof(ascii_out)) == 8);
    CHECK(ascii_out_n == 8);
    CHECK(memcmp(ascii_out, "GG1-test", 8) == 0);

    CHECK(stasis_jit_platform_service_submit(1, 1, 77, TXT(platform_key), 8) == 1);
    platform_text_n = 99;
    platform_text_chars = 99;
    CHECK(stasis_jit_platform_service_poll(BYTES(platform_fields, 5), 5, (uint8_t *)platform_text, (int32_t)sizeof(platform_text), &platform_text_n, &platform_text_chars, sizeof(platform_text)) == 1);
    CHECK(platform_fields[0] == 1 && platform_fields[1] == 1);
    CHECK(platform_fields[2] == 77 && platform_fields[3] == 4);
    CHECK(platform_fields[4] == 0);
    CHECK(platform_text_n == 0);
    CHECK(platform_text_chars == 0);
    CHECK(stasis_jit_platform_service_poll(BYTES(platform_fields, 5), 5, (uint8_t *)platform_text, (int32_t)sizeof(platform_text), &platform_text_n, &platform_text_chars, sizeof(platform_text)) == 0);

#if defined(STASIS_NETWORK_CLIENT_ENABLED)
    CHECK(stasis_web_network_supported() == 1);
    CHECK(stasis_mobile_network_client_set_background(1) == 0);
    CHECK(stasis_mobile_network_client_provision(
        "http://10.0.0.2:9000/#secret=00112233",
        strlen("http://10.0.0.2:9000/#secret=00112233")) == 0);
    CHECK(stasis_web_network_supported() == 1);
    CHECK(stasis_web_network_connect() == 0);
    CHECK(stasis_web_network_status() == STASIS_NETWORK_CLIENT_STATUS_DISCONNECTED);
    CHECK(stasis_mobile_network_client_set_background(0) == 0);
    CHECK(stasis_web_network_status() == STASIS_NETWORK_CLIENT_STATUS_CONNECTED);
    CHECK(stasis_web_network_send(BYTES(client_payload, 4), sizeof(client_payload)) == 0);
    CHECK(stasis_web_network_poll(BYTES(client_out, 4), 2) == -1);
    CHECK(stasis_web_network_poll(NULL, 0, NULL, NULL, sizeof(client_out)) == -1);
    CHECK(stasis_web_network_poll(BYTES(client_out, 4), sizeof(client_out)) == 4);
    CHECK(memcmp(client_out, client_payload, sizeof(client_out)) == 0);
    CHECK(stasis_web_network_send(BYTES(client_payload, 4), 64 * 1024 + 1) == -1);
    CHECK(stasis_web_network_checkpoint(3, 17) == 0);
    CHECK(stasis_web_network_resume_seat() == 3);
    CHECK(stasis_web_network_last_sequence() == 17);
    CHECK(stasis_mobile_network_client_set_background(1) == 0);
    CHECK(stasis_web_network_status() == STASIS_NETWORK_CLIENT_STATUS_DISCONNECTED);
    CHECK(stasis_mobile_network_client_set_background(0) == 0);
    CHECK(stasis_web_network_status() == STASIS_NETWORK_CLIENT_STATUS_CONNECTED);
    stasis_mobile_network_client_shutdown();
    CHECK(client_destroy_count == 1);
    CHECK(stasis_web_network_supported() == 1);
#endif

    for (stress_index = 0; stress_index < STRESS_LITERAL_COUNT; stress_index += 1) {
        snprintf(stress_literals[stress_index], sizeof(stress_literals[stress_index]),
            "asset/path/%d.ttf", stress_index);
        stasis_jit_upsert_string_literal(1000 + stress_index, stress_literals[stress_index]);
    }
    CHECK(stasis_jit_collection_i32_load(1000 + STRESS_LITERAL_COUNT - 1, 1) > 0);
    CHECK(stasis_jit_load_font(TXT(font_path), 19) == 19);
    font_path_n = -1;
    CHECK(stasis_jit_load_font(TXT(font_path), 19) == 0);
    font_path_n = (int32_t)sizeof(font_path) - 1;
    CHECK(stasis_jit_font_status(19) == 3);
    CHECK(stasis_jit_font_status(0) == 0);
    stasis_jit_clear_string_literal_table();
    CHECK(stasis_jit_collection_i32_load(1000 + STRESS_LITERAL_COUNT - 1, 1) == 0);
    CHECK(stasis_jit_audio_load_wav(TXT(font_path)) == 1);
    CHECK(stasis_jit_audio_load_music(TXT(font_path)) == 2);
    CHECK(stasis_jit_audio_load_effect(TXT(font_path)) == 3);
    CHECK(stasis_jit_asset_request_sprite(TXT(font_path), 4, 4) == 31);
    CHECK(stasis_jit_asset_request_audio(TXT(font_path)) == 32);
    CHECK(stasis_jit_gfx_dump_bmp(TXT(font_path)) == 1);
    CHECK(stasis_jit_gfx_cache_text(5, TXT(font_path)) == 6);
    CHECK(strcmp(last_cached_text, "asset/path/rebound.ttf") == 0);
    stasis_jit_print_string(TXT(font_path));
    puts("");
    CHECK(stasis_jit_network_host_start(NULL, 0, NULL, NULL, 0) < 0);
    CHECK(stasis_jit_network_host_start_text(TXT(font_path)) < 0);
    CHECK(stasis_jit_network_host_poll(NULL, 0, NULL, NULL, 0, NULL, 0, NULL, NULL, 0) < 0);
    CHECK(stasis_jit_network_host_send(1, NULL, 0, NULL, NULL, 0) < 0);

    owned = stasis_jit_global_i32_array_ptr(21, 0, 4);
    CHECK(owned != NULL);
    stasis_jit_global_i32_array_store(21, 0, 3, 99);
    CHECK(owned[3] == 99);

    stasis_jit_register_code_ptr(30, (int64_t)(uintptr_t)&add_two);
    CHECK(stasis_jit_call_i32_2(30, 5, 7) == 12);
    CHECK(stasis_jit_call_i32_0(999) == 0);

    stasis_jit_profile_register_function(77, "render");
    stasis_jit_profile_configure(0, 1);
    stasis_jit_profile_frame_begin();
    stasis_jit_profile_frame_enter(77);
    stasis_jit_profile_frame_leave(77);
    stasis_jit_profile_frame_end();
    CHECK(profile_start_logs == 1);
    CHECK(profile_row_logs == 1);
    CHECK(strncmp(profile_row, "STASIS_PROFILE|render|1|", 24) == 0);
    CHECK(profile_done_logs == 1);

    stasis_mobile_aot_reset();
    CHECK(stasis_jit_global_i32_load(10) == 0);
    puts("stasis_mobile_aot_runtime_test: ok");
    return 0;
}
