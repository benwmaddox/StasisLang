/* Optional WebP decoder over libwebp's decode-only objects (still images). */
#include <webp/decode.h>

#include <limits.h>
#include <stddef.h>

#if defined(STASIS_IMAGE_PLUGIN) && defined(_WIN32)
__declspec(dllexport)
#elif defined(STASIS_IMAGE_PLUGIN)
__attribute__((visibility("default")))
#endif
int stasis_image_decode_webp(
    const unsigned char *data, size_t size,
    unsigned char *rgba, size_t rgba_size,
    int *width, int *height) {
    int w = 0, h = 0;
    if (!data || !width || !height || !WebPGetInfo(data, size, &w, &h)) return 0;
    if (w <= 0 || h <= 0 || w > INT_MAX / 4) return 0;
    if (rgba) {
        if ((size_t)w * 4u * (size_t)h > rgba_size) return 0;
        if (!WebPDecodeRGBAInto(data, size, rgba, rgba_size, w * 4)) return 0;
    }
    *width = w;
    *height = h;
    return 1;
}
