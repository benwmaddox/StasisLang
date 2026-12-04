/* Optional JPEG decoder. Private stb copy so it cannot collide with SDL_image's. */
#define STB_IMAGE_STATIC
#define STB_IMAGE_IMPLEMENTATION
#define STBI_ONLY_JPEG
#define STBI_NO_STDIO
#define STBI_NO_LINEAR
#define STBI_NO_HDR
#include "stb_image.h"

#include <limits.h>
#include <string.h>

#if defined(STASIS_IMAGE_PLUGIN) && defined(_WIN32)
__declspec(dllexport)
#elif defined(STASIS_IMAGE_PLUGIN)
__attribute__((visibility("default")))
#endif
int stasis_image_decode_jpg(
    const unsigned char *data, size_t size,
    unsigned char *rgba, size_t rgba_size,
    int *width, int *height) {
    if (!data || !width || !height || size == 0 || size > INT_MAX) return 0;
    int w = 0, h = 0, channels = 0;
    if (!rgba) {
        if (!stbi_info_from_memory(data, (int)size, &w, &h, &channels)) return 0;
        *width = w;
        *height = h;
        return 1;
    }
    unsigned char *pixels = stbi_load_from_memory(data, (int)size, &w, &h, &channels, 4);
    if (!pixels) return 0;
    const size_t bytes = (size_t)w * (size_t)h * 4u;
    const int fits = bytes <= rgba_size;
    if (fits) {
        memcpy(rgba, pixels, bytes);
        *width = w;
        *height = h;
    }
    stbi_image_free(pixels);
    return fits;
}
