#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use stasis_jit::{AotLinkConfig, AotTarget};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FIXTURE: &str = include_str!("../../../tests/fixtures/asset_folder/main.stasis");
const TRAP_CHILD: &str = "STASIS_ASSET_FOLDER_TRAP_CHILD";
const TEST_NAME: &str = "asset_folder_matches_jit_linked_aot_and_executable_wasm";
// 3 stickers * 40 + 2 badges * 10 + one index evaluation per sticker.
const EXPECTED_RESULT: i32 = 143;
// Byte-sorted: upper case first; notes.txt, nested/, and other.png excluded.
const PATHS: [&str; 4] = [
    "assets/stickers/Zebra.png",
    "assets/stickers/cat.png",
    "assets/stickers/dog.png",
    "assets/badges/badge_b.png",
];
const TRAPS: [&str; 2] = ["trap_negative", "trap_upper"];

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn fixture_root() -> String {
    repository_root()
        .join("tests/fixtures/asset_folder")
        .to_string_lossy()
        .into_owned()
}

fn required_roots() -> Vec<String> {
    ["main"]
        .into_iter()
        .chain(TRAPS)
        .map(str::to_string)
        .collect()
}

fn unique_path(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("stasis_{name}_{}_{stamp}", std::process::id()))
}

fn run_isolated_jit_trap(function: &str) {
    let executable = std::env::current_exe().expect("test executable");
    #[cfg(windows)]
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            &format!("Add-Type 'using System; using System.Runtime.InteropServices; public static class StasisAssetTrapMode {{ [DllImport(\"kernel32.dll\")] public static extern uint SetErrorMode(uint mode); }}'; [StasisAssetTrapMode]::SetErrorMode(3) | Out-Null; & $env:STASIS_ASSET_FOLDER_TEST_EXE --exact {TEST_NAME} --nocapture; exit $LASTEXITCODE"),
        ])
        .env("STASIS_ASSET_FOLDER_TEST_EXE", &executable)
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated asset-folder JIT trap child");
    #[cfg(not(windows))]
    let output = Command::new(executable)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(TRAP_CHILD, function)
        .output()
        .expect("run isolated asset-folder JIT trap child");
    assert_trap(
        output.status,
        &format!(
            "JIT {function}; stderr={}",
            String::from_utf8_lossy(&output.stderr)
        ),
    );
}

fn assert_trap(status: std::process::ExitStatus, context: &str) {
    #[cfg(windows)]
    assert_eq!(
        status.code(),
        Some(0xC000001D_u32 as i32),
        "fatal bounds trap: {context}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(4), "fatal bounds trap: {context}");
    }
}

fn run_linked_aot(aot: &AotProcess) {
    let directory = unique_path("asset_folder_aot");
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
    for function in ["main"].into_iter().chain(TRAPS) {
        let executable = directory.join(format!(
            "asset_folder_{function}{}",
            std::env::consts::EXE_SUFFIX
        ));
        aot.link_executable_for_i32_noarg_function(function, &executable, &config)
            .unwrap_or_else(|error| panic!("link asset-folder AOT {function}: {error}"));
        #[cfg(windows)]
        let output = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
            .arg(&executable)
            .current_dir(&directory)
            .output()
            .expect("run linked asset-folder AOT executable");
        #[cfg(not(windows))]
        let output = Command::new(&executable)
            .current_dir(&directory)
            .env(
                if cfg!(target_os = "macos") {
                    "DYLD_LIBRARY_PATH"
                } else {
                    "LD_LIBRARY_PATH"
                },
                &directory,
            )
            .output()
            .expect("run linked asset-folder AOT executable");
        if function == "main" {
            assert_eq!(output.status.code(), Some(EXPECTED_RESULT), "linked AOT");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.ends_with(&PATHS.concat()),
                "linked AOT paths: {stdout:?}"
            );
        } else {
            assert_trap(output.status, &format!("linked AOT {function}"));
        }
    }
    let _ = fs::remove_dir_all(directory);
}

fn run_wasm(wasm: &WasmProcess) {
    let module_path = unique_path("asset_folder.wasm");
    fs::write(&module_path, wasm.module_bytes()).expect("write asset-folder Wasm module");
    // The registered literal table: handle -> (offset, byte length) in memory.
    let table = wasm
        .string_literal_metadata()
        .iter()
        .map(|(handle, literal)| format!("{handle}:{}:{}", literal.offset, literal.byte_length))
        .collect::<Vec<_>>()
        .join(";");
    let node = std::env::var_os("STASIS_NODE").unwrap_or_else(|| "node".into());
    let output = Command::new(node)
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const seen=[];let e;e=new WebAssembly.Instance(m,{env:{stasis_jit_print_string:(data,len,lengthAddr)=>{const n=new DataView(e.memory.buffer).getInt32(lengthAddr,true);seen.push(Buffer.from(e.memory.buffer,data,Math.min(n,len)).toString('utf8'))}}}).exports;const table=new Map(process.argv[2].split(';').map(r=>{const [h,o,n]=r.split(':').map(Number);return [h,Buffer.from(e.memory.buffer,o,n).toString('utf8')]}));const trap=name=>{try{e['stasis_host_v1_'+name]();return false}catch(error){if(!(error instanceof WebAssembly.RuntimeError))throw error;return true}};const result=e.main();const paths=seen.splice(0);process.stdout.write([result,trap('trap_negative'),trap('trap_upper'),seen.length,[...table.values()].includes('assets/badges/badge_a.png'),...paths].join(','));",
        ])
        .arg(&module_path)
        .arg(&table)
        .output()
        .expect("run Node asset-folder fixture");
    let _ = fs::remove_file(&module_path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Traps print nothing, and unselected folder entries are registered too.
    assert_eq!(
        String::from_utf8(output.stdout).expect("Wasm output is UTF-8"),
        format!("{EXPECTED_RESULT},true,true,0,true,{}", PATHS.join(","))
    );
}

#[test]
fn asset_folder_matches_jit_linked_aot_and_executable_wasm() {
    let roots = required_roots();

    let mut jit = JitProcess::new();
    jit.set_project_root(fixture_root()).expect("JIT root");
    jit.set_required_emit_roots(&roots);
    jit.upsert_file("main.stasis", FIXTURE);
    jit.compile().expect("compile asset-folder JIT fixture");
    if let Some(function) = std::env::var_os(TRAP_CHILD) {
        let function = function.to_string_lossy();
        let _ = jit.execute_i32_noarg_by_name(&function);
        panic!("JIT asset-folder trap child {function} returned without trapping");
    }
    stasis_dynload::set_jit_output_capture(true);
    let result = jit.execute_i32_noarg_by_name("main");
    let printed = stasis_dynload::drain_jit_output();
    stasis_dynload::set_jit_output_capture(false);
    assert_eq!(result, Ok(EXPECTED_RESULT));
    assert_eq!(printed, PATHS.concat());
    for function in TRAPS {
        run_isolated_jit_trap(function);
    }

    let mut aot = AotProcess::new();
    aot.set_project_root(fixture_root()).expect("AOT root");
    aot.set_required_emit_roots(&roots);
    aot.upsert_file("main.stasis", FIXTURE);
    aot.compile().expect("compile asset-folder AOT fixture");
    run_linked_aot(&aot);

    let mut wasm = WasmProcess::new();
    wasm.set_project_root(fixture_root()).expect("Wasm root");
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file("main.stasis", FIXTURE);
    wasm.compile().expect("compile asset-folder Wasm fixture");
    run_wasm(&wasm);
}

#[test]
fn added_and_removed_asset_files_rebuild_count_and_path_users_in_the_jit() {
    let root = unique_path("asset_folder_reload");
    let folder = root.join("assets/s");
    fs::create_dir_all(&folder).expect("create asset folder");
    fs::write(folder.join("b.png"), b"b").expect("write asset");
    let source = "const S: AssetPaths = asset_folder(\"assets/s\", \"*.png\"); function size(): i32 { return S.count(); } function first(): string { return S.path(0); } function untouched(): i32 { return 7; } function main(): i32 { let p: string = first(); return size() * 10 + untouched(); }";
    let mut jit = JitProcess::new();
    jit.set_project_root(root.to_string_lossy().into_owned())
        .expect("reload root");
    jit.set_required_emit_roots(&["main".to_string(), "first".to_string()]);
    jit.upsert_file("main.stasis", source);
    jit.compile().expect("compile initial listing");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(17));
    assert_eq!(
        jit.execute_string_noarg_by_name("first").as_deref(),
        Ok("assets/s/b.png")
    );

    fs::write(folder.join("a.png"), b"a").expect("add asset");
    jit.compile().expect("recompile after adding a file");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(27));
    assert_eq!(
        jit.execute_string_noarg_by_name("first").as_deref(),
        Ok("assets/s/a.png")
    );

    fs::remove_file(folder.join("b.png")).expect("remove asset");
    jit.compile().expect("recompile after removing a file");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(17));
    fs::remove_dir_all(root).expect("remove reload project");
}
