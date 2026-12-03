#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// Returns 100, or the number of the first comparison that is wrong.
const SOURCE: &str = r#"
const TITLE: string = "/assets/title.png";
global left: ascii[8];
global right: ascii[8];

function name_of(id: i32): string {
    if (id == 0) { return "Pippin"; }
    if (id == 1) { return "Mochi"; }
    return "";
}
function is_go(command: string): bool { return command == "go"; }
function same(a: string, b: string): bool { return a == b; }
function other_go(): string { return "go"; }

function main(): i32 {
    if (!is_go("go")) { return 1; }
    if (is_go("no")) { return 2; }
    if (is_go("gone")) { return 3; }
    if (name_of(0) != "Pippin" || name_of(1) != "Mochi") { return 4; }
    if (name_of(0) == name_of(1)) { return 5; }
    if (name_of(2) != "") { return 6; }
    if (name_of(0) == "") { return 7; }
    if (TITLE != "/assets/title.png") { return 8; }
    let command: string = other_go();
    if (command != "go") { return 9; }
    if (!same(command, "go")) { return 10; }
    if (left != right) { return 11; }
    left[0] = 103;
    left[1] = 111;
    left.length = 2;
    if (left == right) { return 12; }
    if (left != "go" || "go" != left) { return 13; }
    right[0] = 103;
    right[1] = 111;
    right.length = 2;
    if (left != right) { return 14; }
    right[1] = 112;
    if (left == right) { return 15; }
    if (!same("café", "café")) { return 16; }
    let matches: bool = name_of(1) == "Mochi" && !(name_of(0) == "Mochi");
    if (!matches) { return 17; }
    return 100;
}
"#;

#[cfg(windows)]
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn unique_path(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("stasis_{name}_{}_{stamp}", std::process::id()))
}

fn run_linked_aot(aot: &AotProcess) {
    let directory = unique_path("text_equality_aot");
    fs::create_dir_all(&directory).expect("create linked AOT directory");
    let deps = cargo_layout::cargo_deps_dir();
    let profile = deps.parent().expect("Cargo profile directory");
    let (import_name, runtime_name) = if cfg!(windows) {
        ("stasis_dynload.dll.lib", "stasis_dynload.dll")
    } else if cfg!(target_os = "macos") {
        ("libstasis_dynload.dylib", "libstasis_dynload.dylib")
    } else {
        ("libstasis_dynload.so", "libstasis_dynload.so")
    };
    let (import, runtime) = [&deps, profile]
        .into_iter()
        .find_map(|candidate| {
            let import = candidate.join(import_name);
            let runtime = candidate.join(runtime_name);
            (import.is_file() && runtime.is_file()).then_some((import, runtime))
        })
        .expect("fresh dynload runtime and link library");
    fs::copy(&runtime, directory.join(runtime_name)).expect("copy dynload runtime");
    #[cfg(windows)]
    let linker_path = Some(
        std::env::var_os("STASIS_AOT_LINKER")
            .map(PathBuf::from)
            .or_else(|| {
                cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
                    .map(|tool| tool.path().to_path_buf())
            })
            .expect("MSVC link.exe is required for linked AOT execution"),
    );
    #[cfg(not(windows))]
    let linker_path = std::env::var_os("STASIS_AOT_LINKER").map(PathBuf::from);
    let config = AotLinkConfig {
        linker_path,
        runtime_lib_paths: vec![import],
        target: AotTarget::Native,
    };
    let executable = directory.join(format!("text_equality{}", std::env::consts::EXE_SUFFIX));
    aot.link_executable_for_i32_noarg_function("main", &executable, &config)
        .expect("link text-equality AOT");
    #[cfg(windows)]
    let mut command = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"));
    #[cfg(windows)]
    command.arg(&executable);
    #[cfg(not(windows))]
    let mut command = Command::new(&executable);
    #[cfg(not(windows))]
    command.env(
        if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        },
        &directory,
    );
    let output = command
        .current_dir(&directory)
        .output()
        .expect("run linked text-equality AOT executable");
    assert_eq!(output.status.code(), Some(100), "linked AOT");
    let _ = fs::remove_dir_all(directory);
}

fn run_wasm(wasm: &WasmProcess) {
    let module_path = unique_path("text_equality.wasm");
    fs::write(&module_path, wasm.module_bytes()).expect("write text-equality Wasm module");
    let node = std::env::var_os("STASIS_NODE").unwrap_or_else(|| "node".into());
    let output = Command::new(node)
        .args([
            "-e",
            "const m=new WebAssembly.Module(require('node:fs').readFileSync(process.argv[1]));process.stdout.write(String(new WebAssembly.Instance(m,{env:{}}).exports.main()))",
        ])
        .arg(&module_path)
        .output()
        .expect("run Node text-equality fixture");
    let _ = fs::remove_file(&module_path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "100", "Wasm");
}

#[test]
fn text_equality_compares_contents_in_jit_linked_aot_and_wasm() {
    let roots = ["main".to_string()];

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file("main.stasis", SOURCE);
    jit.compile().expect("compile text-equality JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(100), "JIT");

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file("main.stasis", SOURCE);
    wasm.compile().expect("compile text-equality Wasm");
    run_wasm(&wasm);

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file("main.stasis", SOURCE);
    aot.compile().expect("compile text-equality AOT");
    run_linked_aot(&aot);
}

#[test]
fn text_compares_only_with_text_and_only_for_equality() {
    for (body, expected) in [
        (
            "if (s < \"b\") { return 1; }",
            "only be compared with '==' or '!='",
        ),
        ("if (s == 5) { return 1; }", "only be compared with text"),
    ] {
        let source = format!(
            "function f(s: string): i32 {{ {body} return 0; }}\nfunction main(): i32 {{ return f(\"a\"); }}"
        );
        let roots = ["main".to_string()];
        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&roots);
        jit.upsert_file("main.stasis", source.as_str());
        let error = format!("{:?}", jit.compile().expect_err("JIT must reject it"));
        assert!(error.contains(expected), "JIT {body}: {error}");
        let mut wasm = WasmProcess::new();
        wasm.set_required_emit_roots(&roots);
        wasm.upsert_file("main.stasis", source.as_str());
        let error = format!("{:?}", wasm.compile().expect_err("Wasm must reject it"));
        assert!(error.contains(expected), "Wasm {body}: {error}");
    }
}
