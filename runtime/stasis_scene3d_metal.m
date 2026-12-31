// iOS Scene3D. Compile with ARC. All persistent resources follow their SDL
// owner, so replacing the renderer or releasing a sprite releases them too.
#include "stasis_scene3d.h"
#if defined(SDL_PLATFORM_IOS)
#import <Metal/Metal.h>
#import <QuartzCore/CAMetalLayer.h>
#include <math.h>

#define PIPELINE_KEY "stasis.scene3d.metal.pipeline"
#define GEOMETRY_KEY "stasis.scene3d.metal.geometry"
#define TARGET_KEY "stasis.scene3d.metal.target"
#define ATLAS_KEY "stasis.scene3d.metal.atlas"

// Keep the shaders in the same archive member as the optional 3D pass.
#define MSL(...) #__VA_ARGS__
static NSString *const source = @"#include <metal_stdlib>\n" MSL(
// MSL_BEGIN
using namespace metal;
struct Camera {
    float4 center;
    float4 angles;
    float4 units;
    float4 region;
};
float4 projectPoint(float3 world, float bias, constant Camera &cam) {
    float3 p = world - cam.center.xyz;
    float a = dot(p.xz, cam.angles.yx);
    float2 xy = float2(p.x*cam.angles.x - p.z*cam.angles.y,
                       p.y*cam.angles.z - a*cam.angles.w);
    float toward = a*cam.angles.z + p.y*cam.angles.w + bias;
    float w = 1.0 - toward*cam.center.w;
    float depth = cam.center.w > 0.0 ? w - 0.01 : 0.5 - toward/8192.0;
    return float4(xy*cam.units.xy, depth, w);
}
float2 rotatePair(float2 p, float degrees) {
    float angle = degrees*0.01745329251994329577;
    float c = cos(angle), s = sin(angle);
    return float2(p.x*c-p.y*s, p.x*s+p.y*c);
}
struct Face { float4 position [[position]]; float3 world; float3 rgb; };
vertex Face meshVS(uint vid [[vertex_id]], uint iid [[instance_id]],
                   device const float *vertices [[buffer(0)]],
                   device const float *records [[buffer(1)]],
                   constant Camera &cam [[buffer(2)]]) {
    device const float *v = vertices + 6*vid;
    device const float *m = records + uint(cam.units.z)*iid;
    float3 p = float3(v[0],v[1],v[2]);
    if (cam.units.z == 9.0) {
        if (m[5] == 36000 && m[7] <= -1 && m[7] >= -64 && m[8] >= 0 && m[8] <= 16777215) {
            uint tint = uint(m[8]);
            float3 rgb = float3(tint >> 16, (tint >> 8) & 255u, tint & 255u) / 255.0;
            float3 world = p*m[6] + float3(m[2],m[3],m[4]);
            return {projectPoint(world,0.0,cam),world,float3(v[3],v[4],v[5])*rgb};
        }
        p.yz = rotatePair(p.yz,m[7]);
        p.xy = rotatePair(p.xy,m[8]);
    }
    p.xz = rotatePair(p.xz,m[5]);
    float3 world = p*m[6] + float3(m[2],m[3],m[4]);
    return {projectPoint(world,0.0,cam),world,float3(v[3],v[4],v[5])};
}
fragment float4 meshPS(Face i [[stage_in]], bool front [[front_facing]],
                       constant Camera &cam [[buffer(0)]]) {
    if (cam.units.w != 0) return float4(i.rgb,1.0);
    float3 n = normalize(cross(dfdx(i.world),dfdy(i.world)));
    if (front) n = -n;
    float light = 0.62 + 0.42*saturate(dot(n,float3(-0.48,0.84,0.25)));
    return float4(i.rgb*light,1.0);
}
struct Sprite { float4 position [[position]]; float2 uv; };
vertex Sprite spriteVS(uint vid [[vertex_id]], uint iid [[instance_id]],
                       device const float *records [[buffer(1)]],
                       constant Camera &cam [[buffer(2)]]) {
    device const float *b = records + 9*iid;
    float2 corner = float2(vid&1,vid>>1);
    float4 p = projectPoint(float3(b[0],b[1],b[2]),0.015,cam);
    p.xy += (corner-float2(0.5,0.0))*cam.units.xy*float2(b[3],b[4]);
    float2 uv = mix(float2(b[5],b[6]),float2(b[7],b[8]),float2(corner.x,1.0-corner.y));
    return {p,mix(cam.region.xy,cam.region.zw,uv)};
}
fragment float4 spritePS(Sprite i [[stage_in]], texture2d<float> atlas [[texture(0)]]) {
    constexpr sampler nearestSampler(coord::normalized, address::clamp_to_edge, filter::nearest);
    float4 c = atlas.sample(nearestSampler,i.uv);
    if (c.a < 0.5) discard_fragment();
    return float4(c.rgb,1.0);
}
vertex float4 copyVS(uint vid [[vertex_id]]) {
    return float4(vid == 1 ? 3.0 : -1.0, vid == 2 ? 3.0 : -1.0, 0.0, 1.0);
}
fragment float4 copyPS(float4 pos [[position]], texture2d<float,access::read> color [[texture(0)]]) {
    return color.read(uint2(pos.xy));
}
// MSL_END
);
#undef MSL

@interface StasisMetalPipeline : NSObject {
@public
    id<MTLCommandQueue> queue;
    id<MTLRenderPipelineState> meshes, sprites, copy;
    id<MTLDepthStencilState> depth;
    id<MTLTexture> depthTexture;
    id<MTLBuffer> instanceBuffer;
}
@end
@implementation StasisMetalPipeline
@end

@interface StasisMetalGeometry : NSObject {
@public
    id<MTLBuffer> vertices, indices;
    int count, unique;
}
@end
@implementation StasisMetalGeometry
@end

@interface StasisMetalAtlas : NSObject {
@public
    id<MTLTexture> texture;
    Sint64 revision;
}
@end
@implementation StasisMetalAtlas
@end

static void SDLCALL release_object(void *userdata, void *value) {
    (void)userdata;
    (void)CFBridgingRelease(value);
}

static bool save_object(SDL_PropertiesID props, const char *key, id object) {
    // SDL invokes the cleanup callback even if setting the property fails.
    return SDL_SetPointerPropertyWithCleanup(props, key, (__bridge_retained void *)object,
                                             release_object, NULL);
}

static id<MTLRenderPipelineState> make_pass(id<MTLLibrary> library, NSString *vs,
                                             NSString *fs, bool depth) {
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    d.vertexFunction = [library newFunctionWithName:vs];
    d.fragmentFunction = [library newFunctionWithName:fs];
    d.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    if (depth) d.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *error = nil;
    id<MTLRenderPipelineState> state = [library.device newRenderPipelineStateWithDescriptor:d error:&error];
    if (!state) SDL_SetError("Scene3D Metal pipeline: %s", error.localizedDescription.UTF8String);
    return state;
}

static StasisMetalPipeline *pipeline(SDL_Renderer *renderer, id<MTLDevice> device) {
    SDL_PropertiesID props = SDL_GetRendererProperties(renderer);
    StasisMetalPipeline *p = (__bridge id)SDL_GetPointerProperty(props, PIPELINE_KEY, NULL);
    if (p && p->queue.device == device) return p;
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
    if (!library) {
        SDL_SetError("Scene3D Metal shaders: %s", error.localizedDescription.UTF8String);
        return nil;
    }
    p = [StasisMetalPipeline new];
    p->queue = [device newCommandQueue];
    MTLDepthStencilDescriptor *depth = [MTLDepthStencilDescriptor new];
    depth.depthCompareFunction = MTLCompareFunctionLess;
    depth.depthWriteEnabled = YES;
    p->depth = [device newDepthStencilStateWithDescriptor:depth];
    if (!p->queue || !p->depth) {
        SDL_SetError("Scene3D Metal queue or depth state unavailable");
        return nil;
    }
    p->meshes = make_pass(library, @"meshVS", @"meshPS", true);
    p->sprites = make_pass(library, @"spriteVS", @"spritePS", true);
    p->copy = make_pass(library, @"copyVS", @"copyPS", false);
    if (!p->meshes || !p->sprites || !p->copy || !save_object(props, PIPELINE_KEY, p)) return nil;
    return p;
}

static bool prepare_geometry(const StasisScene3D *s, id<MTLDevice> device, StasisMetalGeometry **out) {
    SDL_PropertiesID props = SDL_GetTextureProperties(s->geometry_target ? s->geometry_target : s->target);
    StasisMetalGeometry *g = (__bridge id)SDL_GetPointerProperty(props, GEOMETRY_KEY, NULL);
    if (!s->vertex_count) {
        if (s->upload && g) SDL_ClearProperty(props, GEOMETRY_KEY);
        return true;
    }
    if (s->upload) {
        g = [StasisMetalGeometry new];
        g->count = s->vertex_count;
        g->unique = s->indices ? s->unique_count : s->vertex_count;
        g->vertices = [device newBufferWithBytes:s->vertices length:g->unique*6*sizeof(float)
                                         options:MTLResourceStorageModeShared];
        if (s->indices) {
            g->indices = [device newBufferWithBytes:s->indices length:g->count*sizeof(uint32_t)
                                            options:MTLResourceStorageModeShared];
        }
        if (!g->vertices || (s->indices && !g->indices)) return SDL_SetError("Metal geometry upload failed");
        if (!save_object(props, GEOMETRY_KEY, g)) return false;
    } else if (!g || g->vertices.device != device || g->count != s->vertex_count) {
        return SDL_SetError("Scene3D Metal geometry is not resident");
    }
    if (s->stats) {
        s->stats[0] = (float)g->unique;
        s->stats[1] = (float)(g->vertices.length + g->indices.length);
        if (s->upload) s->stats[2] = s->stats[1];
    }
    *out = g;
    return true;
}

// SDL exposes its Metal layer and encoder but not its texture objects. Keep a
// copy of each static page until the asset loader changes its revision. SDL
// target textures are mutable, so only reuse a known Scene3D pass for those.
static SDL_Surface *read_page(const StasisScene3D *s) {
    SDL_Texture *atlas = s->atlas;
    SDL_Texture *previous = SDL_GetRenderTarget(s->renderer);
    SDL_BlendMode blend;
    float r, g, b, a;
    if (!SDL_GetTextureBlendMode(atlas, &blend) ||
        !SDL_GetTextureColorModFloat(atlas, &r, &g, &b) ||
        !SDL_GetTextureAlphaModFloat(atlas, &a)) return NULL;
    SDL_Texture *scratch = SDL_CreateTexture(s->renderer, SDL_PIXELFORMAT_RGBA32,
                                             SDL_TEXTUREACCESS_TARGET, atlas->w, atlas->h);
    if (!scratch) return NULL;
    SDL_Surface *pixels = NULL;
    if (SDL_SetRenderTarget(s->renderer, scratch)) {
        if (SDL_SetTextureBlendMode(atlas, SDL_BLENDMODE_NONE) &&
            SDL_SetTextureColorModFloat(atlas, 1, 1, 1) &&
            SDL_SetTextureAlphaModFloat(atlas, 1) &&
            SDL_RenderTexture(s->renderer, atlas, NULL, NULL)) {
            pixels = SDL_RenderReadPixels(s->renderer, NULL);
        }
        bool restored = SDL_SetTextureBlendMode(atlas, blend);
        restored = SDL_SetTextureColorModFloat(atlas, r, g, b) && restored;
        restored = SDL_SetTextureAlphaModFloat(atlas, a) && restored;
        if (!SDL_SetRenderTarget(s->renderer, previous) || !restored) {
            SDL_DestroySurface(pixels);
            pixels = NULL;
        }
    }
    SDL_DestroyTexture(scratch);
    if (pixels && pixels->format != SDL_PIXELFORMAT_RGBA32) {
        SDL_Surface *converted = SDL_ConvertSurface(pixels, SDL_PIXELFORMAT_RGBA32);
        SDL_DestroySurface(pixels);
        pixels = converted;
    }
    return pixels;
}

static id<MTLTexture> atlas_texture(const StasisScene3D *s, id<MTLDevice> device) {
    SDL_PropertiesID props = SDL_GetTextureProperties(s->atlas);
    id<MTLTexture> rendered = (__bridge id)SDL_GetPointerProperty(props, TARGET_KEY, NULL);
    if (rendered.device == device) return rendered;
    Sint64 revision = SDL_GetNumberProperty(props, "stasis.scene3d.atlas_revision", -1);
    StasisMetalAtlas *page = (__bridge id)SDL_GetPointerProperty(props, ATLAS_KEY, NULL);
    if (revision >= 0 && page && page->revision == revision && page->texture.device == device)
        return page->texture;
    SDL_Surface *pixels = read_page(s);
    if (!pixels) return nil;
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                  width:pixels->w height:pixels->h mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModeShared;
    id<MTLTexture> texture = [device newTextureWithDescriptor:d];
    [texture replaceRegion:MTLRegionMake2D(0, 0, pixels->w, pixels->h) mipmapLevel:0
                withBytes:pixels->pixels bytesPerRow:pixels->pitch];
    SDL_DestroySurface(pixels);
    if (!texture) {
        SDL_SetError("Scene3D Metal atlas allocation failed");
        return nil;
    }
    if (revision >= 0) {
        page = [StasisMetalAtlas new];
        page->texture = texture;
        page->revision = revision;
        if (!save_object(props, ATLAS_KEY, page)) return nil;
    }
    return texture;
}

// The SDL command encoder has no depth attachment. Render into a separate
// pass, then copy the finished RGBA pixels without blending in SDL's encoder.
// Switching targets ends that encoder and restores the original SDL view.
static bool publish(const StasisScene3D *s, StasisMetalPipeline *p, id<MTLTexture> color) {
    SDL_Texture *previous = SDL_GetRenderTarget(s->renderer);
    if (!SDL_SetRenderTarget(s->renderer, s->target)) return false;
    id<MTLRenderCommandEncoder> encoder = (__bridge id)SDL_GetRenderMetalCommandEncoder(s->renderer);
    if (encoder) {
        [encoder setViewport:(MTLViewport){0,0,s->width,s->height,0,1}];
        [encoder setScissorRect:(MTLScissorRect){0,0,(NSUInteger)s->width,(NSUInteger)s->height}];
        [encoder setRenderPipelineState:p->copy];
        [encoder setFragmentTexture:color atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (!SDL_SetRenderTarget(s->renderer, previous)) return false;
    if (!encoder) return SDL_SetError("Scene3D Metal target encoder unavailable");
    return save_object(SDL_GetTextureProperties(s->target), TARGET_KEY, color);
}

static bool draw(const StasisScene3D *s, StasisMetalPipeline *p, StasisMetalGeometry *geometry) {
    id<MTLDevice> device = p->queue.device;
    id<MTLTexture> atlas = nil;
    if (s->billboard_count) {
        if (!s->atlas || s->atlas == s->target) return SDL_SetError("Invalid Scene3D Metal atlas");
        atlas = atlas_texture(s, device);
        if (!atlas) return false;
    }
    NSUInteger meshBytes = s->mesh_stride*s->mesh_count*sizeof(float);
    NSUInteger spriteBytes = s->billboard_count*9*sizeof(float);
    // The previous offscreen pass has completed before we reach this point.
    // Keep its stream and depth storage. SDL only consumes the color image.
    id<MTLBuffer> instances = p->instanceBuffer;
    if (meshBytes + spriteBytes) {
        if (instances.length < meshBytes + spriteBytes) {
            instances = [device newBufferWithLength:meshBytes+spriteBytes options:MTLResourceStorageModeShared];
            if (!instances) return SDL_SetError("Scene3D Metal instance upload failed");
            p->instanceBuffer = instances;
        }
        if (meshBytes) SDL_memcpy(instances.contents, s->meshes, meshBytes);
        if (spriteBytes) SDL_memcpy((uint8_t *)instances.contents + meshBytes, s->billboards, spriteBytes);
        if (s->stats) s->stats[2] += (float)(meshBytes + spriteBytes);
    }

    // SDL owns a different command queue. Its previous copy may still be in
    // flight, so never overwrite a color texture SDL may be reading.
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                     width:s->width height:s->height mipmapped:NO];
    d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModePrivate;
    id<MTLTexture> color = [device newTextureWithDescriptor:d];
    if (!color) return SDL_SetError("Scene3D Metal color allocation failed");
    if (p->depthTexture.width != d.width || p->depthTexture.height != d.height) {
        d.pixelFormat = MTLPixelFormatDepth32Float;
        d.usage = MTLTextureUsageRenderTarget;
        p->depthTexture = [device newTextureWithDescriptor:d];
        if (!p->depthTexture) return SDL_SetError("Scene3D Metal depth allocation failed");
    }
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = color;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0,0,0,0);
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.depthAttachment.texture = p->depthTexture;
    pass.depthAttachment.clearDepth = 1;
    pass.depthAttachment.loadAction = MTLLoadActionClear;
    pass.depthAttachment.storeAction = MTLStoreActionDontCare;
    id<MTLCommandBuffer> commands = [p->queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [commands renderCommandEncoderWithDescriptor:pass];
    if (!encoder) return SDL_SetError("Scene3D Metal pass unavailable");
    const float rad = 0.01745329251994329577f;
    const float *c = s->camera;
    const float camera[16] = {
        c[0], c[1], c[2], s->distance > 0 ? 1/s->distance : 0,
        cosf(c[3]*rad), sinf(c[3]*rad), cosf(c[4]*rad), sinf(c[4]*rad),
        2*c[5]/s->width, 2*c[5]/s->height, (float)s->mesh_stride, (float)s->prelit,
        s->u0, s->v0, s->u1, s->v1
    };
    [encoder setDepthStencilState:p->depth];
    [encoder setVertexBytes:camera length:sizeof(camera) atIndex:2];
    int triangles = 0;
    if (s->mesh_count) {
        [encoder setRenderPipelineState:p->meshes];
        [encoder setFrontFacingWinding:MTLWindingCounterClockwise];
        [encoder setCullMode:s->cull ? MTLCullModeBack : MTLCullModeNone];
        [encoder setVertexBuffer:geometry->vertices offset:0 atIndex:0];
        [encoder setFragmentBytes:camera length:sizeof(camera) atIndex:0];
        int stride = s->mesh_stride;
        for (int i = 0; i < s->mesh_count;) {
            const float *m = s->meshes + i*stride;
            int end = i + 1;
            while (end < s->mesh_count && s->meshes[end*stride] == m[0] &&
                   s->meshes[end*stride+1] == m[1]) ++end;
            [encoder setVertexBuffer:instances offset:i*stride*sizeof(float) atIndex:1];
            NSUInteger first = (NSUInteger)m[0], count = (NSUInteger)m[1];
            if (geometry->indices) {
                [encoder drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:count
                           indexType:MTLIndexTypeUInt32 indexBuffer:geometry->indices
                           indexBufferOffset:first*sizeof(uint32_t) instanceCount:end-i];
            } else {
                [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:first
                            vertexCount:count instanceCount:end-i];
            }
            triangles += (int)(count/3)*(end-i);
            if (s->stats) ++s->stats[3];
            i = end;
        }
    }
    if (s->billboard_count) {
        [encoder setRenderPipelineState:p->sprites];
        [encoder setCullMode:MTLCullModeNone];
        [encoder setVertexBuffer:instances offset:meshBytes atIndex:1];
        [encoder setFragmentTexture:atlas atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4
                  instanceCount:s->billboard_count];
        if (s->stats) ++s->stats[3];
    }
    [encoder endEncoding];
    [commands commit];
    // SDL doesn't expose its command buffer for cross-queue event waits.
    [commands waitUntilCompleted];
    if (commands.status != MTLCommandBufferStatusCompleted)
        return SDL_SetError("Scene3D Metal submission failed: %s", commands.error.localizedDescription.UTF8String);
    if (s->profile && s->timing) {
        if (@available(iOS 10.3, *)) {
            if (commands.GPUEndTime > commands.GPUStartTime)
                s->timing[0] = (float)((commands.GPUEndTime - commands.GPUStartTime)*1000);
        }
        s->timing[1] = -1;
        s->timing[2] = (float)triangles;
        s->timing[3] = (float)s->billboard_count;
    }
    return publish(s, p, color);
}

bool stasis_scene3d_render(const StasisScene3D *s) {
    @autoreleasepool {
        CAMetalLayer *layer = (__bridge CAMetalLayer *)SDL_GetRenderMetalLayer(s->renderer);
        id<MTLDevice> device = layer.device;
        if (!device || !s->target || s->target->format != SDL_PIXELFORMAT_RGBA32 || s->direct)
            return SDL_SetError("Scene3D requires an SDL Metal renderer and an RGBA32 target");
        if (s->stats) SDL_memset(s->stats, 0, 4*sizeof(float));
        StasisMetalGeometry *geometry = nil;
        if (!prepare_geometry(s, device, &geometry)) return false;
        if (s->geometry_only) return true;
        StasisMetalPipeline *p = pipeline(s->renderer, device);
        return p && draw(s, p, geometry);
    }
}
#endif
