//! Bulk byte operations over global `u8` storage.
//!
//! The Web target does not import these: each operation a program uses becomes
//! one generated function that resolves the array handles once.
//!
//! `sys_memcpy_u8` is used by the standard library, including text drawing, so
//! it must not raise the browser requirement: it keeps its lenient contract and
//! copies in a loop. The other operations are opted into by calling them; they
//! check the whole range, trap on an invalid one, and use Wasm SIMD (scans) or
//! bulk memory (fill and `copy_bytes`).

use super::binary::{section, sleb, string, uleb, I32};
use crate::frontend::types::{TypeId, TYPE_ID_I32, TYPE_ID_U8};

const V128: u8 = 0x7b;
const I64: u8 = 0x7e;
const ELSE: u8 = 0x05;
const SELECT: u8 = 0x1b;
const I32_LT_S: u8 = 0x48;
const I32_LE_S: u8 = 0x4c;
const I64_CONST: u8 = 0x42;
const I64_LT_S: u8 = 0x53;
const I64_GT_S: u8 = 0x55;
const I64_LE_S: u8 = 0x57;
const I64_ADD: u8 = 0x7c;
const I64_SUB: u8 = 0x7d;
const I32_WRAP_I64: u8 = 0xa7;
const I64_EXTEND_I32_S: u8 = 0xac;
const MEMORY_COPY: u8 = 0x0a;
const I64_LOAD: u8 = 0x29;
const I64_STORE: u8 = 0x37;
const I32_STORE8: u8 = 0x3a;
const I32_LE_U: u8 = 0x4d;
const VOID_BLOCK: u8 = 0x40;
const UNREACHABLE: u8 = 0x00;
const BLOCK: u8 = 0x02;
const LOOP: u8 = 0x03;
const IF: u8 = 0x04;
const END: u8 = 0x0b;
const BR: u8 = 0x0c;
const BR_IF: u8 = 0x0d;
const RETURN: u8 = 0x0f;
const LOCAL_GET: u8 = 0x20;
const LOCAL_SET: u8 = 0x21;
const LOCAL_TEE: u8 = 0x22;
const I32_LOAD8_U: u8 = 0x2d;
const I32_CONST: u8 = 0x41;
const I32_EQ: u8 = 0x46;
const I32_LT_U: u8 = 0x49;
const I32_GT_U: u8 = 0x4b;
const I32_GE_U: u8 = 0x4f;
const I32_CTZ: u8 = 0x68;
const I32_ADD: u8 = 0x6a;
const I32_SUB: u8 = 0x6b;
const I32_AND: u8 = 0x71;
const I32_OR: u8 = 0x72;
const SIMD_PREFIX: u8 = 0xfd;
const V128_LOAD: u8 = 0x00;
const I8X16_SPLAT: u8 = 0x0f;
const I8X16_EQ: u8 = 0x23;
const I8X16_BITMASK: u8 = 0x64;
const BULK_PREFIX: u8 = 0xfc;
const MEMORY_FILL: u8 = 0x0b;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ByteOp {
    IndexOf,
    IndexOfNonAscii,
    Fill,
    /// The lenient `sys_memcpy_u8` / `sys_memmove_u8`.
    Copy,
    /// The strict `copy_bytes`, which uses `memory.copy`.
    CopyBytes,
}

impl ByteOp {
    /// The `src/stdlib/memory.stasis` declaration this operation implements.
    pub(super) fn from_extern_name(name: &str) -> Option<Self> {
        match name {
            "sys_index_of_u8" => Some(Self::IndexOf),
            "sys_index_of_non_ascii_u8" => Some(Self::IndexOfNonAscii),
            "sys_fill_u8" => Some(Self::Fill),
            // One implementation: `memory.copy` already behaves as a move.
            "sys_memcpy_u8" | "sys_memmove_u8" => Some(Self::Copy),
            "sys_copy_u8" => Some(Self::CopyBytes),
            _ => None,
        }
    }

    pub(super) fn parameter_count(self) -> usize {
        match self {
            Self::IndexOfNonAscii => 3,
            Self::IndexOf | Self::Fill => 4,
            Self::Copy | Self::CopyBytes => 5,
        }
    }

    /// The type an argument is checked against; `None` for an array handle.
    pub(super) fn argument_type(self, position: usize) -> Option<TypeId> {
        match (self, position) {
            (_, 0) | (Self::Copy | Self::CopyBytes, 2) => None,
            (Self::IndexOf | Self::Fill, 3) => Some(TYPE_ID_U8),
            _ => Some(TYPE_ID_I32),
        }
    }

    pub(super) fn returns_index(self) -> bool {
        matches!(self, Self::IndexOf | Self::IndexOfNonAscii)
    }

    fn uses_simd(self) -> bool {
        matches!(self, Self::IndexOf | Self::IndexOfNonAscii)
    }

    fn uses_bulk_memory(self) -> bool {
        matches!(self, Self::Fill | Self::CopyBytes)
    }
}

/// One global byte array: its view handle, address and capacity.
#[derive(Debug, Clone, Copy)]
pub(super) struct ByteArray {
    pub(super) handle: i32,
    pub(super) offset: u32,
    pub(super) len: i32,
}

fn local(opcode: u8, index: u32, out: &mut Vec<u8>) {
    out.push(opcode);
    uleb(index, out);
}

fn constant(value: i32, out: &mut Vec<u8>) {
    out.push(I32_CONST);
    sleb(value, out);
}

/// Sets `base` and `len` for the entry named by `handle`, searching the sorted
/// entries by halves: a program can have many string literals. An unknown
/// handle leaves both at zero.
fn lookup(entries: &[ByteArray], handle: u32, base: u32, len: u32, out: &mut Vec<u8>) {
    if entries.len() <= 4 {
        for entry in entries {
            local(LOCAL_GET, handle, out);
            constant(entry.handle, out);
            out.extend([I32_EQ, IF, VOID_BLOCK]);
            constant(entry.offset as i32, out);
            local(LOCAL_SET, base, out);
            constant(entry.len, out);
            local(LOCAL_SET, len, out);
            out.push(END);
        }
        return;
    }
    let (low, high) = entries.split_at(entries.len() / 2);
    local(LOCAL_GET, handle, out);
    constant(high[0].handle, out);
    out.extend([I32_LT_S, IF, VOID_BLOCK]);
    lookup(low, handle, base, len, out);
    out.push(ELSE);
    lookup(high, handle, base, len, out);
    out.push(END);
}

/// `sys_memcpy_u8(dst, dst_index, src, src_index, count)`.
///
/// Element `k` of `0..count` is written only when `dst_index + k` is inside the
/// destination, and reads as 0 when `src_index + k` is outside the source.
/// Positions are computed in 64 bits so extreme indexes cannot wrap.
fn encode_copy(arrays: &[ByteArray], literals: &[ByteArray]) -> Vec<u8> {
    const DST: u32 = 0;
    const DST_INDEX: u32 = 1;
    const SRC: u32 = 2;
    const SRC_INDEX: u32 = 3;
    const COUNT: u32 = 4;
    const DST_BASE: u32 = 5;
    const DST_LEN: u32 = 6;
    const SRC_BASE: u32 = 7;
    const SRC_LEN: u32 = 8;
    // The part of `0..count` that is written, and the part of that also read.
    const WRITE_LOW: u32 = 9;
    const WRITE_HIGH: u32 = 10;
    const READ_LOW: u32 = 11;
    const READ_HIGH: u32 = 12;

    // The addresses, length and position of one loop.
    const TO: u32 = 13;
    const FROM: u32 = 14;
    const SIZE: u32 = 15;
    const STEP: u32 = 16;

    let mut out = vec![3, 4, I32, 4, I64, 4, I32];
    if arrays.is_empty() {
        // Nothing can be written, and the module may have no memory at all.
        out.push(END);
        return out;
    }
    local(LOCAL_GET, COUNT, &mut out);
    constant(0, &mut out);
    out.extend([I32_LE_S, IF, VOID_BLOCK, RETURN, END]);

    let mut destinations = arrays.to_vec();
    destinations.sort_by_key(|entry| entry.handle);
    lookup(&destinations, DST, DST_BASE, DST_LEN, &mut out);
    let mut sources = arrays.iter().chain(literals).copied().collect::<Vec<_>>();
    sources.sort_by_key(|entry| entry.handle);
    lookup(&sources, SRC, SRC_BASE, SRC_LEN, &mut out);

    let get = |index: u32| {
        let mut bytes = Vec::new();
        local(LOCAL_GET, index, &mut bytes);
        bytes
    };
    let wide = |index: u32| {
        let mut bytes = get(index);
        bytes.push(I64_EXTEND_I32_S);
        bytes
    };
    let minus = |left: Vec<u8>, right: Vec<u8>| [left, right, vec![I64_SUB]].concat();
    let zero = vec![I64_CONST, 0];
    // `local = a OP b ? a : b`, a maximum or a minimum.
    let pick = |a: Vec<u8>, b: Vec<u8>, compare: u8, into: u32, out: &mut Vec<u8>| {
        out.extend([a.as_slice(), &b, &a, &b].concat());
        out.extend([compare, SELECT]);
        local(LOCAL_SET, into, out);
    };

    pick(
        zero.clone(),
        minus(zero.clone(), wide(DST_INDEX)),
        I64_GT_S,
        WRITE_LOW,
        &mut out,
    );
    pick(
        wide(COUNT),
        minus(wide(DST_LEN), wide(DST_INDEX)),
        I64_LT_S,
        WRITE_HIGH,
        &mut out,
    );
    local(LOCAL_GET, WRITE_HIGH, &mut out);
    local(LOCAL_GET, WRITE_LOW, &mut out);
    out.extend([I64_LE_S, IF, VOID_BLOCK, RETURN, END]);

    pick(
        get(WRITE_LOW),
        minus(zero.clone(), wide(SRC_INDEX)),
        I64_GT_S,
        READ_LOW,
        &mut out,
    );
    pick(
        get(WRITE_HIGH),
        minus(wide(SRC_LEN), wide(SRC_INDEX)),
        I64_LT_S,
        READ_HIGH,
        &mut out,
    );
    // Nothing readable: copy nothing and zero the whole written part.
    local(LOCAL_GET, READ_HIGH, &mut out);
    local(LOCAL_GET, READ_LOW, &mut out);
    out.extend([I64_LE_S, IF, VOID_BLOCK]);
    local(LOCAL_GET, WRITE_LOW, &mut out);
    local(LOCAL_SET, READ_LOW, &mut out);
    local(LOCAL_GET, WRITE_LOW, &mut out);
    local(LOCAL_SET, READ_HIGH, &mut out);
    out.push(END);

    // `base + index + k` as an address, and `high - low` as a length.
    let address = |base: u32, index: u32, k: u32| {
        [
            get(base),
            wide(index),
            get(k),
            vec![I64_ADD, I32_WRAP_I64, I32_ADD],
        ]
        .concat()
    };
    let length = |low: u32, high: u32| {
        let mut bytes = minus(get(high), get(low));
        bytes.push(I32_WRAP_I64);
        bytes
    };

    // Copy first: zeroing first could overwrite bytes still to be read.
    local(LOCAL_GET, READ_HIGH, &mut out);
    local(LOCAL_GET, READ_LOW, &mut out);
    out.extend([I64_GT_S, IF, VOID_BLOCK]);
    out.extend(address(DST_BASE, DST_INDEX, READ_LOW));
    local(LOCAL_SET, TO, &mut out);
    out.extend(address(SRC_BASE, SRC_INDEX, READ_LOW));
    local(LOCAL_SET, FROM, &mut out);
    out.extend(length(READ_LOW, READ_HIGH));
    local(LOCAL_SET, SIZE, &mut out);
    // Overlapping ranges behave as a move: run towards the overlap.
    local(LOCAL_GET, TO, &mut out);
    local(LOCAL_GET, FROM, &mut out);
    out.extend([I32_LE_U, IF, VOID_BLOCK]);
    ascending(TO, Some(FROM), SIZE, STEP, &mut out);
    out.push(ELSE);
    descending(TO, FROM, SIZE, &mut out);
    out.extend([END, END]);

    for (low, high) in [(WRITE_LOW, READ_LOW), (READ_HIGH, WRITE_HIGH)] {
        out.extend(address(DST_BASE, DST_INDEX, low));
        local(LOCAL_SET, TO, &mut out);
        out.extend(length(low, high));
        local(LOCAL_SET, SIZE, &mut out);
        ascending(TO, None, SIZE, STEP, &mut out);
    }
    out.push(END);
    out
}

/// `to + at` and, for a copy, the bytes at `from + at`, or zeros.
fn transfer(to: u32, from: Option<u32>, at: u32, wide: bool, out: &mut Vec<u8>) {
    local(LOCAL_GET, to, out);
    local(LOCAL_GET, at, out);
    out.push(I32_ADD);
    match from {
        Some(from) => {
            local(LOCAL_GET, from, out);
            local(LOCAL_GET, at, out);
            out.extend([I32_ADD, if wide { I64_LOAD } else { I32_LOAD8_U }, 0, 0]);
        }
        None if wide => out.extend([I64_CONST, 0]),
        None => constant(0, out),
    }
    out.extend([if wide { I64_STORE } else { I32_STORE8 }, 0, 0]);
}

/// Copies (or zeros) `size` bytes from the lowest address up: 8 at a time with
/// unaligned loads, which every Wasm engine has, then the rest singly.
fn ascending(to: u32, from: Option<u32>, size: u32, step: u32, out: &mut Vec<u8>) {
    constant(0, out);
    local(LOCAL_SET, step, out);
    for (width, wide) in [(8, true), (1, false)] {
        out.extend([BLOCK, VOID_BLOCK, LOOP, VOID_BLOCK]);
        local(LOCAL_GET, size, out);
        local(LOCAL_GET, step, out);
        out.push(I32_SUB);
        constant(width, out);
        out.extend([I32_LT_U, BR_IF, 1]);
        transfer(to, from, step, wide, out);
        local(LOCAL_GET, step, out);
        constant(width, out);
        out.push(I32_ADD);
        local(LOCAL_SET, step, out);
        out.extend([BR, 0, END, END]);
    }
}

/// The same from the highest address down; `size` counts what is left.
fn descending(to: u32, from: u32, size: u32, out: &mut Vec<u8>) {
    for (width, wide) in [(8, true), (1, false)] {
        out.extend([BLOCK, VOID_BLOCK, LOOP, VOID_BLOCK]);
        local(LOCAL_GET, size, out);
        constant(width, out);
        out.extend([I32_LT_U, BR_IF, 1]);
        local(LOCAL_GET, size, out);
        constant(width, out);
        out.push(I32_SUB);
        local(LOCAL_SET, size, out);
        transfer(to, Some(from), size, wide, out);
        out.extend([BR, 0, END, END]);
    }
}

/// `copy_bytes(dst, at, src, src_at, count)`: both ranges are checked before
/// anything is written.
fn encode_copy_bytes(arrays: &[ByteArray]) -> Vec<u8> {
    const DST: u32 = 0;
    const DST_AT: u32 = 1;
    const SRC: u32 = 2;
    const SRC_AT: u32 = 3;
    const COUNT: u32 = 4;
    const DST_BASE: u32 = 5;
    const DST_LEN: u32 = 6;
    const SRC_BASE: u32 = 7;
    const SRC_LEN: u32 = 8;

    let mut out = vec![1, 4, I32];
    if arrays.is_empty() {
        out.extend([UNREACHABLE, END]);
        return out;
    }
    let mut sorted = arrays.to_vec();
    sorted.sort_by_key(|entry| entry.handle);
    for (handle, at, base, len) in [
        (DST, DST_AT, DST_BASE, DST_LEN),
        (SRC, SRC_AT, SRC_BASE, SRC_LEN),
    ] {
        // A negative length marks a handle that names no array.
        constant(-1, &mut out);
        local(LOCAL_SET, len, &mut out);
        lookup(&sorted, handle, base, len, &mut out);
        local(LOCAL_GET, len, &mut out);
        constant(0, &mut out);
        out.extend([I32_LT_S, IF, VOID_BLOCK, UNREACHABLE, END]);
        local(LOCAL_GET, at, &mut out);
        local(LOCAL_GET, len, &mut out);
        out.push(I32_GT_U);
        local(LOCAL_GET, COUNT, &mut out);
        local(LOCAL_GET, len, &mut out);
        local(LOCAL_GET, at, &mut out);
        out.extend([I32_SUB, I32_GT_U, I32_OR, IF, VOID_BLOCK, UNREACHABLE, END]);
    }
    local(LOCAL_GET, DST_BASE, &mut out);
    local(LOCAL_GET, DST_AT, &mut out);
    out.push(I32_ADD);
    local(LOCAL_GET, SRC_BASE, &mut out);
    local(LOCAL_GET, SRC_AT, &mut out);
    out.push(I32_ADD);
    local(LOCAL_GET, COUNT, &mut out);
    out.extend([BULK_PREFIX, MEMORY_COPY, 0x00, 0x00, END]);
    out
}

/// The size-prefixed-ready body (locals and code) of one operation.
pub(super) fn encode_byte_op(op: ByteOp, arrays: &[ByteArray], literals: &[ByteArray]) -> Vec<u8> {
    match op {
        ByteOp::Copy => return encode_copy(arrays, literals),
        ByteOp::CopyBytes => return encode_copy_bytes(arrays),
        _ => {}
    }
    const HANDLE: u32 = 0;
    const AT: u32 = 1;
    const COUNT: u32 = 2;
    const VALUE: u32 = 3;
    let first_local = op.parameter_count() as u32;
    let base = first_local;
    let len = first_local + 1;
    let found = first_local + 2;
    let cursor = first_local + 3;
    let end = first_local + 4;
    let mask = first_local + 5;
    let needle = first_local + 6;

    let mut out = vec![2, 6, I32, 1, V128];
    if arrays.is_empty() {
        // No array can be named, and the module may have no memory at all.
        out.extend([UNREACHABLE, END]);
        return out;
    }

    // Resolve the handle once; an unknown handle is fatal.
    for array in arrays {
        local(LOCAL_GET, HANDLE, &mut out);
        constant(array.handle, &mut out);
        out.extend([I32_EQ, IF, VOID_BLOCK]);
        constant(array.offset as i32, &mut out);
        local(LOCAL_SET, base, &mut out);
        constant(array.len, &mut out);
        local(LOCAL_SET, len, &mut out);
        constant(1, &mut out);
        local(LOCAL_SET, found, &mut out);
        out.push(END);
    }
    local(LOCAL_GET, found, &mut out);
    out.extend([0x45, IF, VOID_BLOCK, UNREACHABLE, END]);

    // Unsigned comparisons also reject a negative `at` or `count`.
    local(LOCAL_GET, AT, &mut out);
    local(LOCAL_GET, len, &mut out);
    out.push(I32_GT_U);
    local(LOCAL_GET, COUNT, &mut out);
    local(LOCAL_GET, len, &mut out);
    local(LOCAL_GET, AT, &mut out);
    out.extend([I32_SUB, I32_GT_U, I32_OR, IF, VOID_BLOCK, UNREACHABLE, END]);

    local(LOCAL_GET, base, &mut out);
    local(LOCAL_GET, AT, &mut out);
    out.push(I32_ADD);
    local(LOCAL_TEE, cursor, &mut out);
    local(LOCAL_GET, COUNT, &mut out);
    out.push(I32_ADD);
    local(LOCAL_SET, end, &mut out);

    if op == ByteOp::Fill {
        local(LOCAL_GET, cursor, &mut out);
        local(LOCAL_GET, VALUE, &mut out);
        local(LOCAL_GET, COUNT, &mut out);
        out.extend([BULK_PREFIX, MEMORY_FILL, 0x00, END]);
        return out;
    }

    if op == ByteOp::IndexOf {
        local(LOCAL_GET, VALUE, &mut out);
        out.extend([SIMD_PREFIX, I8X16_SPLAT]);
        local(LOCAL_SET, needle, &mut out);
    }

    // Whole 16-byte blocks.
    out.extend([BLOCK, VOID_BLOCK, LOOP, VOID_BLOCK]);
    local(LOCAL_GET, end, &mut out);
    local(LOCAL_GET, cursor, &mut out);
    out.push(I32_SUB);
    constant(16, &mut out);
    out.extend([I32_LT_U, BR_IF, 1]);
    local(LOCAL_GET, cursor, &mut out);
    out.extend([SIMD_PREFIX, V128_LOAD, 0x00, 0x00]);
    if op == ByteOp::IndexOf {
        local(LOCAL_GET, needle, &mut out);
        out.extend([SIMD_PREFIX, I8X16_EQ]);
    }
    // The high bit of each byte: a match, or a non-ASCII byte.
    out.extend([SIMD_PREFIX, I8X16_BITMASK]);
    local(LOCAL_TEE, mask, &mut out);
    out.extend([IF, VOID_BLOCK]);
    local(LOCAL_GET, cursor, &mut out);
    local(LOCAL_GET, base, &mut out);
    out.push(I32_SUB);
    local(LOCAL_GET, mask, &mut out);
    out.extend([I32_CTZ, I32_ADD, RETURN, END]);
    local(LOCAL_GET, cursor, &mut out);
    constant(16, &mut out);
    out.push(I32_ADD);
    local(LOCAL_SET, cursor, &mut out);
    out.extend([BR, 0, END, END]);

    // The last bytes, one at a time.
    out.extend([BLOCK, VOID_BLOCK, LOOP, VOID_BLOCK]);
    local(LOCAL_GET, cursor, &mut out);
    local(LOCAL_GET, end, &mut out);
    out.extend([I32_GE_U, BR_IF, 1]);
    local(LOCAL_GET, cursor, &mut out);
    out.extend([I32_LOAD8_U, 0x00, 0x00]);
    if op == ByteOp::IndexOf {
        local(LOCAL_GET, VALUE, &mut out);
        constant(255, &mut out);
        out.extend([I32_AND, I32_EQ]);
    } else {
        constant(128, &mut out);
        out.push(I32_GE_U);
    }
    out.extend([IF, VOID_BLOCK]);
    local(LOCAL_GET, cursor, &mut out);
    local(LOCAL_GET, base, &mut out);
    out.extend([I32_SUB, RETURN, END]);
    local(LOCAL_GET, cursor, &mut out);
    constant(1, &mut out);
    out.push(I32_ADD);
    local(LOCAL_SET, cursor, &mut out);
    out.extend([BR, 0, END, END]);

    constant(-1, &mut out);
    out.push(END);
    out
}

/// The standard `target_features` custom section. Tools such as `wasm-opt`
/// reject SIMD and bulk memory instructions unless the module declares them.
/// Only what the module's operations use is declared, and nothing at all for
/// the standard library's copy.
pub(super) fn append_target_features_section(
    ops: impl IntoIterator<Item = ByteOp>,
    module: &mut Vec<u8>,
) {
    let ops = ops.into_iter().collect::<Vec<_>>();
    let mut features = Vec::new();
    if ops.iter().any(|op| op.uses_bulk_memory()) {
        features.extend(["bulk-memory", "bulk-memory-opt"]);
    }
    if ops.iter().any(|op| op.uses_simd()) {
        features.push("simd128");
    }
    if features.is_empty() {
        return;
    }
    let mut payload = Vec::new();
    string("target_features", &mut payload);
    uleb(features.len() as u32, &mut payload);
    for feature in features {
        payload.push(b'+');
        string(feature, &mut payload);
    }
    section(0, payload, module);
}
