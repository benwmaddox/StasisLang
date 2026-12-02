//! The `i64` lane: 64-bit signed integers as locals, parameters and returns.
//!
//! The same oracle runs in the native JIT, in linked native AOT (Windows) and
//! in Node as WebAssembly, so a 32-bit truncation anywhere shows up as a case
//! number. Storage (globals, fields, arrays, constants, externs) is rejected.

#[path = "support/cargo_layout.rs"]
#[cfg(windows)]
mod cargo_layout;

use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

/// `main` returns 0 when every case holds, otherwise the failing case number.
const ORACLE_SOURCE: &str = r#"
function widen(value: i32): i64 {
    return i32_to_i64(value);
}

function @inline double_it(value: i64): i64 {
    return value * 2;
}

// Not inlined: it calls itself, and the sum passes 2^32.
function weighted_sum(n: i64): i64 {
    if (n == 0) {
        return 0;
    }
    return n * 10000000 + weighted_sum(n - 1);
}

function @inline wide_constant(): i64 {
    return 4294967296;
}

function pack(address: i32, length: i32): i64 {
    return (i32_to_i64(address) << 32) | (i32_to_i64(length) & 4294967295);
}

function pick(flag: bool, a: i64, b: i64): i64 {
    if (flag) {
        return a;
    }
    return b;
}

function main(): i32 {
    // Nothing is truncated to 32 bits.
    let two32: i64 = 4294967296;
    if (two32 == 0) { return 1; }
    if (two32 <= 1) { return 2; }
    if (two32 + 5 <= two32) { return 3; }
    if (i64_to_i32(two32 + 5) != 5) { return 4; }
    if (i64_to_i32(two32) != 0) { return 5; }
    if (i64_to_i32(two32 - 1) != -1) { return 6; }

    // Conversions: sign extension from i32, zero extension from u32.
    if (widen(-1) != -1) { return 7; }
    if (widen(2147483647) + 1 != 2147483648) { return 8; }
    let top: u32 = 4294967295;
    if (u32_to_i64(top) != 4294967295) { return 9; }
    if (u32_to_i64(top) <= 0) { return 10; }
    let lowest: i32 = -2147483647 - 1;
    if (widen(lowest) != -2147483648) { return 11; }

    // Two's complement wrap at the ends of the range.
    let most: i64 = 9223372036854775807;
    let least: i64 = -9223372036854775807 - 1;
    if (most + 1 != least) { return 12; }
    if (least - 1 != most) { return 13; }
    if (most * 2 != -2) { return 14; }
    if (least * -1 != least) { return 15; }
    if (-least != least) { return 16; }
    if (least >= most) { return 17; }
    if (!(least < 0 && most > 0)) { return 18; }

    // Division and remainder round toward zero.
    let seven: i64 = 7;
    if (-seven / 2 != -3) { return 19; }
    if (-seven % 2 != -1) { return 20; }
    if (seven / -2 != -3) { return 21; }
    if (seven % -2 != 1) { return 22; }
    let eight: i64 = 8589934592;
    if (eight / two32 != 2) { return 23; }
    if ((eight + 5) % two32 != 5) { return 24; }

    // Shifts: logical left, arithmetic right, counts taken modulo 64.
    let one: i64 = 1;
    if ((one << 62) != 4611686018427387904) { return 25; }
    if ((one << 63) != least) { return 26; }
    if ((one << 32) != two32) { return 27; }
    let negative: i64 = -8;
    if ((negative >> 1) != -4) { return 29; }
    if ((negative >> 63) != -1) { return 30; }
    if ((least >> 63) != -1) { return 31; }
    if ((most >> 62) != 1) { return 32; }
    let count: i32 = 0;
    if ((one << count) != 1) { return 33; }
    count = 31;
    if ((one << count) != 2147483648) { return 34; }
    count = 32;
    if ((one << count) != two32) { return 35; }
    count = 64;
    if ((one << count) != 1) { return 36; }
    count = 65;
    if ((one << count) != 2) { return 37; }
    let wide: i64 = 4294967301;
    if ((wide >> 32) != 1) { return 38; }
    if ((wide >> 0) != wide) { return 39; }

    // Bitwise operators.
    let pattern: i64 = 1311768467294899695;
    if ((pattern & 4294967295) != 2427178479) { return 40; }
    if ((pattern | 0) != pattern) { return 41; }
    if ((pattern ^ pattern) != 0) { return 42; }
    let zero: i64 = 0;
    if (~zero != -1) { return 44; }
    if ((~pattern & pattern) != 0) { return 45; }
    if (((pattern >> 32) & 4294967295) != 305419896) { return 46; }

    // Compound assignment.
    let total: i64 = 4294967296;
    total += 4294967296;
    if (total != 8589934592) { return 47; }
    total -= 1;
    if (total != 8589934591) { return 48; }
    total *= 4;
    if (total != 34359738364) { return 49; }
    total /= 4;
    if (total != 8589934591) { return 50; }
    total %= 4294967296;
    if (total != 4294967295) { return 51; }

    // Calls, inlined and not, carry all 64 bits.
    if (double_it(4294967296) != 8589934592) { return 52; }
    if (weighted_sum(1) != 10000000) { return 53; }
    if (weighted_sum(100) != 50500000000) { return 54; }
    if (pick(true, two32, 1) != two32) { return 55; }
    if (pick(false, two32, 1) != 1) { return 56; }

    // The packed (address, length) pair of the challenge's `render`.
    let packed: i64 = pack(589808, 4);
    if (packed != 2533206070919172) { return 57; }
    if (i64_to_i32(packed) != 4) { return 58; }
    if (i64_to_i32(packed >> 32) != 589808) { return 59; }
    let high: i64 = pack(-1, 5);
    if (high >= 0) { return 60; }
    if (i64_to_i32(high >> 32) != -1) { return 61; }
    if (i64_to_i32(high) != 5) { return 62; }

    // Literals alone: shifts and arithmetic on them take the i64 lane.
    let shifted: i64 = 1 << 40;
    if (shifted != 1099511627776) { return 63; }
    let folded: i64 = 3000000000 * 3;
    if (folded != 9000000000) { return 64; }
    let negative_wide: i64 = -4294967296;
    if (negative_wide + two32 != 0) { return 65; }
    if (4294967296 != two32) { return 66; }
    if (!(5 < two32)) { return 67; }
    if (-1 > two32) { return 68; }
    if (wide_constant() != two32) { return 69; }
    if (wide_constant() + 1 != 4294967297) { return 70; }
    return 0;
}

function @host_export(trap_divide_by_zero) trap_divide_by_zero(): i32 {
    let zero: i64 = 0;
    let one: i64 = 1;
    return i64_to_i32(one / zero);
}

function @host_export(trap_remainder_by_zero) trap_remainder_by_zero(): i32 {
    let zero: i64 = 0;
    let one: i64 = 1;
    return i64_to_i32(one % zero);
}

function @host_export(trap_least_over_minus_one) trap_least_over_minus_one(): i32 {
    let least: i64 = -9223372036854775807 - 1;
    let minus_one: i64 = -1;
    return i64_to_i32(least / minus_one);
}
"#;

const TRAPS: [&str; 3] = [
    "trap_divide_by_zero",
    "trap_remainder_by_zero",
    "trap_least_over_minus_one",
];
const TRAP_CHILD: &str = "STASIS_I64_TRAP_CHILD";

fn roots() -> Vec<String> {
    std::iter::once("main")
        .chain(TRAPS)
        .map(str::to_string)
        .collect()
}

fn compile_jit(source: &str, roots: &[String]) -> Result<JitProcess, String> {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(roots);
    jit.upsert_file("main.stasis", source);
    jit.compile().map_err(|error| format!("{error:?}"))?;
    Ok(jit)
}

#[test]
fn i64_arithmetic_matches_in_jit() {
    let jit = compile_jit(ORACLE_SOURCE, &roots()).expect("compile i64 oracle JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(0), "case id");
}

#[test]
fn i64_division_traps_are_fatal_in_jit() {
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy().into_owned();
        let jit = compile_jit(ORACLE_SOURCE, &roots()).expect("compile i64 oracle JIT");
        let _ = jit.execute_i32_noarg_by_name(&function);
        // Reaching here means the division did not trap.
        std::process::exit(0);
    }
    for function in TRAPS {
        let output = Command::new(std::env::current_exe().expect("test executable"))
            .args(["i64_division_traps_are_fatal_in_jit", "--exact"])
            .env(TRAP_CHILD, function)
            .output()
            .expect("run isolated trap child");
        assert!(
            !output.status.success()
                && !String::from_utf8_lossy(&output.stderr).contains("panicked"),
            "{function} must trap; stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn i64_arithmetic_matches_in_node_wasm() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots());
    wasm.upsert_file("main.stasis", ORACLE_SOURCE);
    wasm.compile().expect("compile i64 oracle Wasm");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("stasis_i64_{}_{stamp}.wasm", std::process::id()));
    fs::write(&path, wasm.module_bytes()).expect("write i64 Wasm module");
    let script = "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));if(WebAssembly.Module.imports(m).length!==0){throw new Error('unexpected imports')}const e=new WebAssembly.Instance(m,{}).exports;const out=['main='+e.main()];for(const name of process.argv.slice(2)){try{e['stasis_host_v1_'+name]();out.push(name+' returned')}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;out.push('trapped')}}process.stdout.write(out.join(','));";
    let output = Command::new("node")
        .args(["-e", script])
        .arg(&path)
        .args(TRAPS)
        .output()
        .expect("run Node i64 oracle");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("main=0,{}", ["trapped"; 3].join(","))
    );
}

#[cfg(windows)]
#[test]
fn i64_arithmetic_matches_in_linked_native_aot() {
    use stasis_compiler::backend::aot::AotProcess;
    use stasis_jit::{AotLinkConfig, AotTarget};
    use std::path::PathBuf;

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots());
    aot.upsert_file("main.stasis", ORACLE_SOURCE);
    aot.compile().expect("compile i64 oracle AOT");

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
    let directory = target.join(format!("i64-aot-{}-{stamp}", std::process::id()));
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
        let executable = directory.join(format!("i64_{function}.exe"));
        aot.link_executable_for_i32_noarg_function(
            function,
            &executable,
            &AotLinkConfig {
                linker_path: Some(linker.clone()),
                runtime_lib_paths: vec![import.clone()],
                target: AotTarget::Native,
            },
        )
        .expect("link i64 AOT executable");
        let status = Command::new(repository.join(".cargo/stasis-sign-and-run.cmd"))
            .arg(executable.file_name().expect("linked executable name"))
            .current_dir(&directory)
            .status()
            .expect("run linked AOT executable");
        if must_succeed {
            assert_eq!(status.code(), Some(0), "linked AOT oracle case id");
        } else {
            assert!(!status.success(), "linked AOT {function} must trap");
        }
    }
    let _ = fs::remove_dir_all(directory);
}

/// Forms the first slice rejects, each with a diagnostic naming `i64`.
const REJECTED: [(&str, &str); 16] = [
    (
        "global narrow: u8; function main(): i32 { narrow = 1 + -5000000000; return 0; }",
        "integer literal",
    ),
    (
        "global wide: i32; function main(): i32 { wide = 7 + -5000000000; return wide; }",
        "integer literal",
    ),
    (
        "global total: i64; function main(): i32 { return 0; }",
        "i64",
    ),
    (
        "struct Pair { value: i64; } global pair: Pair; function main(): i32 { return 0; }",
        "i64",
    ),
    (
        "global values: i64[4]; function main(): i32 { return 0; }",
        "i64",
    ),
    (
        "const LIMIT: i64 = 5; function main(): i32 { return 0; }",
        "i64",
    ),
    (
        "extern function host_value(value: i64): i32; function main(): i32 { return host_value(1); }",
        "i64",
    ),
    (
        "extern function host_value(): i64; function main(): i32 { return 0; }",
        "i64",
    ),
    (
        "function main(): i32 { let a: i64 = 1; let b: i32 = 2; let c: i64 = a + b; return 0; }",
        "i64",
    ),
    (
        "function main(): i32 { let a: i64 = 1; let b: i32 = 2; if (a == b) { return 1; } return 0; }",
        "i64",
    ),
    (
        "function main(): i32 { let a: i64 = 1; let b: i32 = a; return b; }",
        "i64",
    ),
    (
        "function main(): i32 { let b: i32 = 1; let a: i64 = b; return 0; }",
        "i64",
    ),
    (
        "function value(): i64 { return 1; } function main(): i32 { return value(); }",
        "i64",
    ),
    (
        "global data: u8[4]; function main(): i32 { let index: i64 = 1; return data[index]; }",
        "i64",
    ),
    (
        "function main(): i32 { let a: i64 = 1.5; return 0; }",
        "i64",
    ),
    (
        "function main(): i32 { let a: i64 = 9223372036854775808; return 0; }",
        "9223372036854775808",
    ),
];

#[test]
fn i64_storage_and_implicit_mixing_are_rejected() {
    for (source, expected) in REJECTED {
        let error = compile_jit(source, &["main".to_string()])
            .err()
            .unwrap_or_else(|| panic!("must be rejected: {source}"));
        assert!(error.contains(expected), "{source}\n=> {error}");
        let mut wasm = WasmProcess::new();
        wasm.set_required_emit_roots(&["main".to_string()]);
        wasm.upsert_file("main.stasis", source);
        let error = wasm
            .compile()
            .err()
            .map(|error| format!("{error:?}"))
            .unwrap_or_else(|| panic!("Wasm must reject: {source}"));
        assert!(error.contains(expected), "{source}\n=> {error}");
    }
}
