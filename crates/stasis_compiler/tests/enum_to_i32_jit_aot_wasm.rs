#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const FIXTURE_PATH: &str = "tests/stasis/seams/enum_to_i32_cross_backend.stasis";
const FIXTURE: &str = include_str!("../../../tests/stasis/seams/enum_to_i32_cross_backend.stasis");

// docs/spec.md section 8: `enum_to_i32(value: EnumType): i32` is the explicit
// enum-to-integer conversion.
#[test]
fn enum_to_i32_converts_in_jit_native_aot_and_wasm() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file(FIXTURE_PATH, FIXTURE);
    jit.compile().expect("compile enum_to_i32 JIT fixture");
    assert_eq!(
        jit.execute_i32_noarg_by_name("main"),
        Ok(0),
        "JIT check code"
    );

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&["main".to_string()]);
    aot.upsert_file(FIXTURE_PATH, FIXTURE);
    aot.compile().expect("compile enum_to_i32 native AOT");
    run_linked_native_aot(&aot);

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file(FIXTURE_PATH, FIXTURE);
    wasm.compile().expect("compile enum_to_i32 Wasm");
    run_node_wasm(&wasm);
}

#[test]
fn enum_to_i32_rejects_non_enum_arguments_and_wrong_arity() {
    let prelude = "enum Phase { Idle, Run, }
struct Box { value: i32; }
global box: Box;
";
    for (body, expected) in [
        ("return enum_to_i32(3);", "requires an enum argument"),
        ("return enum_to_i32(box);", "requires an enum argument"),
        ("return enum_to_i32(1.5);", "requires an enum argument"),
        ("return enum_to_i32();", "expects 1 argument(s), found 0"),
        (
            "let p: Phase = enum_from_i32(1); return 0;",
            "expects 2 argument(s), found 1",
        ),
        (
            "let p: Phase = enum_from_i32(1, 0); return 0;",
            "'enum_from_i32' requires an enum fallback",
        ),
        (
            "let p: Phase = enum_from_i32(Phase.Run, Phase.Idle); return 0;",
            "'enum_from_i32' requires an i32 value",
        ),
        (
            "let p: Phase = enum_from_i32(1.5, Phase.Idle); return 0;",
            "'enum_from_i32' requires an i32 value",
        ),
        (
            "if (enum_has_i32(1, 1)) { return 1; } return 0;",
            "'enum_has_i32' requires an enum",
        ),
        (
            "if (enum_has_i32(Phase.Idle, Phase.Run)) { return 1; } return 0;",
            "'enum_has_i32' requires an i32 value",
        ),
        (
            "let v: i32 = enum_from_i32(1, Phase.Idle); return v;",
            "expected i32 expression but found Phase",
        ),
        (
            "return enum_to_i32(Phase.Idle, Phase.Run);",
            "expects 1 argument(s), found 2",
        ),
    ] {
        let source = format!(
            "{prelude}function main(): i32 {{ {body} }}
"
        );
        for web in [false, true] {
            let error = if web {
                let mut wasm = WasmProcess::new();
                wasm.set_required_emit_roots(&["main".to_string()]);
                wasm.upsert_file("misuse.stasis", source.clone());
                format!("{:?}", wasm.compile().expect_err("misuse must be rejected"))
            } else {
                let mut jit = JitProcess::new();
                jit.set_required_emit_roots(&["main".to_string()]);
                jit.upsert_file("misuse.stasis", source.clone());
                format!("{:?}", jit.compile().expect_err("misuse must be rejected"))
            };
            assert!(error.contains(expected), "web={web} {body}: {error}");
        }
    }
}

const ENUM_PRELUDE: &str = "enum Phase { Idle, Run, }
enum Other { A, B, }
struct Box { phase: Phase; n: i32; }
global box: Box;
global phases: Phase[2];
global nums: i32[2];
function takes_i32(v: i32): i32 { return v; }
function takes_phase(p: Phase): i32 { return 0; }
function same_phase(p: Phase): Phase { return p; }
";

/// Compiles `body` as `main`, next to `helper` (another function, or empty).
fn enum_compile(body: &str, helper: &str) -> Result<(), String> {
    let source = format!(
        "{ENUM_PRELUDE}{helper}
function main(): i32 {{ {body} }}
"
    );
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("enums.stasis", source);
    jit.compile()
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

// docs/spec.md section 8: no implicit enum <-> i32 conversion.
#[test]
fn implicit_enum_and_integer_conversions_are_compile_errors() {
    for (body, helper) in [
        ("let p: Phase = Phase.Run; let v: i32 = p; return v;", ""),
        ("let v: i32 = Phase.Run; return v;", ""),
        ("let p: Phase = 1; return 0;", ""),
        ("let v: i32 = 1; let p: Phase = v; return 0;", ""),
        ("let p: Phase = Other.A; return 0;", ""),
        ("box.n = Phase.Run; return 0;", ""),
        ("box.phase = 1; return 0;", ""),
        ("box.phase = Other.B; return 0;", ""),
        ("nums[0] = Phase.Run; return 0;", ""),
        ("phases[0] = 1; return 0;", ""),
        ("return takes_i32(Phase.Run);", ""),
        ("return takes_phase(1);", ""),
        ("return takes_phase(Other.A);", ""),
        ("return 0;", "function ret_i32(p: Phase): i32 { return p; }"),
        (
            "return 0;",
            "function ret_phase(v: i32): Phase { return v; }",
        ),
        ("return Phase.Run;", ""),
        (
            "let p: Phase = Phase.Run; if (p == 1) { return 1; } return 0;",
            "",
        ),
        (
            "let p: Phase = Phase.Run; if (p == Other.B) { return 1; } return 0;",
            "",
        ),
        (
            "let p: Phase = Phase.Run; let v: i32 = p + 1; return v;",
            "",
        ),
        (
            "let v: i32 = 1 - enum_to_i32(Phase.Run) * Phase.Run; return v;",
            "",
        ),
        ("let v: i32 = -Phase.Run; return v;", ""),
        ("return nums[Phase.Run];", ""),
        ("let v: i32 = 1; v += Phase.Run; return v;", ""),
    ] {
        assert!(
            enum_compile(body, helper).is_err(),
            "must be rejected: {body} {helper}"
        );
    }
    let message = enum_compile("let v: i32 = Phase.Run; return v;", "").expect_err("message");
    assert!(message.contains("enum_to_i32"), "{message}");
}

#[test]
fn same_enum_use_and_explicit_conversion_still_compile() {
    for body in [
        "let p: Phase = Phase.Run; let q: Phase = p; box.phase = q; phases[1] = box.phase; return takes_phase(phases[1]);",
        "let p: Phase = same_phase(Phase.Run); if (p == Phase.Run && box.phase != p) { return 1; } return 0;",
        "let p: Phase = Phase.Idle; if (p < Phase.Run) { return 1; } return 0;",
        "let v: i32 = enum_to_i32(Phase.Run) + 1; return nums[enum_to_i32(Phase.Idle)] + takes_i32(enum_to_i32(box.phase)) + v;",
        "if (enum_to_i32(box.phase) == 1) { return 1; } return 0;",
    ] {
        enum_compile(body, "").unwrap_or_else(|error| panic!("{body}: {error}"));
    }
}

fn run_node_wasm(wasm: &WasmProcess) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_enum_to_i32_{}_{}.wasm",
        std::process::id(),
        stamp
    ));
    fs::write(&path, wasm.module_bytes()).expect("write enum_to_i32 Wasm module");
    let node = std::env::var_os("STASIS_NODE").unwrap_or_else(|| "node".into());
    let output = Command::new(node)
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports=WebAssembly.Module.imports(m);if(imports.length!==0){throw new Error('unexpected imports: '+JSON.stringify(imports))}const i=new WebAssembly.Instance(m,{});process.stdout.write(String(i.exports.main()));",
        ])
        .arg(&path)
        .output()
        .expect("run Node enum_to_i32 Wasm fixture");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
}

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn run_linked_native_aot(aot: &AotProcess) {
    use stasis_jit::{AotLinkConfig, AotTarget};

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repository_root().join("target"));
    let directory = target.join(format!("enum-to-i32-aot-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&directory).expect("create linked enum_to_i32 AOT directory");
    let deps = cargo_layout::cargo_deps_dir();
    let (import, runtime) = [&deps, deps.parent().expect("Cargo profile directory")]
        .into_iter()
        .find_map(|candidate| {
            let (import_name, runtime_name) = if cfg!(windows) {
                ("stasis_dynload.dll.lib", "stasis_dynload.dll")
            } else if cfg!(target_os = "macos") {
                ("libstasis_dynload.dylib", "libstasis_dynload.dylib")
            } else {
                ("libstasis_dynload.so", "libstasis_dynload.so")
            };
            let import = candidate.join(import_name);
            let runtime = candidate.join(runtime_name);
            (import.is_file() && runtime.is_file()).then_some((import, runtime))
        })
        .expect("fresh dynload runtime and link library");
    fs::copy(
        &runtime,
        directory.join(runtime.file_name().expect("runtime library name")),
    )
    .expect("copy linked enum_to_i32 dynload runtime");
    let executable = directory.join(format!("enum_to_i32_aot{}", std::env::consts::EXE_SUFFIX));

    #[cfg(windows)]
    let linker_path = Some(
        std::env::var_os("STASIS_AOT_LINKER")
            .map(PathBuf::from)
            .or_else(|| {
                cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
                    .map(|tool| tool.path().to_path_buf())
            })
            .expect("MSVC link.exe is required for linked enum_to_i32 AOT execution"),
    );
    #[cfg(not(windows))]
    let linker_path = std::env::var_os("STASIS_AOT_LINKER").map(PathBuf::from);

    aot.link_executable_for_i32_noarg_function(
        "main",
        &executable,
        &AotLinkConfig {
            linker_path,
            runtime_lib_paths: vec![import],
            target: AotTarget::Native,
        },
    )
    .expect("link enum_to_i32 native AOT executable");

    #[cfg(windows)]
    let output = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
        .arg(executable.file_name().expect("linked executable name"))
        .current_dir(&directory)
        .output()
        .expect("run signed enum_to_i32 AOT executable");
    #[cfg(not(windows))]
    let output = {
        let variable = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };
        let mut paths = vec![directory.clone()];
        if let Some(existing) = std::env::var_os(variable) {
            paths.extend(std::env::split_paths(&existing));
        }
        Command::new(&executable)
            .current_dir(&directory)
            .env(
                variable,
                std::env::join_paths(paths).expect("join runtime search path"),
            )
            .output()
            .expect("run linked enum_to_i32 AOT executable")
    };
    let _ = fs::remove_dir_all(directory);
    assert!(
        output.status.success(),
        "linked enum_to_i32 AOT failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
