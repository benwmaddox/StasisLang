#include <stdio.h>
#include <stdlib.h>

#include "../stasis_render_contract.h"

#if defined(_WIN32)
#define STASIS_TEST_EXPORT __declspec(dllexport)
#else
#define STASIS_TEST_EXPORT __attribute__((visibility("default")))
#endif

STASIS_TEST_EXPORT int stasis_graphics_runtime_abi_version(void) {
    return STASIS_GRAPHICS_RUNTIME_ABI_VERSION;
}

STASIS_TEST_EXPORT int stasis_set_asset_root(const char *path) {
    return path && path[0];
}

STASIS_TEST_EXPORT int stasis_gfx_set_sprite_atlas_page_size(int page_size) {
    return page_size >= 256 && page_size <= 4096 &&
           (page_size & (page_size - 1)) == 0;
}

STASIS_TEST_EXPORT int stasis_gfx_set_shrink_unused_sprites(int enabled) {
    puts("PACKAGED_RUNNER_SHRINK_ENABLED");
    return enabled == 1;
}

STASIS_TEST_EXPORT int stasis_gfx_set_async_sprite_growth(int enabled) {
    puts("PACKAGED_RUNNER_ASYNC_GROWTH_ENABLED");
    return enabled == 1;
}

STASIS_TEST_EXPORT int stasis_init_window(int width, int height, const char *title) {
    (void)width;
    (void)height;
    (void)title;
    const char *fail = getenv("STASIS_TEST_WINDOW_INIT_FAILURE");
    if (fail && fail[0] == '1') {
        return 0;
    }
    return setenv("STASIS_TEST_WINDOW_READY", "1", 1) == 0;
}

STASIS_TEST_EXPORT int stasis_set_fullscreen(int enabled) {
    (void)enabled;
    return 1;
}
