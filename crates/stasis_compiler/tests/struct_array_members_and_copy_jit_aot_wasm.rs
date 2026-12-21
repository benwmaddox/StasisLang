#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
#[cfg(windows)]
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURE_PATH: &str = "tests/fixtures/struct_array_members_and_copy/main.stasis";
const FIXTURE: &str =
    include_str!("../../../tests/fixtures/struct_array_members_and_copy/main.stasis");
const EXPECTED: i32 = 42;
const TRAP_CHILD: &str = "STASIS_STRUCT_COPY_TRAP_CHILD";
const COPY_TEST: &str = "whole_struct_copies_between_views_match_across_backends";
const ALIAS_TEST: &str = "local_aliases_of_arrays_of_structs_match_across_backends";
#[cfg(windows)]
const WINDOWS_ILLEGAL_INSTRUCTION: i32 = 0xC000001D_u32 as i32;

#[cfg(windows)]
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn unique(label: &str) -> String {
    format!(
        "stasis_{label}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    )
}

#[cfg(windows)]
fn run_linked_aot(aot: &AotProcess, runs: &[(&str, bool)]) {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root().join("target"));
    let directory = target.join(unique("struct_copy_aot"));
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
    let config = AotLinkConfig {
        linker_path: Some(
            cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
                .map(|tool| tool.path().to_path_buf())
                .filter(|path| path.is_file())
                .expect("MSVC link.exe is required for linked AOT execution"),
        ),
        runtime_lib_paths: vec![import],
        target: AotTarget::Native,
    };
    for (function, traps) in runs {
        let executable = directory.join(format!("{function}.exe"));
        aot.link_executable_for_i32_noarg_function(function, &executable, &config)
            .unwrap_or_else(|error| panic!("link AOT {function}: {error}"));
        let status = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
            .arg(executable.file_name().expect("linked executable name"))
            .current_dir(&directory)
            .status()
            .unwrap_or_else(|error| panic!("run linked AOT {function}: {error}"));
        let expected = if *traps {
            WINDOWS_ILLEGAL_INSTRUCTION
        } else {
            EXPECTED
        };
        assert_eq!(status.code(), Some(expected), "linked AOT {function}");
    }
    let _ = fs::remove_dir_all(directory);
}

fn run_wasm(wasm: &WasmProcess, runs: &[(&str, bool)]) {
    let path = std::env::temp_dir().join(format!("{}.wasm", unique("struct_copy")));
    fs::write(&path, wasm.module_bytes()).expect("write Wasm module");
    for (function, traps) in runs {
        let export = format!("stasis_host_v1_{function}");
        let output = Command::new("node")
            .args([
                "-e",
                "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance})=>{let result;try{result=String(instance.exports[process.argv[2]]())}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;result='trap'}process.stdout.write(result)}).catch(error=>{console.error(error);process.exit(1)})",
            ])
            .arg(&path)
            .arg(&export)
            .output()
            .expect("execute Wasm module");
        assert!(
            output.status.success(),
            "Node failed for {function}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let expected = if *traps {
            "trap".to_string()
        } else {
            EXPECTED.to_string()
        };
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "Wasm {function}"
        );
    }
    let _ = fs::remove_file(path);
}

#[cfg(windows)]
fn assert_jit_traps(test: &str, function: &str) {
    let executable = std::env::current_exe().expect("test executable");
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Add-Type 'using System; using System.Runtime.InteropServices; public static class StasisCopyTrapMode {{ [DllImport(\"kernel32.dll\")] public static extern uint SetErrorMode(uint mode); }}'; [StasisCopyTrapMode]::SetErrorMode(3) | Out-Null; & $env:STASIS_STRUCT_COPY_TEST_EXE --exact {test} --nocapture; exit $LASTEXITCODE"),
        ])
        .env("STASIS_STRUCT_COPY_TEST_EXE", &executable)
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated JIT trap child");
    assert_eq!(
        output.status.code(),
        Some(WINDOWS_ILLEGAL_INSTRUCTION),
        "JIT {function} must trap; stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn assert_jit_traps(test: &str, function: &str) {
    use std::os::unix::process::ExitStatusExt;
    let output = Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", test, "--nocapture"])
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated JIT trap child");
    assert_eq!(output.status.signal(), Some(4), "JIT {function} must trap");
}

/// Compiles the fixture with `root` and `traps` in all three backends, then
/// runs each of them.
fn check_backends(test: &str, root: &str, traps: &[&str]) {
    let roots: Vec<String> = std::iter::once(root)
        .chain(traps.iter().copied())
        .map(str::to_string)
        .collect();

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file(FIXTURE_PATH, FIXTURE);
    let jit_compiled = jit.compile().map(|_| ());
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy();
        jit_compiled.expect("compile JIT trap child");
        let _ = jit.execute_i32_noarg_by_name(&function);
        panic!("JIT trap child {function} returned without trapping");
    }

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file(FIXTURE_PATH, FIXTURE);
    let aot_compiled = aot.compile().map(|_| ());

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file(FIXTURE_PATH, FIXTURE);
    let wasm_compiled = wasm.compile().map(|_| ());

    // Report every backend's rejection at once.
    assert!(
        jit_compiled.is_ok() && aot_compiled.is_ok() && wasm_compiled.is_ok(),
        "{root}\n  JIT: {jit_compiled:?}\n  AOT: {aot_compiled:?}\n  Wasm: {wasm_compiled:?}"
    );

    assert_eq!(
        jit.execute_i32_noarg_by_name(root),
        Ok(EXPECTED),
        "JIT {root}"
    );
    for function in traps {
        assert_jit_traps(test, function);
    }
    let runs: Vec<(&str, bool)> = std::iter::once((root, false))
        .chain(traps.iter().map(|function| (*function, true)))
        .collect();
    #[cfg(windows)]
    run_linked_aot(&aot, &runs);
    run_wasm(&wasm, &runs);
}

#[test]
fn array_of_structs_fields_pass_to_array_parameters_across_backends() {
    check_backends("", "pass_array", &[]);
}

#[test]
fn foreach_walks_array_of_structs_fields_across_backends() {
    check_backends("", "walk_array", &[]);
}

#[test]
fn whole_struct_copies_between_views_match_across_backends() {
    check_backends(
        COPY_TEST,
        "copy_struct",
        &["trap_copy_source", "trap_copy_target"],
    );
}

#[test]
fn local_aliases_of_arrays_of_structs_match_across_backends() {
    check_backends(
        ALIAS_TEST,
        "alias_array",
        &["trap_alias_index", "trap_alias_walk"],
    );
}

#[test]
fn unsupported_struct_array_alias_forms_are_diagnosed_by_every_backend() {
    const DECLARATIONS: &str = "struct Rig { tag: i32; }
struct Yard { spare: Rig[2]; three: Rig[3]; }
global yard: Yard;
";
    // The expected text for the native backends, then for the web.
    for (body, native, web) in [
        (
            "let list: Rig[] = yard.spare; foreach (let r in list) { list = yard.three; r.tag = 1; }",
            "cannot assign to 'list' inside a foreach over it",
            "cannot assign to 'list' inside a foreach over it",
        ),
        (
            "let list: Rig[] = yard.spare; list += yard.three;",
            "array of structs 'list' only supports '=' assignment",
            "array of structs 'list' only supports '=' assignment",
        ),
        (
            "let list: Rig[]; list[0].tag = 1;",
            "array of structs 'list' requires an array of structs value",
            "web named-struct array view must be a collection path or existing view",
        ),
        (
            "let list = yard.spare;",
            "local 'list' of an array of structs requires an explicit type",
            "web backend requires an explicit type for local 'list'",
        ),
    ] {
        let source = format!("{DECLARATIONS}function main(): i32 {{ {body} return 0; }}
");
        let mut jit = JitProcess::new();
        jit.upsert_file("diagnostic.stasis", &source);
        let mut aot = AotProcess::new();
        aot.upsert_file("diagnostic.stasis", &source);
        let mut wasm = WasmProcess::new();
        wasm.upsert_file("diagnostic.stasis", &source);
        for (backend, expected, result) in [
            ("JIT", native, format!("{:?}", jit.compile().map(|_| ()))),
            ("AOT", native, format!("{:?}", aot.compile().map(|_| ()))),
            ("Wasm", web, format!("{:?}", wasm.compile().map(|_| ()))),
        ] {
            assert!(
                result.starts_with("Err")
                    && result.contains(expected)
                    && !result.contains("panicked"),
                "{backend} `{body}`: {result}"
            );
        }
    }
}

#[test]
fn unsupported_struct_copies_are_diagnosed_by_every_backend() {
    const DECLARATIONS: &str = "struct Pic { image: i32; }
struct Tile { image: i32; }
struct Bag { items: i32[2]; }
struct Holder { a: Pic; b: Pic; tile: Tile; x: Bag; y: Bag; }
global holder: Holder;
";
    for (statement, expected) in [
        (
            "self.a += self.b;",
            "struct copy assignment only supports '=' for 'self.a'",
        ),
        (
            "self.a = self.tile;",
            "struct copy assignment to 'self.a' requires a 'Pic' value",
        ),
        (
            "self.a = 3;",
            "struct copy assignment to 'self.a' requires a 'Pic' value",
        ),
        ("self.x = self.y;", "field 'items' is an array"),
    ] {
        let source = format!(
            "{DECLARATIONS}function change(self: Holder): void {{ {statement} }}
function main(): i32 {{ holder.change(); return 0; }}
"
        );
        let mut jit = JitProcess::new();
        jit.upsert_file("diagnostic.stasis", &source);
        let mut aot = AotProcess::new();
        aot.upsert_file("diagnostic.stasis", &source);
        let mut wasm = WasmProcess::new();
        wasm.upsert_file("diagnostic.stasis", &source);
        for (backend, result) in [
            ("JIT", format!("{:?}", jit.compile().map(|_| ()))),
            ("AOT", format!("{:?}", aot.compile().map(|_| ()))),
            ("Wasm", format!("{:?}", wasm.compile().map(|_| ()))),
        ] {
            assert!(
                result.starts_with("Err") && result.contains(expected),
                "{backend} `{statement}`: {result}"
            );
        }
    }
}
