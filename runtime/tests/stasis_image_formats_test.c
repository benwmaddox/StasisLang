/* Loads one sprite per raster format, draws it, and checks the presented pixels. */
#include <SDL3/SDL.h>
#include <stdio.h>
#include <stdlib.h>

#if defined(STASIS_LINK_IMAGE_JPG)
#include "stasis_image_formats.h"
int stasis_image_decode_jpg(const unsigned char*, size_t, unsigned char*, size_t, int*, int*);
int stasis_image_decode_webp(const unsigned char*, size_t, unsigned char*, size_t, int*, int*);
#endif

int stasis_init_window(int width, int height, const char* title);
void stasis_shutdown(void);
int stasis_gfx_load_sprite(const char* path, int max_w, int max_h);
void stasis_gfx_draw_sprite(int handle, float x, float y, float w, float h, int rot_degrees, int a);
void stasis_begin_frame(void);
void stasis_end_frame(void);
void stasis_clear(float r, float g, float b, float a);
int stasis_gfx_dump_bmp(const char* path);

#define CHECK(condition) do { \
    if (!(condition)) { \
        fprintf(stderr, "check failed at %s:%d: %s\n", __FILE__, __LINE__, #condition); \
        exit(1); \
    } \
} while (0)

static void expect_pixel(SDL_Surface* frame, int x, int y, int r, int g, int b) {
    Uint8 actual_r = 0, actual_g = 0, actual_b = 0, actual_a = 0;
    CHECK(SDL_ReadSurfacePixel(frame, x, y, &actual_r, &actual_g, &actual_b, &actual_a));
    if (abs(actual_r - r) > 8 || abs(actual_g - g) > 8 || abs(actual_b - b) > 8) {
        fprintf(stderr, "pixel (%d,%d): expected %d,%d,%d found %d,%d,%d\n",
                x, y, r, g, b, actual_r, actual_g, actual_b);
        exit(1);
    }
}

static int load(const char* name) {
    char path[1024];
    SDL_snprintf(path, sizeof(path), "%s/%s", STASIS_TEST_IMAGE_DIR, name);
    const int handle = stasis_gfx_load_sprite(path, 32, 32);
    if (handle <= 0) {
        fprintf(stderr, "failed to load %s\n", path);
        exit(1);
    }
    return handle;
}

int main(void) {
#if defined(STASIS_LINK_IMAGE_JPG)
    stasis_image_register_decoder(STASIS_IMAGE_FORMAT_JPG, stasis_image_decode_jpg);
    stasis_image_register_decoder(STASIS_IMAGE_FORMAT_WEBP, stasis_image_decode_webp);
#endif
    CHECK(stasis_init_window(128, 64, "Image formats") == 1);
    const int png = load("solid.png");
    const int jpg = load("solid.jpg");
    const int webp = load("alpha.webp");

    stasis_begin_frame();
    stasis_clear(0.0f, 0.0f, 1.0f, 1.0f);
    stasis_gfx_draw_sprite(png, 0.0f, 0.0f, 32.0f, 32.0f, 0, 255);
    stasis_gfx_draw_sprite(jpg, 40.0f, 0.0f, 32.0f, 32.0f, 0, 255);
    stasis_gfx_draw_sprite(webp, 80.0f, 0.0f, 32.0f, 32.0f, 0, 255);
    CHECK(stasis_gfx_dump_bmp(STASIS_TEST_IMAGE_OUTPUT) == 1);
    stasis_end_frame();

    SDL_Surface* frame = SDL_LoadBMP(STASIS_TEST_IMAGE_OUTPUT);
    CHECK(frame != NULL);
    CHECK(frame->w == 128 && frame->h == 64);
    expect_pixel(frame, 16, 16, 220, 40, 30);      /* PNG */
    expect_pixel(frame, 56, 16, 30, 110, 210);     /* JPEG */
    expect_pixel(frame, 84, 16, 20, 200, 60);      /* WebP opaque */
    expect_pixel(frame, 100, 16, 120, 0, 127);     /* WebP half alpha over blue */
    expect_pixel(frame, 108, 16, 0, 0, 255);       /* WebP fully transparent */
    expect_pixel(frame, 56, 48, 0, 0, 255);        /* background */
    SDL_DestroySurface(frame);
    stasis_shutdown();
    puts("png, jpg, and webp load-and-draw contract passed");
    return 0;
}
