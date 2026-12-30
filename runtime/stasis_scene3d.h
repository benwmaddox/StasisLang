#ifndef STASIS_SCENE3D_H
#define STASIS_SCENE3D_H
#include <SDL3/SDL.h>
#include <stdint.h>

enum { STASIS_MESH_WORDS = 7, STASIS_ROTATED_MESH_WORDS = 9 };

// Validated, borrowed for the duration of one render. The caller flushes SDL first.
// The target is an RGBA-capable SDL_TEXTUREACCESS_TARGET texture. Attach private
// resources via SDL_SetPointerPropertyWithCleanup on its properties.
typedef struct StasisScene3D {
    bool (*replay)(SDL_Texture *);
    SDL_Renderer *renderer;
    SDL_Texture *target;
    SDL_Texture *atlas; // only present if billboard_count > 0
    float u0, v0, u1, v1; // sprite region inside the physical atlas
    int width, height;
    SDL_Texture *geometry_target; // independent owner for immutable mesh buffers
    const uint32_t *indices;
    int unique_count, geometry_only, cull, direct, asset, prelit;
    bool software;
    float distance; // camera distance, zero for orthographic
    float *stats; // unique vertices, geometry bytes, upload bytes, draw calls
    const float *vertices; // xyz rgb, linear 0..1, CCW outward, Y up
    int vertex_count, upload; // reuse resident buffer if upload == 0
    const float *camera; // center x,y,z, yaw degrees, elevation degrees, pixels per unit
    // first, count, x,y,z, yaw, uniform scale; v5 adds pitch, roll.
    // Reserved yaw 36000 selects voxel tiles. In v5, pitch -1..-64
    // encodes -(tile+1) and roll holds an exact unsigned RGB24 tint.
    // These cube instances are axis-aligned. Other tiled draws carry
    // their material per vertex and have zero pitch and roll.
    const float *meshes;
    int mesh_stride; // floats per instance, fixed for a given frame
    const float *billboards; // foot x,y,z, width,height, u0,v0,u1,v1 relative to sprite
    int mesh_count, billboard_count;
    int profile; // Version 2 adds four writable floats after the active records.
    float *timing; // scene ms, billboard ms, submitted triangles, billboard count
} StasisScene3D;

// Clear transparent black and depth. For p = world - center:
// right = x*cos(yaw)-z*sin(yaw), a = z*cos(yaw)+x*sin(yaw)
// up = y*cos(elev)-a*sin(elev), toward = a*cos(elev)+y*sin(elev)
// center in target, +/- 4096 depth, larger toward wins. Version 5 rotates
// yz by pitch, then xy by roll, then xz by yaw (all degrees). Instance yaw rotates
// local x,z to x*c-z*s, x*s+z*c. Two-sided, flat light 0.62 + 0.42 *
// saturate(dot(normal,(-0.48,0.84,0.25))). Version 3 flag 8 (prelit)
// bypasses face lighting and outputs interpolated RGB. Upright camera-facing billboards
// use foot depth +0.015, alpha cutout >=0.5. Output opaque for surviving pixels.
// Mesh and billboard caps: 4096 each. Vertex cap: 65535 (v3+: 1048575). Resident resources
// must reject incompatible vertex_count on reuse. Preserve SDL state.
#ifdef __cplusplus
extern "C" {
#endif
bool stasis_scene3d_render(const StasisScene3D *scene);
bool stasis_scene3d_software(const StasisScene3D *scene);
#ifdef __cplusplus
}
#endif
#endif
