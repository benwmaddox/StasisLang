use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::frontend::parser::rewrite_top_level_test_declarations;
use std::path::Path;
use std::sync::Mutex;

const STASIS_TEST_PATH: &str = "tests/stasis/surface_cache.test.stasis";
const STASIS_TESTS: &str = include_str!("../../../tests/stasis/surface_cache.test.stasis");

#[test]
fn surface_cache_stasis_tests_pass_in_the_production_jit_test_shape() {
    run_surface_tests(STASIS_TEST_PATH, STASIS_TESTS);
}

#[test]
fn surface_raster_and_composition_stasis_tests() {
    run_surface_tests(
        "tests/stasis/surface2d.test.stasis",
        include_str!("../../../tests/stasis/surface2d.test.stasis"),
    );
}

#[test]
fn rotation3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/rotation3d.test.stasis",
        include_str!("../../../tests/stasis/rotation3d.test.stasis"),
    );
}

#[test]
fn camera3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/camera3d.test.stasis",
        include_str!("../../../tests/stasis/camera3d.test.stasis"),
    );
}

#[test]
fn material3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/material3d.test.stasis",
        include_str!("../../../tests/stasis/material3d.test.stasis"),
    );
}

#[test]
fn prefab3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/prefab3d.test.stasis",
        include_str!("../../../tests/stasis/prefab3d.test.stasis"),
    );
}

#[test]
fn navigation_stasis_tests() {
    run_surface_tests(
        "tests/stasis/navigation.test.stasis",
        include_str!("../../../tests/stasis/navigation.test.stasis"),
    );
}

#[test]
fn collision3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/collision3d.test.stasis",
        include_str!("../../../tests/stasis/collision3d.test.stasis"),
    );
}

#[test]
fn rig3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/rig3d.test.stasis",
        include_str!("../../../tests/stasis/rig3d.test.stasis"),
    );
}

#[test]
fn stage3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/stage3d.test.stasis",
        include_str!("../../../tests/stasis/stage3d.test.stasis"),
    );
}

#[test]
fn sprite3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/sprite3d.test.stasis",
        include_str!("../../../tests/stasis/sprite3d.test.stasis"),
    );
}

#[test]
fn picking3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/picking3d.test.stasis",
        include_str!("../../../tests/stasis/picking3d.test.stasis"),
    );
}

#[test]
fn model3d_stasis_tests() {
    run_surface_tests(
        "tests/stasis/model3d.test.stasis",
        include_str!("../../../tests/stasis/model3d.test.stasis"),
    );
}

#[test]
fn procedural_mesh_and_light_stasis_tests() {
    run_surface_tests(
        "tests/stasis/mesh3d.test.stasis",
        include_str!("../../../tests/stasis/mesh3d.test.stasis"),
    );
}

#[test]
fn directional_shadow_stasis_tests() {
    run_surface_tests(
        "tests/stasis/shadow3d.test.stasis",
        include_str!("../../../tests/stasis/shadow3d.test.stasis"),
    );
}

fn run_surface_tests(path: &str, source: &str) {
    // Compiling rebinds process-wide JIT storage. Keep it exclusive until
    // this fixture has finished executing and dropped its JitProcess.
    static JIT_TEST_LOCK: Mutex<()> = Mutex::new(());
    let _guard = JIT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (rewritten, tests) =
        rewrite_top_level_test_declarations(source).expect("discover Stasis tests");
    assert!(!tests.is_empty(), "expected surface behavior tests");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root");
    let mut process = JitProcess::new();
    process
        .set_project_root(root.to_string_lossy())
        .expect("set Stasis test project root");
    process.set_required_emit_roots(
        &tests
            .iter()
            .map(|test| test.generated_function_name.clone())
            .collect::<Vec<_>>(),
    );
    process.upsert_file(path, rewritten);
    process.compile().expect("compile surface tests");
    for test in tests {
        assert!(
            process
                .execute_bool_noarg_by_name(&test.generated_function_name)
                .unwrap_or_else(|error| panic!("execute '{}': {error}", test.display_name)),
            "Stasis test returned false: {}",
            test.display_name
        );
    }
}
