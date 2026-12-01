//! `sys_memcpy_u8` / `sys_memmove_u8` behave the same in the native JIT and in
//! a Web module, which performs the copy itself instead of importing it.
//!
//! The contract is lenient: indexes outside the source read as 0, writes
//! outside the destination are dropped, and overlap behaves as a move.

use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

const MEMORY_SOURCE: &str = include_str!("../../../src/stdlib/memory.stasis");

/// `main` returns 0 when every case holds, otherwise the failing case number.
const ORACLE_SOURCE: &str = r#"
import "memory.stasis";

global source: u8[8];
global destination: u8[8];
global long_bytes: u8[48];
global text_source: utf8[4];
global text_destination: ascii[4];

// Moves `length` bytes within one array and checks every element.
function moves(to: i32, from: i32, length: i32): bool {
    for (let i: i32 = 0; i < 48; i += 1) {
        if (i < 16) { long_bytes[i] = 10; }
        if (i >= 16 && i < 32) { long_bytes[i] = 20; }
        if (i >= 32) { long_bytes[i] = 30; }
    }
    long_bytes[from] = 1;
    long_bytes[from + length / 2] = 2;
    long_bytes[from + length] = 3;
    let first: u8 = long_bytes[from];
    let middle: u8 = long_bytes[from + length / 2];
    sys_memmove_u8(long_bytes, to, long_bytes, from, length);
    if (length > 0 && long_bytes[to] != first) {
        return false;
    }
    return length == 0 || long_bytes[to + length / 2] == middle;
}

function reset(): void {
    for (let i: i32 = 0; i < 8; i += 1) {
        source[i] = 0;
        destination[i] = 9;
    }
    source[0] = 1;
    source[1] = 2;
    source[2] = 3;
    source[3] = 4;
    source[4] = 5;
    source[5] = 6;
    source[6] = 7;
    source[7] = 8;
}

// `values` holds exactly a, b, c, d, e, f, g, h.
function holds(values: u8[], a: u8, b: u8, c: u8, d: u8, e: u8, f: u8, g: u8, h: u8): bool {
    return values[0] == a && values[1] == b && values[2] == c && values[3] == d && values[4] == e && values[5] == f && values[6] == g && values[7] == h;
}

// The text is usually a literal when a frame draws it.
function copy_text(at: i32, text: u8[], from: i32, count: i32): void {
    sys_memcpy_u8(destination, at, text, from, count);
}

function main(): i32 {
    reset();
    sys_memcpy_u8(destination, 1, source, 1, 5);
    if (!holds(destination, 9, 2, 3, 4, 5, 6, 9, 9)) {
        return 1;
    }

    // A literal source; bytes past its end read as 0.
    reset();
    copy_text(0, "AbC", 0, 5);
    if (!holds(destination, 65, 98, 67, 0, 0, 9, 9, 9)) {
        return 2;
    }
    reset();
    copy_text(2, "AbC", 1, 2);
    if (!holds(destination, 9, 9, 98, 67, 9, 9, 9, 9)) {
        return 3;
    }

    // Writes past the destination are dropped.
    reset();
    copy_text(7, "AbC", 0, 3);
    if (!holds(destination, 9, 9, 9, 9, 9, 9, 9, 65)) {
        return 4;
    }

    // Zero and negative counts copy nothing.
    reset();
    sys_memcpy_u8(destination, 0, source, 0, 0);
    sys_memcpy_u8(destination, 0, source, 0, -3);
    if (!holds(destination, 9, 9, 9, 9, 9, 9, 9, 9)) {
        return 5;
    }

    // A negative source index reads zeros first.
    reset();
    sys_memcpy_u8(destination, 0, source, -2, 4);
    if (!holds(destination, 0, 0, 1, 2, 9, 9, 9, 9)) {
        return 6;
    }

    // A negative destination index drops the first bytes.
    reset();
    sys_memcpy_u8(destination, -2, source, 0, 4);
    if (!holds(destination, 3, 4, 9, 9, 9, 9, 9, 9)) {
        return 7;
    }

    // Reading past the source writes zeros.
    reset();
    sys_memcpy_u8(destination, 0, source, 6, 4);
    if (!holds(destination, 7, 8, 0, 0, 9, 9, 9, 9)) {
        return 8;
    }
    reset();
    sys_memcpy_u8(destination, 1, source, 20, 3);
    if (!holds(destination, 9, 0, 0, 0, 9, 9, 9, 9)) {
        return 9;
    }

    // Overlap in both directions behaves as a move.
    reset();
    sys_memmove_u8(source, 1, source, 0, 4);
    if (!holds(source, 1, 1, 2, 3, 4, 6, 7, 8)) {
        return 10;
    }
    reset();
    sys_memmove_u8(source, 0, source, 4, 6);
    if (!holds(source, 5, 6, 7, 8, 0, 0, 7, 8)) {
        return 11;
    }

    // Indexes and counts near the i32 limits neither wrap nor trap.
    reset();
    sys_memcpy_u8(destination, 2147483647, source, 0, 4);
    sys_memcpy_u8(destination, -2147483647, source, 0, 4);
    if (!holds(destination, 9, 9, 9, 9, 9, 9, 9, 9)) {
        return 12;
    }
    sys_memcpy_u8(destination, 6, source, 2147483647, 4);
    if (!holds(destination, 9, 9, 9, 9, 9, 9, 0, 0)) {
        return 13;
    }

    // ascii and utf8 storage.
    text_source[0] = 65;
    text_source[1] = 66;
    sys_memcpy_u8(text_destination, 1, text_source, 0, 2);
    if (text_destination[0] != 0 || text_destination[1] != 65 || text_destination[2] != 66) {
        return 14;
    }

    // Long copies cross the 8-byte blocks, in both directions.
    for (let length: i32 = 0; length < 40; length += 1) {
        if (!moves(0, 3, length) || !moves(3, 0, length) || !moves(5, 5, length)) {
            return 100 + length;
        }
    }

    // The bounded stdlib wrapper.
    reset();
    if (mem_copy_u8(destination, 8, 0, source, 8, 5, 8) != 3) {
        return 15;
    }
    if (!holds(destination, 6, 7, 8, 9, 9, 9, 9, 9)) {
        return 16;
    }
    return 0;
}
"#;

#[test]
fn byte_copies_match_in_jit() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("memory.stasis", MEMORY_SOURCE);
    jit.upsert_file("main.stasis", ORACLE_SOURCE);
    jit.compile().expect("compile byte copy oracle JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(0));
}

#[test]
fn byte_copies_match_in_wasm_without_a_host_import() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("memory.stasis", MEMORY_SOURCE);
    wasm.upsert_file("main.stasis", ORACLE_SOURCE);
    wasm.compile().expect("compile byte copy oracle Wasm");
    assert!(
        wasm.imported_symbols().is_empty(),
        "{:?}",
        wasm.imported_symbols()
    );
    // The standard library copy must not raise the browser requirement.
    let declares = |name: &str| {
        wasm.module_bytes()
            .windows(name.len())
            .any(|window| window == name.as_bytes())
    };
    assert!(!declares("target_features"));

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_byte_copy_{}_{stamp}.wasm",
        std::process::id()
    ));
    fs::write(&path, wasm.module_bytes()).expect("write byte copy Wasm module");
    let script = "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));process.stdout.write(String(new WebAssembly.Instance(m,{}).exports.main()));";
    let output = Command::new("node")
        .args(["-e", script])
        .arg(&path)
        .output()
        .expect("run Node byte copy oracle");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0", "case id");
}
