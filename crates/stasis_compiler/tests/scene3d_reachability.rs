use stasis_compiler::backend::wasm::WasmProcess;
use std::path::Path;

fn compile_game(extra_import: &str, render: &str) -> WasmProcess {
    let mut wasm = WasmProcess::new();
    wasm.set_project_root(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .to_string_lossy(),
    )
    .expect("repository project root");
    wasm.set_required_emit_roots(&["main".into(), "tick".into(), "render".into()]);
    wasm.upsert_file(
        "game.stasis",
        format!(
            r#"
import "src/stdlib/graphics.stasis";
{extra_import}
function main(): i32 {{ return 0; }}
function tick(): i32 {{ return 0; }}
function render(): i32 {{
    {render}
    fill_rect(1.0, 2.0, 3.0, 4.0, 1.0, 1.0, 1.0, 1.0);
    return 0;
}}
"#
        ),
    );
    wasm.compile().expect("compile scene reachability fixture");
    wasm
}

#[test]
fn unused_scene3d_preserves_2d_wasm_imports_and_size() {
    let plain = compile_game("", "");
    let unused = compile_game(r#"import "src/stdlib/graphics3d.stasis";"#, "");
    assert!(!unused.imported_symbols().contains("stasis_jit_scene3d"));
    assert_eq!(unused.imported_symbols(), plain.imported_symbols());
    assert_eq!(unused.memory_layout(), plain.memory_layout());
    assert!(
        unused.module_bytes() == plain.module_bytes(),
        "an unused scene import changed the 2D WebAssembly module"
    );
}

#[test]
fn publishing_scene3d_adds_the_web_host_import() {
    let live = compile_game(
        r#"import "src/stdlib/graphics3d.stasis";
global scene: Scene3D<1, 1, 1>;
global camera: Camera3D;
global mesh: Mesh3D;"#,
        r#"camera.pixels_per_unit = 16.0;
    scene.start_mesh(mesh);
    if (!scene.triangle(mesh, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.5, 1.0)) { return 1; }
    scene.begin_scene(camera);
    if (!scene.draw_mesh(mesh, 0.0, 0.0, 0.0, 0.0, 1.0)) { return 1; }
    if (!scene.end_scene(64, 64)) { return 1; }"#,
    );
    assert!(live.imported_symbols().contains("stasis_jit_scene3d"));
}
