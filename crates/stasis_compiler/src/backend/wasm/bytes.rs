//! Bulk byte operations over global `u8` storage.
//!
//! The Web target does not import these: each operation a program uses becomes
//! one generated function that resolves the array handle once, checks the whole
//! range, and then works 16 bytes at a time (Wasm SIMD and bulk memory).

use super::binary::{section, sleb, string, uleb, I32};

const V128: u8 = 0x7b;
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
}

impl ByteOp {
    /// The `src/stdlib/memory.stasis` declaration this operation implements.
    pub(super) fn from_extern_name(name: &str) -> Option<Self> {
        match name {
            "sys_index_of_u8" => Some(Self::IndexOf),
            "sys_index_of_non_ascii_u8" => Some(Self::IndexOfNonAscii),
            "sys_fill_u8" => Some(Self::Fill),
            _ => None,
        }
    }

    pub(super) fn parameter_count(self) -> usize {
        match self {
            Self::IndexOfNonAscii => 3,
            Self::IndexOf | Self::Fill => 4,
        }
    }

    pub(super) fn returns_index(self) -> bool {
        self != Self::Fill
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

/// The size-prefixed-ready body (locals and code) of one operation.
pub(super) fn encode_byte_op(op: ByteOp, arrays: &[ByteArray]) -> Vec<u8> {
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
/// reject SIMD and bulk memory instructions unless the module declares them;
/// only modules that contain these operations do.
pub(super) fn append_target_features_section(module: &mut Vec<u8>) {
    let features = ["bulk-memory", "bulk-memory-opt", "simd128"];
    let mut payload = Vec::new();
    string("target_features", &mut payload);
    uleb(features.len() as u32, &mut payload);
    for feature in features {
        payload.push(b'+');
        string(feature, &mut payload);
    }
    section(0, payload, module);
}
