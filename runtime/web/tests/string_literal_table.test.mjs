import test from "node:test";
import assert from "node:assert/strict";
import { loadRuntime } from "./asset_paths.test.mjs";

const encoder = new TextEncoder();

// Lays text out as the compiler lays out a literal: a {length, char_length}
// header, then the bytes. Returns the four words (data, len, lengthAddr, charLengthAddr).
function place(memory, bytes, header, charLength = bytes.length) {
  const view = new DataView(memory.buffer);
  view.setInt32(header, bytes.length, true);
  view.setInt32(header + 4, charLength, true);
  new Uint8Array(memory.buffer).set(bytes, header + 8);
  return [header + 8, bytes.length, header, header + 4];
}

test("web UTF-8 text words feed host adapters without copied payloads", async () => {
  const fontPath = "assets/font.ttf";
  const spritePath = "assets/sprite.svg";
  const copiedText = "éclair";
  let font = 0;
  let sprite = 0;
  const result = await loadRuntime({ memory: {}, strings: {}, assets: {} }, {
    main: (env, memory) => {
      const fontWords = place(memory, encoder.encode(fontPath), 16);
      const spriteWords = place(memory, encoder.encode(spritePath), 64);
      const textWords = place(memory, encoder.encode(copiedText), 128, copiedText.length);
      const emptyWords = place(memory, new Uint8Array(0), 192);
      font = env.load_font(...fontWords, 20);
      sprite = env.gfx_load_sprite(...spriteWords);
      assert.equal(env.measure_text(font, ...textWords), copiedText.length * 7);
      assert.equal(env.measure_text(font, ...emptyWords), 0);
      assert.ok(env.stasis_jit_gfx_cache_text(font, ...textWords) > 0);
    },
  });
  await result.runtimePromise;

  assert.ok(font > 0);
  assert.ok(sprite > 0);
  assert.deepEqual(result.imageSources, [spritePath]);
  assert.ok(result.fontSources.includes(`url(${fontPath})`));
});

test("web text words reject invalid UTF-8 and malformed spans without fallback", async () => {
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: (env, memory) => {
      const font = env.load_font(...place(memory, encoder.encode("assets/font.ttf"), 16), 20);
      const view = new DataView(memory.buffer);
      const malformedUtf8 = place(memory, Uint8Array.of(0xc3, 0x28), 64);
      const lengthPastCapacity = place(memory, encoder.encode("aa"), 96);
      lengthPastCapacity[1] = 1;
      const negativeLength = place(memory, encoder.encode("aa"), 128);
      view.setInt32(128, -1, true);
      const noLengthCell = [136, 2, 0, 0];
      const outsideMemory = [memory.buffer.byteLength - 1, 4, 96, 100];
      const lengthCellOutside = [136, 2, memory.buffer.byteLength, 0];
      for (const words of [malformedUtf8, lengthPastCapacity, negativeLength, noLengthCell,
        outsideMemory, lengthCellOutside]) {
        assert.equal(env.measure_text(font, ...words), 0);
        assert.equal(env.stasis_jit_gfx_cache_text(font, ...words), 0);
      }
      // An empty text whose data sits at the very end of memory is valid.
      const atEnd = place(memory, new Uint8Array(0), 192);
      atEnd[0] = memory.buffer.byteLength;
      assert.equal(env.measure_text(font, ...atEnd), 0);
      assert.ok(env.stasis_jit_gfx_cache_text(font, ...atEnd) > 0);
    },
  });
  await result.runtimePromise;
  // Rejected text measures as empty; nothing is decoded from a malformed span.
  assert.ok(result.measurements.filter(({ value }) => value !== "Mg").every(({ value }) => value === ""));
});

test("web text reads observe memory.grow and decode the new buffer", async () => {
  let firstWidth = 0;
  let secondWidth = 0;
  const result = await loadRuntime({ memory: {}, strings: {} }, {
    main: (env, memory) => {
      const font = env.load_font(...place(memory, encoder.encode("assets/font.ttf"), 16), 20);
      const words = place(memory, encoder.encode("aa"), 64);
      firstWidth = env.measure_text(font, ...words);
      memory.grow(1);
      place(memory, encoder.encode("é"), 64);
      secondWidth = env.measure_text(font, ...words.slice(0, 1), 2, ...words.slice(2));
      // The grown buffer also makes a span past the old 64 KiB limit readable.
      const high = place(memory, encoder.encode("bb"), 70000);
      assert.equal(env.measure_text(font, ...high), 14);
    },
  });
  await result.runtimePromise;

  assert.equal(firstWidth, 14);
  assert.equal(secondWidth, 7);
  assert.deepEqual(
    result.measurements
      .filter(({ value }) => value === "aa" || value === "é")
      .map(({ value }) => value),
    ["aa", "é"],
  );
});
