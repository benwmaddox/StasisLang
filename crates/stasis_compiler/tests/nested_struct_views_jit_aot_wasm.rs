#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
#[cfg(windows)]
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;

const FIXTURE_PATH: &str = "tests/fixtures/nested_struct_views/main.stasis";
const FIXTURE: &str = include_str!("../../../tests/fixtures/nested_struct_views/main.stasis");
// Before nested struct views, the JIT rejected this with `unknown local struct field path 'self.sky'`.
const STDLIB_FIXTURE_PATH: &str = "tests/fixtures/nested_struct_views/stdlib_sprites.stasis";
const STDLIB_FIXTURE: &str =
    include_str!("../../../tests/fixtures/nested_struct_views/stdlib_sprites.stasis");
const ROOTS: &[&str] = &["main", "trap_negative", "trap_upper", "trap_member"];
const TRAP_CHILD: &str = "STASIS_NESTED_STRUCT_TRAP_CHILD";
const EXPECTED: i32 = 42;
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
    ROOTS.iter().map(|root| (*root).to_string()).collect()
}

#[cfg(windows)]
fn linker_path() -> PathBuf {
    cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
        .map(|tool| tool.path().to_path_buf())
        .filter(|path| path.is_file())
        .expect("MSVC link.exe is required for linked nested-struct AOT execution")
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
        "nested-struct-indexing-aot-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("create nested-struct AOT directory");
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
    for (function, expected) in [
        ("main", Some(EXPECTED)),
        ("trap_negative", None),
        ("trap_upper", None),
        ("trap_member", None),
    ] {
        let executable = directory.join(format!("nested_struct_{function}.exe"));
        aot.link_executable_for_i32_noarg_function(function, &executable, &config)
            .unwrap_or_else(|error| panic!("link nested-struct AOT {function}: {error}"));
        let status = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
            .arg(executable.file_name().expect("linked executable name"))
            .current_dir(&directory)
            .status()
            .unwrap_or_else(|error| panic!("run linked nested-struct AOT {function}: {error}"));
        if let Some(expected) = expected {
            assert_eq!(status.code(), Some(expected), "linked AOT result parity");
        } else {
            assert_eq!(
                status.code(),
                Some(WINDOWS_ILLEGAL_INSTRUCTION),
                "linked AOT {function} must preserve the fatal bounds trap"
            );
        }
    }
    let _ = fs::remove_dir_all(directory);
}

fn run_isolated_jit_trap(function: &str) {
    let executable = std::env::current_exe().expect("test executable");
    #[cfg(windows)]
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "Add-Type 'using System; using System.Runtime.InteropServices; public static class StasisNestedStructTrapMode { [DllImport(\"kernel32.dll\")] public static extern uint SetErrorMode(uint mode); }'; [StasisNestedStructTrapMode]::SetErrorMode(3) | Out-Null; & $env:STASIS_NESTED_STRUCT_TEST_EXE --exact nested_struct_views_match_jit_linked_aot_and_executable_wasm --nocapture; exit $LASTEXITCODE",
        ])
        .env("STASIS_NESTED_STRUCT_TEST_EXE", &executable)
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated nested-struct JIT trap child");
    #[cfg(not(windows))]
    let output = Command::new(executable)
        .args([
            "--exact",
            "nested_struct_views_match_jit_linked_aot_and_executable_wasm",
            "--nocapture",
        ])
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated nested-struct JIT trap child");
    #[cfg(windows)]
    assert_eq!(
        output.status.code(),
        Some(WINDOWS_ILLEGAL_INSTRUCTION),
        "JIT {function} must preserve the fatal bounds trap; stdout={} stderr={}",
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

#[test]
fn nested_struct_views_match_jit_linked_aot_and_executable_wasm() {
    let roots = required_roots();

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file(FIXTURE_PATH, FIXTURE);
    jit.compile().expect("compile nested-struct JIT fixture");
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy();
        jit.execute_i32_noarg_by_name(&function)
            .unwrap_or_else(|error| {
                panic!("execute JIT nested-struct trap child {function}: {error}")
            });
        panic!("JIT nested-struct trap child {function} returned without trapping");
    }
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(EXPECTED));
    for function in ["trap_negative", "trap_upper", "trap_member"] {
        run_isolated_jit_trap(function);
    }

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file(FIXTURE_PATH, FIXTURE);
    aot.compile()
        .expect("compile nested-struct native AOT fixture");
    #[cfg(windows)]
    run_linked_aot(&aot);

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file(FIXTURE_PATH, FIXTURE);
    wasm.compile().expect("compile nested-struct Wasm fixture");
    let wasm_path = std::env::temp_dir().join(format!(
        "stasis_nested_struct_{}_{}.wasm",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    fs::write(&wasm_path, wasm.module_bytes()).expect("write nested-struct Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance})=>{const e=instance.exports;const trap=(name)=>{try{e['stasis_host_v1_'+name]();return false}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;return true}};process.stdout.write([e.main(),trap('trap_negative'),trap('trap_upper'),trap('trap_member')].join(','))}).catch(error=>{console.error(error);process.exit(1)})",
        ])
        .arg(&wasm_path)
        .output()
        .expect("execute nested-struct Wasm module");
    let _ = fs::remove_file(wasm_path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "42,true,true,true");
}

struct RecorderReset(std::path::PathBuf);

impl Drop for RecorderReset {
    fn drop(&mut self) {
        std::env::remove_var(stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV);
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn stdlib_sprites_load_through_nested_struct_fields() {
    let recording = std::env::temp_dir().join(format!(
        "stasis_nested_struct_assets_{}.tsv",
        std::process::id()
    ));
    let _ = fs::remove_file(&recording);
    // Records sprite loads instead of opening a window.
    std::env::set_var(stasis_dynload::ASSET_EXTERN_SEAM_EVIDENCE_ENV, &recording);
    let _reset = RecorderReset(recording.clone());

    let mut jit = JitProcess::new();
    jit.set_project_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy(),
    )
    .expect("set JIT project root");
    jit.upsert_file(STDLIB_FIXTURE_PATH, STDLIB_FIXTURE);
    jit.compile().expect("compile stdlib sprite JIT fixture");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(42));
    let loads = fs::read_to_string(&recording).expect("recorded sprite loads");
    assert_eq!(loads.matches("\tload_sprite\t").count(), 4, "{loads}");
    let _ = fs::remove_file(&recording);

    let mut aot = AotProcess::new();
    aot.set_project_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy(),
    )
    .expect("set AOT project root");
    aot.upsert_file(STDLIB_FIXTURE_PATH, STDLIB_FIXTURE);
    aot.compile().expect("compile stdlib sprite AOT fixture");

    let mut wasm = WasmProcess::new();
    wasm.set_project_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy(),
    )
    .expect("set Wasm project root");
    wasm.upsert_file(STDLIB_FIXTURE_PATH, STDLIB_FIXTURE);
    wasm.compile().expect("compile stdlib sprite Wasm fixture");
}
