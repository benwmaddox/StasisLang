//! Indexes the range pass proves through `&&`, `||` and struct parameters run
//! unchecked, so every access the pass cannot prove must still trap fatally in
//! JIT, linked AOT and Wasm.

#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
#[cfg(windows)]
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURE_PATH: &str = "tests/fixtures/range_short_circuit/main.stasis";
const FIXTURE: &str = include_str!("../../../tests/fixtures/range_short_circuit/main.stasis");
const TRAPS: &[&str] = &[
    "trap_guarded_upper",
    "trap_either_negative",
    "trap_param_upper",
    "trap_param_negative",
    "trap_param_reuse_upper",
];
// guarded 396 + either 36 + life_of 360 + life_twice 720 + total_life 360 - 2.
const EXPECTED: i32 = 1870;
const TRAP_CHILD: &str = "STASIS_RANGE_SHORT_CIRCUIT_TRAP_CHILD";
#[cfg(windows)]
const WINDOWS_ILLEGAL_INSTRUCTION: i32 = 0xC000001D_u32 as i32;

#[cfg(windows)]
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn required_roots() -> Vec<String> {
    ["main", "render"]
        .into_iter()
        .chain(TRAPS.iter().copied())
        .map(str::to_string)
        .collect()
}

#[test]
fn unproven_short_circuit_and_struct_parameter_indexes_trap_in_jit_aot_and_wasm() {
    let roots = required_roots();

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file(FIXTURE_PATH, FIXTURE);
    jit.compile().expect("compile short-circuit JIT fixture");
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy();
        jit.execute_i32_noarg_by_name(&function)
            .unwrap_or_else(|error| panic!("execute JIT trap child {function}: {error}"));
        panic!("JIT trap child {function} returned without a fatal bounds trap");
    }
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(EXPECTED));
    for function in TRAPS {
        run_isolated_jit_trap(function);
    }

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file(FIXTURE_PATH, FIXTURE);
    aot.compile().expect("compile short-circuit AOT fixture");
    #[cfg(windows)]
    run_linked_aot(&aot);

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file(FIXTURE_PATH, FIXTURE);
    wasm.compile().expect("compile short-circuit Wasm fixture");
    let wasm_path = std::env::temp_dir().join(format!(
        "stasis_range_short_circuit_{}_{}.wasm",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    fs::write(&wasm_path, wasm.module_bytes()).expect("write short-circuit Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance})=>{const e=instance.exports;const traps=(selector)=>{try{e.render(Number(selector));return false}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;return true}};process.stdout.write([e.main(),...process.argv.slice(2).map(traps)].join(','))}).catch(error=>{console.error(error);process.exit(1)})",
        ])
        .arg(&wasm_path)
        .args((0..TRAPS.len()).map(|selector| selector.to_string()))
        .output()
        .expect("execute short-circuit Wasm module");
    let _ = fs::remove_file(wasm_path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{EXPECTED},true,true,true,true,true")
    );
}

#[cfg(windows)]
fn linker_path() -> PathBuf {
    cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
        .map(|tool| tool.path().to_path_buf())
        .filter(|path| path.is_file())
        .expect("MSVC link.exe is required for linked short-circuit AOT execution")
}

#[cfg(windows)]
fn run_linked_aot(aot: &AotProcess) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root().join("target"));
    let directory = target.join(format!(
        "range-short-circuit-aot-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("create short-circuit AOT directory");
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
    let config = AotLinkConfig {
        linker_path: Some(linker_path()),
        runtime_lib_paths: vec![import],
        target: AotTarget::Native,
    };
    let cases =
        std::iter::once(("main", Some(EXPECTED))).chain(TRAPS.iter().map(|name| (*name, None)));
    for (function, expected) in cases {
        let executable = directory.join(format!("range_short_circuit_{function}.exe"));
        aot.link_executable_for_i32_noarg_function(function, &executable, &config)
            .unwrap_or_else(|error| panic!("link short-circuit AOT {function}: {error}"));
        let status = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
            .arg(executable.file_name().expect("linked executable name"))
            .current_dir(&directory)
            .status()
            .unwrap_or_else(|error| panic!("run linked short-circuit AOT {function}: {error}"));
        let expected = expected.unwrap_or(WINDOWS_ILLEGAL_INSTRUCTION);
        assert_eq!(status.code(), Some(expected), "linked AOT {function}");
    }
    let _ = fs::remove_dir_all(directory);
}

fn run_isolated_jit_trap(function: &str) {
    let executable = std::env::current_exe().expect("test executable");
    let test_name = "unproven_short_circuit_and_struct_parameter_indexes_trap_in_jit_aot_and_wasm";
    #[cfg(windows)]
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Add-Type 'using System; using System.Runtime.InteropServices; public static class StasisTrapMode {{ [DllImport(\"kernel32.dll\")] public static extern uint SetErrorMode(uint mode); }}'; [StasisTrapMode]::SetErrorMode(3) | Out-Null; & $env:STASIS_RANGE_TEST_EXE --exact {test_name} --nocapture; exit $LASTEXITCODE"),
        ])
        .env("STASIS_RANGE_TEST_EXE", &executable)
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated short-circuit JIT trap child");
    #[cfg(not(windows))]
    let output = Command::new(executable)
        .args(["--exact", test_name, "--nocapture"])
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated short-circuit JIT trap child");
    #[cfg(windows)]
    assert_eq!(
        output.status.code(),
        Some(WINDOWS_ILLEGAL_INSTRUCTION),
        "JIT {function} must keep its fatal bounds trap; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            output.status.signal(),
            Some(4),
            "JIT {function} bounds trap"
        );
    }
}
