use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::frontend::parser::rewrite_top_level_test_declarations;
use std::path::Path;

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

fn run_surface_tests(path: &str, source: &str) {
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
