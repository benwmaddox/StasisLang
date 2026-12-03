//! Bulk byte operations (`index_of_byte`, `index_of_non_ascii`, `fill_bytes`,
//! `copy_bytes`) agree with scalar reference loops in JIT, linked native AOT and
//! Wasm, accept any `u8[]` argument, and treat an invalid range as fatal before
//! any byte is written.

#[cfg(windows)]
#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

const MEMORY_SOURCE: &str = include_str!("../../../src/stdlib/memory.stasis");

/// `main` returns 0 when every case holds, otherwise a number naming the check
/// and the range that failed.
const ORACLE_SOURCE: &str = r#"
import "memory.stasis";

global data: u8[96];
global text: ascii[64];
global wide: utf8[64];

struct Holder {
    label: u8[40];
}

global holder: Holder;

function expected_byte(at: i32, count: i32, value: u8): i32 {
    for (let i: i32 = at; i < at + count; i += 1) {
        if (data[i] == value) {
            return i;
        }
    }
    return -1;
}

function expected_non_ascii(at: i32, count: i32): i32 {
    for (let i: i32 = at; i < at + count; i += 1) {
        if (data[i] >= 128) {
            return i;
        }
    }
    return -1;
}

function reset(): void {
    for (let i: i32 = 0; i < 96; i += 1) {
        data[i] = 97;
    }
}

function view_index(values: u8[], at: i32, count: i32, value: u8): i32 {
    return values.index_of_byte(at, count, value);
}

function view_fill(values: u8[], at: i32, count: i32, value: u8): void {
    values.fill_bytes(at, count, value);
}

function view_non_ascii(values: u8[], count: i32): i32 {
    return values.index_of_non_ascii(0, count);
}

function view_copy(to: u8[], at: i32, source: u8[], count: i32): void {
    to.copy_bytes(at, source, 0, count);
}

// A write into a literal argument is visible through that same argument.
function fill_then_scan(values: u8[]): bool {
    values.fill_bytes(0, 2, 122);
    return values.index_of_byte(0, 3, 122) == 0 && values.index_of_byte(0, 3, 115) == 2;
}

// The operations accept any `u8[]` argument, not only a global named in place.
function check_view_arguments(): i32 {
    view_fill(holder.label, 0, 40, 65);
    holder.label[37] = 66;
    if (view_index(holder.label, 0, 40, 66) != 37) {
        return 1;
    }
    let borrowed: u8[] = holder.label;
    borrowed.fill_bytes(0, 4, 67);
    if (borrowed.index_of_byte(0, 40, 66) != 37 || holder.label[3] != 67 || holder.label[4] != 65) {
        return 2;
    }
    if (view_index("view", 0, 4, 119) != 3) {
        return 3;
    }
    if (view_non_ascii("view", 4) != -1) {
        return 4;
    }
    view_copy(data, 8, "copy", 4);
    if (data[8] != 99 || data[11] != 121) {
        return 5;
    }
    if (!fill_then_scan("qrs")) {
        return 6;
    }
    return 0;
}

function check_scans(at: i32, count: i32): i32 {
    let hit: u8 = 200;
    // No match: the neighbours just outside the range must not be found.
    reset();
    if (at > 0) {
        data[at - 1] = hit;
    }
    if (at + count < 96) {
        data[at + count] = hit;
    }
    if (data.index_of_byte(at, count, hit) != -1) {
        return 1;
    }
    if (data.index_of_non_ascii(at, count) != -1) {
        return 2;
    }
    // One match at every position of the range.
    for (let p: i32 = at; p < at + count; p += 1) {
        reset();
        data[p] = hit;
        if (data.index_of_byte(at, count, hit) != expected_byte(at, count, hit)) {
            return 3;
        }
        if (view_index(data, at, count, hit) != p) {
            return 4;
        }
        if (data.index_of_non_ascii(at, count) != expected_non_ascii(at, count)) {
            return 5;
        }
    }
    // The first of two matches wins.
    if (count > 1) {
        reset();
        data[at] = 128;
        data[at + count - 1] = 128;
        if (data.index_of_byte(at, count, 128) != at) {
            return 6;
        }
        if (data.index_of_non_ascii(at, count) != at) {
            return 7;
        }
    }
    return 0;
}

function check_fill(at: i32, count: i32): i32 {
    reset();
    data.fill_bytes(at, count, 5);
    for (let i: i32 = 0; i < 96; i += 1) {
        let wanted: u8 = 97;
        if (i >= at && i < at + count) {
            wanted = 5;
        }
        if (data[i] != wanted) {
            return 1;
        }
    }
    view_fill(data, at, count, 250);
    if (count > 0 && data.index_of_byte(0, 96, 250) != at) {
        return 2;
    }
    if (data.index_of_byte(0, 96, 5) != -1) {
        return 3;
    }
    return 0;
}

function check_range(at: i32, count: i32): i32 {
    let scan: i32 = check_scans(at, count);
    if (scan != 0) {
        return scan;
    }
    let fill: i32 = check_fill(at, count);
    if (fill != 0) {
        return 20 + fill;
    }
    return 0;
}

function expected_after_copy(i: i32, to: i32, from: i32, count: i32): u8 {
    if (i >= to && i < to + count) {
        return from_pattern(i - to + from);
    }
    return from_pattern(i);
}

function from_pattern(i: i32): u8 {
    return (i * 7 + 3) % 251;
}

// Overlapping copies within one array behave as a move.
function check_copy(to: i32, from: i32, count: i32): bool {
    for (let i: i32 = 0; i < 96; i += 1) {
        data[i] = from_pattern(i);
    }
    data.copy_bytes(to, data, from, count);
    for (let i: i32 = 0; i < 96; i += 1) {
        if (data[i] != expected_after_copy(i, to, from, count)) {
            return false;
        }
    }
    return true;
}

function main(): i32 {
    for (let count: i32 = 0; count < 36; count += 1) {
        if (!check_copy(0, 5, count) || !check_copy(5, 0, count) || !check_copy(96 - count, 0, count)) {
            return 800000 + count;
        }
    }
    for (let at: i32 = 0; at < 4; at += 1) {
        for (let count: i32 = 0; count < 36; count += 1) {
            let result: i32 = check_range(at, count);
            if (result != 0) {
                return result * 10000 + at * 100 + count;
            }
        }
    }
    // A range that ends exactly at the capacity, and the empty range there.
    let tail: i32 = check_range(63, 33);
    if (tail != 0) {
        return 900000 + tail;
    }
    if (data.index_of_byte(96, 0, 97) != -1) {
        return 901000;
    }

    text[0] = 104;
    text[1] = 105;
    text[2] = 33;
    if (text.index_of_byte(0, 3, 33) != 2) {
        return 902000;
    }
    if (text.index_of_non_ascii(0, 3) != -1) {
        return 903000;
    }
    for (let i: i32 = 0; i < 64; i += 1) {
        data[i] = 97;
    }
    if (wide.index_of_byte(0, 64, 97) != -1) {
        return 904000;
    }
    holder.label.fill_bytes(0, 40, 65);
    holder.label[37] = 66;
    if (holder.label.index_of_byte(0, 40, 66) != 37) {
        return 905000;
    }
    // A literal is a constant copy that byte operations may read.
    if (index_of_byte("abc", 0, 3, 99) != 2) {
        return 906000;
    }
    let views: i32 = check_view_arguments();
    if (views != 0) {
        return 907000 + views;
    }
    return 0;
}

// The range is checked against the argument's own capacity.
function @host_export(trap_view_past_end) trap_view_past_end(): i32 {
    return view_index(holder.label, 38, 3, 0);
}

function @host_export(trap_negative_at) trap_negative_at(): i32 {
    return data.index_of_byte(-1, 4, 0);
}

function @host_export(trap_negative_count) trap_negative_count(): i32 {
    return data.index_of_non_ascii(4, -1);
}

function @host_export(trap_past_end) trap_past_end(): i32 {
    return data.index_of_byte(90, 7, 0);
}

function @host_export(trap_overflow) trap_overflow(): i32 {
    return data.index_of_non_ascii(8, 2147483647);
}

function @host_export(trap_fill_past_end) trap_fill_past_end(): i32 {
    data.fill_bytes(90, 7, 1);
    return 0;
}

function @host_export(trap_copy_destination) trap_copy_destination(): i32 {
    data.copy_bytes(90, data, 0, 7);
    return 0;
}

function @host_export(trap_copy_source) trap_copy_source(): i32 {
    data.copy_bytes(90, holder.label, 38, 6);
    return 0;
}

function @host_export(prepare_tail) prepare_tail(): i32 {
    for (let i: i32 = 90; i < 96; i += 1) {
        data[i] = 33;
    }
    return 0;
}

// 0 while the bytes the failing fill covered are unchanged.
function @host_export(check_tail) check_tail(): i32 {
    for (let i: i32 = 90; i < 96; i += 1) {
        if (data[i] != 33) {
            return i;
        }
    }
    return 0;
}
"#;

const TRAPS: [&str; 8] = [
    "trap_view_past_end",
    "trap_negative_at",
    "trap_negative_count",
    "trap_past_end",
    "trap_overflow",
    "trap_fill_past_end",
    "trap_copy_destination",
    "trap_copy_source",
];
const TRAP_CHILD: &str = "STASIS_BULK_BYTE_TRAP_CHILD";

fn roots() -> Vec<String> {
    ["main", "prepare_tail", "check_tail"]
        .into_iter()
        .chain(TRAPS)
        .map(str::to_string)
        .collect()
}

fn declares_target_features(module: &[u8]) -> bool {
    module
        .windows(b"target_features".len())
        .any(|window| window == b"target_features")
}

fn compile_jit() -> JitProcess {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots());
    jit.upsert_file("memory.stasis", MEMORY_SOURCE);
    jit.upsert_file("main.stasis", ORACLE_SOURCE);
    jit.compile().expect("compile bulk byte oracle JIT");
    jit
}

#[test]
fn bulk_byte_ops_match_scalar_loops_in_jit() {
    assert_eq!(compile_jit().execute_i32_noarg_by_name("main"), Ok(0));
}

#[test]
fn bulk_byte_ops_match_scalar_loops_in_node_wasm_without_imports() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots());
    wasm.upsert_file("memory.stasis", MEMORY_SOURCE);
    wasm.upsert_file("main.stasis", ORACLE_SOURCE);
    wasm.compile().expect("compile bulk byte oracle Wasm");
    // `wasm-opt` rejects the instructions unless the module declares them, and
    // a declared section turns off multivalue unless it is listed too.
    assert!(declares_target_features(wasm.module_bytes()));
    assert!(wasm
        .module_bytes()
        .windows(
            b"+
multivalue"
                .len()
        )
        .any(|window| window
            == b"+
multivalue"));
    let mut plain = WasmProcess::new();
    plain.set_required_emit_roots(&["main".to_string()]);
    plain.upsert_file("main.stasis", "function main(): i32 { return 0; }\n");
    plain.compile().expect("compile plain Wasm");
    assert!(!declares_target_features(plain.module_bytes()));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_bulk_bytes_{}_{stamp}.wasm",
        std::process::id()
    ));
    fs::write(&path, wasm.module_bytes()).expect("write bulk byte Wasm module");
    // `main` must pass, every invalid range must be a Wasm trap, and a failing
    // fill must leave memory untouched.
    let script = "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports=WebAssembly.Module.imports(m);if(imports.length!==0){throw new Error('unexpected imports: '+JSON.stringify(imports))}const e=new WebAssembly.Instance(m,{}).exports;const call=n=>e['stasis_host_v1_'+n]();const out=['main='+e.main()];call('prepare_tail');for(const name of process.argv.slice(2)){try{call(name);out.push(name+' returned')}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;out.push('trapped')}}out.push('tail='+call('check_tail'));process.stdout.write(out.join(','));";
    let output = Command::new("node")
        .args(["-e", script])
        .arg(&path)
        .args(TRAPS)
        .output()
        .expect("run Node bulk byte oracle");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = format!("main=0,{}tail=0", "trapped,".repeat(TRAPS.len()));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[test]
fn a_program_function_may_share_a_built_in_name() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file(
        "main.stasis",
        "function sys_index_of_u8(a: i32): i32 { return a + 1; }
function main(): i32 { return sys_index_of_u8(4); }
",
    );
    wasm.compile().expect("compile same-named program function");
    assert!(!declares_target_features(wasm.module_bytes()));
}

#[test]
fn bulk_byte_invalid_ranges_are_fatal_in_jit() {
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy().into_owned();
        let _ = compile_jit().execute_i32_noarg_by_name(&function);
        // Reaching here means the range was accepted: exit successfully so the
        // parent reports it.
        std::process::exit(0);
    }
    for function in TRAPS {
        let output = Command::new(std::env::current_exe().expect("test executable"))
            .args(["bulk_byte_invalid_ranges_are_fatal_in_jit", "--exact"])
            .env(TRAP_CHILD, function)
            .output()
            .expect("run isolated trap child");
        assert!(
            // A compile failure also exits unsuccessfully, but as a Rust panic.
            !output.status.success()
                && !String::from_utf8_lossy(&output.stderr).contains("panicked"),
            "{function} must be fatal; stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(windows)]
#[test]
fn bulk_byte_ops_match_scalar_loops_in_linked_native_aot() {
    use stasis_compiler::backend::aot::AotProcess;
    use stasis_jit::{AotLinkConfig, AotTarget};
    use std::path::PathBuf;

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots());
    aot.upsert_file("memory.stasis", MEMORY_SOURCE);
    aot.upsert_file("main.stasis", ORACLE_SOURCE);
    aot.compile().expect("compile bulk byte oracle AOT");

    let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root");
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repository.join("target"));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let directory = target.join(format!("bulk-bytes-aot-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&directory).expect("create AOT directory");
    let deps = cargo_layout::cargo_deps_dir();
    let (import, runtime) = [&deps, deps.parent().expect("Cargo profile directory")]
        .into_iter()
        .find_map(|candidate| {
            let import = candidate.join("stasis_dynload.dll.lib");
            let runtime = candidate.join("stasis_dynload.dll");
            (import.is_file() && runtime.is_file()).then_some((import, runtime))
        })
        .expect("fresh dynload artifacts");
    fs::copy(runtime, directory.join("stasis_dynload.dll")).expect("copy dynload runtime");
    let linker = cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
        .map(|tool| tool.path().to_path_buf())
        .filter(|path| path.is_file())
        .expect("MSVC link.exe is required for linked AOT execution");
    for (function, must_succeed) in
        std::iter::once(("main", true)).chain(TRAPS.map(|name| (name, false)))
    {
        let executable = directory.join(format!("bulk_bytes_{function}.exe"));
        aot.link_executable_for_i32_noarg_function(
            function,
            &executable,
            &AotLinkConfig {
                linker_path: Some(linker.clone()),
                runtime_lib_paths: vec![import.clone()],
                target: AotTarget::Native,
            },
        )
        .expect("link bulk byte AOT executable");
        let status = Command::new(repository.join(".cargo/stasis-sign-and-run.cmd"))
            .arg(executable.file_name().expect("linked executable name"))
            .current_dir(&directory)
            .status()
            .expect("run linked AOT executable");
        if must_succeed {
            assert_eq!(status.code(), Some(0), "linked AOT oracle case id");
        } else {
            assert!(!status.success(), "linked AOT {function} must be fatal");
        }
    }
    let _ = fs::remove_dir_all(directory);
}
