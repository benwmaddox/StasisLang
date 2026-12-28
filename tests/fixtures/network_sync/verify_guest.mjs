// Run against the packaged Wasm so changes in the actual mailbox ABI fail here.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const wasm = readFileSync(process.argv[2] ?? new URL("dist/web/game.wasm", import.meta.url));
const queue = [];
const sent = [];
let status = 0;
let connections = 0;
const { instance } = await WebAssembly.instantiate(wasm, {
  env: {
    stasis_web_network_connect() {
      connections++;
      status = 1;
      return 0;
    },
    stasis_web_network_status: () => status,
    stasis_web_network_poll(ptr, capacity, _used, _chars, limit) {
      const next = queue.shift();
      if (!next) return 0;
      assert.ok(next.length <= limit && limit <= capacity);
      new Uint8Array(instance.exports.memory.buffer, ptr, next.length).set(next);
      return next.length;
    },
    stasis_web_network_send(ptr, capacity, _used, _chars, length) {
      assert.ok(length <= capacity);
      sent.push(Buffer.from(new Uint8Array(instance.exports.memory.buffer, ptr, length)));
      return 0;
    },
  },
});

function packet(kind, epoch, revision, sequence, value) {
  const bytes = Buffer.alloc(28);
  bytes.set([83, 83, 1, kind]);
  bytes.writeUInt32LE(102, 4);
  bytes.writeUInt32LE(epoch, 8);
  bytes.writeUInt32LE(revision, 12);
  bytes.writeUInt32LE(sequence, 16);
  bytes.writeUInt32LE(4, 20);
  bytes.writeInt32LE(value, 24);
  return bytes;
}

const guest = instance.exports;
function receive(epoch, revision, ack, value) {
  queue.push(packet(1, epoch, revision, ack, value));
  assert.equal(guest.tick(), 0);
  assert.equal(queue.length, 0);
}

assert.equal(guest.main(), 0);
assert.equal(guest.tick(), 0);
assert.equal(sent.length, 0);
// Invalid payloads must not consume the revision or send a command.
for (const bad of [packet(1, 1, 1, 0, -249), packet(1, 1, 1, 0, 7).subarray(0, 27)]) {
  bad.writeUInt32LE(bad.length - 24, 20);
  queue.push(bad);
  assert.equal(guest.tick(), 61);
  assert.equal(sent.length, 0);
}
receive(1, 1, 0, 7);
assert.deepEqual(sent, [packet(2, 1, 1, 1, 3)]);
receive(1, 1, 0, 7);
receive(1, 2, 1, 10);
assert.equal(guest.guest_total.value, 10);
status = 0;
assert.equal(guest.tick(), 0);
assert.equal(connections, 2);
receive(1, 1, 0, 7);
assert.equal(guest.guest_connected.value, 0);
receive(2, 1, 0, 10);
assert.equal(guest.guest_connected.value, 1);
receive(1, 3, 0, 7);
assert.equal(guest.guest_total.value, 10);
assert.equal(sent.length, 1);
console.log("Wasm guest applied the baseline and acknowledgement, then resumed without replay");
