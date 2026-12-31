#include "stasis_scene3d.h"
#include <math.h>
#include <string.h>

// The SDL software renderer used by stasis record has no depth buffer.
// Keep retained triangles and scratch images on the same textures that own
// the hardware buffers in live play. A sprite release drops all of them.
typedef struct CpuScene {
    float *vertices;
    int count;
    float *depth;
    uint8_t *rgba;
    int width, height;
} CpuScene;

static void SDLCALL destroy_scene(void *unused, void *data) {
    (void)unused;
    CpuScene *scene = data;
    SDL_free(scene->vertices);
    SDL_free(scene->depth);
    SDL_free(scene->rgba);
    SDL_free(scene);
}

static CpuScene *resources(SDL_Texture *texture, int width, int height) {
    const char *key = "stasis.scene3d.software";
    SDL_PropertiesID props = SDL_GetTextureProperties(texture);
    CpuScene *scene = SDL_GetPointerProperty(props, key, NULL);
    if (scene) return scene;
    scene = SDL_calloc(1, sizeof(*scene));
    if (!scene) return NULL;
    if (width) {
        scene->width = width;
        scene->height = height;
        scene->rgba = SDL_malloc(width * height * 4);
        scene->depth = SDL_malloc(width * height * sizeof(float));
        if (!scene->rgba || !scene->depth) {
            destroy_scene(NULL, scene);
            return NULL;
        }
    }
    if (!SDL_SetPointerPropertyWithCleanup(props, key, scene, destroy_scene, NULL)) {
        destroy_scene(NULL, scene);
        return NULL;
    }
    return scene;
}

typedef struct Vec3 { float x, y, z; } Vec3;
typedef struct Rotation { float c, s; } Rotation;
typedef struct Camera {
    Vec3 center;
    Rotation yaw, tilt;
    float scale, distance;
} Camera;

static Rotation rotation(float degrees) {
    float a = degrees * (SDL_PI_F / 180.0f);
    Rotation r = { cosf(a), sinf(a) };
    return r;
}

static void rotate_pair(float *x, float *y, Rotation r) {
    float a = *x * r.c - *y * r.s;
    *y = *x * r.s + *y * r.c;
    *x = a;
}

static Vec3 difference(Vec3 a, Vec3 b) {
    Vec3 d = { a.x - b.x, a.y - b.y, a.z - b.z };
    return d;
}

static float face_light(Vec3 a, Vec3 b, Vec3 c) {
    Vec3 u = difference(b, a), v = difference(c, a);
    Vec3 n = {u.y*v.z - u.z*v.y, u.z*v.x - u.x*v.z, u.x*v.y - u.y*v.x};
    float length = sqrtf(n.x*n.x + n.y*n.y + n.z*n.z);
    float diffuse = length > 0 ? (-0.48f*n.x + 0.84f*n.y + 0.25f*n.z) / length : 0;
    return 0.62f + 0.42f * SDL_clamp(diffuse, 0.0f, 1.0f);
}

// Before division, xy are offsets from the center in pixel units. After
// division, w holds 1/w and rgb holds rgb/w for perspective interpolation.
typedef struct Vertex {
    float x, y, depth, w, rgb[3];
} Vertex;

static Vertex project(const Camera *cam, Vec3 world, float bias) {
    Vec3 p = difference(world, cam->center);
    rotate_pair(&p.x, &p.z, cam->yaw);
    rotate_pair(&p.y, &p.z, cam->tilt);
    Vertex v = {0};
    v.x = p.x * cam->scale;
    v.y = -p.y * cam->scale;
    v.depth = p.z + bias;
    v.w = cam->distance ? 1.0f - v.depth / cam->distance : 1.0f;
    return v;
}

static void divide(Vertex *v, const CpuScene *out, bool perspective) {
    v->w = 1.0f / v->w;
    v->x = v->x * v->w + out->width * 0.5f;
    v->y = v->y * v->w + out->height * 0.5f;
    // Larger depth wins. In perspective the GPU interpolates reciprocal w.
    if (perspective) v->depth = v->w;
    for (int k = 0; k < 3; ++k) v->rgb[k] *= v->w;
}

static int pixel_edge(float p, int size) {
    // Clamp before conversion. Extreme finite camera inputs can overflow.
    return (int)fminf((float)size, fmaxf(0.0f, ceilf(p - 0.5f)));
}

static void triangle(CpuScene *out, const Vertex *a, const Vertex *b,
                     const Vertex *c, bool cull, float light) {
    float bx = b->x - a->x, by = b->y - a->y;
    float cx = c->x - a->x, cy = c->y - a->y;
    float area = bx*cy - by*cx;
    if (area == 0 || !isfinite(area) || (cull && area > 0)) return;
    int x0 = pixel_edge(fminf(a->x, fminf(b->x, c->x)), out->width);
    int x1 = pixel_edge(fmaxf(a->x, fmaxf(b->x, c->x)), out->width);
    int y0 = pixel_edge(fminf(a->y, fminf(b->y, c->y)), out->height);
    int y1 = pixel_edge(fmaxf(a->y, fmaxf(b->y, c->y)), out->height);
    float inv = 1.0f / area;
    for (int y = y0; y < y1; ++y) {
        float dy = y + 0.5f - a->y;
        int index = y * out->width + x0;
        for (int x = x0; x < x1; ++x, ++index) {
            float dx = x + 0.5f - a->x;
            float v = (dx*cy - dy*cx) * inv;
            float w = (dy*bx - dx*by) * inv;
            float u = 1.0f - v - w;
            if (!(u >= 0 && v >= 0 && w >= 0)) continue;
            float z = a->depth*u + b->depth*v + c->depth*w;
            if (!(z > out->depth[index] && z <= 4096.0f)) continue;
            out->depth[index] = z;
            float gain = (255.0f * light) / (a->w*u + b->w*v + c->w*w);
            uint8_t *dest = out->rgba + 4*index;
            for (int k = 0; k < 3; ++k) {
                float color = a->rgb[k]*u + b->rgb[k]*v + c->rgb[k]*w;
                dest[k] = (uint8_t)fminf(255.0f, color * gain + 0.5f);
            }
            dest[3] = 255;
        }
    }
}

static int clip_near(const Vertex in[3], Vertex out[4]) {
    int count = 0;
    const Vertex *a = &in[2];
    for (int i = 0; i < 3; ++i) {
        const Vertex *b = &in[i];
        if ((a->w >= 0.01f) != (b->w >= 0.01f)) {
            float t = (0.01f - a->w) / (b->w - a->w);
            Vertex *v = &out[count++];
            v->x = a->x + t*(b->x - a->x);
            v->y = a->y + t*(b->y - a->y);
            v->w = 0.01f;
            for (int k = 0; k < 3; ++k) v->rgb[k] = a->rgb[k] + t*(b->rgb[k]-a->rgb[k]);
        }
        if (b->w >= 0.01f) out[count++] = *b;
        a = b;
    }
    return count;
}

static void draw_mesh(CpuScene *out, const Camera *cam, const StasisScene3D *s,
                      const float *vertices, const float *m) {
    const bool cube = s->mesh_stride == 9 && m[5] == 36000 && m[7] <= -1 &&
                      m[7] >= -64 && m[8] >= 0 && m[8] <= 16777215;
    const unsigned tint = cube ? (unsigned)m[8] : 0;
    Rotation yaw = rotation(cube ? 0 : m[5]);
    Rotation pitch = rotation(s->mesh_stride == 9 && !cube ? m[7] : 0);
    Rotation roll = rotation(s->mesh_stride == 9 && !cube ? m[8] : 0);
    const float *src = vertices + 6*(int)m[0];
    for (int i = 0; i < (int)m[1]; i += 3) {
        Vertex face[3];
        Vec3 world[3];
        for (int j = 0; j < 3; ++j, src += 6) {
            Vec3 p = {src[0], src[1], src[2]};
            rotate_pair(&p.y, &p.z, pitch);
            rotate_pair(&p.x, &p.y, roll);
            rotate_pair(&p.x, &p.z, yaw);
            p.x = m[2] + p.x*m[6];
            p.y = m[3] + p.y*m[6];
            p.z = m[4] + p.z*m[6];
            world[j] = p;
            face[j] = project(cam, p, 0);
            memcpy(face[j].rgb, src+3, sizeof(face[j].rgb));
            if (cube) {
                face[j].rgb[0] *= (tint >> 16) / 255.0f;
                face[j].rgb[1] *= ((tint >> 8) & 255) / 255.0f;
                face[j].rgb[2] *= (tint & 255) / 255.0f;
            }
        }
        float light = s->prelit ? 1 : face_light(world[0],world[1],world[2]);
        Vertex clipped[4], *v = face;
        int count = 3;
        if (cam->distance && (face[0].w < 0.01f || face[1].w < 0.01f || face[2].w < 0.01f)) {
            count = clip_near(face, clipped);
            v = clipped;
        }
        for (int k = 0; k < count; ++k) divide(&v[k], out, cam->distance != 0);
        for (int k = 2; k < count; ++k)
            triangle(out, &v[0], &v[k-1], &v[k], s->cull, light);
    }
}

// Static SDL atlas pages cannot be locked or selected as render targets.
// Copy once per billboard pass with blending off to preserve cutout alpha.
static SDL_Surface *read_atlas(const StasisScene3D *s) {
    SDL_Texture *previous = SDL_GetRenderTarget(s->renderer);
    SDL_Texture *copy = SDL_CreateTexture(s->renderer, SDL_PIXELFORMAT_RGBA32,
        SDL_TEXTUREACCESS_TARGET, s->atlas->w, s->atlas->h);
    if (!copy) return NULL;
    SDL_BlendMode blend;
    SDL_Surface *pixels = NULL;
    if (SDL_GetTextureBlendMode(s->atlas, &blend) && SDL_SetRenderTarget(s->renderer, copy)) {
        if (SDL_SetTextureBlendMode(s->atlas, SDL_BLENDMODE_NONE) &&
            SDL_RenderTexture(s->renderer, s->atlas, NULL, NULL)) {
            pixels = SDL_RenderReadPixels(s->renderer, NULL);
        }
        SDL_SetTextureBlendMode(s->atlas, blend);
        SDL_SetRenderTarget(s->renderer, previous);
    }
    SDL_DestroyTexture(copy);
    if (pixels && pixels->format != SDL_PIXELFORMAT_RGBA32) {
        SDL_Surface *converted = SDL_ConvertSurface(pixels, SDL_PIXELFORMAT_RGBA32);
        SDL_DestroySurface(pixels);
        pixels = converted;
    }
    return pixels;
}

static void billboard(CpuScene *out, const Camera *cam, const StasisScene3D *s,
                      const SDL_Surface *atlas, const float *b) {
    Vec3 foot = {b[0], b[1], b[2]};
    Vertex v = project(cam, foot, 0.015f);
    if (v.w < 0.01f) return;
    divide(&v, out, cam->distance != 0);
    if (v.depth > 4096) return;
    float width = b[3]*cam->scale*v.w, height = b[4]*cam->scale*v.w;
    float x0 = v.x - width * 0.5f, y0 = v.y - height;
    int left = pixel_edge(x0, out->width), right = pixel_edge(x0 + width, out->width);
    int top = pixel_edge(y0, out->height), bottom = pixel_edge(v.y, out->height);
    for (int y = top; y < bottom; ++y) {
        float t = b[6] + (b[8] - b[6]) * ((y+0.5f-y0)/height);
        float ty = (s->v0 + (s->v1-s->v0)*t) * atlas->h;
        int iy = (int)fminf(atlas->h-1, fmaxf(0, ty));
        const uint8_t *row = (const uint8_t *)atlas->pixels + iy*atlas->pitch;
        for (int x = left; x < right; ++x) {
            int index = y*out->width + x;
            if (!(v.depth > out->depth[index])) continue;
            float u = b[5] + (b[7] - b[5]) * ((x+0.5f-x0)/width);
            float tx = (s->u0 + (s->u1-s->u0)*u) * atlas->w;
            int ix = (int)fminf(atlas->w-1, fmaxf(0, tx));
            const uint8_t *pixel = row + 4*ix;
            if (pixel[3] < 128) continue;
            out->depth[index] = v.depth;
            memcpy(out->rgba + 4*index, pixel, 3);
            out->rgba[4*index+3] = 255;
        }
    }
}

bool stasis_scene3d_software(const StasisScene3D *s) {
    CpuScene *out = resources(s->target, s->geometry_only ? 0 : s->width, s->height);
    if (!out) return false;
    CpuScene *geometry = s->asset ? resources(s->geometry_target, 0, 0) : out;
    if (!geometry || (!s->upload && geometry->count != s->vertex_count)) return false;
    size_t bytes = (size_t)s->vertex_count * 6 * sizeof(float);
    if (s->upload) {
        if (geometry->count != s->vertex_count) {
            float *copy = bytes ? SDL_malloc(bytes) : NULL;
            if (bytes && !copy) return false;
            SDL_free(geometry->vertices);
            geometry->vertices = copy;
            geometry->count = s->vertex_count;
        }
        if (bytes) memcpy(geometry->vertices, s->vertices, bytes);
    }
    if (s->stats) {
        s->stats[0] = (float)geometry->count;
        s->stats[1] = (float)bytes;
        s->stats[2] = s->upload ? (float)bytes : 0;
        s->stats[3] = (float)(s->mesh_count + !!s->billboard_count);
    }
    if (s->geometry_only) return true;
    if (out->width != s->width || out->height != s->height) return false;
    const float *c = s->camera;
    Camera camera = {{c[0], c[1], c[2]}, rotation(c[3]), rotation(c[4]), c[5], s->distance};
    int pixels = out->width * out->height;
    memset(out->rgba, 0, pixels * 4);
    for (int i = 0; i < pixels; ++i) out->depth[i] = -4096.0f;
    for (int i = 0; i < s->mesh_count; ++i) {
        draw_mesh(out, &camera, s, geometry->vertices, s->meshes + i*s->mesh_stride);
    }
    if (s->billboard_count) {
        SDL_Surface *atlas = read_atlas(s);
        if (!atlas) return false;
        for (int i = 0; i < s->billboard_count; ++i)
            billboard(out, &camera, s, atlas, s->billboards + 9*i);
        SDL_DestroySurface(atlas);
    }
    return SDL_UpdateTexture(s->target, NULL, out->rgba, s->width*4);
}
