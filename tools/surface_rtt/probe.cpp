// Windows SDL3/D3D11 experiment. Input files are tightly packed straight RGBA8.
#define SDL_MAIN_HANDLED
#define NOMINMAX
#include <SDL3/SDL.h>
#include <SDL3/SDL_main.h>
#include <d3d11.h>
#include <wrl/client.h>
#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <vector>
using Microsoft::WRL::ComPtr;
using Clock = std::chrono::steady_clock;
using Pixels = std::vector<unsigned char>;

static void check(bool ok, const char *operation) {
    if (!ok) {
        std::fprintf(stderr, "%s failed: %s\n", operation, SDL_GetError());
        std::exit(1);
    }
}
#define CHECK(x) check(!!(x), #x)

static Pixels read_pixels(const char *path, int w, int h) {
    FILE *file = nullptr;
    CHECK(fopen_s(&file, path, "rb") == 0);
    Pixels pixels(w * h * 4);
    CHECK(fread(pixels.data(), 1, pixels.size(), file) == pixels.size());
    CHECK(fgetc(file) == EOF);
    fclose(file);
    return pixels;
}

static SDL_Renderer *renderer;
static ComPtr<ID3D11DeviceContext> context;
static ComPtr<ID3D11Query> fence;
static SDL_Texture *tiles[2];
static SDL_Texture *block;
static SDL_Texture *target;

static void wait_for_gpu() {
    context->End(fence.Get());
    context->Flush();
    auto start = Clock::now();
    HRESULT hr;
    while ((hr = context->GetData(fence.Get(), nullptr, 0, D3D11_ASYNC_GETDATA_DONOTFLUSH)) ==
           S_FALSE) {
        CHECK(Clock::now() - start < std::chrono::seconds(5));
    }
    CHECK(hr == S_OK);
}

static SDL_Texture *texture(int w, int h, const Pixels *data) {
    auto *t = SDL_CreateTexture(renderer, SDL_PIXELFORMAT_RGBA32,
                                data ? SDL_TEXTUREACCESS_STATIC : SDL_TEXTUREACCESS_TARGET, w, h);
    CHECK(t);
    if (data)
        CHECK(SDL_UpdateTexture(t, nullptr, data->data(), w * 4));
    CHECK(SDL_SetTextureScaleMode(t, SDL_SCALEMODE_LINEAR));
    CHECK(
        SDL_SetTextureBlendMode(t, data ? SDL_BLENDMODE_BLEND : SDL_BLENDMODE_BLEND_PREMULTIPLIED));
    return t;
}

static void compose() {
    SDL_Texture *previous = SDL_GetRenderTarget(renderer);
    CHECK(SDL_SetRenderTarget(renderer, target));
    CHECK(SDL_SetRenderDrawColor(renderer, 0, 0, 0, 0));
    CHECK(SDL_RenderClear(renderer));
    for (int y = 0; y < 4; ++y) {
        for (int x = 0; x < 4; ++x) {
            SDL_FRect dst{143.f + (x - y) * 48.f, (x + y) * 24.f, 102.f, 52.f};
            CHECK(SDL_RenderTexture(renderer, tiles[(x + y + x * y) % 2], nullptr, &dst));
        }
    }
    CHECK(SDL_SetRenderTarget(renderer, previous));
}

static void draw(SDL_Texture *image, int bg = 0) {
    CHECK(SDL_SetRenderDrawColor(renderer, bg ? 247 : 31, bg ? 235 : 46, bg ? 209 : 51, 255));
    CHECK(SDL_RenderClear(renderer));
    for (int i = 0; i < 12; ++i) {
        SDL_FRect rect{(i % 3) * 388.f, (i / 3) * 196.f, 388.f, 196.f};
        CHECK(SDL_RenderTexture(renderer, image, nullptr, &rect));
    }
}

static Pixels capture(SDL_Texture *image, int bg, int scale, const char *path) {
    CHECK(SDL_SetRenderDrawColor(renderer, bg ? 247 : 31, bg ? 235 : 46, bg ? 209 : 51, 255));
    CHECK(SDL_RenderClear(renderer));
    SDL_FRect dst{0, 0, 388.f * scale, 196.f * scale};
    CHECK(SDL_RenderTexture(renderer, image, nullptr, &dst));
    SDL_Rect rect{0, 0, 388 * scale, 196 * scale};
    auto *pixels = SDL_RenderReadPixels(renderer, &rect);
    CHECK(pixels);
    CHECK(SDL_SaveBMP(pixels, path));
    Pixels result(rect.w * rect.h * 4);
    CHECK(SDL_ConvertPixels(rect.w, rect.h, pixels->format, pixels->pixels, pixels->pitch,
                            SDL_PIXELFORMAT_RGBA32, result.data(), rect.w * 4));
    SDL_DestroySurface(pixels);
    return result;
}

static void compare(int bg, int scale, const char *cpu_path, const char *gpu_path,
                    bool equivalent = false) {
    auto a = capture(block, bg, scale, cpu_path);
    auto b = capture(target, bg, scale, gpu_path);
    int peak = 0, changed = 0;
    double total = 0;
    for (size_t i = 0; i < a.size(); i += 4) {
        int diff = 0;
        for (int c = 0; c < 3; ++c) {
            int d = std::abs(int(a[i + c]) - int(b[i + c]));
            diff = std::max(diff, d);
            total += d;
        }
        if (diff > 1)
            ++changed;
        peak = std::max(peak, diff);
    }
    std::fprintf(stderr, "%s vs %s: max %d, pixels over 1: %d, mean RGB error %.5f\n", cpu_path,
                 gpu_path, peak, changed, total / (3 * (a.size() / 4)));
    // Filtering between straight and premultiplied texels differs at fractional samples.
    if (scale == 1 || equivalent)
        CHECK(peak <= 1);
}

template <typename Fn> static void measure(const char *label, int runs, Fn work) {
    std::vector<double> submit, finished;
    for (int i = -8; i < runs; ++i) {
        auto begin = Clock::now();
        work();
        CHECK(SDL_FlushRenderer(renderer));
        auto sent = Clock::now();
        wait_for_gpu();
        auto end = Clock::now();
        if (i >= 0) {
            submit.push_back(std::chrono::duration<double, std::micro>(sent - begin).count());
            finished.push_back(std::chrono::duration<double, std::micro>(end - begin).count());
        }
    }
    std::sort(submit.begin(), submit.end());
    std::sort(finished.begin(), finished.end());
    std::printf("%s,%d,%.2f,%.2f,%.2f,%.2f\n", label, runs, submit[runs / 2],
                submit[runs * 95 / 100 - 1], finished[runs / 2], finished[runs * 95 / 100 - 1]);
}

int main(int argc, char **argv) {
    SDL_SetMainReady();
    CHECK(SDL_Init(SDL_INIT_VIDEO));
    auto *window = SDL_CreateWindow("Stasis RTT", 1164, 784, SDL_WINDOW_HIDDEN);
    CHECK(window);
    renderer = SDL_CreateRenderer(window, "direct3d11");
    CHECK(renderer);
    auto *device = static_cast<ID3D11Device *>(SDL_GetPointerProperty(
        SDL_GetRendererProperties(renderer), SDL_PROP_RENDERER_D3D11_DEVICE_POINTER, nullptr));
    CHECK(device);
    ComPtr<IDXGIDevice> dxgi;
    ComPtr<IDXGIAdapter> adapter;
    DXGI_ADAPTER_DESC info{};
    CHECK(SUCCEEDED(device->QueryInterface(IID_PPV_ARGS(&dxgi))));
    CHECK(SUCCEEDED(dxgi->GetAdapter(&adapter)));
    CHECK(SUCCEEDED(adapter->GetDesc(&info)));
    std::fprintf(stderr, "D3D11 adapter: %ls\n", info.Description);
    device->GetImmediateContext(&context);
    D3D11_QUERY_DESC desc{D3D11_QUERY_EVENT, 0};
    CHECK(SUCCEEDED(device->CreateQuery(&desc, &fence)));
    auto plain = read_pixels("plain.rgba", 102, 52);
    auto flower = read_pixels("flower.rgba", 102, 52);
    auto cpu = read_pixels("block.rgba", 388, 196);
    tiles[0] = texture(102, 52, &plain);
    tiles[1] = texture(102, 52, &flower);
    block = texture(388, 196, &cpu);
    target = texture(388, 196, nullptr);
    compose();
    compare(0, 1, "cpu.bmp", "gpu.bmp");
    compare(1, 1, "cpu-light.bmp", "gpu-light.bmp");
    compare(0, 2, "cpu-zoom.bmp", "gpu-zoom.bmp");
    compare(1, 2, "cpu-light-zoom.bmp", "gpu-light-zoom.bmp");
    // Premultiply before filtering as a control for representation differences.
    auto premult = cpu;
    for (size_t i = 0; i < premult.size(); i += 4) {
        for (int c = 0; c < 3; ++c)
            premult[i + c] = (premult[i + c] * premult[i + 3] + 127) / 255;
    }
    CHECK(SDL_UpdateTexture(block, nullptr, premult.data(), 388 * 4));
    CHECK(SDL_SetTextureBlendMode(block, SDL_BLENDMODE_BLEND_PREMULTIPLIED));
    compare(0, 2, "control.bmp", "gpu-zoom.bmp", true);
    compare(1, 2, "control-light.bmp", "gpu-light-zoom.bmp", true);
    CHECK(SDL_FlushRenderer(renderer));
    wait_for_gpu();
    std::printf("case,n,submit_p50_us,submit_p95_us,fenced_p50_us,fenced_p95_us\n");
    measure("empty", 200, [] {});
    measure("cpu_block_upload", 200, [&] {
        SDL_DestroyTexture(block);
        block = texture(388, 196, &cpu);
    });
    measure("gpu_new_tiles_target", 200, [&] {
        SDL_DestroyTexture(tiles[0]);
        SDL_DestroyTexture(tiles[1]);
        SDL_DestroyTexture(target);
        tiles[0] = texture(102, 52, &plain);
        tiles[1] = texture(102, 52, &flower);
        target = texture(388, 196, nullptr);
        compose();
    });
    measure("cpu_update", 200,
            [&] { CHECK(SDL_UpdateTexture(block, nullptr, cpu.data(), 388 * 4)); });
    measure("gpu_recompose", 200, compose);
    measure("cpu_warm", 500, [] { draw(block); });
    measure("gpu_warm", 500, [] { draw(target); });
    if (argc == 2 && SDL_strcmp(argv[1], "--soak") == 0) {
        auto start = Clock::now();
        int frames = 0;
        while (Clock::now() - start < std::chrono::seconds(60)) {
            draw(target);
            CHECK(SDL_FlushRenderer(renderer));
            wait_for_gpu();
            ++frames;
            SDL_Delay(16);
        }
        std::fprintf(stderr, "Soak: %d draws of 12 placements, no rebuilds\n", frames);
        measure("cpu_late", 500, [] { draw(block); });
        measure("gpu_late", 500, [] { draw(target); });
    }
    compare(0, 1, "cpu-final.bmp", "gpu-final.bmp");
    fence.Reset();
    context.Reset();
    adapter.Reset();
    dxgi.Reset();
    SDL_DestroyRenderer(renderer);
    SDL_DestroyWindow(window);
    SDL_Quit();
}
