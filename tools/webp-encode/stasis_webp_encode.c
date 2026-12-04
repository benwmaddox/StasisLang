/* Build-host WebP encoder for the Stasis asset pipeline.
 * Usage: stasis_webp_encode <width> <height> <quality|lossless>
 * Reads width*height*4 bytes of straight RGBA8 from stdin, writes a WebP file
 * to stdout. On failure prints one line to stderr and exits nonzero. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif
#include <webp/encode.h>

static int fail(const char *message) {
    fprintf(stderr, "stasis_webp_encode: %s\n", message);
    return 1;
}

static int parse_dimension(const char *text, int *out) {
    char *end = NULL;
    long value = strtol(text, &end, 10);
    if (text[0] == '\0' || *end != '\0' || value < 1 || value > 16383) {
        return 0;
    }
    *out = (int)value;
    return 1;
}

int main(int argc, char **argv) {
    int width, height, lossless = 0;
    float quality = 0.0f;
    if (argc != 4) {
        return fail("usage: stasis_webp_encode <width> <height> <quality|lossless>");
    }
    if (!parse_dimension(argv[1], &width) || !parse_dimension(argv[2], &height)) {
        return fail("width and height must be integers in 1..=16383");
    }
    if (strcmp(argv[3], "lossless") == 0) {
        lossless = 1;
    } else {
        char *end = NULL;
        long value = strtol(argv[3], &end, 10);
        if (argv[3][0] == '\0' || *end != '\0' || value < 1 || value > 100) {
            return fail("quality must be an integer in 1..=100 or \"lossless\"");
        }
        quality = (float)value;
    }
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    size_t expected = (size_t)width * (size_t)height * 4u;
    uint8_t *rgba = (uint8_t *)malloc(expected);
    if (rgba == NULL) {
        return fail("out of memory");
    }
    size_t got = fread(rgba, 1, expected, stdin);
    if (got != expected) {
        free(rgba);
        return fail("short read: stdin held fewer than width*height*4 bytes");
    }
    uint8_t *output = NULL;
    size_t size = lossless
        ? WebPEncodeLosslessRGBA(rgba, width, height, width * 4, &output)
        : WebPEncodeRGBA(rgba, width, height, width * 4, quality, &output);
    free(rgba);
    if (size == 0 || output == NULL) {
        return fail("libwebp encoder failed");
    }
    size_t written = fwrite(output, 1, size, stdout);
    WebPFree(output);
    if (written != size || fflush(stdout) != 0) {
        return fail("failed to write output");
    }
    return 0;
}
