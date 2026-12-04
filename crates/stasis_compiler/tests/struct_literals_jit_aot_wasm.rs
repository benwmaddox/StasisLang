#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const FIXTURE_PATH: &str = "tests/stasis/seams/struct_literals_cross_backend.stasis";
const FIXTURE: &str =
    include_str!("../../../tests/stasis/seams/struct_literals_cross_backend.stasis");

#[test]
fn struct_literals_store_fields_and_defaults_in_jit_native_aot_and_wasm() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file(FIXTURE_PATH, FIXTURE);
    jit.compile().expect("compile struct literal JIT fixture");
    assert_eq!(
        jit.execute_i32_noarg_by_name("main"),
        Ok(0),
        "JIT check code"
    );

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&["main".to_string()]);
    aot.upsert_file(FIXTURE_PATH, FIXTURE);
    aot.compile().expect("compile struct literal native AOT");
    run_linked_native_aot(&aot);

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file(FIXTURE_PATH, FIXTURE);
    wasm.compile().expect("compile struct literal Wasm");
    run_node_wasm(&wasm);
}

#[test]
fn editing_a_struct_default_reexpands_unchanged_literal_bodies() {
    // The function body is unchanged, so its parse would be cached; the
    // literal's omitted field must still take the new default.
    let source = |default: i32| {
        format!(
            "struct Point {{ x: i32 = {default}; y: i32; }}
global p: Point;
function main(): i32 {{
    p = Point {{ y: 1 }};
    return p.x;
}}
"
        )
    };
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("default_edit.stasis", source(7));
    jit.compile().expect("compile first default");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(7));
    jit.upsert_file("default_edit.stasis", source(9));
    jit.compile().expect("compile edited default");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(9));
}

#[test]
fn struct_literals_work_when_no_struct_field_has_a_default() {
    // Regression: the literal catalog came back empty when the program had no
    // field default at all, so every literal was an "unknown struct".
    let source = "struct Spot { x: i32; y: i32; }
struct Holder { spot: Spot; }
global holder: Holder;
global items: Spot[4];
global spot: Spot;
function main(): i32 {
    holder.spot = Spot { x: 3, y: 4 };
    items[1] = Spot { x: 5 };
    spot = Spot { y: 6 };
    return holder.spot.x * 1000 + holder.spot.y * 100 + items[1].x * 10 + items[1].y + spot.y + spot.x;
}
";
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("no_defaults.stasis", source);
    jit.compile().expect("compile literals without defaults");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(3456));
}

#[test]
fn struct_literals_work_next_to_a_generic_struct() {
    let source = "struct Ring<N: i32> { values: i32[N]; count: i32; }
struct Material { ramp: i32 = 2; gloss: i32; }
struct Defs { materials: Material[2]; }
global defs: Defs;
global ring: Ring<4>;
function main(): i32 {
    defs.materials[0] = Material { gloss: 5 };
    return defs.materials[0].ramp * 10 + defs.materials[0].gloss;
}
";
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("generic_neighbor.stasis", source);
    jit.compile()
        .expect("compile literal next to generic struct");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(25));

    // Diagnostics keep the declared name, not the generated one.
    jit.upsert_file(
        "generic_neighbor.stasis",
        source.replace("Material { gloss: 5 }", "Material { shine: 5 }"),
    );
    let error = format!("{:?}", jit.compile().expect_err("unknown field"));
    assert!(
        error.contains("struct 'Material' has no field 'shine'"),
        "{error}"
    );
}

#[test]
fn struct_literals_work_after_importing_stdlib_rig2d() {
    let source = "import \"src/stdlib/rig2d.stasis\";
struct Material { ramp: i32 = 2; gloss: i32; }
struct Defs { materials: Material[2]; }
global defs: Defs;
function main(): i32 {
    defs.materials[0] = Material { ramp: 1 };
    return defs.materials[0].ramp * 10 + defs.materials[0].gloss;
}
";
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for module in ["rig2d", "math"] {
        let path = format!("src/stdlib/{module}.stasis");
        let text = fs::read_to_string(root.join(&path)).expect("read stdlib module");
        jit.upsert_file(&path, text);
    }
    jit.upsert_file("rig_import.stasis", source);
    jit.compile().expect("compile literal after rig2d import");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(10));
}

#[test]
fn omitted_enum_fields_store_the_member_with_the_default_value() {
    // There is no implicit i32 -> enum conversion, so the literal stores a member.
    let source = |members: &str, default: &str| {
        format!(
            "enum Mode {{ {members} }}
struct Unit {{ mode: Mode{default}; hp: i32; }}
global unit: Unit;
function main(): i32 {{
    unit.mode = Mode.Fast;
    unit = Unit {{ hp: 3 }};
    return enum_to_i32(unit.mode);
}}
"
        )
    };
    let run = |members: &str, default: &str| {
        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&["main".to_string()]);
        jit.upsert_file("enum_default.stasis", source(members, default));
        jit.compile()
            .map_err(|error| format!("{error:?}"))
            .and_then(|_| jit.execute_i32_noarg_by_name("main"))
    };
    assert_eq!(run("Slow, Fast,", ""), Ok(0), "zero member");
    assert_eq!(
        run("Slow, Fast = 5,", " = Mode.Fast"),
        Ok(5),
        "declared default"
    );
    let error = run("Slow = 1, Fast = 2,", "").expect_err("no zero member");
    assert!(
        error.contains("must name field 'mode': enum Mode has no member with its default value 0"),
        "{error}"
    );
}

/// Compiles `body` as `main` next to the fixture's structs and returns the error.
fn literal_error(body: &str) -> String {
    let structs = &FIXTURE[..FIXTURE
        .find("// Named fields")
        .expect("fixture struct section")];
    let source = format!(
        "{structs}
function main(): i32 {{
{body}
    return 0;
}}
"
    );
    let mut jit = JitProcess::new();
    jit.upsert_file("literal_errors.stasis", source);
    format!(
        "{:?}",
        jit.compile().expect_err("struct literal must be rejected")
    )
}

#[test]
fn struct_literal_misuse_is_a_deterministic_compile_error() {
    for (body, expected) in [
        (
            "    holder.segment.from = Point { z: 1 };",
            "struct 'Point' has no field 'z'",
        ),
        (
            "    holder.segment.from = Point { x: 1, x: 2 };",
            "names field 'x' more than once",
        ),
        (
            "    holder.segment.from = Pointy { x: 1 };",
            "unknown struct 'Pointy' in struct literal",
        ),
        (
            "    holder.segment.from = Point { x: holder.segment.from.y };",
            "cannot read 'holder.segment.from'",
        ),
        (
            "    holder.segment.from += Point { x: 1 };",
            "must be assigned into existing global struct storage",
        ),
        (
            "    let p: Point = Point { x: 1 };",
            "must be assigned into existing global struct storage",
        ),
        (
            "    holder = Holder { segment: Segment { scale: 1.0 } };",
            "must name field 'points'",
        ),
    ] {
        let error = literal_error(body);
        assert!(error.contains(expected), "{body}: {error}");
    }
}

fn run_node_wasm(wasm: &WasmProcess) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_struct_literals_{}_{}.wasm",
        std::process::id(),
        stamp
    ));
    fs::write(&path, wasm.module_bytes()).expect("write struct-literal Wasm module");
    let node = std::env::var_os("STASIS_NODE").unwrap_or_else(|| "node".into());
    let output = Command::new(node)
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports=WebAssembly.Module.imports(m);if(imports.length!==0){throw new Error('unexpected imports: '+JSON.stringify(imports))}const i=new WebAssembly.Instance(m,{});process.stdout.write(String(i.exports.main()));",
        ])
        .arg(&path)
        .output()
        .expect("run Node struct-literal Wasm fixture");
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
    let directory = target.join(format!(
        "struct-literals-aot-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir_all(&directory).expect("create linked struct-literal AOT directory");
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
    .expect("copy linked struct-literal dynload runtime");
    let executable = directory.join(format!(
        "struct_literals_aot{}",
        std::env::consts::EXE_SUFFIX
    ));

    #[cfg(windows)]
    let linker_path = Some(
        std::env::var_os("STASIS_AOT_LINKER")
            .map(PathBuf::from)
            .or_else(|| {
                cc::windows_registry::find_tool("x86_64-pc-windows-msvc", "link.exe")
                    .map(|tool| tool.path().to_path_buf())
            })
            .expect("MSVC link.exe is required for linked struct-literal AOT execution"),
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
    .expect("link struct-literal native AOT executable");

    #[cfg(windows)]
    let output = Command::new(repository_root().join(".cargo/stasis-sign-and-run.cmd"))
        .arg(executable.file_name().expect("linked executable name"))
        .current_dir(&directory)
        .output()
        .expect("run signed struct-literal AOT executable");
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
            .expect("run linked struct-literal AOT executable")
    };
    let _ = fs::remove_dir_all(directory);
    assert!(
        output.status.success(),
        "linked struct-literal AOT failed: status={} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
