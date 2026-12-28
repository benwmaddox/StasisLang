#include "stasis_scene3d.h"
#include <math.h>
#include <string.h>

// Keep this entry and the GPU backend in separate archive members. No 2D
// entry references either one. Array parameters follow host_extern_arrays.md.
int stasis_scene3d_prepare(StasisScene3D *scene, int target, int atlas);
void stasis_gfx_release_sprite(int handle);

static bool whole(float x, int limit) {
    return x >= 0 && x <= (float)limit && x == (float)(int)x;
}

static bool decode_scene(StasisScene3D *s, const float *v, int vlen,
                         float *f, int flen, int w, int h) {
    if (!f || !v || flen < 11 || vlen < 0 || w < 1 || h < 1 ||
        w > 4096 || h > 4096 || w*h > 4194304 || (!whole(f[0],5) || f[0]<1) ||
        !whole(f[7],4096) || !whole(f[8],4096) || !whole(f[9],f[0] >= 3 ? 1048575 : 65535) ||
        !whole(f[10],1) || f[6] <= 0) return false;
    s->width = w;
    s->height = h;
    s->camera = f + 1;
    s->mesh_count = (int)f[7];
    s->mesh_stride = f[0] == 5 ? STASIS_ROTATED_MESH_WORDS : STASIS_MESH_WORDS;
    s->billboard_count = (int)f[8];
    s->vertex_count = (int)f[9];
    s->upload = (int)f[10];
    const int end = 11 + s->mesh_count*s->mesh_stride + s->billboard_count*9;
    s->profile = f[0] == 2;
    if (flen < end + (f[0] >= 3 ? 12 : 4*s->profile) || s->vertex_count%3 != 0) return false;
    if (f[0] >= 3) {
        float *extra = f + end;
        if (!whole(extra[0],15) || !isfinite(extra[1]) || (extra[1] != 0 && extra[1] < 0.01f) ||
            !whole(extra[2],65535) || !whole(extra[3],32767)) return false;
        s->asset = (int)extra[2] + 65536*(int)extra[3];
        s->geometry_only = f[0] == 4;
        s->profile = (int)extra[0] & 1;
        s->cull = ((int)extra[0] & 2) != 0;
        s->direct = ((int)extra[0] & 4) != 0;
        s->prelit = ((int)extra[0] & 8) != 0;
        s->distance = extra[1];
        if (s->geometry_only && (!s->upload || s->asset || !s->vertex_count ||
            end != 11 || w != 1 || h != 1 || extra[0] != 0)) return false;
        if ((s->asset && s->upload) || (s->direct && s->vertex_count && !s->asset)) return false;
        s->stats = extra + 8;
        memset(s->stats, 0, 4*sizeof(float));
    }
    if (!s->asset && vlen < s->vertex_count*6) return false;
    for (int i=1; i<end; ++i) if (!isfinite(f[i])) return false;
    s->vertices = v;
    if (s->upload) {
        for (int i=0; i<s->vertex_count*6; ++i)
            if (!isfinite(v[i]) || (i%6 >= 3 && (v[i]<0 || v[i]>1))) return false;
    }
    s->meshes = f + 11;
    for (int i=0; i<s->mesh_count; ++i) {
        const float *m = s->meshes + i*s->mesh_stride;
        if (!whole(m[0],s->vertex_count) || !whole(m[1],s->vertex_count) ||
            (int)m[0]%3 || (int)m[1]%3 || m[1]==0 ||
            m[0]+m[1] > s->vertex_count || m[6] <= 0) return false;
    }
    s->billboards = s->meshes + s->mesh_count*s->mesh_stride;
    for (int i=0; i<s->billboard_count; ++i) {
        const float *b = s->billboards + i*9;
        if (b[3]<=0 || b[4]<=0 || b[5]==b[7] || b[6]==b[8]) return false;
        for (int j=5; j<9; ++j) if (b[j]<0 || b[j]>1) return false;
    }
    if (s->profile) {
        s->timing = f + end + (f[0] >= 3 ? 4 : 0);
        s->timing[0] = -1;
    }
    return true;
}

#if defined(_WIN32) || defined(__ANDROID__) || defined(SDL_PLATFORM_IOS)
// The packed data stays in guest storage. Build an exact position/color index
// only on upload, falling back to a triangle list when indexing saves no space.
static bool upload_or_draw(StasisScene3D *s) {
    if (!s->upload || !s->vertex_count) return stasis_scene3d_render(s);
    const unsigned n = (unsigned)s->vertex_count;
    s->unique_count = (int)n;
    unsigned slots = 16;
    while (slots < n * 2) slots *= 2;
    uint32_t *storage = SDL_calloc(slots + n * 7, sizeof(uint32_t));
    if (!storage) return stasis_scene3d_render(s);
    uint32_t *indices = storage + slots;
    float *packed = (float *)(indices + n);
    unsigned count = 0;
    for (unsigned i = 0; i < n; ++i) {
        const float *v = s->vertices + 6*i;
        uint32_t hash = 2166136261u;
        for (int j=0; j<6; ++j) {
            uint32_t word;
            memcpy(&word, v+j, sizeof(word));
            hash = (hash ^ word) * 16777619u;
        }
        unsigned k = (hash ^ (hash >> 16)) & (slots - 1);
        unsigned probes = 0;
        while (storage[k] && memcmp(packed + (storage[k]-1)*6, v, 24)) {
            if (++probes > 96) goto draw;
            k = (k + 1) & (slots - 1);
        }
        if (!storage[k]) {
            memcpy(packed + count*6, v, 24);
            storage[k] = ++count;
            if (count * 6 >= n * 5) goto draw;
        }
        indices[i] = storage[k]-1;
    }
    s->vertices = packed;
    s->indices = indices;
    s->unique_count = (int)count;
draw:;
    bool ok = stasis_scene3d_render(s);
    SDL_free(storage);
    return ok;
}

static void trace_sample(const StasisScene3D *s) {
    if (!s->profile || s->timing[0] < 0) return;
    static int trace = -1;
    if (trace < 0) trace = SDL_GetHintBoolean("STASIS_SCENE3D_TRACE", false);
    if (trace) SDL_Log("scene3d %llu %d %d %.6f %.6f",
        (unsigned long long)SDL_GetTicksNS(), (int)s->timing[2], (int)s->timing[3],
        (double)s->timing[0], (double)s->timing[1]);
}
#endif

#ifdef _WIN32
#define STASIS_VIEW_PROPERTY "stasis.scene3d.view"
typedef struct DirectView {
    StasisScene3D scene;
    int target, atlas, capacity;
    float *commands;
    float timing[4], stats[4];
} DirectView;

static void SDLCALL free_view(void *unused, void *data) {
    (void)unused;
    DirectView *v = data;
    SDL_free(v->commands);
    SDL_free(v);
}

static bool replay_view(SDL_Texture *texture) {
    DirectView *v = SDL_GetPointerProperty(SDL_GetTextureProperties(texture), STASIS_VIEW_PROPERTY, NULL);
    if (!v) return SDL_SetError("Missing Scene3D view");
    StasisScene3D *s = &v->scene;
    // Re-resolve dependencies after command acceptance. A released sprite
    // must never leave a borrowed texture in a deferred command.
    if (!stasis_scene3d_prepare(s, v->target, v->atlas))
        return SDL_SetError("Scene3D view references a released resource");
    if (!SDL_FlushRenderer(s->renderer) || !stasis_scene3d_render(s)) return false;
    trace_sample(s);
    return true;
}

static bool defer_view(StasisScene3D *s, int target, int atlas) {
    SDL_PropertiesID props = SDL_GetTextureProperties(s->target);
    DirectView *v = SDL_GetPointerProperty(props, STASIS_VIEW_PROPERTY, NULL);
    if (!v) {
        v = SDL_calloc(1,sizeof(*v));
        if (!v) return false;
        v->timing[0] = -1;
        if (!SDL_SetPointerPropertyWithCleanup(props, STASIS_VIEW_PROPERTY, v, free_view, NULL)) return false;
    }
    const int length = 6 + s->mesh_count*s->mesh_stride + s->billboard_count*9;
    if (length > v->capacity) {
        float *next = SDL_realloc(v->commands, length*sizeof(float));
        if (!next) return false;
        v->commands = next;
        v->capacity = length;
    }
    memcpy(v->commands,s->camera,6*sizeof(float));
    memcpy(v->commands+6,s->meshes,(length-6)*sizeof(float));
    if (s->profile) memcpy(s->timing,v->timing,sizeof(v->timing));
    memcpy(s->stats,v->stats,sizeof(v->stats));
    memset(v->stats,0,sizeof(v->stats));
    v->timing[0] = -1;
    v->target = target;
    v->atlas = atlas;
    v->scene = *s;
    v->scene.vertices = NULL;
    v->scene.camera = v->commands;
    v->scene.meshes = v->commands+6;
    v->scene.billboards = v->commands+6+s->mesh_count*s->mesh_stride;
    v->scene.timing = v->timing;
    v->scene.stats = v->stats;
    v->scene.geometry_target = v->scene.atlas = NULL;
    return true;
}
#endif

#if !defined(STASIS_GRAPHICS_STATIC) && !defined(_WIN32)
__attribute__((visibility("default")))
#endif
int32_t stasis_jit_scene3d(int32_t target, int32_t atlas,
    const float *vertices, int32_t vertex_capacity, int32_t *vl, int32_t *vc,
    float *frame, int32_t frame_capacity, int32_t *fl, int32_t *fc,
    int32_t width, int32_t height) {
    (void)vl; (void)vc; (void)fl; (void)fc;
    StasisScene3D s = {0};
    if (!decode_scene(&s,vertices,vertex_capacity,frame,frame_capacity,width,height) ||
        (s.geometry_only && (target || atlas)) || (!target && !s.upload && !s.asset) || (s.billboard_count && (!atlas || atlas == target))) return 0;
#if defined(_WIN32) || defined(__ANDROID__) || defined(SDL_PLATFORM_IOS) || defined(STASIS_SCENE3D_SOFTWARE)
#if defined(__ANDROID__) || defined(SDL_PLATFORM_IOS)
    // Mobile backends attach private depth to a cached target and composite through SDL.
    s.direct = 0;
#endif
#ifdef _WIN32
    if (s.direct) s.replay = replay_view;
#endif
    int handle = stasis_scene3d_prepare(&s,target,atlas);
    if (!handle) return 0;
#ifdef STASIS_SCENE3D_SOFTWARE
    if (s.software) {
        if (!stasis_scene3d_software(&s)) {
            if (!target) stasis_gfx_release_sprite(handle);
            return 0;
        }
        if (s.geometry_only) {
            frame[13] = (float)(handle & 65535);
            frame[14] = (float)((unsigned)handle >> 16);
        }
        return handle;
    }
#endif
#if defined(_WIN32) || defined(__ANDROID__) || defined(SDL_PLATFORM_IOS)
#ifdef _WIN32
    if (s.direct) {
        if (defer_view(&s,handle,atlas)) return handle;
    } else
#endif
    if ((s.geometry_only || SDL_FlushRenderer(s.renderer)) && upload_or_draw(&s)) {
        if (s.geometry_only) {
            frame[13] = (float)(handle & 65535);
            frame[14] = (float)((unsigned)handle >> 16);
        }
        trace_sample(&s);
        return handle;
    }
#endif
    if (!target) stasis_gfx_release_sprite(handle);
#else
    SDL_SetError("Scene3D requires a supported hardware renderer");
#endif
    return 0;
}
