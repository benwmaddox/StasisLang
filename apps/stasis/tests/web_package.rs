use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use stasis_assets::{AssetPackageIdentity, ASSET_PACKAGE_IDENTITY_PATH};
use stasis_network::StaticBundle;

const CONTINUE_LOOP_PARITY: &str =
    include_str!("../../../tests/stasis/seams/continue_loop_parity.stasis");
const ROOTED_WEB_ASSET: &str = "/assets/smoke.svg";

#[test]
fn release_package_excludes_swap_export_and_reload_only_import() {
    let workspace = repo_root()
        .join("build")
        .join(format!("release-swap-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create fixture");
    fs::create_dir_all(workspace.join("assets")).expect("create assets");
    for name in ["shared", "reload"] {
        fs::write(workspace.join(format!("assets/{name}.svg")), r#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="red"/></svg>"#).expect("write asset");
    }
    fs::write(workspace.join("stasis.json"), r#"{"manifest_version":1,"name":"release_swap","entry":"src/main.stasis","tests":"tests","output":"build"}"#).expect("write manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        include_str!("../../../tests/stasis/seams/release_swap_roots.stasis.fixture"),
    )
    .expect("write fixture");
    for development in [false, true] {
        let output = package_with_mode(
            &workspace,
            Path::new(if development {
                "build/development"
            } else {
                "build/release"
            }),
            development,
        );
        assert!(
            output.join("assets/shared.svg").is_file(),
            "startup/shared asset missing"
        );
        assert_eq!(
            output.join("assets/reload.svg").is_file(),
            development,
            "reload-only package asset"
        );
        let execution = Command::new("node").arg("-e").arg(r#"
const fs = require('node:fs');
const bytes = fs.readFileSync(process.argv[1]);
const development = process.argv[2] === 'true';
const module = new WebAssembly.Module(bytes);
const exports = WebAssembly.Module.exports(module).map(entry => entry.name);
const imports = WebAssembly.Module.imports(module).map(entry => entry.name);
if (exports.includes('on_code_swap') !== development) throw new Error('wrong swap export policy');
if (imports.includes('print_i32') !== development) throw new Error('wrong reload-only import policy');
const instance = new WebAssembly.Instance(module, {env: {print_i32: () => {}}});
if (instance.exports.main() !== 7 || instance.exports.render() !== 7) throw new Error('shared dependency lost');
if (instance.exports.tick() !== 0) throw new Error('startup invoked swap');
if (development) {
  instance.exports.on_code_swap();
  if (instance.exports.tick() !== 7) throw new Error('development reload failed');
}
"#).arg(output.join("game.wasm")).arg(development.to_string()).output().expect("inspect final Wasm");
        assert!(
            execution.status.success(),
            "{}",
            String::from_utf8_lossy(&execution.stderr)
        );
    }
    fs::write(workspace.join("src/main.stasis"), "function on_code_swap(value: i32): i32 { return value + 1; } function on_code_swap(): void { print_i32(654); } function main(): i32 { return on_code_swap(6); } function tick(): i32 { return 0; } function render(): i32 { return 0; }").unwrap();
    let explicit = package(&workspace, Path::new("build/explicit"));
    let run = execute_web_main(&explicit.join("game.wasm"));
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "7");
    fs::remove_dir_all(workspace).expect("clean fixture");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .to_path_buf()
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos()
}

fn package_with_mode(workspace: &Path, relative_output: &Path, development: bool) -> PathBuf {
    let output = workspace.join(relative_output);
    let mut command = Command::new(env!("CARGO_BIN_EXE_stasis"));
    command
        .arg("package")
        .arg("--workspace")
        .arg(workspace)
        .arg("--target")
        .arg("web")
        .arg("--out")
        .arg(relative_output);
    if development {
        command.arg("--development-build");
    }
    let result = command.arg("--json").output().expect("run web package");
    assert!(
        result.status.success(),
        "web package failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        String::from_utf8_lossy(&result.stdout).contains(&format!(
            "\"development_build\":{}",
            if development { "true" } else { "false" }
        )),
        "package receipt did not report the selected development mode: {}",
        String::from_utf8_lossy(&result.stdout)
    );
    let provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("stasis_provenance.json")).expect("read web provenance"),
    )
    .expect("parse web provenance");
    let receipt: serde_json::Value =
        serde_json::from_slice(&result.stdout).expect("parse Web package command receipt");
    assert_eq!(
        provenance["build_class"],
        if development {
            "development"
        } else {
            "local_release"
        }
    );
    assert_eq!(provenance["development_build"], development);
    assert_eq!(
        receipt["result"]["web_size_metrics"],
        provenance["web_package"]["size_metrics"]
    );
    output
}

fn package_with_extra_args(workspace: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stasis"));
    command
        .arg("package")
        .arg("--workspace")
        .arg(workspace)
        .arg("--target")
        .arg("web")
        .args(args)
        .arg("--json");
    command.output().expect("run configured Web package")
}

fn package(workspace: &Path, relative_output: &Path) -> PathBuf {
    package_with_mode(workspace, relative_output, false)
}

fn package_development(workspace: &Path, relative_output: &Path) -> PathBuf {
    package_with_mode(workspace, relative_output, true)
}

fn runtime_config(source: &str) -> serde_json::Value {
    let json = source
        .strip_prefix("window.STASIS_GAME = ")
        .and_then(|source| source.split_once(";\n").map(|(json, _)| json))
        .expect("runtime metadata prefix");
    serde_json::from_str(json).expect("parse runtime metadata")
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("create copied fixture directory");
    let mut entries = fs::read_dir(source)
        .expect("read copied fixture")
        .collect::<Result<Vec<_>, _>>()
        .expect("enumerate copied fixture");
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_type = entry.file_type().expect("copied fixture file type");
        assert!(!file_type.is_symlink(), "fixture symlinks are unsupported");
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_tree(&entry.path(), &target);
        } else if file_type.is_file() {
            fs::copy(entry.path(), target).expect("copy fixture file");
        }
    }
}

fn execute_web_main(wasm: &Path) -> Output {
    Command::new("node")
        .arg("-e")
        .arg(
            "const fs = require('node:fs'); WebAssembly.instantiate(fs.readFileSync(process.argv[1]), {}).then(({ instance }) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
        )
        .arg(wasm)
        .output()
        .expect("execute packaged Wasm in Node")
}

fn execute_web_main_with_measure_text(wasm: &Path) -> Output {
    Command::new("node")
        .arg("-e")
        .arg(
            "const fs = require('node:fs'); const bytes = fs.readFileSync(process.argv[1]); const imports = WebAssembly.Module.imports(new WebAssembly.Module(bytes)); if (!imports.some(({ module, name }) => module === 'env' && name === 'measure_text')) throw new Error('package did not retain env.measure_text'); WebAssembly.instantiate(bytes, { env: { measure_text: () => 12.5 } }).then(({ instance }) => process.stdout.write(String(instance.exports.main()))).catch((error) => { console.error(error); process.exit(1); });",
        )
        .arg(wasm)
        .output()
        .expect("execute packaged Wasm with measure_text import")
}

fn execute_web_main_with_byte_memcpy(package: &Path) -> Output {
    Command::new("node")
        .arg("-e")
        .arg(
            r#"const fs = require('node:fs');
const root = process.argv[1];
const source = fs.readFileSync(`${root}/game.js`, 'utf8');
const game = JSON.parse(source.slice('window.STASIS_GAME = '.length, source.indexOf(';', 'window.STASIS_GAME = '.length)));
const layoutsByHandle = new Map(Object.values(game.memory || {})
  .filter(layout => layout?.byte_backed === true && Number.isSafeInteger(layout.handle))
  .map(layout => [layout.handle | 0, layout]));
const layoutFor = reference => layoutsByHandle.get(reference | 0);
let instance;
function copy_u8(destinationHash, destinationIndex, sourceHash, sourceIndex, count) {
  const destination = layoutFor(destinationHash);
  const sourceLayout = layoutFor(sourceHash);
  if (!destination || !sourceLayout || !instance?.exports?.memory || count <= 0) return;
  const bytes = new Uint8Array(instance.exports.memory.buffer);
  const values = [];
  for (let offset = 0; offset < count; offset += 1) {
    values.push(bytes[sourceLayout.offset + (sourceIndex + offset) * sourceLayout.stride]);
  }
  values.forEach((value, offset) => {
    bytes[destination.offset + (destinationIndex + offset) * destination.stride] = value;
  });
}
const bytes = fs.readFileSync(`${root}/game.wasm`);
WebAssembly.instantiate(bytes, { env: { sys_memcpy_u8: copy_u8 } })
  .then(({ instance: value }) => { instance = value; process.stdout.write(String(instance.exports.main())); })
  .catch(error => { console.error(error); process.exit(1); });"#,
        )
        .arg(package)
        .output()
        .expect("execute packaged Wasm with byte memcpy import")
}

#[test]
fn web_continue_matches_native_for_and_foreach_loop_steps() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-continue-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create web continue fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_continue_parity","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write web continue manifest");
    fs::write(workspace.join("src/main.stasis"), CONTINUE_LOOP_PARITY)
        .expect("write web continue source");

    let output = package(&workspace, Path::new("build/web-package"));
    let execution = execute_web_main(&output.join("game.wasm"));
    assert!(
        execution.status.success(),
        "packaged Wasm execution failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&execution.stdout),
        String::from_utf8_lossy(&execution.stderr)
    );
    assert_eq!(
        String::from_utf8(execution.stdout).expect("UTF-8 result"),
        "434"
    );

    fs::remove_dir_all(&workspace).expect("clean web continue fixture");
}

#[test]
fn web_nested_text_views_update_memory_backed_metadata() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-nested-text-metadata-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create nested text fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_nested_text_metadata","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write nested text manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        r#"
struct GameState {
    status_text: ascii[160];
    note_text: utf8[160];
}

global game: GameState;

function update_ascii(value: ascii[]): i32 {
    value.length = 3;
    return value.length;
}

function update_utf8(value: utf8[]): i32 {
    value.length = 4;
    value.char_length = 2;
    return value.length * 10 + value.char_length;
}

function literal_ascii_metadata(value: ascii[]): i32 {
    return value.length * 10 + value.max_length;
}

function literal_utf8_metadata(value: utf8[]): i32 {
    return value.length * 100 + value.max_length * 10 + value.char_length;
}

function literal_ascii_byte(value: ascii[], index: i32): u8 {
    return value[index];
}

function literal_utf8_byte(value: utf8[], index: i32): u8 {
    return value[index];
}

function literal_bytes_ok(): i32 {
    if (literal_ascii_byte("go", 0) != 103) {
        return 0;
    }
    if (literal_ascii_byte("go", 1) != 111) {
        return 0;
    }
    if (literal_utf8_byte("é", 0) != 195) {
        return 0;
    }
    if (literal_utf8_byte("é", 1) != 169) {
        return 0;
    }
    if (literal_utf8_byte("é", 2) != 0) {
        return 0;
    }
    if (literal_utf8_byte("é", -1) != 0) {
        return 0;
    }
    return 1;
}

function write_ascii_byte(value: ascii[], index: i32, byte: u8): u8 {
    value[index] = byte;
    return value[index];
}

function write_utf8_byte(value: utf8[], index: i32, byte: u8): u8 {
    value[index] = byte;
    return value[index];
}

function fixed_text_views_ok(): i32 {
    if (write_ascii_byte(game.status_text, 0, 65) != 65) {
        return 0;
    }
    if (write_utf8_byte(game.note_text, 0, 195) != 195) {
        return 0;
    }
    if (write_utf8_byte(game.note_text, 1, 169) != 169) {
        return 0;
    }
    return 1;
}

function main(): i32 {
    let metadata: i32 = update_ascii(game.status_text) * 100000
        + update_utf8(game.note_text) * 1000
        + literal_ascii_metadata("go") * 10
        + literal_utf8_metadata("é");
    return (metadata * 10 + literal_bytes_ok()) * 10 + fixed_text_views_ok();
}

function tick(): i32 {
    return 0;
}

function render(): i32 {
    return 0;
}
"#,
    )
    .expect("write nested text source");

    let output = package(&workspace, Path::new("build/web-package"));
    let execution = execute_web_main(&output.join("game.wasm"));
    assert!(
        execution.status.success(),
        "nested text Wasm execution failed: stdout={} stderr={}",
        String::from_utf8_lossy(&execution.stdout),
        String::from_utf8_lossy(&execution.stderr)
    );
    assert_eq!(
        String::from_utf8(execution.stdout).expect("UTF-8 result"),
        "34244111"
    );

    fs::remove_dir_all(&workspace).expect("clean nested text fixture");
}

#[test]
fn web_package_executes_scalar_struct_to_collection_copy() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-struct-copy-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create struct copy fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_struct_copy","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write struct copy manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        r#"
struct CopyState {
    count: i32;
    enabled: bool;
}

global source: CopyState;
global destination: CopyState[2];

function main(): i32 {
    source.count = 40;
    source.enabled = true;
    destination[0] = source;
    destination[1] = destination[0];
    if (destination[1].enabled) {
        return destination[1].count + 2;
    }
    return -1;
}

function tick(): i32 {
    return 0;
}

function render(): i32 {
    return 0;
}
"#,
    )
    .expect("write struct copy source");

    let output = package(&workspace, Path::new("build/web-package"));
    let execution = execute_web_main(&output.join("game.wasm"));
    assert!(
        execution.status.success(),
        "scalar struct copy Wasm execution failed: stdout={} stderr={}",
        String::from_utf8_lossy(&execution.stdout),
        String::from_utf8_lossy(&execution.stderr)
    );
    assert_eq!(
        String::from_utf8(execution.stdout).expect("UTF-8 result"),
        "42"
    );

    fs::remove_dir_all(&workspace).expect("clean struct copy fixture");
}

#[test]
fn web_package_instantiates_public_measure_text_import() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-measure-text-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create measure_text fixture");
    copy_tree(&root.join("src"), &workspace.join("vendor/stasis/src"));
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_measure_text","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write measure_text manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        r#"
import "/vendor/stasis/src/stdlib/graphics.stasis";

function main(): i32 {
    let width: f32 = measure_text(2, "abc");
    if (width == 12.5) {
        return 0;
    }
    return 1;
}

function tick(): i32 {
    return 0;
}

function render(): i32 {
    return 0;
}
"#,
    )
    .expect("write measure_text source");

    let output = package(&workspace, Path::new("build/web-package"));
    let runtime = fs::read_to_string(output.join("game.js")).expect("measure_text web runtime");
    assert!(
        runtime.contains("measure_text:"),
        "web host omitted the public measure_text import"
    );
    let execution = execute_web_main_with_measure_text(&output.join("game.wasm"));
    assert!(
        execution.status.success(),
        "measure_text Wasm instantiation failed: stdout={} stderr={}",
        String::from_utf8_lossy(&execution.stdout),
        String::from_utf8_lossy(&execution.stderr)
    );
    assert_eq!(
        String::from_utf8(execution.stdout).expect("UTF-8 result"),
        "0"
    );

    fs::remove_dir_all(&workspace).expect("clean measure_text fixture");
}

#[test]
fn web_package_retains_byte_backed_text_layouts_for_memcpy_import() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-byte-memcpy-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create byte memcpy fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_byte_memcpy","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write byte memcpy manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        r#"
extern function sys_memcpy_u8(dst: u8[], dst_index: i32, src: u8[], src_index: i32, count: i32): void;

global source: utf8[4];
global destination: ascii[4];

function seed_source(value: utf8[]): void {
    value[0] = 65;
    value[1] = 66;
}

function read_destination(value: ascii[]): i32 {
    return value[0] * 100 + value[1];
}

function main(): i32 {
    seed_source(source);
    sys_memcpy_u8(destination, 0, source, 0, 2);
    return read_destination(destination);
}

function tick(): i32 {
    return 0;
}

function render(): i32 {
    return 0;
}
"#,
    )
    .expect("write byte memcpy source");

    let output = package_development(&workspace, Path::new("build/web-package"));
    let runtime = fs::read_to_string(output.join("game.js")).expect("byte memcpy runtime");
    let game = runtime
        .strip_prefix("window.STASIS_GAME = ")
        .and_then(|source| source.split_once(';').map(|(json, _)| json))
        .map(|json| {
            serde_json::from_str::<serde_json::Value>(json).expect("parse runtime metadata")
        })
        .expect("runtime metadata prefix");
    assert_eq!(game["collectionViewAbiVersion"], serde_json::json!(2));
    for path in ["source", "destination"] {
        assert_eq!(
            game["memory"][path]["byte_backed"],
            serde_json::json!(true),
            "release metadata omitted byte-backed marker for {path}"
        );
        assert!(
            game["memory"][path]["handle"].as_i64().is_some(),
            "release metadata omitted collection handle for {path}"
        );
        assert!(
            game["memory"][path]["offset"].as_u64().is_some(),
            "release metadata omitted physical memory offset for {path}"
        );
    }
    assert_ne!(
        game["memory"]["source"]["handle"],
        game["memory"]["destination"]["handle"]
    );
    for expected in [
        "const COLLECTION_VIEW_ABI_VERSION = 2;",
        "const collectionViewAbiVersion = game.collectionViewAbiVersion ?? 1;",
        "const memoryLayoutsByHandle = typeId => new Map(",
        "const u8MemoryLayoutsByHandle = new Map(",
        "collectionViewAbiVersion === COLLECTION_VIEW_ABI_VERSION",
        "u8MemoryLayoutsByHandle.get(reference | 0)",
        "sysMemcpyU8",
    ] {
        assert!(
            runtime.contains(expected),
            "development Web runtime omitted handle-based collection logic {expected}"
        );
    }

    let execution = execute_web_main_with_byte_memcpy(&output);
    assert!(
        execution.status.success(),
        "byte memcpy Wasm execution failed: stdout={} stderr={}",
        String::from_utf8_lossy(&execution.stdout),
        String::from_utf8_lossy(&execution.stderr)
    );
    assert_eq!(
        String::from_utf8(execution.stdout).expect("UTF-8 result"),
        "6566"
    );

    fs::remove_dir_all(&workspace).expect("clean byte memcpy fixture");
}

#[test]
fn web_package_contains_runnable_static_bundle_without_standalone_html() {
    let workspace = repo_root().join("samples/web_export_smoke");
    let stamp = stamp();
    let relative_output = PathBuf::from(format!("build/web-package-test-{stamp}"));
    let output = package(&workspace, &relative_output);
    let first_runtime = fs::read(output.join("game.js")).expect("first deterministic game.js");
    let first_provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("stasis_provenance.json")).expect("first provenance"),
    )
    .expect("parse first provenance");
    fs::write(output.join("stale.txt"), "old package").expect("write stale package file");
    let output = package(&workspace, &relative_output);
    assert!(
        !output.join("stale.txt").exists(),
        "replacement retained a stale package file"
    );
    assert_eq!(
        fs::read(output.join("game.js")).expect("second deterministic game.js"),
        first_runtime
    );
    let provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("stasis_provenance.json")).expect("second provenance"),
    )
    .expect("parse second provenance");
    assert_eq!(
        provenance["web_package"]["size_metrics"],
        first_provenance["web_package"]["size_metrics"]
    );
    let metrics = &provenance["web_package"]["size_metrics"];
    assert_eq!(metrics["javascript_minified"], true);
    assert!(
        metrics["javascript"]["after"]["raw_bytes"].as_u64()
            < metrics["javascript"]["before"]["raw_bytes"].as_u64()
    );
    assert!(
        metrics["javascript"]["after"]["gzip_bytes"].as_u64()
            < metrics["javascript"]["before"]["gzip_bytes"].as_u64()
    );

    let wasm = fs::read(output.join("game.wasm")).expect("game.wasm");
    assert!(wasm.starts_with(b"\0asm\x01\0\0\0"));
    for export in ["main", "tick", "render"] {
        assert!(
            wasm.windows(export.len())
                .any(|window| window == export.as_bytes()),
            "missing Wasm export {export}"
        );
    }
    assert!(
        !wasm
            .windows("player_x".len())
            .any(|window| window == b"player_x"),
        "local release retained development-only Wasm symbols"
    );
    let runtime = fs::read_to_string(output.join("game.js"))
        .expect("game.js")
        .replace("\r\n", "\n");
    assert!(
        !runtime.contains("__STASIS_WASM_BYTES__"),
        "loading progress needs the packaged Wasm size"
    );
    let runtime_config = runtime_config(&runtime);
    assert_eq!(runtime_config["strings"], serde_json::json!({}));
    assert_eq!(runtime_config["portal"]["provider"], "none");
    assert!(runtime_config.get("adLifecycleUrl").is_none());
    assert!(!output.join("ad_lifecycle.js").exists());
    assert_eq!(
        runtime_config["stringLiteralTableVersion"],
        serde_json::json!(1)
    );
    let literal_table = runtime_config["stringLiteralTable"]
        .as_object()
        .expect("static literal metadata table");
    assert!(literal_table.values().all(|metadata| {
        metadata.as_array().is_some_and(|pair| {
            pair.len() == 2 && pair[0].as_u64().is_some() && pair[1].as_u64().is_some()
        })
    }));
    let index = fs::read_to_string(output.join("index.html"))
        .expect("index.html")
        .replace("\r\n", "\n");
    assert!(index.contains(r#"<title>web_export_smoke</title>"#));
    assert!(index.contains(r#"<h1 id="stasis-loading-title">web_export_smoke</h1>"#));
    assert!(index.contains(r#"id="stasis-loading-status">Preparing…</div>"#));
    assert!(index.contains(r#"id="stasis-loading-progress" role="progressbar""#));
    assert_eq!(index.matches("viewport-fit=cover").count(), 1);
    let (page_and_loading_styles, ad_controls_styles) = index
        .split_once("#stasis-ad-controls {")
        .expect("ad controls safe-area CSS");
    let ad_controls_rule = ad_controls_styles
        .split_once('}')
        .map(|(rule, _)| rule)
        .expect("ad controls rule terminator");
    let ad_status_rule = index
        .split_once("#stasis-ad-status {")
        .and_then(|(_, styles)| styles.split_once('}').map(|(rule, _)| rule))
        .expect("ad status rule terminator");
    assert_eq!(
        page_and_loading_styles.matches("safe-area-inset-").count(),
        8
    );
    assert_eq!(ad_controls_rule.matches("safe-area-inset-").count(), 4);
    assert_eq!(ad_status_rule.matches("safe-area-inset-").count(), 3);
    assert_eq!(index.matches("safe-area-inset-").count(), 15);
    for inset in [
        "safe-area-inset-top",
        "safe-area-inset-right",
        "safe-area-inset-bottom",
        "safe-area-inset-left",
    ] {
        assert_eq!(ad_controls_rule.matches(inset).count(), 1, "{inset}");
    }
    for inset in [
        "safe-area-inset-right",
        "safe-area-inset-bottom",
        "safe-area-inset-left",
    ] {
        assert_eq!(ad_status_rule.matches(inset).count(), 1, "{inset}");
    }
    assert_eq!(index.matches("100svh").count(), 1);
    assert_eq!(index.matches("100dvh").count(), 1);
    assert_eq!(index.matches("<script>\n    (() => {").count(), 1);
    assert_eq!(
        index
            .matches("      addEventListener(\"resize\", fit)")
            .count(),
        1
    );
    assert_eq!(
        index
            .matches("      addEventListener(\"orientationchange\", fit)")
            .count(),
        1
    );
    assert_eq!(index.matches("visualViewport.addEventListener").count(), 2);
    assert_eq!(index.matches("new MutationObserver(fit)").count(), 1);
    assert!(!index.contains("stasis-audio"));
    assert!(!index.contains("Enable sound"));
    for expected in [
        "requestAnimationFrame(frame)",
        "web_play_tone",
        "dataset.underBudget",
        "dataset.wasmRenderMs",
        "dataset.browserReplayMs",
        "dataset.frameWorkMs",
        "dataset.worstFrameWorkMs",
        "dataset.backend",
        "dataset.hostReplayMs",
        "dataset.renderPrepMs",
        "dataset.gpuSubmitMs",
        "dataset.presentWaitMs",
        "dataset.instances",
        "dataset.composites",
        "dataset.renderSubmissions",
        "dataset.atlasPages",
        "dataset.atlasLiveEntries",
        "dataset.atlasAllocatedBytes",
        "dataset.atlasUploadCount",
        "dataset.atlasUploadBytes",
        "dataset.uploadedBytes",
        "PERF_ROLLING_CAPACITY",
        "performanceWorstTimes",
        "recordPerformanceWorst",
        "getGpuBatcher",
        "drawArraysInstanced",
        "drawSprites",
        "atlasByResource",
        "atlasPages",
        "atlasUploadBytes",
        "performanceBackend",
        "getContext",
        "WebGL2 is required by the Stasis Web renderer",
        "host_i32",
        "host_f32",
        "audio_push_f32_interleaved",
        "writeHostFrame",
        "applyWindowRequest",
        "enableWebAudio",
        "pointerdown",
        "sdlScancode",
        ".setClip(",
        "drawPreparedText",
        "deterministicMissingSprite",
    ] {
        assert!(
            runtime.contains(expected),
            "missing web runtime data {expected}"
        );
    }
    assert!(!runtime.contains("GFX_CMD_V2_VERSION"));
    assert!(!runtime.contains("GFX_CMD_V3_VERSION"));
    assert!(!runtime.contains("GFX_CMD_V4_VERSION"));
    assert!(!runtime.contains("GFX_CMD_V5_VERSION"));
    assert!(!runtime.contains("render prep N/A"));
    assert!(!runtime.contains("GPU submit N/A"));
    assert!(!runtime.contains("present wait N/A"));
    assert!(!runtime.contains("STASIS_WASM_BASE64"));
    assert!(!runtime.contains("data:application/wasm;base64,"));
    assert!(output.join("index.html").is_file());
    let index = fs::read_to_string(output.join("index.html")).expect("index.html");
    assert!(!index.contains(r#"id="stasis-hud""#));
    assert!(!index.contains("__STASIS_"));
    assert!(!output.join("play").exists());
    assert!(output.join("stasis_provenance.json").is_file());
    assert!(!output.join(ASSET_PACKAGE_IDENTITY_PATH).exists());
    assert!(!runtime.contains("\"schema\":\"stasis.asset_package\""));
    assert!(!output.join("web_export_smoke.html").exists());

    fs::remove_dir_all(&output).expect("clean web package test output");
}

#[test]
fn web_package_portal_profile_emits_ad_runtime_and_deterministic_upload_zip() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-portal-profile-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create portal fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_portal_probe","entry":"src/main.stasis","tests":"tests","output":"build","web":{"portal":{"provider":"gamedistribution","game_id":"public-game-833"}}}"#,
    )
    .expect("write portal manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        r#"
function @extern("stasis_jit_ad_request") ad_request(kind: i32): i32;
function @extern("stasis_jit_ad_poll") ad_poll(handle: i32): i32;
function @extern("stasis_jit_ad_gameplay_blocked") ad_gameplay_blocked(): i32;
function @extern("stasis_jit_ad_take_reward") ad_take_reward(handle: i32): i32;
function @extern("stasis_jit_ad_release") ad_release(handle: i32): void;
function @extern("stasis_jit_portal_lifecycle") portal_lifecycle(event: i32): void;
function main(): i32 {
    let handle: i32 = ad_request(0);
    return ad_poll(handle) + ad_gameplay_blocked() + ad_take_reward(handle);
}
function tick(): i32 { ad_release(0); portal_lifecycle(1); return 0; }
function render(): i32 { return 0; }
"#,
    )
    .expect("write ad-importing fixture");

    let package = || {
        let result = package_with_extra_args(&workspace, &["--portal-profile", "gamedistribution"]);
        assert!(
            result.status.success(),
            "portal package failed: stdout={} stderr={}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        workspace.join("dist/web_portal_probe-web-gamedistribution")
    };
    let output = package();
    let archive_path = output.join("gamedistribution-upload.zip");
    let first_zip = fs::read(&archive_path).expect("provider upload archive");
    let first_hash = Sha256::digest(&first_zip);

    let runtime = fs::read_to_string(output.join("game.js")).expect("portal game runtime");
    let config = runtime_config(&runtime);
    assert_eq!(config["portal"]["provider"], "gamedistribution");
    assert_eq!(config["portal"]["game_id"], "public-game-833");
    let module_bytes = fs::read(output.join("ad_lifecycle.js")).expect("ad lifecycle module");
    assert_eq!(
        config["adLifecycleUrl"],
        format!("ad_lifecycle.js?hash={:x}", Sha256::digest(&module_bytes))
    );
    let index = fs::read_to_string(output.join("index.html")).expect("portal index");
    for expected in [
        "id=\"stasis-ad-controls\"",
        "id=\"stasis-ad-watch\"",
        "id=\"stasis-ad-cancel\"",
        "id=\"stasis-ad-status\"",
    ] {
        assert!(
            index.contains(expected),
            "missing accessible ad control {expected}"
        );
    }

    let imports = Command::new("node")
        .arg("-e")
        .arg("const fs = require('node:fs'); const module = new WebAssembly.Module(fs.readFileSync(process.argv[1])); process.stdout.write(JSON.stringify(WebAssembly.Module.imports(module).filter(item => item.module === 'env').map(item => item.name).filter(name => name.startsWith('stasis_jit_ad_') || name === 'stasis_jit_portal_lifecycle').sort()));")
        .arg(output.join("game.wasm"))
        .output()
        .expect("inspect portal Wasm imports");
    assert!(
        imports.status.success(),
        "portal import inspection failed: {}",
        String::from_utf8_lossy(&imports.stderr)
    );
    let imports: Vec<String> = serde_json::from_slice(&imports.stdout).expect("decode imports");
    assert_eq!(
        imports,
        [
            "stasis_jit_ad_gameplay_blocked",
            "stasis_jit_ad_poll",
            "stasis_jit_ad_release",
            "stasis_jit_ad_request",
            "stasis_jit_ad_take_reward",
            "stasis_jit_portal_lifecycle",
        ]
    );

    let inspect_zip = Command::new("python")
        .arg("-c")
        .arg("import json,pathlib,sys,zipfile; z=zipfile.ZipFile(sys.argv[1]); bad=z.testzip(); names=z.namelist(); assert bad is None, f'bad member: {bad}'; assert names == sorted(names), 'entries are not sorted'; assert 'index.html' in names, 'index.html is not at archive root'; assert all(not n.startswith('/') and '..' not in pathlib.PurePosixPath(n).parts for n in names), 'unsafe archive path'; assert not any(n.endswith('.zip') for n in names), 'archive includes itself'; print(json.dumps(names))")
        .arg(&archive_path)
        .output()
        .expect("inspect upload archive with Python zipfile");
    assert!(
        inspect_zip.status.success(),
        "upload ZIP is invalid: {}",
        String::from_utf8_lossy(&inspect_zip.stderr)
    );
    let entries: Vec<String> =
        serde_json::from_slice(&inspect_zip.stdout).expect("decode ZIP files");
    for required in ["game.js", "game.wasm", "ad_lifecycle.js", "index.html"] {
        assert!(
            entries.iter().any(|entry| entry == required),
            "ZIP missing {required}"
        );
    }

    let second = package();
    assert_eq!(
        Sha256::digest(fs::read(second.join("gamedistribution-upload.zip")).expect("second ZIP")),
        first_hash,
        "same package inputs must produce the same upload archive"
    );
    fs::remove_dir_all(&workspace).expect("clean portal package fixture");
}

#[test]
fn web_package_rejects_invalid_portal_cli_combinations_before_building() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-portal-cli-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create portal CLI fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_portal_cli_probe","entry":"src/main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write no-portal manifest");
    fs::write(
        workspace.join("src/main.stasis"),
        "function main(): i32 { return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
    )
    .expect("write CLI fixture source");

    for (args, expected) in [
        (
            vec!["--portal-profile", "none", "--portal-game-id", "id-1"],
            "does not accept a game ID",
        ),
        (
            vec!["--portal-profile", "gamedistribution"],
            "requires --portal-game-id",
        ),
        (
            vec!["--portal-profile", "poki", "--portal-game-id", "id-1"],
            "does not accept a game ID",
        ),
        (
            vec!["--portal-game-id", "gm-public-833"],
            "requires a manifest profile",
        ),
        (
            vec![
                "--portal-profile",
                "gamemonetize",
                "--portal-game-id",
                "bad/id",
            ],
            "game ID",
        ),
    ] {
        let result = package_with_extra_args(&workspace, &args);
        assert!(
            !result.status.success(),
            "invalid args unexpectedly succeeded: {args:?}"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "expected error {expected:?}, got {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    let result = Command::new(env!("CARGO_BIN_EXE_stasis"))
        .arg("package")
        .arg("--workspace")
        .arg(&workspace)
        .arg("--target")
        .arg("desktop")
        .arg("--portal-profile")
        .arg("crazygames")
        .arg("--json")
        .output()
        .expect("run non-Web portal CLI check");
    assert!(
        !result.status.success(),
        "portal options must reject non-Web targets"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("only supported for --target web"),
        "unexpected non-Web validation: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(
        !workspace.join("dist/web_portal_cli_probe-web").exists(),
        "invalid option must fail before package output is created"
    );
    fs::remove_dir_all(&workspace).expect("clean portal CLI fixture");
}

#[test]
fn web_package_profiles_cover_all_providers_and_none_without_guest_imports() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-portal-switch-test-{}", stamp()));
    fs::create_dir_all(workspace.join("src")).expect("create profile-switch fixture");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"web_portal_switch","entry":"src/main.stasis","tests":"tests","output":"build","web":{"portal":{"provider":"crazygames"}}}"#,
    )
    .expect("write CrazyGames manifest profile");
    fs::write(
        workspace.join("src/main.stasis"),
        "function main(): i32 { return 0; } function tick(): i32 { return 0; } function render(): i32 { return 0; }",
    )
    .expect("write no-ad-import source");

    let profiles = [
        ("crazygames", Vec::<&str>::new(), None),
        (
            "gamemonetize",
            vec![
                "--portal-profile",
                "gamemonetize",
                "--portal-game-id",
                "gm-public-833",
            ],
            Some("gm-public-833"),
        ),
        (
            "gamedistribution",
            vec![
                "--portal-profile",
                "gamedistribution",
                "--portal-game-id",
                "gd-public-833",
            ],
            Some("gd-public-833"),
        ),
        ("poki", vec!["--portal-profile", "poki"], None),
    ];
    for (provider, args, game_id) in profiles {
        let result = package_with_extra_args(&workspace, &args);
        assert!(
            result.status.success(),
            "{provider} package failed: stdout={} stderr={}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        let output = workspace.join(format!("dist/web_portal_switch-web-{provider}"));
        assert!(
            output.join("ad_lifecycle.js").is_file(),
            "{provider} module missing without guest imports"
        );
        assert!(
            output.join(format!("{provider}-upload.zip")).is_file(),
            "{provider} upload archive missing"
        );
        let runtime = fs::read_to_string(output.join("game.js")).expect("read profile runtime");
        let config = runtime_config(&runtime);
        assert_eq!(config["portal"]["provider"], provider);
        if let Some(game_id) = game_id {
            assert_eq!(config["portal"]["game_id"], game_id);
        } else {
            assert!(config["portal"].get("game_id").is_none());
        }
        let inspect_zip = Command::new("python")
            .arg("-c")
            .arg("import json,sys,zipfile; z=zipfile.ZipFile(sys.argv[1]); bad=z.testzip(); names=z.namelist(); assert bad is None, f'bad member: {bad}'; assert names == sorted(names), 'entries are not sorted'; assert 'index.html' in names, 'index.html is not at archive root'; print(json.dumps(names))")
            .arg(output.join(format!("{provider}-upload.zip")))
            .output()
            .expect("validate profile ZIP");
        assert!(
            inspect_zip.status.success(),
            "{provider} upload ZIP is invalid: {}",
            String::from_utf8_lossy(&inspect_zip.stderr)
        );
        let wasm_ad_imports = Command::new("node")
            .arg("-e")
            .arg("const fs = require('node:fs'); const module = new WebAssembly.Module(fs.readFileSync(process.argv[1])); const imports = WebAssembly.Module.imports(module).filter(item => item.module === 'env' && (item.name.startsWith('stasis_jit_ad_') || item.name === 'stasis_jit_portal_lifecycle')); process.stdout.write(JSON.stringify(imports));")
            .arg(output.join("game.wasm"))
            .output()
            .expect("inspect no-ad-import Wasm");
        assert!(wasm_ad_imports.status.success());
        let wasm_ad_imports: Vec<serde_json::Value> =
            serde_json::from_slice(&wasm_ad_imports.stdout).expect("decode Wasm imports");
        assert!(
            wasm_ad_imports.is_empty(),
            "portal SDK loading is independent of guest ad imports"
        );
    }

    let explicit_output = Path::new("build/explicit-portal-output");
    let explicit_result = package_with_extra_args(
        &workspace,
        &[
            "--portal-profile",
            "gamedistribution",
            "--portal-game-id",
            "gd-explicit-833",
            "--out",
            explicit_output.to_str().expect("UTF-8 package path"),
        ],
    );
    assert!(
        explicit_result.status.success(),
        "explicit portal output failed: stdout={} stderr={}",
        String::from_utf8_lossy(&explicit_result.stdout),
        String::from_utf8_lossy(&explicit_result.stderr)
    );
    assert!(
        workspace
            .join(explicit_output)
            .join("gamedistribution-upload.zip")
            .is_file(),
        "--out must be the exact portal package directory"
    );

    let result = package_with_extra_args(&workspace, &["--portal-profile", "none"]);
    assert!(
        result.status.success(),
        "none override failed: stdout={} stderr={}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let none_output = workspace.join("dist/web_portal_switch-web");
    let none_runtime = fs::read_to_string(none_output.join("game.js")).expect("none runtime");
    let none_config = runtime_config(&none_runtime);
    assert_eq!(none_config["portal"]["provider"], "none");
    assert!(none_config.get("adLifecycleUrl").is_none());
    assert!(!none_output.join("ad_lifecycle.js").exists());
    assert!(!none_output.join("crazygames-upload.zip").exists());
    fs::remove_dir_all(&workspace).expect("clean profile-switch fixture");
}

#[test]
fn network_web_package_embeds_retained_nested_assets_only() {
    let root = repo_root();
    let source = root.join("samples/windows_launch_smoke");
    let workspace = root.join(format!("build/network-bundle-fixture-{}", stamp()));
    copy_tree(&source, &workspace);

    fs::create_dir_all(workspace.join("assets/fonts")).expect("create nested font directory");
    fs::copy(
        workspace.join("assets/smoke.ttf"),
        workspace.join("assets/fonts/ui.ttf"),
    )
    .expect("copy retained font fixture");
    fs::copy(
        workspace.join("assets/smoke.ttf"),
        workspace.join("assets/fonts/loading.ttf"),
    )
    .expect("copy configured loading font fixture");
    let source_path = workspace.join("main.stasis");
    let source_text = fs::read_to_string(&source_path)
        .expect("read network fixture source")
        .replace("/assets/smoke.ttf", "/assets/fonts/ui.ttf");
    assert!(source_text.contains("load_font(\"/assets/fonts/ui.ttf\""));
    fs::write(&source_path, source_text).expect("rewrite retained font path");

    let unused_path = workspace.join("assets/fonts/unused.ttf");
    fs::copy(workspace.join("assets/smoke.ttf"), &unused_path).expect("copy unused font fixture");
    let unused = fs::read(&unused_path).expect("read unused font fixture");
    let manifest_path = workspace.join("assets/manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read fixture asset manifest"))
            .expect("parse fixture asset manifest");
    let assets = manifest["assets"].as_array_mut().expect("asset entries");
    assets
        .iter_mut()
        .find(|asset| asset["id"] == "smoke_font")
        .expect("font entry")["path"] = serde_json::Value::String("assets/fonts/ui.ttf".into());
    assets.push(serde_json::json!({
        "id": "unused_asset",
        "path": "assets/fonts/unused.ttf",
        "content_sha256": format!("{:x}", Sha256::digest(&unused)),
        "format": {"kind": "font", "encoding": "ttf"},
        "dependencies": []
    }));
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("encode fixture asset manifest"),
    )
    .expect("write fixture asset manifest");

    let mut project: serde_json::Value = serde_json::from_slice(
        &fs::read(workspace.join("stasis.json")).expect("read fixture project manifest"),
    )
    .expect("parse fixture project manifest");
    project["capabilities"] = serde_json::json!({"network": true});
    project["libraries"] = serde_json::json!({
        "selections": {"stasis.network": {"features": ["host"]}}
    });
    project["web"] = serde_json::json!({
        "entry": "main.stasis",
        "loading_font": "/assets/fonts/loading.ttf"
    });
    fs::write(
        workspace.join("stasis.json"),
        serde_json::to_vec_pretty(&project).expect("encode fixture project manifest"),
    )
    .expect("write fixture project manifest");

    let relative_output = PathBuf::from(format!("build/network-bundle-output-{}", stamp()));
    let output = package(&workspace, &relative_output);
    let asset_identity: AssetPackageIdentity = serde_json::from_slice(
        &fs::read(output.join(ASSET_PACKAGE_IDENTITY_PATH)).expect("asset package identity"),
    )
    .expect("parse asset package identity");
    asset_identity.validate().expect("valid asset identity");
    assert_eq!(
        asset_identity.manifest_sha256,
        format!(
            "{:x}",
            Sha256::digest(fs::read(output.join("assets/manifest.json")).unwrap())
        )
    );
    let runtime = fs::read_to_string(output.join("game.js")).expect("packaged Web runtime");
    let loading_font = fs::read(output.join("assets/fonts/loading.ttf"))
        .expect("read staged configured loading font");
    let loading_font_url = format!(
        "assets/fonts/loading.ttf?hash={:x}",
        Sha256::digest(&loading_font)
    );
    let index = fs::read_to_string(output.join("index.html")).expect("packaged Web index");
    assert!(index.contains(&loading_font_url));
    assert!(!runtime.contains("\"schema\":\"stasis.asset_package\""));
    assert!(!runtime.contains(&asset_identity.manifest_sha256));
    let config = runtime_config(&runtime);
    assert!(config.get("replayIdentity").is_none());
    assert!(config.get("replayControllerUrl").is_none());
    assert!(!output.join("replay_controller.mjs").exists());
    let bundle = StaticBundle::decode(
        &fs::read(output.join("network_guest.bundle")).expect("read network guest bundle"),
    )
    .expect("decode network guest bundle");
    for core in ["index.html", "game.js", "game.wasm"] {
        assert!(
            bundle.get(core).is_some(),
            "missing core bundle file {core}"
        );
    }
    assert!(bundle.get("replay_controller.mjs").is_none());
    assert_eq!(
        bundle.get("game.js").expect("bundled game.js").bytes,
        fs::read(output.join("game.js")).expect("final game.js")
    );
    let expected_font = fs::read(output.join("assets/fonts/ui.ttf")).expect("read staged font");
    let font = bundle
        .get("assets/fonts/ui.ttf")
        .expect("retained nested font");
    assert_eq!(font.mime, "font/ttf");
    assert_eq!(font.bytes, expected_font);
    assert_eq!(
        bundle
            .get("assets/fonts/loading.ttf")
            .expect("configured loading font")
            .bytes,
        loading_font
    );
    assert!(bundle.get("assets/fonts/unused.ttf").is_none());

    fs::remove_dir_all(&workspace).expect("clean network fixture");
}

#[test]
fn pong_packages_the_single_webgl2_runtime_with_unused_features_stripped() {
    let workspace = repo_root().join("samples/pong_web_minimal");
    let relative_output = PathBuf::from(format!("build/web-package-test-{}", stamp()));
    let output = package(&workspace, &relative_output);

    let wasm = fs::read(output.join("game.wasm")).expect("minimal Pong Wasm");
    let runtime = fs::read_to_string(output.join("game.js"))
        .expect("Pong runtime")
        .replace("\r\n", "\n");
    let index = fs::read_to_string(output.join("index.html")).expect("minimal Pong index");
    for reachable in ["main", "tick", "render", "web_draw_rect"] {
        assert!(
            wasm.windows(reachable.len())
                .any(|window| window == reachable.as_bytes()),
            "missing reachable Pong dependency {reachable}"
        );
    }
    for omitted in [
        "unused_audio_feature",
        "unused_keyboard_feature",
        "web_play_tone",
        "web_input_axis",
    ] {
        assert!(
            !wasm
                .windows(omitted.len())
                .any(|window| window == omitted.as_bytes()),
            "Wasm retained unreachable dependency {omitted}"
        );
        assert!(!runtime.contains(omitted), "JS retained {omitted}");
    }
    assert!(!runtime.contains("AudioContext"));
    assert!(runtime.contains("keydown"));
    assert!(runtime.contains("pointerdown"));
    assert!(!index.contains("Enable sound"));
    for expected in [
        "dataset.wasmRenderMs",
        "dataset.browserReplayMs",
        "dataset.frameWorkMs",
        "dataset.worstFrameWorkMs",
        "dataset.backend",
        "dataset.hostReplayMs",
        "dataset.renderPrepMs",
        "dataset.gpuSubmitMs",
        "dataset.presentWaitMs",
        "PERF_ROLLING_CAPACITY",
        "recordPerformanceWorst",
        "recordPerformanceWorst(",
        "getContext",
    ] {
        assert!(
            runtime.contains(expected),
            "single runtime missing {expected}"
        );
    }
    assert!(!runtime.contains("N/A"));
    assert!(!runtime.contains("game_minimal"));

    let standard = repo_root().join("samples/pong_web_standard");
    let standard_runtime =
        fs::read_to_string(standard.join("game.js")).expect("standard Pong runtime");
    let standard_index =
        fs::read_to_string(standard.join("index.html")).expect("standard Pong index");
    for omitted in ["AudioContext", "keydown", "pointerdown"] {
        assert!(
            !standard_runtime.contains(omitted),
            "standard JS retained {omitted}"
        );
        assert!(
            !standard_index.contains(omitted),
            "standard HTML retained {omitted}"
        );
    }
    for expected in [
        "requestAnimationFrame(frame)",
        "context.fillRect",
        "context.fillText",
        "SCREEN_WIDTH = 640",
        "SCREEN_HEIGHT = 360",
    ] {
        assert!(
            standard_runtime.contains(expected),
            "standard JS missing {expected}"
        );
    }

    fs::remove_dir_all(&output).expect("clean Pong package");
}

#[test]
fn existing_windows_game_packages_command_buffers_sprites_and_font_for_web() {
    let workspace = repo_root().join("samples/windows_launch_smoke");
    let relative_output = PathBuf::from(format!("build/web-package-test-{}", stamp()));
    let output = package(&workspace, &relative_output);

    let wasm = fs::read(output.join("game.wasm")).expect("existing game Wasm");
    assert!(wasm.starts_with(b"\0asm\x01\0\0\0"));
    assert!(wasm.windows(6).any(|window| window == b"memory"));
    let runtime = fs::read_to_string(output.join("game.js")).expect("existing game runtime");
    for expected in [
        "gfx_cmd_i32",
        "gfx_cmd_f32",
        "stasis_jit_gfx_cache_text",
        "sysMemcpyI32",
        "sysMemcpyF32",
        "pointerCount",
        "pointerleave",
        "pointerup",
        "pointercancel",
    ] {
        assert!(
            runtime.contains(expected),
            "missing web runtime data {expected}"
        );
    }
    assert!(!runtime.contains("AudioContext"));
    assert!(!runtime.contains("audio_init"));
    let index = fs::read_to_string(output.join("index.html")).expect("existing game index");
    assert!(!index.contains("Enable sound"));
    let config = runtime_config(&runtime);
    assert_eq!(config["assets"], serde_json::json!({}));
    let replay_controller =
        fs::read(output.join("replay_controller.mjs")).expect("packaged replay controller");
    let replay_controller_url = format!(
        "replay_controller.mjs?hash={:x}",
        Sha256::digest(&replay_controller)
    );
    assert_eq!(config["replayControllerUrl"], replay_controller_url);
    assert!(runtime.contains(&replay_controller_url));
    let replay_identity = config["replayIdentity"]
        .as_object()
        .expect("complete packaged replay identity");
    assert_eq!(replay_identity.len(), 2);
    assert!(replay_identity.contains_key("compatibility"));
    assert!(replay_identity.contains_key("consumer"));
    let compatibility = replay_identity["compatibility"]
        .as_object()
        .expect("portable replay compatibility");
    for field in [
        "stasis_version",
        "release_id",
        "source_sha256",
        "state_layout_sha256",
        "compiler_layout_sha256",
        "asset_manifest_sha256",
        "host_schema_version",
        "host_i32_count",
        "host_f32_count",
        "input_usage_sha256",
        "tick_rate_hz",
        "hash_scope",
        "determinism_profile",
        "controller_schema_version",
        "observed_i32",
        "observed_f32",
    ] {
        assert!(
            compatibility.contains_key(field),
            "missing replay compatibility {field}"
        );
    }
    let consumer = replay_identity["consumer"]
        .as_object()
        .expect("Web replay consumer provenance");
    assert_eq!(consumer["target"], "wasm32-web");
    assert_eq!(consumer["runtime_sha256"].as_str().map(str::len), Some(64));
    assert_eq!(compatibility["hash_scope"], "simulation_after_tick");
    assert_eq!(
        compatibility["asset_manifest_sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    for hash in [
        "source_sha256",
        "state_layout_sha256",
        "compiler_layout_sha256",
        "input_usage_sha256",
    ] {
        assert_eq!(
            compatibility[hash].as_str().map(str::len),
            Some(64),
            "invalid {hash}"
        );
    }
    let asset_urls = config["asset_urls"]
        .as_object()
        .expect("hashed release asset URLs");
    for path in ["assets/smoke.png", "assets/smoke.svg", "assets/smoke.ttf"] {
        let bytes = fs::read(output.join(path)).expect("read staged smoke asset");
        let expected = format!("{path}?hash={:x}", Sha256::digest(&bytes));
        assert_eq!(asset_urls[path], expected);
        assert!(runtime.contains(&expected));
    }
    let wasm_bytes = fs::read(output.join("game.wasm")).expect("read existing game Wasm");
    let runtime_bytes = fs::read(output.join("game.js")).expect("read existing game runtime");
    let wasm_url = format!("game.wasm?hash={:x}", Sha256::digest(&wasm_bytes));
    let game_url = format!("game.js?hash={:x}", Sha256::digest(&runtime_bytes));
    assert!(runtime.contains(&wasm_url));
    assert!(index.contains(&format!(r#"<script src="{game_url}"></script>"#)));
    let smoke = config["asset_metadata"]["assets/smoke.png"]
        .as_object()
        .expect("release smoke metadata");
    assert_eq!(smoke["prepared_width"], 64);
    assert!(smoke.keys().all(|field| [
        "encoding",
        "prepared_width",
        "prepared_height",
        "logical_width",
        "logical_height"
    ]
    .contains(&field.as_str())));
    for removed in [
        "path",
        "prepared_bytes",
        "source_bytes",
        "source_sha256",
        "prepared_sha256",
    ] {
        assert!(!smoke.contains_key(removed), "release retained {removed}");
    }
    assert!(config.get("asset_package").is_none());
    let provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("stasis_provenance.json")).expect("asset provenance"),
    )
    .expect("parse asset provenance");
    let audit = &provenance["web_package"]["asset_metadata_audit"]["assets/smoke.png"];
    assert_eq!(audit["path"], "assets/smoke.png");
    assert_eq!(audit["prepared_bytes"], 455);
    assert_eq!(audit["source_bytes"], 455);
    assert_eq!(
        audit["source_sha256"],
        "98d61197c8db539121336207a1cc722093a0d3e0acd5ef5196c1eda3e9b92d72"
    );
    assert!(!runtime.contains("../assets/"));
    for expected in [
        "data:image/png;base64,",
        "data:image/svg+xml;base64,",
        "data:font/ttf;base64,",
    ] {
        assert!(
            !runtime.contains(expected),
            "web runtime embedded {expected}"
        );
    }
    assert!(output.join("assets/smoke.png").is_file());
    assert!(output.join("assets/smoke.svg").is_file());
    assert!(output.join("assets/smoke.ttf").is_file());

    fs::remove_dir_all(&output).expect("clean existing game web package");
}

#[test]
fn brickout_line_batch_packages_with_canonical_repo_stdlib_for_web() {
    let repository = repo_root();
    let workspace = repository
        .join("build")
        .join(format!("web-brickout-line-batch-test-{}", stamp()));
    let sample = repository.join("samples/brickout_revenge");
    copy_tree(&sample, &workspace.join("samples/brickout_revenge"));
    copy_tree(&repository.join("src"), &workspace.join("src"));
    copy_tree(&sample.join("assets"), &workspace.join("assets"));
    fs::write(
        workspace.join("main.stasis"),
        r#"import "samples/brickout_revenge/brickout_revenge.stasis";

function render(): i32 { return 0; }
"#,
    )
    .expect("write Brickout web entry adapter");
    fs::write(
        workspace.join("stasis.json"),
        r#"{"manifest_version":1,"name":"brickout_line_batch_web","entry":"main.stasis","tests":"tests","output":"build"}"#,
    )
    .expect("write Brickout web manifest");

    let asset_shapes = [
        ("paddle.svg", 128, 24),
        ("ball.svg", 32, 32),
        ("brick_basic.svg", 160, 64),
        ("brick_basic_turret.svg", 160, 64),
        ("brick_basic_fx.svg", 160, 64),
        ("brick_armored.svg", 160, 64),
        ("brick_armored_turret.svg", 160, 64),
        ("brick_armored_fx.svg", 160, 64),
        ("brick_reflector.svg", 160, 64),
        ("brick_reflector_fx.svg", 160, 64),
    ];
    let assets = asset_shapes
        .iter()
        .map(|(name, width, height)| {
            let bytes =
                fs::read(workspace.join("assets").join(name)).expect("read Brickout sprite asset");
            serde_json::json!({
                "id": name.trim_end_matches(".svg"),
                "path": format!("assets/{name}"),
                "content_sha256": format!("{:x}", Sha256::digest(bytes)),
                "format": {
                    "kind": "sprite",
                    "encoding": "svg",
                    "width": width,
                    "height": height
                },
                "dependencies": []
            })
        })
        .collect::<Vec<_>>();
    fs::write(
        workspace.join("assets/manifest.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "stasis-assets",
            "version": 1,
            "assets": assets
        }))
        .expect("serialize Brickout asset manifest"),
    )
    .expect("write Brickout asset manifest");

    let output = package(&workspace, Path::new("build/web-package"));
    assert!(output.join("game.wasm").is_file());
    assert!(output.join("game.js").is_file());
    assert!(output.join("index.html").is_file());

    fs::remove_dir_all(&workspace).expect("clean Brickout web fixture");
}

#[test]
fn web_packages_keep_gl_error_polling_only_for_targeted_gpu_operations() {
    let workspace = repo_root().join("samples/windows_launch_smoke");
    for development in [false, true] {
        let relative_output = PathBuf::from(format!(
            "build/webgl-error-polling-{}-{}",
            if development {
                "development"
            } else {
                "release"
            },
            stamp()
        ));
        let output = package_with_mode(&workspace, &relative_output, development);
        let runtime = fs::read_to_string(output.join("game.js")).expect("read packaged runtime");

        assert_eq!(
            runtime.matches("gl.getError()").count(),
            2,
            "ordinary draw paths must not add WebGL error polls (development={development})"
        );
        assert_eq!(
            runtime.matches("failIfBad").count(),
            6,
            "atlas setup, allocation, and upload operations must retain targeted checks (development={development})"
        );
        assert_eq!(
            runtime.matches("failIfBad=()=>").count() + runtime.matches("failIfBad = () =>").count(),
            1,
            "the packaged runtime must retain exactly one failIfBad helper (development={development})"
        );
        assert_eq!(
            runtime.matches("drainPendingErrors").count(),
            6,
            "queued draw errors must be drained before targeted atlas operations (development={development})"
        );
        assert_eq!(
            runtime.matches("drainPendingErrors=()=>").count()
                + runtime.matches("drainPendingErrors = () =>").count(),
            1,
            "the packaged runtime must retain exactly one error-drain helper (development={development})"
        );
        assert!(
            runtime.contains("isContextLost"),
            "context-loss detection was removed"
        );
        assert!(
            runtime.contains("texSubImage2D"),
            "targeted atlas upload check was removed"
        );
        if development {
            let draw = runtime
                .split("const draw = (values, count, texture) => {")
                .nth(1)
                .and_then(|runtime| runtime.split("return (gpuBatcher = {").next())
                .expect("development WebGL draw function");
            assert!(draw.contains("failIfLost();"));
            assert!(!draw.contains("failIfBad();"));
            assert!(!draw.contains("getError"));
        }

        fs::remove_dir_all(output).expect("clean WebGL error polling package");
    }
}

#[test]
fn development_web_package_remains_readable_and_retains_asset_diagnostics() {
    let workspace = repo_root().join("samples/windows_launch_smoke");
    let relative_output = PathBuf::from(format!("build/web-development-test-{}", stamp()));
    let output = package_development(&workspace, &relative_output);
    let runtime = fs::read_to_string(output.join("game.js")).expect("development game.js");
    let runtime_bytes = fs::read(output.join("game.js")).expect("development game bytes");
    let wasm_bytes = fs::read(output.join("game.wasm")).expect("development Wasm bytes");
    let index = fs::read_to_string(output.join("index.html")).expect("development index");
    let wasm_url = format!("game.wasm?hash={:x}", Sha256::digest(&wasm_bytes));
    let game_url = format!("game.js?hash={:x}", Sha256::digest(&runtime_bytes));
    assert!(runtime.contains(&wasm_url));
    assert!(index.contains(&format!(r#"<script src="{game_url}"></script>"#)));
    assert!(runtime.contains("const canvas = document.getElementById"));
    assert!(runtime.contains("const rasterSprite = async request =>"));
    assert!(runtime.lines().count() > 1000);

    let config = runtime_config(&runtime);
    let asset_urls = config["asset_urls"]
        .as_object()
        .expect("hashed development asset URLs");
    for path in ["assets/smoke.png", "assets/smoke.svg", "assets/smoke.ttf"] {
        let bytes = fs::read(output.join(path)).expect("read development asset");
        let expected = format!("{path}?hash={:x}", Sha256::digest(&bytes));
        assert_eq!(asset_urls[path], expected);
        assert!(runtime.contains(&expected));
    }
    let smoke = config["asset_metadata"]["assets/smoke.png"]
        .as_object()
        .expect("development smoke metadata");
    for diagnostic in [
        "path",
        "prepared_bytes",
        "source_bytes",
        "source_sha256",
        "prepared_sha256",
    ] {
        assert!(
            smoke.contains_key(diagnostic),
            "development omitted {diagnostic}"
        );
    }
    assert_eq!(config["asset_package"]["schema"], "stasis.asset_package");

    let provenance: serde_json::Value = serde_json::from_slice(
        &fs::read(output.join("stasis_provenance.json")).expect("development provenance"),
    )
    .expect("parse development provenance");
    let metrics = &provenance["web_package"]["size_metrics"];
    assert_eq!(metrics["javascript_minified"], false);
    assert_eq!(
        metrics["javascript"]["before"],
        metrics["javascript"]["after"]
    );
    assert_eq!(
        metrics["asset_metadata"]["before"],
        metrics["asset_metadata"]["after"]
    );

    fs::remove_dir_all(&output).expect("clean development Web package");
}

#[test]
fn configured_web_loading_font_is_staged_and_missing_font_fails_check() {
    let source = repo_root().join("samples/windows_launch_smoke");
    let workspace = repo_root()
        .join("build")
        .join(format!("web-loading-font-test-{}", stamp()));
    copy_tree(&source, &workspace);
    let manifest_path = workspace.join("stasis.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read fixture manifest"))
            .expect("parse fixture manifest");
    manifest["web"] = serde_json::json!({"loading_font": "/assets/smoke.ttf"});
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize fixture manifest"),
    )
    .expect("write fixture manifest");

    let output = package(&workspace, Path::new("build/web-package"));
    let index = fs::read_to_string(output.join("index.html")).expect("read configured index");
    let font_bytes = fs::read(output.join("assets/smoke.ttf")).expect("read loading font");
    let font_url = format!("assets/smoke.ttf?hash={:x}", Sha256::digest(&font_bytes));
    let game_bytes = fs::read(output.join("game.js")).expect("read configured game runtime");
    let game_url = format!("game.js?hash={:x}", Sha256::digest(&game_bytes));
    assert!(index.contains(&format!(
        r#"<link rel="preload" href="{font_url}" as="font" type="font/ttf" crossorigin>"#
    )));
    assert!(index.contains(&format!(
        r#"@font-face {{ font-family: "StasisLoadingFont"; src: url("{font_url}") format("truetype");"#
    )));
    assert!(index.contains(&format!(r#"<script src="{game_url}"></script>"#)));
    assert!(output.join("assets/smoke.ttf").is_file());
    fs::remove_dir_all(&output).expect("clean configured package");

    manifest["web"]["loading_font"] = serde_json::json!("assets/smoke.ttf");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize relative manifest"),
    )
    .expect("write relative manifest");
    let relative_output = package(&workspace, Path::new("build/web-package-relative"));
    let relative_index =
        fs::read_to_string(relative_output.join("index.html")).expect("read relative index");
    let relative_font_bytes =
        fs::read(relative_output.join("assets/smoke.ttf")).expect("read relative loading font");
    let relative_font_url = format!(
        "assets/smoke.ttf?hash={:x}",
        Sha256::digest(&relative_font_bytes)
    );
    assert!(relative_index.contains(&format!(
        r#"<link rel="preload" href="{relative_font_url}" as="font" type="font/ttf" crossorigin>"#
    )));
    assert!(relative_output.join("assets/smoke.ttf").is_file());
    fs::remove_dir_all(&relative_output).expect("clean relative package");

    manifest["web"]["loading_font"] = serde_json::json!("/assets/missing.ttf");
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize missing manifest"),
    )
    .expect("write missing manifest");
    let check = Command::new(env!("CARGO_BIN_EXE_stasis"))
        .arg("check")
        .arg("--workspace")
        .arg(&workspace)
        .output()
        .expect("run missing loading font check");
    assert!(
        !check.status.success(),
        "missing loading font unexpectedly passed"
    );
    let diagnostics = format!(
        "{}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(
        diagnostics.contains("web.loading_font must name an existing file"),
        "missing font diagnostic was not clear: {diagnostics}"
    );
    fs::remove_dir_all(&workspace).expect("clean loading font fixture");
}

#[test]
fn web_atlas_budget_projects_to_runtime_and_rejects_malformed_manifest_values() {
    let source = repo_root().join("samples/windows_launch_smoke");
    let workspace = repo_root()
        .join("build")
        .join(format!("web-atlas-budget-test-{}", stamp()));
    copy_tree(&source, &workspace);
    let manifest_path = workspace.join("stasis.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("read atlas budget manifest"))
            .expect("parse atlas budget manifest");
    manifest["manifest_version"] = serde_json::json!(2);
    manifest["graphics"] = serde_json::json!({"sprite_atlas_page_size": 1024});
    let exact_budget = 9_u64 * 1024 * 1024 * 4;
    manifest["web"] = serde_json::json!({"atlas_budget_bytes": exact_budget});
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize configured atlas budget"),
    )
    .expect("write configured atlas budget");

    let release_output = package(&workspace, Path::new("build/web-atlas-budget-release"));
    let release_runtime =
        fs::read_to_string(release_output.join("game.js")).expect("read release atlas runtime");
    assert_eq!(
        runtime_config(&release_runtime)["atlasBudgetBytes"],
        exact_budget
    );
    assert_eq!(
        runtime_config(&release_runtime)["spriteAtlasPageSize"],
        1024
    );
    fs::remove_dir_all(&release_output).expect("clean release atlas package");

    let development_output =
        package_development(&workspace, Path::new("build/web-atlas-budget-development"));
    let development_runtime = fs::read_to_string(development_output.join("game.js"))
        .expect("read development atlas runtime");
    assert_eq!(
        runtime_config(&development_runtime)["atlasBudgetBytes"],
        exact_budget
    );
    assert_eq!(
        runtime_config(&development_runtime)["spriteAtlasPageSize"],
        1024
    );
    fs::remove_dir_all(&development_output).expect("clean development atlas package");

    manifest["web"] = serde_json::json!({});
    fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialize omitted atlas budget"),
    )
    .expect("write omitted atlas budget");
    let omitted_output = package(&workspace, Path::new("build/web-atlas-budget-omitted"));
    let omitted_runtime =
        fs::read_to_string(omitted_output.join("game.js")).expect("read omitted atlas runtime");
    assert!(runtime_config(&omitted_runtime)
        .get("atlasBudgetBytes")
        .is_none());
    fs::remove_dir_all(&omitted_output).expect("clean omitted atlas package");

    for (value, expected) in [
        (serde_json::json!(4_194_304.0), 4_194_304_u64),
        (serde_json::json!(5e6), 5_000_000_u64),
    ] {
        manifest["web"] = serde_json::json!({"atlas_budget_bytes": value});
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).expect("serialize integral atlas budget"),
        )
        .expect("write integral atlas budget");
        let integral_output = package(&workspace, Path::new("build/web-atlas-budget-integral"));
        let integral_runtime = fs::read_to_string(integral_output.join("game.js"))
            .expect("read integral atlas runtime");
        assert_eq!(
            runtime_config(&integral_runtime)["atlasBudgetBytes"],
            expected
        );
        fs::remove_dir_all(&integral_output).expect("clean integral atlas package");
    }

    for value in [
        serde_json::json!(0),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("4096"),
        serde_json::Value::Null,
        serde_json::json!(9_007_199_254_740_992_u64),
    ] {
        manifest["web"] = serde_json::json!({"atlas_budget_bytes": value});
        fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).expect("serialize invalid atlas budget"),
        )
        .expect("write invalid atlas budget");
        let check = Command::new(env!("CARGO_BIN_EXE_stasis"))
            .arg("check")
            .arg("--workspace")
            .arg(&workspace)
            .output()
            .expect("run invalid atlas budget check");
        assert!(
            !check.status.success(),
            "invalid atlas budget unexpectedly passed"
        );
        let diagnostics = format!(
            "{}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
        assert!(
            diagnostics
                .contains("web.atlas_budget_bytes must be a positive JavaScript safe integer"),
            "invalid atlas budget diagnostic was not field-specific: {diagnostics}"
        );
    }

    fs::remove_dir_all(&workspace).expect("clean atlas budget fixture");
}

#[test]
fn rooted_web_asset_paths_emit_package_relative_assets() {
    let root = repo_root();
    let source_workspace = root.join("samples/windows_launch_smoke");
    let workspace = root
        .join("build")
        .join(format!("web-rooted-assets-test-{}", stamp()));
    fs::create_dir_all(workspace.join("assets")).expect("create rooted web fixture");
    for file in ["stasis.json", "main.stasis"] {
        fs::copy(source_workspace.join(file), workspace.join(file)).expect("copy web fixture");
    }
    for file in ["manifest.json", "smoke.png", "smoke.svg", "smoke.ttf"] {
        fs::copy(
            source_workspace.join("assets").join(file),
            workspace.join("assets").join(file),
        )
        .expect("copy web fixture asset");
    }
    let source = fs::read_to_string(workspace.join("main.stasis"))
        .expect("read rooted web fixture source")
        .replace(
            "import \".stasis_cache/toolchain/src/stdlib/graphics.stasis\";",
            &format!(
                "import \".stasis_cache/toolchain/src/stdlib/graphics.stasis\";\n\nconst ROOTED_SMOKE_PATH: string = \"{ROOTED_WEB_ASSET}\";"
            ),
        )
        .replace("\"assets/smoke.svg\"", "ROOTED_SMOKE_PATH");
    fs::write(workspace.join("main.stasis"), source).expect("write rooted web fixture source");

    let output = package(&workspace, Path::new("build/web-package"));
    assert!(
        output.join("assets/smoke.svg").is_file(),
        "rooted asset was not emitted at its package-relative key"
    );
    let runtime = fs::read_to_string(output.join("game.js")).expect("rooted web runtime");
    let config = runtime_config(&runtime);
    let literal_table = config["stringLiteralTable"]
        .as_object()
        .expect("rooted literal metadata table");
    assert!(
        !runtime.contains(&format!("\"{ROOTED_WEB_ASSET}\"")),
        "rooted asset literal payload was duplicated into JavaScript"
    );
    assert!(
        literal_table.values().any(|metadata| {
            metadata.as_array().is_some_and(|pair| {
                pair.len() == 2
                    && pair[0].as_u64().is_some()
                    && pair[1].as_u64() == Some(ROOTED_WEB_ASSET.len() as u64)
            })
        }),
        "rooted asset literal metadata was not projected"
    );
    let wasm = fs::read(output.join("game.wasm")).expect("rooted web wasm");
    assert!(
        wasm.windows(ROOTED_WEB_ASSET.len())
            .any(|window| window == ROOTED_WEB_ASSET.as_bytes()),
        "rooted asset literal payload was not retained in Wasm memory"
    );
    assert!(
        runtime.contains("startsWith")
            && runtime.contains("/assets/")
            && runtime.contains("slice(1)"),
        "web runtime is missing the rooted-to-package-relative asset mapping"
    );

    fs::remove_dir_all(&workspace).expect("clean rooted web fixture");
}

#[test]
fn existing_audio_game_packages_wav_and_mp3_for_web_audio() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-audio-test-{}", stamp()));
    copy_tree(&root.join("samples/audio_asset_playback"), &workspace);
    copy_tree(&root.join("src"), &workspace.join("vendor/stasis/src"));
    let output = package(&workspace, Path::new("build/web-package"));

    let runtime = fs::read_to_string(output.join("game.js")).expect("audio game runtime");
    for expected in [
        "stasis_jit_asset_request_audio",
        "stasis_jit_asset_task_poll",
        "stasis_jit_asset_task_take_handle",
        "audio_play:",
        "decodeAudioData",
        "visibilitychange",
        "pagehide",
        "pageshow",
        "suspendWebAudio",
        "shutdownWebAudio",
        "pendingAudio",
        "pendingAudioFrames",
        "queuedAudioFrames",
        "allocateAudioVoiceHandle",
        "setAudioVoiceVolumePan",
        "startAudio",
        "createStereoPanner",
        ".suspend()",
        ".resume()",
        ".close()",
    ] {
        assert!(
            runtime.contains(expected),
            "missing web audio data {expected}"
        );
    }
    for expected in ["data:audio/mpeg;base64,", "data:audio/wav;base64,"] {
        assert!(
            !runtime.contains(expected),
            "web runtime embedded {expected}"
        );
    }
    assert!(!runtime.contains("audioButton"));
    assert!(runtime.contains(r#""assets":{}"#));
    assert!(!runtime.contains("../assets/"));
    assert!(output.join("assets/tone.mp3").is_file());
    assert!(output.join("assets/tone.wav").is_file());

    fs::remove_dir_all(&workspace).expect("clean existing audio web fixture");
}

#[test]
fn web_package_retains_all_public_audio_stream_imports() {
    let root = repo_root();
    let workspace = root
        .join("build")
        .join(format!("web-audio-stream-test-{}", stamp()));
    fs::create_dir_all(&workspace).expect("create AudioStream fixture");
    for file in ["stasis.json", "main.stasis"] {
        fs::copy(
            root.join("samples/audio_stream_pcm").join(file),
            workspace.join(file),
        )
        .expect("copy AudioStream fixture");
    }
    let output = package(&workspace, Path::new("build/web-package"));
    let runtime = fs::read_to_string(output.join("game.js")).expect("AudioStream runtime");
    let required = [
        "stasis_jit_audio_get_channels",
        "stasis_jit_audio_get_queued_frames",
        "stasis_jit_audio_get_sample_rate",
        "stasis_jit_audio_get_underruns",
        "stasis_jit_audio_init",
        "stasis_jit_audio_is_available",
        "stasis_jit_audio_play",
        "stasis_jit_audio_push_f32_interleaved",
        "stasis_jit_audio_shutdown",
        "stasis_jit_audio_stop",
        "stasis_jit_audio_voice_is_playing",
        "stasis_jit_audio_voice_set_paused",
        "stasis_jit_audio_voice_set_volume_pan",
    ];
    let inspection = Command::new("node")
        .arg("-e")
        .arg("const fs = require('node:fs'); const module = new WebAssembly.Module(fs.readFileSync(process.argv[1])); process.stdout.write(JSON.stringify(WebAssembly.Module.imports(module).filter(item => item.module === 'env' && item.name.startsWith('stasis_jit_audio_')).map(item => item.name).sort()));")
        .arg(output.join("game.wasm"))
        .output()
        .expect("inspect packaged AudioStream imports");
    assert!(
        inspection.status.success(),
        "AudioStream import inspection failed: {}",
        String::from_utf8_lossy(&inspection.stderr)
    );
    let imports: Vec<String> =
        serde_json::from_slice(&inspection.stdout).expect("parse AudioStream imports");
    assert_eq!(
        imports, required,
        "public fixture must retain all stream and voice imports"
    );
    for name in required {
        assert!(
            runtime.contains(&format!("{name}:")),
            "packaged runtime omitted public AudioStream binding {name}"
        );
    }
    fs::remove_dir_all(&workspace).expect("clean AudioStream web fixture");
}
