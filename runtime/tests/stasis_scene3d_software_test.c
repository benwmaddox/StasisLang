#include "../stasis_scene3d.h"
#include <stdio.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "line %d: %s (%s)\n", __LINE__, #expr, SDL_GetError()); return 1; } } while (0)

// Read the public SDL target rather than the rasterizer's private scratch data.
static bool pixel(StasisScene3D *s, int x, int y, int r, int g, int b, int a) {
    SDL_Rect rect = {x,y,1,1};
    if (!SDL_SetRenderTarget(s->renderer, s->target)) return false;
    SDL_Surface *image = SDL_RenderReadPixels(s->renderer, &rect);
    SDL_SetRenderTarget(s->renderer, NULL);
    if (!image) return false;
    Uint8 red, green, blue, alpha;
    bool ok = SDL_ReadSurfacePixel(image, 0, 0, &red, &green, &blue, &alpha);
    SDL_DestroySurface(image);
    if (!ok || r != red || g != green || b != blue || a != alpha) {
        fprintf(stderr, "at (%d,%d) got %d %d %d %d\n", x,y,red,green,blue,alpha);
        return false;
    }
    return true;
}

int main(void) {
    CHECK(SDL_Init(0));
    SDL_Surface *surface = SDL_CreateSurface(32,32,SDL_PIXELFORMAT_RGBA32);
    CHECK(surface);
    SDL_Renderer *renderer = SDL_CreateSoftwareRenderer(surface);
    CHECK(renderer);
    SDL_Texture *target = SDL_CreateTexture(renderer,SDL_PIXELFORMAT_RGBA32,SDL_TEXTUREACCESS_TARGET,32,32);
    SDL_Texture *asset = SDL_CreateTexture(renderer,SDL_PIXELFORMAT_RGBA32,SDL_TEXTUREACCESS_TARGET,1,1);
    CHECK(target && asset);
    float vertices[] = {
        -1,-1,1, 1,0,0,   1,-1,1, 1,0,0,   0,1,1, 1,0,0,
        -1,-1,0, 0,1,0,   1,-1,0, 0,1,0,   0,1,0, 0,1,0
    };
    float camera[] = {0,0,0,0,0,8};
    float mesh[] = {0,6, 0,0,0, 0,1, 0,0};
    float stats[4] = {0};
    StasisScene3D s = {0};
    s.renderer = renderer;
    s.target = asset;
    s.width = s.height = 1;
    s.stats = stats;
    s.camera = camera;
    s.upload = s.geometry_only = 1;
    s.vertices = vertices;
    s.vertex_count = 6;
    CHECK(stasis_scene3d_software(&s));
    CHECK(stats[2] == sizeof(vertices));
    s.target = target;
    s.geometry_target = asset;
    s.width = s.height = 32;
    s.upload = s.geometry_only = 0;
    s.asset = 1;
    s.vertices = NULL;
    s.prelit = s.cull = 1;
    s.meshes = mesh;
    s.mesh_stride = 9;
    s.mesh_count = 1;
    CHECK(stasis_scene3d_software(&s));
    CHECK(stats[2] == 0);
    CHECK(pixel(&s,16,16,255,0,0,255)); // red wins even though green came last
    CHECK(pixel(&s,11,12,0,0,0,0));
    mesh[8] = 180;
    CHECK(stasis_scene3d_software(&s));
    CHECK(pixel(&s,11,12,255,0,0,255));
    mesh[8] = 0;
    mesh[7] = 180;
    CHECK(stasis_scene3d_software(&s));
    CHECK(pixel(&s,16,16,0,0,0,0)); // back faces
    s.cull = 0;
    CHECK(stasis_scene3d_software(&s));
    CHECK(pixel(&s,16,16,0,255,0,255)); // rotated red is behind green
    mesh[7] = 0;
    s.prelit = 0;
    CHECK(stasis_scene3d_software(&s));
    CHECK(pixel(&s,16,16,185,0,0,255)); // +Z flat diffuse
    s.prelit = 1;
    s.distance = 1;
    CHECK(stasis_scene3d_software(&s));
    CHECK(pixel(&s,16,16,0,255,0,255)); // red lies on the eye plane
    s.distance = 0;
    s.vertex_count = 3;
    CHECK(!stasis_scene3d_software(&s));
    s.vertex_count = 6;

    const uint8_t texels[] = {0,0,255,127, 0,0,255,128};
    SDL_Texture *atlas = SDL_CreateTexture(renderer,SDL_PIXELFORMAT_RGBA32,SDL_TEXTUREACCESS_STATIC,2,1);
    CHECK(atlas && SDL_UpdateTexture(atlas,NULL,texels,8));
    float billboard[] = {0,-1,1, 2,2, 0,0,1,1};
    s.billboards = billboard;
    s.billboard_count = 1;
    s.atlas = atlas;
    s.u1 = s.v1 = 1;
    CHECK(stasis_scene3d_software(&s));
    CHECK(!SDL_GetRenderTarget(renderer));
    CHECK(pixel(&s,15,16,255,0,0,255));
    CHECK(pixel(&s,16,16,0,0,255,255));

    SDL_DestroyTexture(atlas);
    SDL_DestroyTexture(asset);
    SDL_DestroyTexture(target);
    SDL_DestroyRenderer(renderer);
    SDL_DestroySurface(surface);
    SDL_Quit();
    return 0;
}
