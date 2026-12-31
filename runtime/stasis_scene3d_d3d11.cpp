#include "stasis_scene3d.h"

#ifdef _WIN32
#include <d3d11_1.h>
#include <d3dcompiler.h>
#include <wrl/client.h>
#include <cmath>
#include <cstring>
#include <memory>
#include <new>

namespace {
using Microsoft::WRL::ComPtr;
constexpr float radians = 0.01745329251994329577f;
constexpr char pipelineKey[] = "stasis.scene3d.d3d11.pipeline";
constexpr char targetKey[] = "stasis.scene3d.d3d11.target";
constexpr char geometryKey[] = "stasis.scene3d.d3d11.geometry";
constexpr char atlasKey[] = "stasis.scene3d.d3d11.atlas";

constexpr char shaders[] = R"hlsl(
cbuffer Camera : register(b0) {
    float3 center;
    float inverseDistance;
    float2 yaw;
    float2 elevation;
    float2 scale;
    float2 atlasSize;
    float4 region;
    uint prelit;
};
float4 project(float3 world, float bias) {
    float3 p = world - center;
    float a = dot(p.xz,yaw.yx);
    float2 xy = float2(p.x*yaw.x-p.z*yaw.y, p.y*elevation.x-a*elevation.y);
    float toward = a*elevation.x+p.y*elevation.y+bias;
    if (inverseDistance > 0) {
        float w = 1-toward*inverseDistance;
        return float4(xy*scale, w-0.01, w);
    }
    return float4(xy*scale, 0.5-toward/8192.0, 1);
}
struct Face {
    float4 pos : SV_Position;
    float3 world : TEXCOORD0;
    float3 color : COLOR;
    nointerpolation uint tile : TEXCOORD1;
};
Face meshVS(float3 pos:POSITION, float3 rgb:COLOR, float3 origin:ORIGIN,
            float angle:ANGLE, float size:SIZE) {
    // A reserved whole-turn yaw opts in without changing the instance
    // stride. The red channel contains 8 tint bits followed by 6 tile bits.
    bool tiled = angle == 36000.0;
    float s,c;
    sincos(radians(tiled ? 0.0 : angle), s, c);
    Face o;
    o.world = origin + size*float3(pos.x*c-pos.z*s,pos.y,pos.x*s+pos.z*c);
    o.pos = project(o.world,0);
    o.color = rgb;
    o.tile = 0;
    if (tiled) {
        o.tile = 1 + (uint)(frac(rgb.r * 256.0) * 64.0);
        o.color.r = floor(rgb.r * 256.0) / 255.0;
    }
    return o;
}
Face rotatedMeshVS(float3 pos:POSITION, float3 rgb:COLOR, float3 origin:ORIGIN,
                   float angle:ANGLE, float size:SIZE, float2 pitchRoll:TILT) {
    if (angle == 36000.0 && pitchRoll.x <= -1 && pitchRoll.x >= -64 &&
        pitchRoll.y >= 0 && pitchRoll.y <= 16777215) {
        uint tint = (uint)pitchRoll.y;
        Face o;
        o.world = origin + pos * size;
        o.pos = project(o.world,0);
        o.color = rgb * float3(tint >> 16, (tint >> 8) & 255, tint & 255) / 255.0;
        o.tile = (uint)(-pitchRoll.x);
        return o;
    }
    float2 s,c;
    sincos(radians(pitchRoll), s, c);
    pos.yz = float2(pos.y*c.x-pos.z*s.x, pos.y*s.x+pos.z*c.x);
    pos.xy = float2(pos.x*c.y-pos.y*s.y, pos.x*s.y+pos.y*c.y);
    return meshVS(pos, rgb, origin, angle, size);
}
Texture2D<float4> tiles : register(t1);
float3 voxelColor(Face i) {
    // Use the dominant plane of each axis-aligned face. World-space
    // projection repeats across greedy quads and aligns adjacent chunks.
    float3 axis = abs(cross(ddx(i.world), ddy(i.world)));
    bool cap = axis.y > max(axis.x, axis.z);
    float2 uv = cap ? i.world.xz + 0.5 :
        float2((axis.x > axis.z ? i.world.z : i.world.x) + 0.5, i.world.y);
    uint tile = i.tile - 1 + (cap ? 64 : 0);
    uint2 pixel = uint2(tile % 8, tile / 8) * 16 + uint2(frac(uv) * 16);
    float4 sampleColor = tiles.Load(int3(pixel, 0));
    // Fade subpixel patterns to the prelit base to avoid distant shimmer.
    float2 footprint = max(abs(ddx(uv)), abs(ddy(uv)));
    float detail = saturate(2.0 - 16.0 * max(footprint.x, footprint.y));
    float3 color = i.color * sampleColor.rgb * (255.0 / 128.0) + sampleColor.a;
    return lerp(i.color, color, detail);
}
float4 meshPS(Face i, bool front:SV_IsFrontFace):SV_Target {
    float3 color = i.color;
    if (i.tile != 0) color = voxelColor(i);
    if (prelit) return float4(color,1);
    // Screen y increases downwards. The rasterizer regards clockwise as front.
    float3 n = normalize(cross(ddx(i.world),ddy(i.world)));
    if (!front) n = -n;
    return float4(color*(0.62+0.42*saturate(dot(n,float3(-0.48,0.84,0.25)))),1);
}
struct Sprite {
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};
Sprite spriteVS(float3 foot:POSITION, float2 size:SIZE, float4 crop:TEXCOORD0,
                uint id:SV_VertexID) {
    float2 corner = float2(id%2,id/2);
    float4 p = project(foot,0.015);
    p.xy += (corner-float2(0.5,0))*size*scale;
    Sprite o;
    o.pos = p;
    float2 uv = lerp(crop.xy,crop.zw,float2(corner.x,1-corner.y));
    o.uv = lerp(region.xy,region.zw,uv);
    return o;
}
Texture2D<float4> atlas : register(t0);
float4 spritePS(Sprite i):SV_Target {
    int2 pixel = clamp(int2(i.uv*atlasSize),0,int2(atlasSize)-1);
    float4 c = atlas.Load(int3(pixel,0));
    clip(c.a-0.5);
    return float4(c.rgb,1);
}
)hlsl";

bool failed(HRESULT hr, const char *operation) {
    if (SUCCEEDED(hr))
        return false;
    SDL_SetError("Scene3D D3D11 %s failed (0x%08lx)", operation, static_cast<unsigned long>(hr));
    return true;
}

template <class T> void SDLCALL destroy(void *, void *p) { delete static_cast<T *>(p); }

// Resources follow the originating SDL object's lifetime. A driver reset can
// replace the native object without replacing the SDL properties collection.
template <class T, class Source> T *cached(SDL_PropertiesID props, const char *key, Source *source) {
    auto *entry = static_cast<T *>(SDL_GetPointerProperty(props, key, nullptr));
    if (entry && entry->source == source)
        return entry;
    auto *fresh = new (std::nothrow) T{};
    if (!fresh) {
        SDL_OutOfMemory();
        return nullptr;
    }
    fresh->source = source;
    if (!fresh->init()) {
        delete fresh;
        return nullptr;
    }
    // SDL also invokes the deleter if the property could not be stored.
    if (!SDL_SetPointerPropertyWithCleanup(props, key, fresh, destroy<T>, nullptr))
        return nullptr;
    return fresh;
}

struct Stream {
    ComPtr<ID3D11Buffer> buffer;
    std::unique_ptr<Uint8[]> shadow;
    UINT capacity = 0, initialized = 0;
    UINT uploaded = 0, updates = 0;

    bool write(ID3D11Device *device, ID3D11DeviceContext *ctx, const float *data, UINT count, UINT stride) {
        uploaded = updates = 0;
        const UINT bytes = count * stride;
        const auto *src = reinterpret_cast<const Uint8 *>(data);
        if (!bytes || (bytes <= initialized && std::memcmp(shadow.get(), src, bytes) == 0))
            return true;
        if (bytes > capacity) {
            D3D11_BUFFER_DESC desc{};
            desc.ByteWidth = 256;
            while (desc.ByteWidth < bytes)
                desc.ByteWidth *= 2;
            desc.Usage = D3D11_USAGE_DEFAULT;
            desc.BindFlags = D3D11_BIND_VERTEX_BUFFER;
            std::unique_ptr<Uint8[]> nextShadow(new (std::nothrow) Uint8[desc.ByteWidth]);
            if (!nextShadow)
                return SDL_OutOfMemory();
            ComPtr<ID3D11Buffer> next;
            if (failed(device->CreateBuffer(&desc, nullptr, &next), "create instance stream"))
                return false;
            buffer = next;
            shadow.swap(nextShadow);
            capacity = desc.ByteWidth;
            initialized = 0;
        }

        // Byte offsets remain valid when switching between normal and rotated
        // records. Shrinking the draw count leaves the hidden tail intact.
        const UINT known = (initialized < bytes ? initialized : bytes) / stride * stride;
        struct Range { UINT start, end; };
        Range ranges[4];
        UINT runs = 0;
        for (UINT i = 0; i < bytes; i += stride) {
            if (i < known && std::memcmp(shadow.get() + i, src + i, stride) == 0)
                continue;
            // Keep isolated edits local but bound driver calls for scattered
            // animation. The final range absorbs any additional dirty runs.
            if (!runs || (runs < 4 && i != ranges[runs - 1].end))
                ranges[runs++].start = i;
            ranges[runs - 1].end = i < known ? i + stride : bytes;
            if (i >= known)
                break;
        }
        for (UINT j = 0; j < runs; ++j) {
            const auto &r = ranges[j];
            const D3D11_BOX box{r.start, 0, 0, r.end, 1, 1};
            ctx->UpdateSubresource(buffer.Get(), 0, &box, src + r.start, 0, 0);
            std::memcpy(shadow.get() + r.start, src + r.start, r.end - r.start);
            uploaded += r.end - r.start;
        }
        updates = runs;
        if (bytes > initialized)
            initialized = bytes;
        return true;
    }
};

struct Camera {
    float center[3], inverseDistance;
    float yaw[2], elevation[2];
    float scale[2], atlasSize[2];
    float region[4];
    UINT prelit, padding[3];
};
static_assert(sizeof(Camera) == 80, "D3D11 camera constant buffer");

struct Program {
    ComPtr<ID3D11VertexShader> vs;
    ComPtr<ID3D11PixelShader> ps;
    ComPtr<ID3D11InputLayout> layout;

    bool init(ID3D11Device *device, decltype(&D3DCompile) compile, const char *vertex, const char *pixel,
              const D3D11_INPUT_ELEMENT_DESC *elements, UINT count) {
        for (int i = 0; i < (pixel ? 2 : 1); ++i) {
            ComPtr<ID3DBlob> code, error;
            HRESULT hr =
                compile(shaders, sizeof(shaders) - 1, nullptr, nullptr, nullptr, i ? pixel : vertex,
                        i ? "ps_5_0" : "vs_5_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &error);
            if (FAILED(hr))
                return SDL_SetError("Scene3D shader compile: %s",
                                    error ? static_cast<const char *>(error->GetBufferPointer())
                                          : "D3DCompile failed");
            const void *bytes = code->GetBufferPointer();
            SIZE_T len = code->GetBufferSize();
            if (i == 0) {
                if (failed(device->CreateVertexShader(bytes, len, nullptr, &vs),
                           "create vertex shader") ||
                    failed(device->CreateInputLayout(elements, count, bytes, len, &layout),
                           "create layout"))
                    return false;
            } else if (failed(device->CreatePixelShader(bytes, len, nullptr, &ps),
                              "create pixel shader"))
                return false;
        }
        return true;
    }

    void bind(ID3D11DeviceContext *ctx) {
        ctx->IASetInputLayout(layout.Get());
        ctx->VSSetShader(vs.Get(), nullptr, 0);
        ctx->PSSetShader(ps.Get(), nullptr, 0);
    }
};

// One query interval covers the scene. The billboard pass is last, so both
// measurements share the stop timestamp. Counts travel with delayed results.
struct GpuTimers {
    struct Slot {
        ComPtr<ID3D11Query> interval, start, sprites, stop;
        UINT triangles = 0, billboards = 0;
    };
    static constexpr unsigned capacity = 8;
    Slot slots[capacity];
    unsigned head = 0, pending = 0;

    bool init(ID3D11Device *device) {
        const D3D11_QUERY_DESC interval{D3D11_QUERY_TIMESTAMP_DISJOINT, 0};
        const D3D11_QUERY_DESC stamp{D3D11_QUERY_TIMESTAMP, 0};
        for (auto &slot : slots) {
            if (FAILED(device->CreateQuery(&interval, &slot.interval)) ||
                FAILED(device->CreateQuery(&stamp, &slot.start)) ||
                FAILED(device->CreateQuery(&stamp, &slot.sprites)) ||
                FAILED(device->CreateQuery(&stamp, &slot.stop)))
                return false;
        }
        return true;
    }

    template <class T> static HRESULT read(ID3D11DeviceContext *ctx, ID3D11Query *query, T &value) {
        return ctx->GetData(query, &value, sizeof(value), D3D11_ASYNC_GETDATA_DONOTFLUSH);
    }

    // Consume all ready samples in order, returning the latest valid one.
    // Leave a pending head alone. A full ring skips measurement for this frame.
    bool poll(ID3D11DeviceContext *ctx, float *out) {
        while (pending) {
            auto &slot = slots[head];
            D3D11_QUERY_DATA_TIMESTAMP_DISJOINT interval{};
            UINT64 start = 0, sprites = 0, stop = 0;
            HRESULT hr = read(ctx, slot.interval.Get(), interval);
            if (hr == S_OK)
                hr = read(ctx, slot.start.Get(), start);
            if (hr == S_OK && slot.billboards)
                hr = read(ctx, slot.sprites.Get(), sprites);
            if (hr == S_OK)
                hr = read(ctx, slot.stop.Get(), stop);
            if (hr != S_OK)
                return hr == S_FALSE;
            head = (head + 1) % capacity;
            --pending;
            if (interval.Disjoint || !interval.Frequency || stop <= start ||
                (slot.billboards && (sprites < start || sprites > stop)))
                continue;
            const double ms = 1000.0 / double(interval.Frequency);
            out[0] = float(double(stop - start) * ms);
            out[1] = slot.billboards ? float(double(stop - sprites) * ms) : 0.0f;
            out[2] = float(slot.triangles);
            out[3] = float(slot.billboards);
        }
        return true;
    }

    Slot *reserve(UINT billboards) {
        if (pending == capacity)
            return nullptr;
        auto &slot = slots[(head + pending) % capacity];
        ++pending;
        slot.triangles = 0;
        slot.billboards = billboards;
        return &slot;
    }
};

// RGB multiplies the baked face tint (128 is neutral). Alpha adds a
// highlight. The lower bank contains the horizontal variants of each tile.
struct TilePixel {
    Uint8 r, g, b, light;
};

TilePixel tilePixel(unsigned id, int x, int y, bool cap) {
    const TilePixel neutral{128, 128, 128, 0};
    const TilePixel seam{102, 102, 102, 0};
    const TilePixel bright{128, 128, 128, 16};
    switch (id) {
    case 0: // Turf
        if (!cap && y < 11 + (x / 4) % 2)
            return {162, 65, 129, 0};
        return (x * 7 + y * 11) % 23 == 1 ? bright : neutral;
    case 1: // Planks
        if (y == 0 || y == 5 || y == 10)
            return seam;
        return y < 5 ? neutral : (y < 10 ? TilePixel{118, 118, 118, 0} : bright);
    case 2: case 3: case 4: case 5: // Smooth colored blocks
        if (cap)
            return x == 0 || y == 0 ? TilePixel{121, 121, 121, 0} : neutral;
        return y == 15 ? bright : neutral;
    case 24: // Timber
        if (cap)
            return (x == 3 || x == 12 || y == 3 || y == 12) ? seam : neutral;
        return (x % 5 == 1 && (x + y) % 7 != 0) ? seam : neutral;
    case 32: case 33: // Masonry
        if (y % 8 == 0 || x == (y < 8 ? 10 : 5))
            return {82, 80, 90, 0};
        return y < 8 ? (x < 10 ? bright : neutral) : (x < 5 ? neutral : bright);
    case 34: // Faceted gem
        if ((x == 10 && y >= 6 && y <= 12) || (y == 9 && x >= 8 && x <= 12))
            return {128, 128, 128, 92};
        if (cap || y > 13) return {128, 128, 128, 35};
        return y < 2 ? seam : neutral;
    case 35: // Glazed mosaic
        if (x % 8 == 0 || y % 8 == 0) return {92, 92, 92, 116};
        return (x / 8 == y / 8) ? bright : neutral;
    case 36: // Stripes
        if (!cap && (y * 5 / 16) % 2) return {36, 36, 36, 189};
        return neutral;
    case 37: // Framed panel
        if (cap || y < 2 || y >= 14 || x < 2 || x >= 14)
            return {56, 36, 48, 0};
        return y == 2 || y == 13 ? TilePixel{128, 105, 56, 0} : bright;
    default:
        return neutral;
    }
}

struct Pipeline {
    ID3D11Device *source;
    ComPtr<ID3D11DeviceContext1> context;
    ComPtr<ID3DDeviceContextState> sceneState;
    ComPtr<ID3D11RasterizerState> raster, cull;
    ComPtr<ID3D11Buffer> camera;
    ComPtr<ID3D11ShaderResourceView> tiles;
    Program mesh, rotatedMesh, sprite;
    Stream meshes, billboards;
    // first/count drive CPU draw ranges only. Keep them off the GPU.
    float transforms[4096 * (STASIS_ROTATED_MESH_WORDS - 2)];
    std::unique_ptr<GpuTimers> timers;
    bool triedTimers = false;

    bool prepareTiles(const StasisScene3D &s) {
        if (tiles) return true;
        int i = 0;
        while (i < s.mesh_count && s.meshes[i * s.mesh_stride + 5] != 36000.0f)
            ++i;
        if (i == s.mesh_count) return true;
        constexpr UINT width = 128, height = 256;
        std::unique_ptr<TilePixel[]> pixels(new (std::nothrow) TilePixel[width * height]);
        if (!pixels) return SDL_OutOfMemory();
        for (UINT y = 0; y < height; ++y) {
            for (UINT x = 0; x < width; ++x) {
                const UINT tile = y / 16 * 8 + x / 16;
                pixels[y * width + x] = tilePixel(tile % 64, x % 16, y % 16, tile >= 64);
            }
        }
        D3D11_TEXTURE2D_DESC desc{};
        desc.Width = width;
        desc.Height = height;
        desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
        desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        desc.Usage = D3D11_USAGE_IMMUTABLE;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
        D3D11_SUBRESOURCE_DATA data{pixels.get(), width * sizeof(TilePixel), 0};
        ComPtr<ID3D11Texture2D> texture;
        return !failed(source->CreateTexture2D(&desc, &data, &texture), "create material tiles") &&
               !failed(source->CreateShaderResourceView(texture.Get(), nullptr, &tiles), "create material view");
    }

    GpuTimers::Slot *profile(const StasisScene3D &s) {
        if (!triedTimers) {
            triedTimers = true;
            timers.reset(new (std::nothrow) GpuTimers{});
            if (timers && !timers->init(source))
                timers.reset();
        }
        if (timers && !timers->poll(context.Get(), s.timing))
            timers.reset();
        return timers ? timers->reserve(s.billboard_count) : nullptr;
    }

    bool init() {
        ComPtr<ID3D11Device1> device1;
        if (failed(source->QueryInterface(IID_PPV_ARGS(&device1)), "query device 11.1"))
            return false;
        device1->GetImmediateContext1(&context);
        D3D_FEATURE_LEVEL level = source->GetFeatureLevel();
        if (level < D3D_FEATURE_LEVEL_11_0)
            return SDL_SetError("Scene3D needs D3D feature level 11.0");
        UINT flags = (source->GetCreationFlags() & D3D11_CREATE_DEVICE_SINGLETHREADED)
                         ? D3D11_1_CREATE_DEVICE_CONTEXT_STATE_SINGLETHREADED
                         : 0;
        if (failed(device1->CreateDeviceContextState(flags, &level, 1, D3D11_SDK_VERSION,
                                                     __uuidof(ID3D11Device), nullptr, &sceneState),
                   "create isolated state"))
            return false;
        D3D11_RASTERIZER_DESC rs{};
        rs.FillMode = D3D11_FILL_SOLID;
        rs.CullMode = D3D11_CULL_NONE;
        rs.DepthClipEnable = TRUE;
        rs.ScissorEnable = TRUE;
        D3D11_BUFFER_DESC cb{};
        cb.ByteWidth = sizeof(Camera);
        cb.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
        if (failed(source->CreateRasterizerState(&rs, &raster), "create rasterizer") ||
            failed(source->CreateBuffer(&cb, nullptr, &camera), "create camera"))
            return false;
        // Keep the shader's clockwise SV_IsFrontFace convention. Outward CCW
        // faces survive, so the normal and light match the two-sided pass.
        rs.CullMode = D3D11_CULL_FRONT;
        if (failed(source->CreateRasterizerState(&rs, &cull), "create culling rasterizer"))
            return false;

        const D3D11_INPUT_ELEMENT_DESC meshInputs[] = {
            {"POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0},
            {"COLOR", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 12, D3D11_INPUT_PER_VERTEX_DATA, 0},
            {"ORIGIN", 0, DXGI_FORMAT_R32G32B32_FLOAT, 1, 0, D3D11_INPUT_PER_INSTANCE_DATA, 1},
            {"ANGLE", 0, DXGI_FORMAT_R32_FLOAT, 1, 12, D3D11_INPUT_PER_INSTANCE_DATA, 1},
            {"SIZE", 0, DXGI_FORMAT_R32_FLOAT, 1, 16, D3D11_INPUT_PER_INSTANCE_DATA, 1},
            {"TILT", 0, DXGI_FORMAT_R32G32_FLOAT, 1, 20, D3D11_INPUT_PER_INSTANCE_DATA, 1}};
        const D3D11_INPUT_ELEMENT_DESC spriteInputs[] = {
            {"POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0, D3D11_INPUT_PER_INSTANCE_DATA, 1},
            {"SIZE", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 12, D3D11_INPUT_PER_INSTANCE_DATA, 1},
            {"TEXCOORD", 0, DXGI_FORMAT_R32G32B32A32_FLOAT, 0, 20, D3D11_INPUT_PER_INSTANCE_DATA, 1}};
        HMODULE compiler = LoadLibraryExW(L"d3dcompiler_47.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!compiler)
            return SDL_SetError("Scene3D could not load the system D3D compiler");
        auto compile = reinterpret_cast<decltype(&D3DCompile)>(GetProcAddress(compiler, "D3DCompile"));
        bool ok =
            compile &&
            mesh.init(source, compile, "meshVS", "meshPS", meshInputs, SDL_arraysize(meshInputs) - 1) &&
            rotatedMesh.init(source, compile, "rotatedMeshVS", nullptr, meshInputs,
                             SDL_arraysize(meshInputs)) &&
            sprite.init(source, compile, "spriteVS", "spritePS", spriteInputs,
                        SDL_arraysize(spriteInputs));
        rotatedMesh.ps = mesh.ps;
        FreeLibrary(compiler);
        if (!compile)
            return SDL_SetError("Scene3D D3DCompile unavailable");
        return ok;
    }
};

struct Target {
    ID3D11Texture2D *source;
    ComPtr<ID3D11RenderTargetView> color;
    ComPtr<ID3D11DepthStencilView> depth;
    UINT width = 0, height = 0;
    DXGI_SAMPLE_DESC samples{};

    bool init() { return true; }

    bool ensureDepth(ID3D11Device *device, ID3D11Texture2D *destination) {
        D3D11_TEXTURE2D_DESC desc{};
        destination->GetDesc(&desc);
        if (depth && width == desc.Width && height == desc.Height &&
            samples.Count == desc.SampleDesc.Count && samples.Quality == desc.SampleDesc.Quality)
            return true;
        desc.Format = DXGI_FORMAT_D24_UNORM_S8_UINT;
        desc.BindFlags = D3D11_BIND_DEPTH_STENCIL;
        desc.MiscFlags = 0;
        ComPtr<ID3D11Texture2D> z;
        ComPtr<ID3D11DepthStencilView> next;
        if (failed(device->CreateTexture2D(&desc, nullptr, &z), "create depth texture") ||
            failed(device->CreateDepthStencilView(z.Get(), nullptr, &next), "create depth view"))
            return false;
        width = desc.Width;
        height = desc.Height;
        samples = desc.SampleDesc;
        depth.Swap(next);
        return true;
    }

    bool prepare(ID3D11Device *device) {
        if (!color && failed(device->CreateRenderTargetView(source, nullptr, &color), "create target"))
            return false;
        return depth || ensureDepth(device, source);
    }
};

// SDL only binds a new render target on the next draw. A flush that just
// cleared color may leave a stale OM binding. Resolve the destination from
// SDL's current target or swap chain instead. Only depth survives this call;
// keeping a backbuffer reference would prevent SDL from resizing the window.
struct DirectView {
    ComPtr<ID3D11RenderTargetView> view;

    bool prepare(const StasisScene3D &s, ID3D11Device *device, Target &target,
                 D3D11_VIEWPORT &viewport, D3D11_RECT &scissor) {
        ComPtr<ID3D11Texture2D> destination;
        if (SDL_Texture *texture = SDL_GetRenderTarget(s.renderer)) {
            if (texture == s.atlas || texture == s.target)
                return SDL_SetError("Scene3D direct target aliases a source");
            destination = static_cast<ID3D11Texture2D *>(SDL_GetPointerProperty(
                SDL_GetTextureProperties(texture), SDL_PROP_TEXTURE_D3D11_TEXTURE_POINTER, nullptr));
            if (!destination)
                return SDL_SetError("Scene3D missing current D3D11 target");
        } else {
            auto *swap = static_cast<IDXGISwapChain *>(SDL_GetPointerProperty(
                SDL_GetRendererProperties(s.renderer), SDL_PROP_RENDERER_D3D11_SWAPCHAIN_POINTER, nullptr));
            if (!swap)
                return SDL_SetError("Scene3D missing D3D11 swap chain");
            if (failed(swap->GetBuffer(0, IID_PPV_ARGS(&destination)), "get backbuffer"))
                return false;
        }
        if (!target.ensureDepth(device, destination.Get()) ||
            failed(device->CreateRenderTargetView(destination.Get(), nullptr, &view), "get direct view"))
            return false;

        SDL_FRect presentation{};
        SDL_Rect vp{}, clip{};
        int logicalW, logicalH;
        float sx, sy;
        if (!SDL_GetRenderLogicalPresentation(s.renderer, &logicalW, &logicalH, nullptr) ||
            !SDL_GetRenderLogicalPresentationRect(s.renderer, &presentation) ||
            !SDL_GetRenderScale(s.renderer, &sx, &sy) || !SDL_GetRenderViewport(s.renderer, &vp))
            return false;
        if (logicalW > 0 && logicalH > 0) {
            sx *= presentation.w / logicalW;
            sy *= presentation.h / logicalH;
        }
        // Match SDL's pixel viewport rounding and viewport-relative clip.
        viewport.TopLeftX = std::floor(presentation.x + vp.x * sx);
        viewport.TopLeftY = std::floor(presentation.y + vp.y * sy);
        viewport.Width = s.width * sx;
        viewport.Height = s.height * sy;
        if (viewport.Width <= 0 || viewport.Height <= 0)
            return SDL_SetError("Scene3D empty direct viewport");
        if (SDL_RenderClipEnabled(s.renderer)) {
            SDL_Rect bounds{0, 0, vp.w, vp.h};
            if (!SDL_GetRenderClipRect(s.renderer, &clip))
                return false;
            if (!SDL_GetRectIntersection(&bounds, &clip, &clip))
                clip = {};
        } else {
            clip = {0, 0, vp.w, vp.h};
        }
        scissor.left = LONG(viewport.TopLeftX + std::floor(clip.x * sx));
        scissor.top = LONG(viewport.TopLeftY + std::floor(clip.y * sy));
        scissor.right = scissor.left + LONG(std::ceil(clip.w * sx));
        scissor.bottom = scissor.top + LONG(std::ceil(clip.h * sy));
        return true;
    }
};

// Geometry follows the asset (or the legacy scene texture), independently
// of view size, depth buffer, timers and per-view instance streams.
struct Geometry {
    ID3D11Texture2D *source;
    ComPtr<ID3D11Buffer> vertices, indices;
    int count = 0, unique = 0;

    bool init() { return true; }

    bool update(ID3D11Device *device, const StasisScene3D &s) {
        if (!s.upload)
            return count == s.vertex_count ||
                   SDL_SetError("Scene3D resident vertex count mismatch");
        if (s.vertex_count && !s.vertices)
            return SDL_SetError("Scene3D missing geometry upload");
        ComPtr<ID3D11Buffer> nextVertices, nextIndices;
        if (s.vertex_count) {
            D3D11_BUFFER_DESC bd{};
            bd.ByteWidth = UINT(s.indices ? s.unique_count : s.vertex_count) * 6 * sizeof(float);
            bd.BindFlags = D3D11_BIND_VERTEX_BUFFER;
            bd.Usage = D3D11_USAGE_IMMUTABLE;
            D3D11_SUBRESOURCE_DATA init{s.vertices, 0, 0};
            if (failed(device->CreateBuffer(&bd, &init, &nextVertices), "upload geometry"))
                return false;
            if (s.indices) {
                bd.ByteWidth = UINT(s.vertex_count) * sizeof(uint32_t);
                bd.BindFlags = D3D11_BIND_INDEX_BUFFER;
                init.pSysMem = s.indices;
                if (failed(device->CreateBuffer(&bd, &init, &nextIndices), "upload indices"))
                    return false;
            }
        }
        vertices.Swap(nextVertices);
        indices.Swap(nextIndices);
        count = s.vertex_count;
        unique = s.indices ? s.unique_count : count;
        return true;
    }
};

struct Atlas {
    ID3D11Texture2D *source;
    ComPtr<ID3D11ShaderResourceView> view;
    float width, height;
    bool init() {
        ComPtr<ID3D11Device> device;
        source->GetDevice(&device);
        D3D11_TEXTURE2D_DESC desc{};
        source->GetDesc(&desc);
        width = static_cast<float>(desc.Width);
        height = static_cast<float>(desc.Height);
        return !failed(device->CreateShaderResourceView(source, nullptr, &view), "create atlas view");
    }
};

template <class T> T *textureResource(SDL_Texture *texture, const char *key) {
    SDL_PropertiesID props = SDL_GetTextureProperties(texture);
    auto *native = static_cast<ID3D11Texture2D *>(
        SDL_GetPointerProperty(props, SDL_PROP_TEXTURE_D3D11_TEXTURE_POINTER, nullptr));
    if (!native) {
        SDL_SetError("Scene3D needs a native D3D11 RGBA texture");
        return nullptr;
    }
    return cached<T>(props, key, native);
}
} // namespace

extern "C" bool stasis_scene3d_render(const StasisScene3D *input) {
    const StasisScene3D &s = *input;
    SDL_PropertiesID props = SDL_GetRendererProperties(s.renderer);
    auto *device = static_cast<ID3D11Device *>(
        SDL_GetPointerProperty(props, SDL_PROP_RENDERER_D3D11_DEVICE_POINTER, nullptr));
    if (!device)
        return SDL_SetError("Scene3D requires the SDL direct3d11 renderer on Windows");
    auto *geometry = textureResource<Geometry>(s.geometry_target ? s.geometry_target : s.target, geometryKey);
    if (!geometry || !geometry->update(device, s))
        return false;
    if (s.stats) {
        s.stats[0] = float(geometry->unique);
        s.stats[1] = float(geometry->unique * 24 + (geometry->indices ? geometry->count * 4 : 0));
        s.stats[2] = s.upload ? s.stats[1] : 0;
        s.stats[3] = 0;
    }
    if (s.geometry_only)
        return true;
    // SDL can unload its driver before renderer-property cleanup. Keep COM state on the
    // target so the last reference is released while the D3D runtime is still loaded.
    auto *p = cached<Pipeline>(SDL_GetTextureProperties(s.target), pipelineKey, device);
    if (!p || !p->prepareTiles(s))
        return false;
    auto *target = textureResource<Target>(s.target, targetKey);
    if (!target)
        return false;
    DirectView direct;
    D3D11_VIEWPORT viewport{0, 0, float(s.width), float(s.height), 0, 1};
    D3D11_RECT scissor{0, 0, s.width, s.height};
    if (s.direct) {
        if (!direct.prepare(s, device, *target, viewport, scissor))
            return false;
    } else if (!target->prepare(device)) {
        return false;
    }
    auto *color = s.direct ? direct.view.Get() : target->color.Get();
    auto *atlas = s.billboard_count ? textureResource<Atlas>(s.atlas, atlasKey) : nullptr;
    if (s.billboard_count && !atlas)
        return false;
    auto *ctx = p->context.Get();
    const int stride = s.mesh_stride;
    const UINT meshBytes = UINT((stride - 2) * sizeof(float));
    for (int i = 0; i < s.mesh_count; ++i)
        std::memcpy(p->transforms + i * (stride - 2), s.meshes + i * stride + 2, meshBytes);
    constexpr UINT billboardBytes = 9 * sizeof(float);
    if (!p->meshes.write(device, ctx, p->transforms, s.mesh_count, meshBytes) ||
        !p->billboards.write(device, ctx, s.billboards, s.billboard_count, billboardBytes))
        return false;
    static const bool traceUploads = SDL_GetHintBoolean("STASIS_SCENE3D_UPLOAD_TRACE", false);
    if (traceUploads)
        SDL_Log("scene3d_upload %u %u %u", s.mesh_count * meshBytes + s.billboard_count * billboardBytes,
                p->meshes.uploaded + p->billboards.uploaded, p->meshes.updates + p->billboards.updates);

    const float *c = s.camera;
    const float yaw = c[3] * radians, elevation = c[4] * radians;
    Camera camera{{c[0], c[1], c[2]},
                  s.distance > 0 ? 1.0f / s.distance : 0.0f,
                  {std::cos(yaw), std::sin(yaw)},
                  {std::cos(elevation), std::sin(elevation)},
                  {2 * c[5] / s.width, 2 * c[5] / s.height},
                  {atlas ? atlas->width : 0, atlas ? atlas->height : 0},
                  {s.u0, s.v0, s.u1, s.v1},
                  static_cast<UINT>(s.prelit), {}};
    auto *sample = s.profile && s.timing ? p->profile(s) : nullptr;
    UINT draws = 0;
    // No SDL calls or early exits while the scene owns the immediate context.
    ComPtr<ID3DDeviceContextState> saved;
    ctx->SwapDeviceContextState(p->sceneState.Get(), &saved);
    if (sample) {
        ctx->Begin(sample->interval.Get());
        ctx->End(sample->start.Get());
    }
    ctx->UpdateSubresource(p->camera.Get(), 0, nullptr, &camera, 0, 0);
    ctx->VSSetConstantBuffers(0, 1, p->camera.GetAddressOf());
    ctx->PSSetConstantBuffers(0, 1, p->camera.GetAddressOf());
    ctx->RSSetViewports(1, &viewport);
    ctx->RSSetScissorRects(1, &scissor);
    ctx->RSSetState(s.cull ? p->cull.Get() : p->raster.Get());
    ctx->OMSetRenderTargets(1, &color, target->depth.Get());
    if (!s.direct) {
        const float clear[4]{};
        ctx->ClearRenderTargetView(color, clear);
    }
    ctx->ClearDepthStencilView(target->depth.Get(), D3D11_CLEAR_DEPTH, 1, 0);
    if (s.mesh_count) {
        (stride == STASIS_ROTATED_MESH_WORDS ? p->rotatedMesh : p->mesh).bind(ctx);
        if (p->tiles)
            ctx->PSSetShaderResources(1, 1, p->tiles.GetAddressOf());
        ID3D11Buffer *buffers[] = {geometry->vertices.Get(), p->meshes.buffer.Get()};
        const UINT strides[] = {24, meshBytes}, offsets[] = {0, 0};
        ctx->IASetVertexBuffers(0, 2, buffers, strides, offsets);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        if (geometry->indices)
            ctx->IASetIndexBuffer(geometry->indices.Get(), DXGI_FORMAT_R32_UINT, 0);
        for (int i = 0; i < s.mesh_count;) {
            const float *mesh = s.meshes + stride * i;
            int end = i + 1;
            while (end < s.mesh_count && s.meshes[stride * end] == mesh[0] &&
                   s.meshes[stride * end + 1] == mesh[1])
                ++end;
            if (geometry->indices)
                ctx->DrawIndexedInstanced(UINT(mesh[1]), UINT(end - i), UINT(mesh[0]), 0, UINT(i));
            else
                ctx->DrawInstanced(UINT(mesh[1]), UINT(end - i), UINT(mesh[0]), UINT(i));
            ++draws;
            if (sample)
                sample->triangles += UINT(mesh[1]) / 3 * UINT(end - i);
            i = end;
        }
    }
    if (s.billboard_count) {
        if (sample)
            ctx->End(sample->sprites.Get());
        if (s.cull)
            ctx->RSSetState(p->raster.Get());
        p->sprite.bind(ctx);
        const UINT stride = 36, offset = 0;
        ctx->IASetVertexBuffers(0, 1, p->billboards.buffer.GetAddressOf(), &stride, &offset);
        ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        ctx->PSSetShaderResources(0, 1, atlas->view.GetAddressOf());
        ctx->DrawInstanced(4, UINT(s.billboard_count), 0, 0);
        ++draws;
    }
    if (sample) {
        ctx->End(sample->stop.Get());
        ctx->End(sample->interval.Get());
    }
    ctx->ClearState();
    ctx->SwapDeviceContextState(saved.Get(), nullptr);
    if (s.stats) {
        s.stats[2] += float(p->meshes.uploaded + p->billboards.uploaded);
        s.stats[3] = float(draws);
    }
    return true;
}
#endif
