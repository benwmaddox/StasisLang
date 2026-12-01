use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

// Spec 4.3: arithmetic into a declared unsigned target wraps modulo 2^N.
const CASES: &[(&str, &str, i32)] = &[
    (
        "u8 local compound add",
        "function bump(): u8 { let v: u8 = 250; v += 10; return v; } function main(): i32 { let w: i32 = bump(); return w; }",
        4,
    ),
    (
        "u8 local compound sub",
        "function f(): u8 { let v: u8 = 3; v -= 5; return v; } function main(): i32 { return f(); }",
        254,
    ),
    (
        "u8 local compound mul",
        "function f(): u8 { let v: u8 = 20; v *= 20; return v; } function main(): i32 { return f(); }",
        144,
    ),
    (
        "u8 local plain add",
        "function main(): i32 { let x: u8 = 250; x = x + 10; let w: i32 = x; return w; }",
        4,
    ),
    (
        "u8 local plain sub",
        "function main(): i32 { let x: u8 = 3; x = x - 5; let w: i32 = x; return w; }",
        254,
    ),
    (
        "u8 local plain mul",
        "function main(): i32 { let x: u8 = 20; x = x * 20; let w: i32 = x; return w; }",
        144,
    ),
    (
        "u8 return add",
        "function f(a: u8, b: u8): u8 { return a + b; } function main(): i32 { let r: u8 = f(250, 10); let w: i32 = r; return w; }",
        4,
    ),
    (
        "u8 return sub",
        "function f(a: u8, b: u8): u8 { return a - b; } function main(): i32 { let r: u8 = f(3, 5); let w: i32 = r; return w; }",
        254,
    ),
    (
        "u8 return mul",
        "function f(a: u8, b: u8): u8 { return a * b; } function main(): i32 { let r: u8 = f(20, 20); let w: i32 = r; return w; }",
        144,
    ),
    (
        "u8 return widened directly",
        "function f(a: u8, b: u8): u8 { return a + b; } function main(): i32 { return f(250, 10); }",
        4,
    ),
    (
        "u8 global array compound add",
        "global a: u8[4]; function main(): i32 { a[1] = 250; a[1] += 10; let w: i32 = a[1]; return w; }",
        4,
    ),
    (
        "u8 global array compound sub",
        "global a: u8[4]; function main(): i32 { a[1] = 3; a[1] -= 5; let w: i32 = a[1]; return w; }",
        254,
    ),
    (
        "u8 global array plain mul",
        "global a: u8[4]; function main(): i32 { a[2] = 20; a[2] = a[2] * 20; let w: i32 = a[2]; return w; }",
        144,
    ),
    (
        "u8 global compound add",
        "global g: u8; function main(): i32 { g = 250; g += 10; let w: i32 = g; return w; }",
        4,
    ),
    (
        "u16 local compound add",
        "function f(): u16 { let v: u16 = 65530; v += 10; return v; } function main(): i32 { return f(); }",
        4,
    ),
    (
        "u16 local compound sub",
        "function f(): u16 { let v: u16 = 3; v -= 5; return v; } function main(): i32 { return f(); }",
        65534,
    ),
    (
        "u16 local compound mul",
        "function f(): u16 { let v: u16 = 300; v *= 300; return v; } function main(): i32 { return f(); }",
        24464,
    ),
    (
        "u16 local plain add",
        "function main(): i32 { let x: u16 = 65530; x = x + 10; let w: i32 = x; return w; }",
        4,
    ),
    (
        "u16 return mul",
        "function f(a: u16, b: u16): u16 { return a * b; } function main(): i32 { return f(300, 300); }",
        24464,
    ),
    (
        "u16 return sub",
        "function f(a: u16, b: u16): u16 { return a - b; } function main(): i32 { return f(3, 5); }",
        65534,
    ),
    (
        "u16 global array compound add",
        "global a: u16[4]; function main(): i32 { a[3] = 65530; a[3] += 10; let w: i32 = a[3]; return w; }",
        4,
    ),
    (
        "u16 global array plain sub",
        "global a: u16[4]; function main(): i32 { a[0] = 3; a[0] = a[0] - 5; let w: i32 = a[0]; return w; }",
        65534,
    ),
    (
        "u8 wrapped value divides and compares unsigned",
        "function main(): i32 { let v: u8 = 250; v += 10; if (v < 5) { return v / 3 + v % 3 + 100; } return -1; }",
        102,
    ),
];

fn jit_result(source: &str) -> i32 {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("main.stasis", source);
    jit.compile().expect("compile JIT");
    jit.execute_i32_noarg_by_name("main").expect("run JIT")
}

fn node_result(source: &str, tag: usize) -> String {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("main.stasis", source);
    wasm.compile().expect("compile WebAssembly");
    let path = std::env::temp_dir().join(format!(
        "stasis_narrow_wrap_{}_{tag}.wasm",
        std::process::id()
    ));
    fs::write(&path, wasm.module_bytes()).expect("write Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const i=new WebAssembly.Instance(m,{});process.stdout.write(String(i.exports.main()));",
        ])
        .arg(&path)
        .output()
        .expect("run Node");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn narrow_unsigned_arithmetic_wraps_identically_in_jit_and_node_wasm() {
    let mut failures = Vec::new();
    for (index, (name, source, expected)) in CASES.iter().enumerate() {
        let jit = jit_result(source);
        let wasm = node_result(source, index);
        if jit != *expected || wasm != expected.to_string() {
            failures.push(format!(
                "{name}: expected {expected}, JIT {jit}, Wasm {wasm}"
            ));
        }
    }
    assert!(failures.is_empty(), "mismatches:\n{}", failures.join("\n"));
}
