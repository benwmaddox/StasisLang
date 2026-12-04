//! A scalar array field reached through a view of a global array element,
//! when no global has the element's struct type itself.

#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
#[cfg(windows)]
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::process::Command;

const PATH: &str = "tests/fixtures/element_view_array_fields.stasis";

/// `main` returns 9, or the number of the first check that failed.
const SOURCE: &str = r#"
struct Row { id: i32; cell_w: i32[4]; }
global rows: Row[8];
global past_end: i32;

function paint(self: Row): void {
    self.cell_w[2] = 9;
    self.cell_w[1] = 3;
    self.cell_w[1] += 4;
    self.cell_w[3] = self.cell_w[2] + 1;
}

function bump(self: Row): void {
    self.cell_w[0] += 1;
    self.cell_w[1] += 1;
    self.cell_w[2] += 1;
    self.cell_w[3] += 1;
}

function read(self: Row): i32 { return self.cell_w[2]; }

function total(self: Row): i32 {
    return self.cell_w[0] + self.cell_w[1] + self.cell_w[2] + self.cell_w[3];
}

function write_at(self: Row, index: i32): void { self.cell_w[index] = 1; }

function trap_upper(): i32 {
    past_end = 4;
    write_at(rows[1], past_end);
    return 0;
}

function main(): i32 {
    rows[1].id = 21;
    rows[2].id = 22;
    paint(rows[1]);
    if (read(rows[1]) != 9) { return 101; }
    bump(rows[1]);
    rows[2].cell_w[0] = 50;
    if (read(rows[1]) != 10) { return 102; }
    if (rows[1].cell_w[2] != 10) { return 103; }
    if (total(rows[1]) != 30) { return 104; }
    if (total(rows[2]) != 50) { return 105; }
    if (total(rows[0]) + total(rows[3]) != 0) { return 106; }
    if (rows[1].id != 21) { return 107; }
    if (rows[2].id != 22) { return 108; }
    return 9;
}
"#;

const EXPECTED: i32 = 9;

/// The program as first reported.
const REPORTED_SOURCE: &str = "struct Row { id: i32; cell_w: i32[4]; } global rows: Row[8]; function f(self: Row): void { self.cell_w[2] = 9; } function main(): i32 { f(rows[1]); return rows[1].cell_w[2]; }";

/// The JIT does not yet support `foreach` over a view's array field, its
/// `.max_length`, or passing it as an array, so these are checked on Wasm alone. `main` returns 9, or the number of
/// the first check that failed.
const WASM_FOREACH_SOURCE: &str = r#"
struct Row { id: i32; cell_w: i32[4]; }
global rows: Row[8];

function bump(self: Row): void {
    foreach (let width in self.cell_w) {
        width += 1;
    }
}

function total(self: Row): i32 {
    let sum: i32 = 0;
    foreach (let width in self.cell_w) {
        sum += width;
    }
    return sum;
}

function capacity(self: Row): i32 { return self.cell_w.max_length; }
function ends(values: i32[]): i32 { return values[1] * 100 + values[3]; }
function pass_on(self: Row): i32 { return ends(self.cell_w); }

function main(): i32 {
    rows[1].cell_w[2] = 5;
    bump(rows[1]);
    if (total(rows[1]) != 9) { return 101; }
    if (total(rows[0]) + total(rows[2]) != 0) { return 102; }
    if (capacity(rows[1]) != 4) { return 103; }
    rows[1].cell_w[1] = 8;
    rows[1].cell_w[3] = 11;
    if (pass_on(rows[1]) != 811) { return 104; }
    return 9;
}
"#;

fn roots() -> Vec<String> {
    vec!["main".to_string(), "trap_upper".to_string()]
}

/// Runs `main`, then `trap` if named, and reports `result,trapped`.
fn run_wasm(source: &str, roots: &[String], trap: &str) -> String {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(roots);
    wasm.upsert_file(PATH, source);
    wasm.compile().expect("compile Wasm");
    let wasm_path = std::env::temp_dir().join(format!(
        "stasis_element_view_array_fields_{}_{}.wasm",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    fs::write(&wasm_path, wasm.module_bytes()).expect("write Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({instance})=>{const e=instance.exports;const result=e.main();let trapped=false;if(process.argv[2]){try{e['stasis_host_v1_'+process.argv[2]]()}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;trapped=true}}process.stdout.write(result+','+trapped)}).catch(error=>{console.error(error);process.exit(1)})",
        ])
        .arg(&wasm_path)
        .arg(trap)
        .output()
        .expect("execute Wasm module");
    let _ = fs::remove_file(&wasm_path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[cfg(windows)]
fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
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
        "element-view-array-fields-aot-{}-{stamp}",
        std::process::id()
    ));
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
    let linker_path = cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
        .map(|tool| tool.path().to_path_buf())
        .filter(|path| path.is_file())
        .expect("MSVC link.exe is required for linked AOT execution");
    let executable = directory.join("element_view_array_fields.exe");
    aot.link_executable_for_i32_noarg_function(
        "main",
        &executable,
        &AotLinkConfig {
            linker_path: Some(linker_path),
            runtime_lib_paths: vec![import],
            target: AotTarget::Native,
        },
    )
    .expect("link AOT executable");
    let status = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
        .arg(executable.file_name().expect("linked executable name"))
        .current_dir(&directory)
        .status()
        .expect("run linked AOT executable");
    assert_eq!(status.code(), Some(EXPECTED), "linked AOT result parity");
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn reported_program_returns_nine_on_jit_and_wasm() {
    let roots = ["main".to_string()];
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file(PATH, REPORTED_SOURCE);
    jit.compile().expect("compile JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(EXPECTED));
    assert_eq!(run_wasm(REPORTED_SOURCE, &roots, ""), "9,false");
}

#[test]
fn array_fields_of_viewed_elements_match_jit_aot_and_wasm() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots());
    jit.upsert_file(PATH, SOURCE);
    jit.compile().expect("compile JIT");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(EXPECTED));

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots());
    aot.upsert_file(PATH, SOURCE);
    aot.compile().expect("compile AOT");
    #[cfg(windows)]
    run_linked_aot(&aot);

    assert_eq!(run_wasm(SOURCE, &roots(), "trap_upper"), "9,true");
}

#[test]
fn whole_array_uses_of_a_viewed_element_array_field_run_on_wasm() {
    assert_eq!(
        run_wasm(WASM_FOREACH_SOURCE, &["main".to_string()], ""),
        "9,false"
    );
}
