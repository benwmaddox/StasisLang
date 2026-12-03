#ifndef STASIS_MOBILE_AOT_RUNTIME_H
#define STASIS_MOBILE_AOT_RUNTIME_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

void stasis_jit_register_global_i32_ptr(int32_t path_hash, int32_t *ptr);
void stasis_jit_register_global_f32_ptr(int32_t path_hash, float *ptr);
void stasis_jit_register_global_f64_ptr(int32_t path_hash, double *ptr);
void stasis_jit_register_global_i32_array(
    int32_t collection_hash, int32_t field_hash, int32_t *ptr, int32_t len);
void stasis_jit_register_global_f32_array(
    int32_t collection_hash, int32_t field_hash, float *ptr, int32_t len);
void stasis_jit_register_global_f64_array(
    int32_t collection_hash, int32_t field_hash, double *ptr, int32_t len);
void stasis_jit_register_global_u8_array(
    int32_t collection_hash, int32_t field_hash, uint8_t *ptr, int32_t len);
void stasis_jit_register_global_u16_array(
    int32_t collection_hash, int32_t field_hash, uint16_t *ptr, int32_t len);
int stasis_mobile_aot_registration_succeeded(void);

/* Where the game keeps the globals the host reads and writes every frame. */
typedef struct StasisHostGlobals {
    int32_t *host_i32;
    float *host_f32;
    int32_t *gfx_cmd_i32;
    float *gfx_cmd_f32;
    uint8_t *gfx_cmd_u8;
    int32_t *host_req_seq;
    int32_t *host_req_flags;
    int32_t *host_req_window_w_px;
    int32_t *host_req_window_h_px;
} StasisHostGlobals;
void stasis_mobile_bind_host_globals(const StasisHostGlobals *globals);
const StasisHostGlobals *stasis_mobile_host_globals(void);
void stasis_jit_register_code_ptr(int32_t fn_id, int64_t code_ptr);
void stasis_jit_clear_string_literal_table(void);
void stasis_jit_upsert_string_literal(int32_t id, const char *value);
typedef int (*StasisMobileExternalUrlOpener)(const char *url, int32_t length);
void stasis_mobile_set_external_url_opener(StasisMobileExternalUrlOpener opener);
int32_t stasis_jit_open_external_url(uint8_t *url, int32_t url_len, int32_t *url_length, int32_t *url_chars);
void stasis_jit_profile_register_function(int32_t function_id, const char *name);
void stasis_jit_profile_configure(int32_t warmup_frames, int32_t sample_frames);
void stasis_jit_profile_frame_begin(void);
void stasis_jit_profile_frame_end(void);
void stasis_jit_profile_frame_enter(int32_t function_id);
void stasis_jit_profile_frame_leave(int32_t function_id);
int64_t stasis_jit_lookup_code_ptr(int32_t fn_id);
int32_t stasis_jit_global_i32_load(int32_t hash);
void stasis_jit_global_i32_store(int32_t hash, int32_t value);
float stasis_jit_global_f32_load(int32_t hash);
void stasis_jit_global_f32_store(int32_t hash, float value);
double stasis_jit_global_f64_load(int32_t hash);
void stasis_jit_global_f64_store(int32_t hash, double value);
int32_t stasis_jit_global_i32_array_load(int32_t c, int32_t f, int32_t i);
void stasis_jit_global_i32_array_store(int32_t c, int32_t f, int32_t i, int32_t value);
int32_t *stasis_jit_global_i32_array_ptr(int32_t c, int32_t f, int32_t len);
uint8_t *stasis_jit_global_u8_array_ptr(int32_t c, int32_t f, int32_t len);
float stasis_jit_global_f32_array_load(int32_t c, int32_t f, int32_t i);
void stasis_jit_global_f32_array_store(int32_t c, int32_t f, int32_t i, float value);
float *stasis_jit_global_f32_array_ptr(int32_t c, int32_t f, int32_t len);
double stasis_jit_global_f64_array_load(int32_t c, int32_t f, int32_t i);
void stasis_jit_global_f64_array_store(int32_t c, int32_t f, int32_t i, double value);
double *stasis_jit_global_f64_array_ptr(int32_t c, int32_t f, int32_t len);
int32_t stasis_jit_collection_i32_load(int32_t hash, int32_t kind);
void stasis_jit_collection_i32_store(int32_t hash, int32_t kind, int32_t value);
int32_t stasis_jit_call_i32_0(int32_t fn);
int32_t stasis_jit_call_i32_1(int32_t fn, int32_t a0);
int32_t stasis_jit_call_i32_2(int32_t fn, int32_t a0, int32_t a1);
int32_t stasis_jit_call_i32_3(int32_t fn, int32_t a0, int32_t a1, int32_t a2);
int32_t stasis_jit_call_i32_4(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3);
int32_t stasis_jit_call_i32_5(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4);
int32_t stasis_jit_call_i32_6(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5);
int32_t stasis_jit_call_i32_7(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5, int32_t a6);
int32_t stasis_jit_call_i32_8(int32_t fn, int32_t a0, int32_t a1, int32_t a2, int32_t a3, int32_t a4, int32_t a5, int32_t a6, int32_t a7);
int32_t stasis_jit_call_i32_f32_1(int32_t fn, float a0);
int32_t stasis_jit_call_i32_f32_2(int32_t fn, float a0, float a1);
int32_t stasis_jit_call_i32_f32_3(int32_t fn, float a0, float a1, float a2);
int32_t stasis_jit_call_i32_f32_4(int32_t fn, float a0, float a1, float a2, float a3);
int32_t stasis_jit_call_i32_f32_5(int32_t fn, float a0, float a1, float a2, float a3, float a4);
int32_t stasis_jit_call_i32_f32_6(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5);
int32_t stasis_jit_call_i32_f32_7(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6);
int32_t stasis_jit_call_i32_f32_8(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6, float a7);
float stasis_jit_call_f32_0(int32_t fn);
float stasis_jit_call_f32_1(int32_t fn, float a0);
float stasis_jit_call_f32_2(int32_t fn, float a0, float a1);
float stasis_jit_call_f32_3(int32_t fn, float a0, float a1, float a2);
float stasis_jit_call_f32_4(int32_t fn, float a0, float a1, float a2, float a3);
float stasis_jit_call_f32_5(int32_t fn, float a0, float a1, float a2, float a3, float a4);
float stasis_jit_call_f32_6(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5);
float stasis_jit_call_f32_7(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6);
float stasis_jit_call_f32_8(int32_t fn, float a0, float a1, float a2, float a3, float a4, float a5, float a6, float a7);
float stasis_jit_call_f32_i32_1(int32_t fn, int32_t a0);
int32_t stasis_jit_sys_index_of_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count, int32_t value);
int32_t stasis_jit_sys_index_of_non_ascii_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count);
void stasis_jit_sys_copy_u8(uint8_t *dst, int32_t dst_len, int32_t *dst_length, int32_t *dst_chars, int32_t at, uint8_t *src, int32_t src_len, int32_t *src_length, int32_t *src_chars, int32_t src_at, int32_t count);
void stasis_jit_sys_fill_u8(uint8_t *data, int32_t data_len, int32_t *data_length, int32_t *data_chars, int32_t at, int32_t count, int32_t value);
void stasis_jit_sys_memcpy_u8(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
void stasis_jit_sys_memcpy_i32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
void stasis_jit_sys_memcpy_f32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
void stasis_jit_reject_code_swap(void);
void stasis_jit_sys_memmove_u8(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
void stasis_jit_sys_memmove_i32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
void stasis_jit_sys_memmove_f32(uint8_t *d, int32_t d_len, int32_t *d_length, int32_t *d_chars, int32_t di, uint8_t *s, int32_t s_len, int32_t *s_length, int32_t *s_chars, int32_t si, int32_t n);
int stasis_jit_audio_init(int32_t rate, int32_t channels, int32_t latency);
void stasis_jit_audio_shutdown(void);
int stasis_jit_audio_is_available(void);
int stasis_jit_audio_get_sample_rate(void);
int stasis_jit_audio_get_channels(void);
int stasis_jit_audio_get_queued_frames(void);
int stasis_jit_audio_get_underruns(void);
int stasis_jit_audio_push_f32_interleaved(uint8_t *samples, int32_t samples_len, int32_t *samples_length, int32_t *samples_chars, int32_t frames);
int stasis_jit_audio_load_wav(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
void stasis_jit_audio_release(int32_t asset_handle);
int stasis_jit_audio_play(int32_t asset_handle, int32_t loop, float volume, float pan);
void stasis_jit_audio_stop(int32_t voice_handle);
int stasis_jit_audio_voice_is_playing(int32_t voice_handle);
void stasis_jit_audio_voice_set_paused(int32_t voice_handle, int32_t paused);
void stasis_jit_audio_voice_set_volume_pan(int32_t voice_handle, float volume, float pan);
int stasis_jit_audio_load_music(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
int stasis_jit_audio_load_effect(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
int stasis_jit_audio_play_music(int32_t asset_handle, int32_t loop, float volume);
void stasis_jit_audio_stop_music(int32_t asset_handle);
void stasis_jit_audio_pause_music(int32_t asset_handle, int32_t paused);
void stasis_jit_audio_set_music_volume(int32_t asset_handle, float volume);
int stasis_jit_audio_play_effect(int32_t asset_handle, float volume);
int stasis_jit_gfx_load_sprite(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t max_w, int32_t max_h);
int stasis_jit_asset_request_sprite(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t max_w, int32_t max_h);
int stasis_jit_asset_request_audio(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
int stasis_jit_asset_task_poll(int32_t task);
int stasis_jit_asset_task_take_handle(int32_t task);
void stasis_jit_asset_task_cancel(int32_t task);
int32_t stasis_jit_ad_request(int32_t kind);
int32_t stasis_jit_ad_poll(int32_t handle);
int32_t stasis_jit_ad_gameplay_blocked(void);
int32_t stasis_jit_ad_take_reward(int32_t handle);
void stasis_jit_ad_release(int32_t handle);
void stasis_jit_portal_lifecycle(int32_t event);
void stasis_jit_gfx_release_sprite(int32_t handle);
void stasis_jit_gfx_release_font(int32_t handle);
int stasis_jit_gfx_dump_bmp(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
int stasis_jit_gfx_dump_png(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars);
int stasis_jit_gfx_cache_text(int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars);
int stasis_jit_platform_service_submit(int32_t service, int32_t action, int32_t request_id, uint8_t *key_text, int32_t key_text_len, int32_t *key_text_length, int32_t *key_text_chars, int32_t key_length);
int stasis_jit_platform_service_poll(uint8_t *out_fields, int32_t out_fields_len, int32_t *out_fields_length, int32_t *out_fields_chars, int32_t out_field_capacity, uint8_t *out_text, int32_t out_text_len, int32_t *out_text_length, int32_t *out_text_chars, int32_t out_text_capacity);
int stasis_jit_gfx_poll_reload(int32_t handle);
float stasis_jit_gfx_measure_text_cached(int32_t handle);
float stasis_jit_gfx_measure_text_cached_height(int32_t handle);
int32_t stasis_jit_sprite_load_path(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t width, int32_t height);
int32_t stasis_jit_gfx_published_generation(void);
int32_t stasis_jit_sprite_from_indexed(uint8_t *indices, int32_t indices_len, int32_t *indices_length, int32_t *indices_chars, int32_t at, int32_t width, int32_t height, uint8_t *palette, int32_t palette_len, int32_t *palette_length, int32_t *palette_chars);
int32_t stasis_jit_sprite_from_rgba(uint8_t *pixels, int32_t pixels_len, int32_t *pixels_length, int32_t *pixels_chars, int32_t at, int32_t width, int32_t height);
int stasis_jit_text_run_load(int32_t *font_cell, int32_t *handle_cell, float *height_cell, float *width_cell, int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars);
int stasis_jit_text_run_replace(int32_t *font_cell, int32_t *handle_cell, float *height_cell, float *width_cell, int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars);
int stasis_jit_load_font(uint8_t *path, int32_t path_len, int32_t *path_length, int32_t *path_chars, int32_t size);
int stasis_jit_font_status(int32_t handle);
float stasis_jit_measure_text(int32_t font, uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars);
void stasis_jit_print_string(uint8_t *text, int32_t text_len, int32_t *text_length, int32_t *text_chars);
void stasis_jit_sleep_ms(int32_t ms);
int stasis_jit_clipboard_load_ascii(uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity);
int stasis_jit_clipboard_save_ascii(uint8_t *value, int32_t value_len, int32_t *value_length, int32_t *value_chars, int32_t length);
int stasis_jit_storage_load_ascii(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity);
int stasis_jit_storage_load_i32(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, int32_t fallback);
int stasis_jit_storage_save_ascii(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, uint8_t *value, int32_t value_len, int32_t *value_length, int32_t *value_chars, int32_t length);
int stasis_jit_storage_save_i32(uint8_t *scope, int32_t scope_len, int32_t *scope_length, int32_t *scope_chars, uint8_t *key, int32_t key_len, int32_t *key_length, int32_t *key_chars, int32_t value);
int32_t stasis_jit_network_supported(void);
int32_t stasis_jit_network_host_random_seed(void);
int32_t stasis_jit_network_host_start(uint8_t *content_bytes, int32_t content_bytes_len, int32_t *content_bytes_length, int32_t *content_bytes_chars, int32_t content_length);
int32_t stasis_jit_network_host_start_text(uint8_t *content, int32_t content_len, int32_t *content_length, int32_t *content_chars);
int32_t stasis_jit_network_host_start_bind(uint8_t *content_bytes, int32_t content_bytes_len, int32_t *content_bytes_length, int32_t *content_bytes_chars, int32_t content_length, int32_t bind_ipv4);
int32_t stasis_jit_network_host_start_bind_text(uint8_t *content, int32_t content_len, int32_t *content_length, int32_t *content_chars, int32_t bind_ipv4);
int32_t stasis_jit_network_host_status(void);
int32_t stasis_jit_network_host_overflow_count(void);
int32_t stasis_jit_network_host_port(void);
int32_t stasis_jit_network_host_poll(uint8_t *fields, int32_t fields_len, int32_t *fields_length, int32_t *fields_chars, int32_t field_capacity, uint8_t *payload, int32_t payload_len, int32_t *payload_length, int32_t *payload_chars, int32_t payload_capacity);
int32_t stasis_jit_network_host_send(int32_t connection, uint8_t *packet, int32_t packet_len, int32_t *packet_length, int32_t *packet_chars, int32_t payload_length);
void stasis_jit_network_host_stop(void);
int32_t stasis_mobile_network_copy_i32_payload(
    const int32_t *payload,
    int32_t payload_length,
    uint8_t *out,
    int32_t out_capacity
);
int32_t stasis_mobile_network_start_from_asset_root(void);
int32_t stasis_mobile_network_copy_join_card(char *out, size_t capacity);
int32_t stasis_mobile_network_copy_join_url(char *out, size_t capacity);
int32_t stasis_mobile_network_publish_supervision_join_url(void);
void stasis_mobile_network_stop(void);
int32_t stasis_mobile_network_client_provision(const char *join_url, size_t length);
int32_t stasis_mobile_network_client_connect(void);
int32_t stasis_mobile_network_client_set_background(int32_t background);
void stasis_mobile_network_client_shutdown(void);
int32_t stasis_web_network_supported(void);
int32_t stasis_web_network_connect(void);
int32_t stasis_web_network_status(void);
int32_t stasis_web_network_poll(uint8_t *out, int32_t out_len, int32_t *out_length, int32_t *out_chars, int32_t capacity);
int32_t stasis_web_network_send(uint8_t *packet, int32_t packet_len, int32_t *packet_length, int32_t *packet_chars, int32_t length);
int32_t stasis_web_network_checkpoint(int32_t seat, int32_t last_sequence);
int32_t stasis_web_network_resume_seat(void);
int32_t stasis_web_network_last_sequence(void);
int stasis_mobile_json_escape(const char *input, char *output, size_t capacity);
void stasis_mobile_aot_reset(void);

#ifdef __cplusplus
}
#endif

#endif
