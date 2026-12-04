#define STASIS_ASSET_PATH_READERS
#include "stasis_asset_path.h"

#include <stdio.h>
#include <string.h>

#define CHECK_PATH(input, expected) do { \
    char resolved[128] = {0}; \
    if (!stasis_asset_normalize_relative_path(input, resolved, sizeof(resolved)) || \
        strcmp(resolved, expected) != 0) { \
        fprintf(stderr, "asset path mismatch: %s -> %s (expected %s)\n", \
            input, resolved, expected); \
        return 1; \
    } \
} while (0)

int main(void) {
    CHECK_PATH("assets/ball.svg", "assets/ball.svg");
    CHECK_PATH("../assets/fonts/ui.ttf", "assets/fonts/ui.ttf");
    CHECK_PATH("../../assets/sprites/unit.svg", "assets/sprites/unit.svg");
    CHECK_PATH("src/../assets/ball.svg", "assets/ball.svg");
    CHECK_PATH("./assets\\ball.svg", "assets/ball.svg");
    CHECK_PATH("/assets/ball.svg", "assets/ball.svg");
    CHECK_PATH("/assets/fonts/../ball.svg", "assets/ball.svg");

    char too_small[4] = {0};
    if (stasis_asset_normalize_relative_path("assets/ball.svg", too_small, sizeof(too_small))) {
        fprintf(stderr, "asset path unexpectedly fit in bounded output\n");
        return 1;
    }
    char absolute[128] = {0};
    if (stasis_asset_normalize_relative_path("/tmp/ball.svg", absolute, sizeof(absolute)) ||
        stasis_asset_normalize_relative_path("C:\\tmp\\ball.svg", absolute, sizeof(absolute)) ||
        stasis_asset_normalize_relative_path("C:tmp\\ball.svg", absolute, sizeof(absolute)) ||
        stasis_asset_normalize_relative_path("/assets/../../tmp/ball.svg", absolute, sizeof(absolute)) ||
        stasis_asset_normalize_relative_path("\\\\server\\share\\ball.svg", absolute, sizeof(absolute))) {
        fprintf(stderr, "absolute asset path unexpectedly accepted\n");
        return 1;
    }

    char name[128] = {0};
    if (!stasis_asset_package_name("apk:stasis_game/./assets/ball.svg", name, sizeof(name)) ||
        strcmp(name, "stasis_game/assets/ball.svg") != 0) {
        fprintf(stderr, "package asset name mismatch: %s\n", name);
        return 1;
    }
    if (stasis_asset_path_is_packaged("stasis_game/assets/ball.svg") ||
        stasis_asset_package_name("assets/ball.svg", name, sizeof(name)) ||
        stasis_asset_package_name("apk:/data/ball.svg", name, sizeof(name))) {
        fprintf(stderr, "unpackaged path treated as a package asset\n");
        return 1;
    }

    const char *scratch = "stasis_asset_path_test.tmp";
    FILE *file = fopen(scratch, "wb");
    if (!file || fwrite("abc", 1, 3, file) != 3 || fclose(file) != 0) return 1;
    size_t size = 0;
    unsigned char *bytes = stasis_asset_read_all(scratch, 3, &size);
    unsigned char *too_large = stasis_asset_read_all(scratch, 2, NULL);
    uint64_t reported = 0;
    int ok = bytes && size == 3 && memcmp(bytes, "abc", 4) == 0 && !too_large &&
        stasis_asset_size(scratch, &reported) && reported == 3 &&
        !stasis_asset_read_all("apk:stasis_game/missing", 16, NULL);
    free(bytes);
    free(too_large);
    remove(scratch);
    if (!ok) {
        fprintf(stderr, "asset reader mismatch\n");
        return 1;
    }
    return 0;
}
