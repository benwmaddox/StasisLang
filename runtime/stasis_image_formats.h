#ifndef STASIS_IMAGE_FORMATS_H
#define STASIS_IMAGE_FORMATS_H

#include <stddef.h>

/*
 * Raster formats beyond PNG are optional: a build carries their decoder only
 * when it asks for it. Static final builds (monolith, Android) link the decoder
 * and register it; the shared toolchain runtime loads it from a library beside
 * itself.
 */
#define STASIS_IMAGE_FORMAT_JPG 0
#define STASIS_IMAGE_FORMAT_WEBP 1
#define STASIS_IMAGE_FORMAT_COUNT 2

#ifdef __cplusplus
extern "C" {
#endif

/*
 * With rgba == NULL, reports the image size. Otherwise writes width * height
 * straight-alpha RGBA bytes into rgba. Returns 1 on success and 0 on failure.
 */
typedef int (*StasisImageDecodeFn)(
    const unsigned char *data, size_t size,
    unsigned char *rgba, size_t rgba_size,
    int *width, int *height);

void stasis_image_register_decoder(int format, StasisImageDecodeFn decode);

#ifdef __cplusplus
}
#endif

#endif
