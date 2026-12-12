#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

const MATH_SOURCE: &str = include_str!("../../../src/stdlib/math.stasis");

/// Returns 0 when every edge case holds, otherwise the number of the first
/// case that failed. Operands are typed locals so every backend evaluates the
/// same operations at run time.
const ORACLE_SOURCE: &str = r#"
import "math.stasis";

function main(): i32 {
    let sign_bit: i32 = -2147483647 - 1;
    let zero: f32 = 0.0;
    let one: f32 = 1.0;
    let minus_one: f32 = 0.0 - 1.0;
    let three: f32 = 3.0;
    let four: f32 = 4.0;
    let minus_four: f32 = 0.0 - 4.0;
    let five: f32 = 5.0;
    let negative_zero: f32 = zero * minus_one;
    let nan: f32 = zero / zero;

    if (f32_to_bits(negative_zero) != sign_bit) { return 1; }
    if (f32_to_bits(math_abs(negative_zero)) != 0) { return 2; }
    if (math_abs(minus_four) != four) { return 3; }
    let abs_nan: f32 = math_abs(nan);
    if (abs_nan == abs_nan) { return 4; }

    if (f32_to_bits(math_min(zero, negative_zero)) != sign_bit) { return 5; }
    if (f32_to_bits(math_min(negative_zero, zero)) != sign_bit) { return 6; }
    if (f32_to_bits(math_max(negative_zero, zero)) != 0) { return 7; }
    if (f32_to_bits(math_max(zero, negative_zero)) != 0) { return 8; }
    let min_nan: f32 = math_min(nan, one);
    if (min_nan == min_nan) { return 9; }
    let max_nan: f32 = math_max(one, nan);
    if (max_nan == max_nan) { return 10; }
    if (math_min(three, minus_four) != minus_four) { return 11; }
    if (math_max(three, minus_four) != three) { return 12; }

    if (math_clamp(five, zero, three) != three) { return 13; }
    if (math_clamp(five, three, zero) != three) { return 14; }
    if (f32_to_bits(math_clamp(negative_zero, minus_one, one)) != sign_bit) { return 15; }
    let clamp_nan: f32 = math_clamp(one, nan, three);
    if (clamp_nan == clamp_nan) { return 16; }

    let wide_zero: f64 = 0.0;
    let wide_one: f64 = 1.0;
    let wide_two: f64 = 2.0;
    let wide_four: f64 = 4.0;
    let wide_minus_one: f64 = wide_zero - wide_one;
    let wide_negative_zero: f64 = wide_zero * wide_minus_one;
    let wide_nan: f64 = wide_zero / wide_zero;
    let wide_infinity: f64 = wide_one / wide_zero;

    if (wide_one / wide_negative_zero > wide_zero) { return 20; }
    if (wide_one / math_abs(wide_negative_zero) < wide_zero) { return 21; }
    if (math_abs(wide_minus_one) != wide_one) { return 22; }
    if (wide_one / math_min(wide_zero, wide_negative_zero) > wide_zero) { return 23; }
    if (wide_one / math_min(wide_negative_zero, wide_zero) > wide_zero) { return 24; }
    if (wide_one / math_max(wide_negative_zero, wide_zero) < wide_zero) { return 25; }
    if (wide_one / math_max(wide_zero, wide_negative_zero) < wide_zero) { return 26; }
    let wide_min_nan: f64 = math_min(wide_one, wide_nan);
    if (wide_min_nan == wide_min_nan) { return 27; }
    let wide_max_nan: f64 = math_max(wide_nan, wide_one);
    if (wide_max_nan == wide_max_nan) { return 28; }

    if (math_sqrt(wide_four) != wide_two) { return 30; }
    let root: f64 = math_sqrt(wide_two);
    let square: f64 = root * root;
    let lower: f64 = 1.9999999999999;
    let upper: f64 = 2.0000000000001;
    if (square < lower || square > upper) { return 31; }
    if (wide_one / math_sqrt(wide_negative_zero) < wide_zero) { return 32; }
    if (math_sqrt(wide_minus_one) != wide_zero) { return 33; }
    if (math_sqrt(wide_infinity) != wide_infinity) { return 34; }
    if (math_sqrt(wide_zero - wide_infinity) != wide_zero) { return 35; }
    let root_nan: f64 = math_sqrt(wide_nan);
    if (root_nan == root_nan) { return 36; }

    let half: f32 = 0.5;
    let two: f32 = 2.0;
    let two_and_half: f32 = 2.5;
    let minus_half: f32 = zero - half;
    let minus_two: f32 = zero - two;
    let minus_three: f32 = zero - three;
    let minus_two_and_half: f32 = zero - two_and_half;
    if (math_floor(two_and_half) != two) { return 40; }
    if (math_floor(minus_two_and_half) != minus_three) { return 41; }
    if (math_ceil(two_and_half) != three) { return 42; }
    if (math_ceil(minus_two_and_half) != minus_two) { return 43; }
    if (f32_to_bits(math_floor(negative_zero)) != sign_bit) { return 44; }
    if (f32_to_bits(math_ceil(minus_half)) != sign_bit) { return 45; }
    let floor_nan: f32 = math_floor(nan);
    if (floor_nan == floor_nan) { return 46; }
    if (math_round(two_and_half) != three) { return 47; }
    if (math_round(minus_two_and_half) != minus_two) { return 48; }

    let wide_half: f64 = wide_one / wide_two;
    let wide_two_and_half: f64 = wide_two + wide_half;
    let wide_three: f64 = wide_two + wide_one;
    if (math_floor(wide_two_and_half) != wide_two) { return 50; }
    if (math_ceil(wide_two_and_half) != wide_three) { return 51; }
    if (math_floor(wide_zero - wide_two_and_half) != wide_zero - wide_three) { return 52; }
    if (math_ceil(wide_zero - wide_two_and_half) != wide_zero - wide_two) { return 53; }
    if (math_floor(wide_infinity) != wide_infinity) { return 54; }
    if (wide_one / math_ceil(wide_zero - wide_half) > wide_zero) { return 55; }
    let large: f64 = 4503599627370497.0;
    if (math_floor(large) != large) { return 56; }
    let wide_floor_nan: f64 = math_ceil(wide_nan);
    if (wide_floor_nan == wide_floor_nan) { return 57; }

    // The two scaling loops in ln should stop at their respective boundaries.
    let scale: f64 = 18446744073709551616.0;
    let huge: f64 = scale * scale * wide_two;
    let ln_two: f64 = 0.6931471805599453;
    let tolerance: f64 = 0.000000000001;
    if (math_ln(wide_one) != wide_zero) { return 60; }
    if (!(math_abs(math_ln(scale) - 64.0 * ln_two) < tolerance)) { return 61; }
    if (!(math_abs(math_ln(wide_one / scale) + 64.0 * ln_two) < tolerance)) { return 62; }
    if (!(math_abs(math_ln(huge) - 129.0 * ln_two) < tolerance)) { return 63; }
    if (!(math_abs(math_ln(wide_one / huge) + 129.0 * ln_two) < tolerance)) { return 64; }
    let smallest: f64 = wide_one;
    let index: i32 = 0;
    for (index = 0; index < 1074; index = index + 1) {
        smallest = smallest / wide_two;
    }
    if (!(math_abs(math_ln(smallest) + 744.4400719213812) < tolerance)) { return 65; }
    if (math_ln(wide_negative_zero) != wide_zero - wide_infinity) { return 66; }
    if (math_ln(wide_infinity) != wide_infinity) { return 67; }
    let invalid_ln: f64 = math_ln(wide_minus_one);
    if (invalid_ln == invalid_ln) { return 68; }
    return 0;
}
"#;

const DIRECT_SOURCE: &str = r#"
function pick(a: f32, b: f32, c: f64): f64 {
    let low: f32 = f32_min(a, b);
    let high: f32 = f32_max(a, b);
    let size: f32 = f32_abs(low - high);
    let wide: f64 = f64_ceil(f64_floor(f64_sqrt(f64_abs(c))));
    let rounded: f32 = f32_floor(f32_ceil(low));
    if (size > rounded) {
        return f64_max(wide, f64_min(c, wide));
    }
    return wide;
}

function main(): i32 {
    return 0;
}
"#;

fn compile_oracle() -> (JitProcess, AotProcess, WasmProcess) {
    let roots = vec!["main".to_string()];

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file("math.stasis", MATH_SOURCE);
    jit.upsert_file("main.stasis", ORACLE_SOURCE);
    jit.compile().expect("compile math intrinsic oracle JIT");

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file("math.stasis", MATH_SOURCE);
    aot.upsert_file("main.stasis", ORACLE_SOURCE);
    aot.compile()
        .expect("compile math intrinsic oracle native AOT");

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file("math.stasis", MATH_SOURCE);
    wasm.upsert_file("main.stasis", ORACLE_SOURCE);
    wasm.compile()
        .expect("compile math intrinsic oracle WebAssembly");

    (jit, aot, wasm)
}

#[test]
fn math_instruction_intrinsics_agree_in_jit_linked_native_aot_and_node_wasm() {
    let (jit, aot, wasm) = compile_oracle();
    assert_eq!(
        jit.execute_i32_noarg_by_name("main"),
        Ok(0),
        "math intrinsic oracle case id"
    );

    #[cfg(windows)]
    run_linked_native_aot(&aot);
    #[cfg(not(windows))]
    let _ = aot;

    run_node_wasm(&wasm);
}

#[test]
fn math_instruction_intrinsics_lower_to_single_instructions() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string(), "pick".to_string()]);
    jit.upsert_file("main.stasis", DIRECT_SOURCE);
    jit.compile().expect("compile direct intrinsic calls");
    let clif = jit.clif_for_function_name("pick").expect("pick CLIF");
    for instruction in ["fmin", "fmax", "fabs", "sqrt", "floor", "ceil"] {
        assert!(
            clif.contains(instruction),
            "missing {instruction} in:\n{clif}"
        );
    }
    assert!(
        !clif.contains("call fn"),
        "a math built-in became a call:\n{clif}"
    );
}

/// A one-expression `@inline` function whose call converts between a narrow
/// unsigned lane and `i32` must keep that conversion in every backend.
const WIDENING_SOURCE: &str = r#"
global bytes: u8[4];

function @inline widen(value: u8): i32 {
    return value;
}

function main(): i32 {
    bytes[1] = 3;
    let total: i32 = 800;
    if (widen(bytes[1]) == total / 256) {
        return 0;
    }
    return 1;
}
"#;

#[test]
fn inline_function_keeps_the_conversion_its_call_performs() {
    let roots = vec!["main".to_string()];
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file("main.stasis", WIDENING_SOURCE);
    jit.compile().expect("compile widening fixture in JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(0));

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file("main.stasis", WIDENING_SOURCE);
    wasm.compile()
        .expect("compile widening fixture in WebAssembly");

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file("main.stasis", WIDENING_SOURCE);
    aot.compile()
        .expect("compile widening fixture in native AOT");
}

#[test]
fn math_instruction_intrinsics_reject_wrong_lanes_and_counts() {
    for (source, expected) in [
        (
            "function main(): i32 { let value: f32 = 1.0; let wide: f64 = f64_abs(value); return 0; }\n",
            "f64_abs",
        ),
        (
            "function main(): i32 { let value: f32 = 1.0; let low: f32 = f32_min(value); return 0; }\n",
            "f32_min",
        ),
    ] {
        let mut jit = JitProcess::new();
        jit.upsert_file("main.stasis", source);
        let error = format!("{:?}", jit.compile().expect_err("bad intrinsic call"));
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

fn run_node_wasm(wasm: &WasmProcess) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_math_intrinsic_{}_{}.wasm",
        std::process::id(),
        stamp
    ));
    fs::write(&path, wasm.module_bytes()).expect("write math intrinsic Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports=WebAssembly.Module.imports(m);if(imports.length!==0){throw new Error('unexpected imports: '+JSON.stringify(imports))}const i=new WebAssembly.Instance(m,{});process.stdout.write(String(i.exports.main()));",
        ])
        .arg(&path)
        .output()
        .expect("run Node Wasm math intrinsic oracle");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "0",
        "math intrinsic oracle case id"
    );
}

#[cfg(windows)]
fn repository_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

#[cfg(windows)]
fn linker_path() -> std::path::PathBuf {
    cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
        .map(|tool| tool.path().to_path_buf())
        .filter(|path| path.is_file())
        .expect("MSVC link.exe is required for linked math intrinsic AOT execution")
}

#[cfg(windows)]
fn run_linked_native_aot(aot: &AotProcess) {
    use stasis_jit::{AotLinkConfig, AotTarget};
    use std::path::PathBuf;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root().join("target"));
    let directory = target.join(format!("math-intrinsic-aot-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&directory).expect("create math intrinsic AOT directory");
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
    let executable = directory.join("math_intrinsic_aot.exe");
    aot.link_executable_for_i32_noarg_function(
        "main",
        &executable,
        &AotLinkConfig {
            linker_path: Some(linker_path()),
            runtime_lib_paths: vec![import],
            target: AotTarget::Native,
        },
    )
    .expect("link math intrinsic AOT executable");
    let status = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
        .arg(executable.file_name().expect("linked executable name"))
        .current_dir(&directory)
        .status()
        .expect("run linked math intrinsic AOT executable");
    let _ = fs::remove_dir_all(directory);
    assert_eq!(
        status.code(),
        Some(0),
        "linked AOT math intrinsic oracle case id"
    );
}
