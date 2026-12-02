import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import { fakeWebGL2 } from "./fake_webgl2.mjs";
import { COLLECTION_VIEW_ABI_VERSION, installCollectionViewAbi } from "./collection_view_abi.mjs";

const source = fs.readFileSync(new URL("../game.js", import.meta.url), "utf8");

export async function loadRuntime(game, options = {}) {
  const imageSources = [];
  const measurements = [];
  const animationFrames = [];
  const frameCallbacks = [];
  const addedFonts = [];
  const fontSources = [];
  const contextState = { saves: 0, restores: 0 };
  let env;
  const memory = new WebAssembly.Memory({ initial: options.memoryPages ?? 1 });
  const context2d = {
    fontKerning: "auto",
    textBaseline: "alphabetic",
    fillRect() {}, fillText() {}, save() { contextState.saves += 1; },
    restore() { contextState.restores += 1; }, beginPath() {}, moveTo() {},
    lineTo() {}, stroke() {}, drawImage() {}, translate() {}, rotate() {},
    measureText(value) {
      measurements.push({ font: this.font, value });
      return options.measureText?.({
        font: this.font, fontKerning: this.fontKerning, textBaseline: this.textBaseline, value
      }) || { width: value.length * 7 };
    }
  };
  const canvas = {
    width: 640,
    height: 360,
    style: {},
    parentElement: { style: {} },
    getContext: kind => kind === "webgl2" ? fakeWebGL2() : context2d,
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 640, height: 360 }),
    addEventListener() {},
    setPointerCapture() {},
    focus() {},
    requestFullscreen: async () => {},
  };
  const errorBox = { textContent: "" };
  const document = {
    body: { dataset: {} },
    hidden: false,
    fullscreenElement: null,
    fonts: {
      ready: options.fontsReady || Promise.resolve(),
      add(font) { addedFonts.push(font); },
      delete(font) {
        const index = addedFonts.indexOf(font);
        if (index >= 0) addedFonts.splice(index, 1);
        return index >= 0;
      },
    },
    hasFocus: () => true,
    getElementById(id) {
      if (id === "stasis-canvas") return canvas;
      if (id === "stasis-hud") return { textContent: "" };
      if (id === "stasis-audio") return { addEventListener() {}, disabled: false, textContent: "" };
      if (id === "stasis-error") return errorBox;
      if (options.elements && id in options.elements) return options.elements[id];
      return null;
    },
    addEventListener() {},
    createElement: name => name === "canvas" ? {
      width: 0, height: 0, getContext: kind => kind === "2d" ? context2d : null
    } : {},
  };
  // Writes game.strings[id] into linear memory (as the compiler lays out a
  // literal: {length, char_length} then the bytes) and returns the four
  // argument words (data, len, lengthAddr, charLengthAddr).
  const words = id => {
    const text = game.strings?.[id] ?? "";
    const bytes = new TextEncoder().encode(text);
    const header = 1024 + id * 256;
    const view = new DataView(memory.buffer);
    view.setInt32(header, bytes.length, true);
    view.setInt32(header + 4, [...text].length, true);
    new Uint8Array(memory.buffer, header + 8, bytes.length).set(bytes);
    return [header + 8, bytes.length, header, header + 4];
  };
  const instance = {
    exports: {
      memory,
      ...options.exports,
      __stasis_global_get_i32: hash => options.globalGetI32?.(hash) ?? 0,
      main: () => { options.main?.(env, memory, words); return 0; },
      tick: () => { options.tick?.(env, memory, words); return 0; },
      render: () => { options.render?.(env, memory, words); return 0; },
    }
  };
  installCollectionViewAbi(game, instance.exports, {
    packageVersion: options.collectionViewAbiVersion ?? game.collectionViewAbiVersion ?? COLLECTION_VIEW_ABI_VERSION,
    wasmVersion: options.wasmCollectionViewAbiVersion ?? COLLECTION_VIEW_ABI_VERSION,
    includeWasmExport: options.includeWasmCollectionViewAbi !== false,
    omitPackageVersion: options.omitCollectionViewAbiVersion === true,
  });
  const screen = { width: 640, height: 360 };
  const contextObject = {
    document,
    screen,
    devicePixelRatio: 1,
    performance: { now: () => 0 },
    WebAssembly: {
      Global: WebAssembly.Global,
      Memory: WebAssembly.Memory,
      instantiate: async (_bytes, imports) => {
        env = imports.env;
        return { instance };
      },
    },
    fetch: options.fetch || (async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(0) })),
    requestAnimationFrame: callback => {
      animationFrames.push(true);
      frameCallbacks.push(callback);
      options.onFrame?.();
      return 1;
    },
    cancelAnimationFrame() {},
    addEventListener() {},
    console,
    Image: class {
      addEventListener() {}
      decode() { return options.imageDecode ? options.imageDecode(this) : Promise.resolve(); }
      set src(value) {
        this.value = value;
        imageSources.push(value);
      }
      get src() { return this.value; }
    },
    FontFace: class {
      constructor(family, source) {
        this.family = family;
        this.source = source;
        fontSources.push(source);
      }
      load() { return options.fontLoad ? options.fontLoad(this) : Promise.resolve(this); }
    },
    AudioContext: class {
      constructor() { this.state = "running"; this.currentTime = 0; this.destination = {}; }
      close() {}
      resume() {}
    },
    TextDecoder,
    TextEncoder,
    setTimeout,
    clearTimeout,
  };
  contextObject.window = { STASIS_GAME: game, screen, STASIS_HOST_READY: options.hostReady };
  vm.runInNewContext(source, contextObject, { filename: "runtime/web/game.js" });
  const runtimePromise = contextObject.window.STASIS_RUNTIME_PROMISE;
  runtimePromise?.catch(() => {});
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(typeof env?.gfx_load_sprite, "function", errorBox.textContent);
  return {
    env, memory, words, imageSources, measurements, animationFrames, addedFonts, fontSources,
    document, errorBox, runtimePromise, contextState,
    runFrame(timestamp = 0) {
      const callback = frameCallbacks.shift();
      if (callback) callback(timestamp);
    },
  };
}

test("web asset paths normalize fallback values and preserve explicit overrides", async () => {
  const game = {
    memory: {},
    strings: {
      "1": "../assets/missing-map.png",
      "2": "../../assets/empty-map.png",
      "3": "../assets/override.png",
      "4": "../assets/explicit-empty.png",
    },
  };
  const { env, words, imageSources } = await loadRuntime(game);

  env.gfx_load_sprite(...words(1));
  game.assets = {};
  game.asset_urls = { "assets/empty-map.png": "assets/hashed/empty-map.png?hash=empty" };
  env.gfx_load_sprite(...words(2));
  game.assets = {
    "assets/override.png": "assets/packed/override-123.png",
    "assets/explicit-empty.png": "",
  };
  game.asset_urls["assets/override.png"] = "assets/hashed/override.png?hash=asset-url";
  env.gfx_load_sprite(...words(3));
  env.gfx_load_sprite(...words(4));

  assert.deepEqual(imageSources, [
    "assets/missing-map.png",
    "assets/hashed/empty-map.png?hash=empty",
    "assets/packed/override-123.png",
    "",
  ]);
});

test("release metadata projection does not affect loading paths or fallback", async () => {
  const base = {
    memory: {}, strings: { "1": "/assets/sprite.svg" },
    assets: { "assets/sprite.svg": "assets/prepared/sprite.svg" },
  };
  const retained = {
    encoding: "svg", prepared_width: 64, prepared_height: 32,
    logical_width: 16, logical_height: 8,
  };
  const auditOnly = {
    path: "assets/sprite.svg", prepared_bytes: 455, source_bytes: 4096,
    source_sha256: "source-master", prepared_sha256: "prepared-master",
  };
  const projected = await loadRuntime({ ...base, asset_metadata: { "assets/sprite.svg": retained } });
  const diagnostic = await loadRuntime({
    ...base, asset_metadata: { "assets/sprite.svg": { ...retained, ...auditOnly } }
  });

  projected.env.gfx_load_sprite(...projected.words(1));
  diagnostic.env.gfx_load_sprite(...diagnostic.words(1));
  assert.deepEqual(projected.imageSources, diagnostic.imageSources);
  assert.deepEqual(projected.imageSources, ["assets/prepared/sprite.svg"]);
});

test("web rooted sprite and font paths use package-relative asset keys", async () => {
  const game = {
    memory: {},
    strings: {
      "1": "/assets/rooted-fallback.png",
      "2": "/assets/rooted.png",
      "3": "/assets/rooted.ttf",
      "4": "/textures/absolute.png",
    },
    assets: {
      "assets/rooted.png": "assets/packed/rooted-123.png",
      "assets/rooted.ttf": "assets/packed/rooted-456.ttf",
    },
  };
  const { env, words, imageSources, fontSources } = await loadRuntime(game);

  env.gfx_load_sprite(...words(1));
  env.gfx_load_sprite(...words(2));
  env.load_font(...words(3), 20);
  env.gfx_load_sprite(...words(4));

  assert.deepEqual(imageSources, [
    "assets/rooted-fallback.png",
    "assets/packed/rooted-123.png",
    "/textures/absolute.png",
  ]);
  assert.deepEqual(fontSources, ["url(assets/packed/rooted-456.ttf)"]);
});

test("web measure_text uses the registered Canvas font and string handle", async () => {
  const game = {
    memory: {},
    strings: { "1": "marble" },
  };
  const { env, words, measurements } = await loadRuntime(game);

  const font = env.load_font(...words(7), 20);
  assert.equal(typeof env.measure_text, "function");
  assert.equal(env.measure_text(font, ...words(1)), 42);
  assert.deepEqual(measurements, [{ font: "20px stasis-font-1", value: "marble" }]);
});

test("web cached text matches native pixel-height metrics before the first frame", async () => {
  const game = {
    memory: {
      "run.font": { offset: 0, length: 1, stride: 4, type_id: 1 },
      "run.handle": { offset: 4, length: 1, stride: 4, type_id: 1 },
      "run.width": { offset: 8, length: 1, stride: 4, type_id: 2 },
      "run.height": { offset: 12, length: 1, stride: 4, type_id: 2 },
    },
    views: {
      "101": {
        font: "run.font", handle: "run.handle", width: "run.width", height: "run.height",
      },
    },
    strings: { "1": "assets/font.ttf", "2": "GAMBIT GUARD" },
  };
  let loadedFont = 0;
  const result = await loadRuntime(game, {
    main: (env, _memory, words) => {
      loadedFont = env.load_font(...words(1), 24);
      assert.equal(env.stasis_jit_text_run_load_from(101, 0, 1, loadedFont, ...words(2)), 1);
    },
    measureText: metrics => {
      assert.equal(metrics.textBaseline, "alphabetic");
      assert.equal(metrics.fontKerning, "none");
      if (metrics.font === "1000px stasis-font-1") {
        return { width: 500, fontBoundingBoxAscent: 1011, fontBoundingBoxDescent: 353 };
      }
      assert.ok(Math.abs(Number.parseFloat(metrics.font) - 17.5953079) < 0.0001);
      return { width: 139.25, actualBoundingBoxDescent: 0.25 };
    },
  });
  await result.runtimePromise;

  const view = new DataView(result.memory.buffer);
  assert.equal(view.getInt32(0, true), loadedFont);
  assert.ok(view.getInt32(4, true) > 0);
  assert.equal(view.getFloat32(8, true), 139.25);
  assert.ok(Math.abs(view.getFloat32(12, true) - 18.038856) < 0.0001);
  assert.deepEqual(result.measurements.map(({ font, value }) => ({ font, value })), [
    { font: "1000px stasis-font-1", value: "Mg" },
    { font: "17.595307917888565px stasis-font-1", value: "GAMBIT GUARD" },
  ]);
});

test("web startup fails visibly when a declared font cannot load", async () => {
  const result = await loadRuntime({
    memory: {},
    strings: { "7": "assets/missing.ttf" },
  }, {
    main: (env, _memory, words) => env.load_font(...words(7), 20),
    fontLoad: () => Promise.reject(new Error("font fetch failed")),
  });
  await assert.rejects(result.runtimePromise, /font fetch failed/);

  const { document, errorBox, animationFrames } = result;
  assert.equal(document.body.dataset.ready, "false");
  assert.match(errorBox.textContent, /font fetch failed/);
  assert.deepEqual(animationFrames, []);
});

test("web startup waits for every FontFace load before the fonts-ready signal", async () => {
  const releases = [];
  let fontsReadyResolved = false;
  let frameCount = 0;
  const runtime = loadRuntime({
    memory: {},
    strings: { "7": "assets/first.ttf", "8": "assets/second.ttf" },
  }, {
    main: (env, _memory, words) => {
      env.load_font(...words(7), 20);
      env.load_font(...words(8), 24);
    },
    fontLoad: font => new Promise(resolve => releases.push(() => resolve(font))),
    fontsReady: Promise.resolve().then(() => { fontsReadyResolved = true; }),
    onFrame: () => { frameCount += 1; },
  });

  await new Promise(resolve => setImmediate(resolve));
  assert.equal(releases.length, 2);
  assert.equal(fontsReadyResolved, true);
  assert.equal(frameCount, 0);

  releases.forEach(release => release());
  const afterFontsResolve = await runtime;
  assert.equal(frameCount, 1);
  assert.equal(afterFontsResolve.addedFonts.length, 2);
});

test("web startup reaches main only when package and Wasm collection-view ABI agree", async () => {
  let mainCalls = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: () => { mainCalls += 1; },
  });
  await result.runtimePromise;
  assert.equal(mainCalls, 1);
  assert.equal(result.document.body.dataset.ready, "true");
});

test("web startup rejects a missing package collection-view ABI before main", async () => {
  let mainCalls = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: () => { mainCalls += 1; },
    omitCollectionViewAbiVersion: true,
  });
  await assert.rejects(result.runtimePromise, /collection view ABI mismatch: package=1 wasm=3 runtime=3/);
  assert.equal(mainCalls, 0);
});

test("web startup rejects a mismatched package collection-view ABI before main", async () => {
  let mainCalls = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: () => { mainCalls += 1; },
    collectionViewAbiVersion: 1,
  });
  await assert.rejects(result.runtimePromise, /collection view ABI mismatch: package=1 wasm=3 runtime=3/);
  assert.equal(mainCalls, 0);
});

test("web startup rejects a missing Wasm collection-view ABI export before main", async () => {
  let mainCalls = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: () => { mainCalls += 1; },
    includeWasmCollectionViewAbi: false,
  });
  await assert.rejects(result.runtimePromise, /collection view ABI mismatch: package=3 wasm=0 runtime=3/);
  assert.equal(mainCalls, 0);
});

test("web startup rejects a mismatched Wasm collection-view ABI before main", async () => {
  let mainCalls = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: () => { mainCalls += 1; },
    wasmCollectionViewAbiVersion: 1,
  });
  await assert.rejects(result.runtimePromise, /collection view ABI mismatch: package=3 wasm=1 runtime=3/);
  assert.equal(mainCalls, 0);
});


test("declared host exports initialize state after main before first frame", async () => {
  let observed = 0;
  const order = [];
  const runtime = await loadRuntime({ memory: {}, host_exports: { abi_version: 1, functions: [{
    symbol: "stasis_host_v1_set_access",
    signature: { name: "set_access", parameters: ["i32", "i32", "bool"], return_type: "void" }
  }] } }, {
    main() { observed = 10; order.push("main"); },
    exports: { stasis_host_v1_set_access(a, b, enabled) { if (enabled) observed = a + b; } },
    hostReady(host) {
      order.push("host");
      assert.throws(() => host.invoke("set_access", 20, 22, 1), /bool/);
      assert.throws(() => host.invoke("main"), /not declared/);
      host.invoke("set_access", 20, 22, true);
    },
    onFrame() { order.push("frame"); }
  });
  assert.equal(runtime.document.body.dataset.ready, "true", runtime.errorBox.textContent);
  assert.equal(observed, 42);
  assert.deepEqual(order, ["main", "host", "frame"]);
});


test("unsupported host export ABI stops startup before main", async () => {
  let mainCalls = 0;
  const runtime = await loadRuntime({ memory: {}, host_exports: { abi_version: 2, functions: [] } }, {
    main() { mainCalls += 1; }
  });
  assert.equal(mainCalls, 0);
  assert.equal(runtime.document.body.dataset.ready, "false");
  assert.match(runtime.errorBox.textContent, /host export ABI/);
});

const progressElements = () => {
  const values = [];
  const statuses = [];
  const status = { set textContent(value) { statuses.push(value); } };
  return {
    values, statuses,
    elements: {
      "stasis-loading": { dataset: {}, textContent: "" },
      "stasis-loading-status": status,
      "stasis-loading-progress": {
        setAttribute(name, value) { if (name === "aria-valuenow") values.push(Number(value)); },
        style: { setProperty() {} },
      },
    },
  };
};
const settle = () => new Promise(resolve => setImmediate(resolve));

test("web loading progress advances as each startup asset settles and fills only when the shell hides", async () => {
  const releases = [];
  const progress = progressElements();
  const shell = progress.elements["stasis-loading"];
  const runtime = await loadRuntime({
    memory: {},
    strings: { "7": "assets/first.ttf", "8": "assets/second.ttf" },
  }, {
    elements: progress.elements,
    main: (env, _memory, words) => {
      env.load_font(...words(7), 20);
      env.load_font(...words(8), 24);
    },
    fontLoad: font => new Promise(resolve => releases.push(() => resolve(font))),
  });

  assert.deepEqual(progress.values, [30]);
  assert.equal(progress.statuses.at(-1), "Loading assets…");
  releases[0]();
  await settle();
  assert.deepEqual(progress.values, [30, 53]);
  releases[1]();
  await runtime.runtimePromise;
  assert.deepEqual(progress.values, [30, 53, 77]);
  assert.equal(shell.dataset.hidden, "false");
  assert.equal(shell.dataset.holding, "true");

  runtime.runFrame(0);
  runtime.runFrame(199);
  assert.equal(shell.dataset.hidden, "false");
  runtime.runFrame(200);
  assert.equal(shell.dataset.hidden, "true");
  assert.deepEqual(progress.values, [30, 53, 77, 100]);
});

test("web loading progress measures one-at-a-time requests against the packaged asset count", async () => {
  const progress = progressElements();
  const decodes = [];
  let ticks = 0;
  const runtime = await loadRuntime({
    memory: {},
    strings: { "7": "assets/a.png", "8": "assets/b.png" },
    asset_urls: {
      "assets/a.png": "assets/a.png", "assets/b.png": "assets/b.png",
      "assets/c.png": "assets/c.png", "assets/d.png": "assets/d.png",
    },
  }, {
    elements: progress.elements,
    imageDecode: () => new Promise((_resolve, reject) => decodes.push(reject)),
    tick: (env, _memory, words) => {
      ticks += 1;
      if (ticks === 1) env.stasis_jit_asset_request_sprite(...words(7), 32, 32);
      if (ticks === 3) env.stasis_jit_asset_request_sprite(...words(8), 32, 32);
    },
  });
  await runtime.runtimePromise;

  runtime.runFrame(0);
  await settle();
  decodes.shift()(new Error("decode failed"));
  await settle();
  assert.deepEqual(progress.values, [30, 48], "one of four packaged assets, not one of one");
  runtime.runFrame(50);
  runtime.runFrame(100);
  await settle();
  decodes.shift()(new Error("decode failed"));
  await settle();
  assert.deepEqual(progress.values, [30, 48, 65]);
});

test("web loading progress follows streamed Wasm bytes without moving backward", async () => {
  const progress = progressElements();
  const chunks = [new Uint8Array(25), new Uint8Array(25), new Uint8Array(50)];
  const runtime = await loadRuntime({ memory: {}, strings: {} }, {
    elements: progress.elements,
    fetch: async () => ({
      ok: true,
      headers: { get: name => name === "content-length" ? "100" : null },
      body: { getReader: () => ({ read: async () => chunks.length ? { done: false, value: chunks.shift() } : { done: true } }) },
      arrayBuffer: async () => { throw new Error("streamed response must not be re-read"); },
    }),
  });
  await runtime.runtimePromise;

  assert.deepEqual(progress.values, [8, 15, 30]);
});

test("web loading shell stays up while assets requested from early ticks are outstanding", async () => {
  const progress = progressElements();
  const shell = progress.elements["stasis-loading"];
  const decodes = [];
  let ticks = 0;
  let task = 0;
  let lateTask = 0;
  const runtime = await loadRuntime({
    memory: {},
    strings: { "7": "assets/hero.png", "8": "assets/late.png" },
  }, {
    elements: progress.elements,
    imageDecode: () => new Promise((_resolve, reject) => decodes.push(reject)),
    tick: (env, _memory, words) => {
      ticks += 1;
      if (ticks === 2) task = env.stasis_jit_asset_request_sprite(...words(7), 32, 32);
      if (ticks === 7) lateTask = env.stasis_jit_asset_request_sprite(...words(8), 32, 32);
    },
  });
  await runtime.runtimePromise;

  runtime.runFrame(0);
  runtime.runFrame(100);
  await settle();
  assert.equal(runtime.env.stasis_jit_asset_task_poll(task), 2);
  runtime.runFrame(5000);
  assert.equal(shell.dataset.hidden, "false", "an outstanding request keeps the shell regardless of elapsed time");
  assert.deepEqual(progress.values, [30]);

  decodes.shift()(new Error("decode failed"));
  await settle();
  assert.equal(runtime.env.stasis_jit_asset_task_poll(task), 4);
  assert.deepEqual(progress.values, [30, 65], "a failed request is settled, so the game can show its own error");
  runtime.runFrame(5100);
  runtime.runFrame(5299);
  assert.equal(shell.dataset.hidden, "false");
  runtime.runFrame(5300);
  assert.equal(shell.dataset.hidden, "true");
  assert.deepEqual(progress.values, [30, 65, 100]);

  runtime.runFrame(5400);
  assert.equal(runtime.env.stasis_jit_asset_task_poll(lateTask), 2);
  runtime.runFrame(5500);
  assert.equal(shell.dataset.hidden, "true", "gameplay-time requests never bring the shell back");
});
