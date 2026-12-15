use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::frontend::parser::rewrite_top_level_test_declarations;
use std::path::Path;

const STASIS_TEST_PATH: &str = "tests/stasis/surface_cache.test.stasis";
const STASIS_TESTS: &str = include_str!("../../../tests/stasis/surface_cache.test.stasis");

#[test]
fn surface_cache_stasis_tests_pass_in_the_production_jit_test_shape() {
    let (rewritten, tests) =
        rewrite_top_level_test_declarations(STASIS_TESTS).expect("discover Stasis tests");
    assert!(!tests.is_empty(), "expected surface cache behavior tests");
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
    process.upsert_file(STASIS_TEST_PATH, rewritten);
    process.compile().expect("compile surface cache tests");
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
