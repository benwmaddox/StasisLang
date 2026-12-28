import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import { fakeWebGL2 } from "./fake_webgl2.mjs";
import { installCollectionViewAbi } from "./collection_view_abi.mjs";

const source = fs.readFileSync(new URL("../game.js", import.meta.url), "utf8");

async function loadRuntime({ logical = [640, 360], css = logical, dpr = 1, includeHostF32 = true } = {}) {
  const memory = new WebAssembly.Memory({ initial: 2 });
  const hostI32 = { offset: 0, length: 768 };
  const hostF32 = { offset: 768 * 4, length: 64 };
  const game = {
    memory: { host_i32: hostI32, ...(includeHostF32 ? { host_f32: hostF32 } : {}) },
    strings: {}, assets: {}
  };
  const events = new Map();
  const raf = [];
  const transforms = [];
  let left = 10;
  let top = 20;
  const canvas = {
    width: logical[0], height: logical[1], dataset: {}, style: {},
    listeners: new Map(),
    getContext: kind => kind === "webgl2" ? fakeWebGL2() : ({
      setTransform(...value) { transforms.push(value); },
      fillRect() {}, fillText() {}, save() {}, restore() {}, beginPath() {},
      moveTo() {}, lineTo() {}, stroke() {}, drawImage() {}, translate() {}, rotate() {},
    }),
    getBoundingClientRect: () => ({
      left, top, width: css[0], height: css[1], right: left + css[0], bottom: top + css[1]
    }),
    addEventListener(type, listener) { this.listeners.set(type, listener); },
    setPointerCapture() {}, focus() {}, requestFullscreen: async () => {},
  };
  const body = { dataset: {} };
  const errorBox = { textContent: "" };
  const ticks = [];
  const instance = { exports: {
    memory,
    main: () => 0,
    tick: () => {
      if (!includeHostF32) return;
      const i32 = new Int32Array(memory.buffer, hostI32.offset, hostI32.length);
      const f32 = new Float32Array(memory.buffer, hostF32.offset, hostF32.length);
      ticks.push({
        logical: [f32[50], f32[51]], css: [i32[22], i32[23]],
        backing: [i32[24], i32[25]], generation: i32[30], density: i32[31], resized: i32[11],
        desktop: [i32[12], i32[13]],
        pointer: [f32[0], f32[1]], normalized: [f32[4], f32[5]],
        pointerCount: i32[7], pointerState: [i32[544], i32[545], i32[546], i32[547]],
        pointerDelta: [f32[2], f32[3]],
        slots: Array.from({length: 8}, (_, i) => ({
          state: Array.from(i32.slice(544 + 4*i, 548 + 4*i)),
          coords: Array.from(f32.slice(6*i, 6*i + 6)),
        })),
      });
    },
    render: () => 0,
  }};
  installCollectionViewAbi(game, instance.exports);
  const document = {
    body, hidden: false, fullscreenElement: null,
    fonts: { ready: Promise.resolve(), add() {} }, hasFocus: () => true,
    getElementById(id) {
      if (id === "stasis-canvas") return canvas;
      if (id === "stasis-error") return errorBox;
      if (id === "stasis-hud") return null;
      return null;
    },
    addEventListener(type, listener) { events.set(`document:${type}`, listener); },
  };
  let currentDpr = dpr;
  const context = {
    document, window: null, screen: { width: css[0], height: css[1] },
    get devicePixelRatio() { return currentDpr; },
    performance: { now: () => 0 },
    WebAssembly: { Global: WebAssembly.Global, instantiate: async () => ({ instance }) },
    fetch: async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(0) }),
    requestAnimationFrame: callback => { raf.push(callback); return raf.length; },
    cancelAnimationFrame() {}, addEventListener(type, listener) { events.set(`window:${type}`, listener); },
    console, Image: class {}, FontFace: class { load() { return Promise.resolve(this); } },
    AudioContext: class { constructor() { this.state = "running"; this.currentTime = 0; this.destination = {}; } close() {} resume() {} },
    TextDecoder, TextEncoder, setTimeout, clearTimeout, STASIS_GAME: game,
  };
  context.window = { STASIS_GAME: game, screen: context.screen, visualViewport: undefined };
  vm.runInNewContext(source, context, { filename: "runtime/web/game.js" });
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(body.dataset.ready, "true", errorBox.textContent);
  assert.equal(raf.length, 1);
  const frame = () => raf.shift()(0);
  frame();
  return {
    body, canvas, ticks, transforms, frame, events, document,
    setDpr(value) { currentDpr = value; events.get("window:resize")?.(); },
    setCss(width, height, origin = [left, top]) {
      css[0] = width;
      css[1] = height;
      [left, top] = origin;
      events.get("window:resize")?.();
    },
  };
}

test("web backing dimensions follow CSS extent times DPR tiers", async () => {
  for (const dpr of [1, 1.25, 1.5, 2, 3]) {
    const runtime = await loadRuntime({ logical: [640, 360], css: [640, 360], dpr });
    const frame = runtime.ticks.at(-1);
    assert.deepEqual(frame.logical, [640, 360]);
    assert.deepEqual(frame.css, [640, 360]);
    assert.deepEqual(frame.backing, [Math.round(640 * dpr), Math.round(360 * dpr)]);
    assert.equal(runtime.body.dataset.backingFallback, "none");
  }
});

test("logical metadata remains authoritative through resize and DPR changes", async () => {
  const runtime = await loadRuntime({ logical: [320, 200], css: [800, 500], dpr: 1 });
  const first = runtime.ticks.at(-1);
  runtime.setDpr(2);
  runtime.frame();
  const second = runtime.ticks.at(-1);
  assert.deepEqual(second.logical, [320, 200]);
  assert.deepEqual(second.backing, [1600, 1000]);
  assert.equal(second.generation, first.generation + 1);
  assert.equal(second.density, first.density + 1);
  assert.equal(runtime.body.dataset.logicalWidth, "320");
  assert.equal(runtime.canvas.dataset.logicalWidth, "320");
});

test("raster-scale changes advance density generation within one tier", async () => {
  const runtime = await loadRuntime({ logical: [640, 360], css: [640, 360], dpr: 1.1 });
  const first = runtime.ticks.at(-1);
  const firstRasterScale = runtime.body.dataset.rasterScale;
  assert.equal(runtime.body.dataset.densityTier, "1.25");

  runtime.setDpr(1.2);
  runtime.frame();
  const second = runtime.ticks.at(-1);
  assert.equal(runtime.body.dataset.densityTier, "1.25");
  assert.notEqual(runtime.body.dataset.rasterScale, firstRasterScale);
  assert.equal(second.density, first.density + 1);
  assert.equal(second.resized, 1);
});

test("backing axis and byte caps are explicit and inspectable", async () => {
  const runtime = await loadRuntime({ logical: [10000, 10000], css: [10000, 10000], dpr: 3 });
  const frame = runtime.ticks.at(-1);
  assert.ok(frame.backing[0] <= 8192 && frame.backing[1] <= 8192);
  assert.ok(frame.backing[0] * frame.backing[1] * 4 <= 64 * 1024 * 1024);
  assert.notEqual(runtime.body.dataset.backingFallback, "none");
  assert.equal(runtime.body.dataset.backingCap, "capped");
});

test("DPR cap is explicit when the browser reports an extreme density", async () => {
  const runtime = await loadRuntime({ logical: [640, 360], css: [640, 360], dpr: 5 });
  const frame = runtime.ticks.at(-1);
  assert.equal(runtime.body.dataset.devicePixelRatio, "5");
  assert.deepEqual(frame.desktop, [3200, 1800]);
  assert.deepEqual(frame.backing, [2560, 1440]);
  assert.equal(runtime.body.dataset.effectiveDpr, "4");
  assert.match(runtime.body.dataset.backingFallback, /dpr/);
  assert.equal(runtime.body.dataset.backingCap, "capped");
});

test("requested DPR remains visible when desktop metrics exceed the backing cap", async () => {
  const runtime = await loadRuntime({ logical: [320, 180], css: [960, 540], dpr: 5 });
  const frame = runtime.ticks.at(-1);
  assert.equal(runtime.body.dataset.devicePixelRatio, "5");
  assert.deepEqual(frame.desktop, [4800, 2700]);
  assert.deepEqual(frame.backing, [3840, 2160]);
  assert.ok(frame.backing[0] < frame.desktop[0]);
  assert.ok(frame.backing[1] < frame.desktop[1]);
});

test("CSS pointer coordinates round trip into logical normalized coordinates", async () => {
  const runtime = await loadRuntime({ logical: [400, 200], css: [800, 400], dpr: 2 });
  runtime.canvas.listeners.get("pointerdown")({
    pointerId: 7, pointerType: "mouse", clientX: 10, clientY: 20,
  });
  runtime.frame();
  const frame = runtime.ticks.at(-1);
  assert.deepEqual(frame.pointer, [0, 0]);
  assert.deepEqual(frame.normalized, [0, 0]);
  runtime.canvas.listeners.get("pointerup")({
    pointerId: 7, pointerType: "mouse", clientX: 810, clientY: 420,
  });
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointer, [400, 200]);
  assert.deepEqual(runtime.ticks.at(-1).normalized, [1, 1]);
});

test("browser cancellation clears a held gesture without publishing a release", async () => {
  const runtime = await loadRuntime();
  const send = (type, pointerId = 7) => runtime.canvas.listeners.get(type)({
    pointerId, pointerType: "touch", clientX: 110, clientY: 120,
  });
  send("pointerdown");
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 2);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 1, 1, 0]);

  send("pointercancel", 8);
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 2);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 1, 0, 0]);

  send("pointercancel");
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 0);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [0, 0, 0, 0]);

  send("pointerdown");
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 1, 1, 0]);
  send("pointerup");
  send("lostpointercapture");
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 2);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 0, 0, 1]);
});

test("a press canceled before the next tick leaves neither pointer edge", async () => {
  const runtime = await loadRuntime();
  const event = { pointerId: 7, pointerType: "touch", clientX: 110, clientY: 120 };
  runtime.canvas.listeners.get("pointerdown")(event);
  runtime.canvas.listeners.get("pointercancel")(event);
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 0);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [0, 0, 0, 0]);
});

test("unexpected capture loss clears a held pointer without a release", async () => {
  const runtime = await loadRuntime();
  const event = { pointerId: 7, pointerType: "mouse", clientX: 110, clientY: 120 };
  runtime.canvas.listeners.get("pointerdown")(event);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 1, 1, 0]);

  runtime.canvas.listeners.get("lostpointercapture")(event);
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 0);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [0, 0, 0, 0]);
});

test("cancellation reaches the guest before a press received in the same tick", async () => {
  const runtime = await loadRuntime();
  const send = (type, pointerId, clientX) => runtime.canvas.listeners.get(type)({
    pointerId, pointerType: "touch", clientX, clientY: 120,
  });
  send("pointerdown", 7, 110);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 1, 1, 0]);

  send("pointercancel", 7, 110);
  send("pointerdown", 8, 150);
  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 0);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [0, 0, 0, 0]);

  runtime.frame();
  assert.equal(runtime.ticks.at(-1).pointerCount, 2);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [8, 1, 1, 0]);
  assert.deepEqual(runtime.ticks.at(-1).pointer, [140, 100]);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [8, 1, 0, 0]);
});

test("a held pointer follows a resized canvas without creating motion deltas", async () => {
  const runtime = await loadRuntime({ logical: [400, 200], css: [800, 400], dpr: 2 });
  const send = (type, clientX, clientY) => runtime.canvas.listeners.get(type)({
    pointerId: 7, pointerType: "mouse", clientX, clientY,
  });
  send("pointerdown", 210, 120);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointer, [100, 50]);
  send("pointermove", 310, 170);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointerDelta, [50, 25]);

  runtime.setCss(400, 200, [60, 40]);
  runtime.frame();
  const resized = runtime.ticks.at(-1);
  assert.deepEqual(resized.pointer, [250, 130]);
  assert.deepEqual(resized.pointerState, [7, 1, 0, 0]);
  assert.deepEqual(resized.pointerDelta, [0, 0]);

  // Moving before the next tick must also use the new canvas origin for
  // both endpoints of the motion delta.
  runtime.setCss(400, 200, [80, 50]);
  send("pointermove", 330, 180);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointer, [250, 130]);
  assert.deepEqual(runtime.ticks.at(-1).pointerDelta, [20, 10]);

  send("pointerup", 340, 190);
  runtime.setCss(400, 200, [100, 60]);
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointer, [260, 140]);
  assert.deepEqual(runtime.ticks.at(-1).pointerState, [7, 0, 0, 1]);
});

test("1600x720 fitted canvas keeps DPR backing and pointer center and edges through resize", async () => {
  const runtime = await loadRuntime({ logical: [1600, 720], css: [1920, 864], dpr: 2 });
  const initial = runtime.ticks.at(-1);
  assert.deepEqual(initial.css, [1920, 864]);
  assert.deepEqual(initial.backing, [3840, 1728]);
  assert.equal(runtime.body.dataset.backingFallback, "none");

  for (const [clientX, clientY, expected, normalized] of [
    [10, 20, [0, 0], [0, 0]],
    [970, 452, [800, 360], [0.5, 0.5]],
    [1930, 884, [1600, 720], [1, 1]]
  ]) {
    runtime.canvas.listeners.get("pointermove")({
      pointerId: 7, pointerType: "mouse", clientX, clientY
    });
    runtime.frame();
    assert.deepEqual(runtime.ticks.at(-1).pointer, expected);
    assert.deepEqual(runtime.ticks.at(-1).normalized, normalized);
  }

  runtime.setCss(1200, 540);
  runtime.frame();
  const resized = runtime.ticks.at(-1);
  assert.deepEqual(resized.css, [1200, 540]);
  assert.deepEqual(resized.backing, [2400, 1080]);
  assert.equal(resized.generation, initial.generation + 1);
  runtime.canvas.listeners.get("pointermove")({
    pointerId: 7, pointerType: "mouse", clientX: 1210, clientY: 560
  });
  runtime.frame();
  assert.deepEqual(runtime.ticks.at(-1).pointer, [1600, 720]);
  assert.deepEqual(runtime.ticks.at(-1).normalized, [1, 1]);
});

test("WebGL2 keeps logical coordinates while using the DPR-scaled backing", async () => {
  const runtime = await loadRuntime({ logical: [320, 180], css: [640, 360], dpr: 2 });
  assert.equal(runtime.canvas.width, 1280);
  assert.equal(runtime.canvas.height, 720);
});

test("display backing still follows viewport changes when host_f32 is absent", async () => {
  const runtime = await loadRuntime({
    logical: [320, 180], css: [393, 221.0625], dpr: 3, includeHostF32: false
  });
  const initialGeneration = Number(runtime.body.dataset.displayGeneration);
  runtime.setCss(698.65625, 393);
  runtime.frame();
  assert.equal(runtime.body.dataset.logicalWidth, "320");
  assert.equal(runtime.body.dataset.logicalHeight, "180");
  assert.equal(runtime.body.dataset.cssWidth, "698.65625");
  assert.equal(runtime.body.dataset.cssHeight, "393");
  assert.equal(runtime.body.dataset.backingWidth, "2096");
  assert.equal(runtime.body.dataset.backingHeight, "1179");
  assert.equal(Number(runtime.body.dataset.displayGeneration), initialGeneration + 1);
});

function contact(runtime, type, pointerId, x, y, pointerType = "touch") {
  runtime.canvas.listeners.get(type)({ pointerId, pointerType, clientX: x + 10, clientY: y + 20 });
}

test("touch slots keep independent identity through movement, resize, cancellation and reuse", async () => {
  const r = await loadRuntime({ logical: [400, 200], css: [800, 400], dpr: 2 });
  contact(r, "pointerdown", 7, 200, 200);
  contact(r, "pointerdown", 13, 400, 100);
  r.frame();
  let { slots, pointerCount } = r.ticks.at(-1);
  assert.equal(pointerCount, 3);
  assert.deepEqual(slots[0], slots[1]);
  assert.deepEqual(slots[1].state, [7, 1, 1, 0]);
  assert.deepEqual(slots[2].state, [13, 1, 1, 0]);
  assert.deepEqual(slots[2].coords, [200, 50, 0, 0, 0.5, 0.25]);
  contact(r, "pointermove", 13, 500, 200);
  r.frame();
  slots = r.ticks.at(-1).slots;
  assert.deepEqual(slots[1].coords, [100, 100, 0, 0, 0.25, 0.5]);
  assert.deepEqual(slots[2].coords, [250, 100, 50, 50, 0.625, 0.5]);
  r.setCss(1600, 800);
  r.frame();
  assert.deepEqual(r.ticks.at(-1).slots[2].coords, [125, 50, 0, 0, 0.3125, 0.25]);
  contact(r, "lostpointercapture", 7, 200, 200);
  r.frame();
  ({slots, pointerCount} = r.ticks.at(-1));
  assert.equal(pointerCount, 3);
  assert.deepEqual(slots[0].state, [0, 0, 0, 0]);
  assert.deepEqual(slots[1].state, [0, 0, 0, 0]);
  assert.deepEqual(slots[2].state, [13, 1, 0, 0]);
  contact(r, "pointerdown", 21, 100, 40);
  contact(r, "pointerup", 21, 100, 40);
  contact(r, "pointerup", 13, 500, 200);
  r.frame();
  slots = r.ticks.at(-1).slots;
  assert.deepEqual(slots[1].state, [21, 0, 1, 1]);
  assert.deepEqual(slots[2].state, [13, 0, 0, 1]);
  r.frame();
  assert.equal(r.ticks.at(-1).pointerCount, 0);
});

test("seven touch slots coexist with the mouse, ignore overflow, and reset on focus loss", async () => {
  const r = await loadRuntime();
  contact(r, "pointerdown", 1, 10, 20, "mouse");
  for (let id = 2; id <= 9; ++id) contact(r, "pointerdown", id, 10*id, 20);
  r.frame();
  assert.equal(r.ticks.at(-1).pointerCount, 8);
  assert.deepEqual(r.ticks.at(-1).slots.map(p => p.state[0]), [1,2,3,4,5,6,7,8]);
  contact(r, "pointercancel", 5, 50, 20);
  r.frame();
  assert.equal(r.ticks.at(-1).pointerCount, 8);
  assert.deepEqual(r.ticks.at(-1).slots[4].state, [0,0,0,0]);
  r.events.get("window:blur")();
  contact(r, "pointerup", 8, 80, 20);
  r.frame();
  assert.equal(r.ticks.at(-1).pointerCount, 0);
  contact(r, "pointerdown", 7, 20, 10);
  r.document.hidden = true;
  r.events.get("document:visibilitychange")();
  r.frame();
  assert.equal(r.ticks.at(-1).pointerCount, 0);
});
