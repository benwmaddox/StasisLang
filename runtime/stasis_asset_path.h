#ifndef STASIS_ASSET_PATH_H
#define STASIS_ASSET_PATH_H

#include <stddef.h>
#include <string.h>

/*
 * An asset root that starts with this prefix names files inside the installed
 * Android package, not the filesystem. The prefix keeps a resolved asset path
 * distinct from a relative one, so it is never resolved a second time.
 */
#define STASIS_ASSET_PACKAGE_PREFIX "apk:"

static int stasis_asset_path_is_virtual_root(const char *path) {
    return path != NULL &&
        (strcmp(path, "/assets") == 0 || strncmp(path, "/assets/", 8) == 0);
}

static int stasis_asset_normalize_relative_path(
    const char *path,
    char *out,
    size_t out_size
) {
    const char *cursor = path;
    size_t used = 0;
    if (path == NULL || out == NULL || out_size < 2) return 0;
    int rooted = stasis_asset_path_is_virtual_root(path);
    if (path[0] == '/' && !rooted) return 0;
    if (path[0] == '\\') return 0;
    if (((path[0] >= 'A' && path[0] <= 'Z') ||
         (path[0] >= 'a' && path[0] <= 'z')) &&
        path[1] == ':') {
        return 0;
    }
    if (strstr(path, "://") != NULL) return 0;
    if (rooted) cursor = path + 1;

    while (*cursor != '\0') {
        while (*cursor == '/' || *cursor == '\\') cursor += 1;
        if (*cursor == '\0') break;

        const char *segment = cursor;
        while (*cursor != '\0' && *cursor != '/' && *cursor != '\\') cursor += 1;
        size_t segment_len = (size_t)(cursor - segment);
        if (segment_len == 1 && segment[0] == '.') continue;
        if (segment_len == 2 && segment[0] == '.' && segment[1] == '.') {
            while (used > 0 && out[used - 1] != '/') used -= 1;
            if (used > 0) used -= 1;
            continue;
        }

        size_t separator = used > 0 ? 1 : 0;
        if (used + separator + segment_len + 1 > out_size) return 0;
        if (separator != 0) out[used++] = '/';
        memcpy(out + used, segment, segment_len);
        used += segment_len;
    }

    if (used == 0) return 0;
    out[used] = '\0';
    if (rooted && strcmp(out, "assets") != 0 && strncmp(out, "assets/", 7) != 0) {
        return 0;
    }
    return 1;
}

static inline int stasis_asset_path_is_packaged(const char *path) {
    return path != NULL && strncmp(path, STASIS_ASSET_PACKAGE_PREFIX,
        sizeof(STASIS_ASSET_PACKAGE_PREFIX) - 1) == 0;
}

/* The name the package knows "apk:root/./assets/x" by: "root/assets/x". */
static inline int stasis_asset_package_name(const char *path, char *out, size_t out_size) {
    if (!stasis_asset_path_is_packaged(path)) return 0;
    return stasis_asset_normalize_relative_path(
        path + sizeof(STASIS_ASSET_PACKAGE_PREFIX) - 1, out, out_size);
}

#endif

/* Readers for translation units that open assets. */
#if defined(STASIS_ASSET_PATH_READERS) && !defined(STASIS_ASSET_PATH_READERS_H)
#define STASIS_ASSET_PATH_READERS_H

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#if defined(__ANDROID__) && defined(__has_include)
#if __has_include(<SDL3/SDL_iostream.h>)
#include <SDL3/SDL_iostream.h>
#define STASIS_ASSET_PACKAGE_READS 1
#endif
#endif

typedef struct {
    FILE *file;
#if defined(STASIS_ASSET_PACKAGE_READS)
    SDL_IOStream *package;
#endif
    uint64_t size;
} StasisAssetFile;

static inline void stasis_asset_close(StasisAssetFile *asset) {
    if (asset->file != NULL) fclose(asset->file);
#if defined(STASIS_ASSET_PACKAGE_READS)
    if (asset->package != NULL) SDL_CloseIO(asset->package);
#endif
    memset(asset, 0, sizeof(*asset));
}

static inline int stasis_asset_open(const char *path, StasisAssetFile *asset) {
    memset(asset, 0, sizeof(*asset));
    if (path == NULL || path[0] == '\0') return 0;
    if (stasis_asset_path_is_packaged(path)) {
#if defined(STASIS_ASSET_PACKAGE_READS)
        char name[1024];
        if (!stasis_asset_package_name(path, name, sizeof(name))) return 0;
        asset->package = SDL_IOFromFile(name, "rb");
        if (asset->package == NULL) return 0;
        Sint64 size = SDL_GetIOSize(asset->package);
        if (size < 0) {
            stasis_asset_close(asset);
            return 0;
        }
        asset->size = (uint64_t)size;
        return 1;
#else
        return 0;
#endif
    }
    asset->file = fopen(path, "rb");
    if (asset->file == NULL) return 0;
    long size = -1;
    if (fseek(asset->file, 0, SEEK_END) == 0) size = ftell(asset->file);
    if (size < 0 || fseek(asset->file, 0, SEEK_SET) != 0) {
        stasis_asset_close(asset);
        return 0;
    }
    asset->size = (uint64_t)size;
    return 1;
}

static inline size_t stasis_asset_read(StasisAssetFile *asset, void *out, size_t wanted) {
    size_t total = 0;
    while (total < wanted) {
        size_t count = 0;
#if defined(STASIS_ASSET_PACKAGE_READS)
        if (asset->package != NULL) {
            count = SDL_ReadIO(asset->package, (unsigned char *)out + total, wanted - total);
        } else
#endif
        {
            count = fread((unsigned char *)out + total, 1, wanted - total, asset->file);
        }
        if (count == 0) break;
        total += count;
    }
    return total;
}

static inline int stasis_asset_size(const char *path, uint64_t *out_size) {
    StasisAssetFile asset;
    if (!stasis_asset_open(path, &asset)) return 0;
    *out_size = asset.size;
    stasis_asset_close(&asset);
    return 1;
}

/* Reads a whole asset into a malloc'd, NUL-terminated buffer. Returns NULL when
 * it is missing, unreadable or larger than max_bytes. */
static inline unsigned char *stasis_asset_read_all(
    const char *path, size_t max_bytes, size_t *out_size) {
    StasisAssetFile asset;
    if (!stasis_asset_open(path, &asset)) return NULL;
    unsigned char *bytes = NULL;
    if (asset.size <= (uint64_t)max_bytes && asset.size < (uint64_t)SIZE_MAX) {
        size_t size = (size_t)asset.size;
        bytes = (unsigned char *)malloc(size + 1);
        if (bytes != NULL && stasis_asset_read(&asset, bytes, size) != size) {
            free(bytes);
            bytes = NULL;
        }
        if (bytes != NULL) {
            bytes[size] = 0;
            if (out_size != NULL) *out_size = size;
        }
    }
    stasis_asset_close(&asset);
    return bytes;
}

#endif
