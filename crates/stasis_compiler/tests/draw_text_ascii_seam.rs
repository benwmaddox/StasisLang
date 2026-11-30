use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::frontend::parser::rewrite_top_level_test_declarations;
use std::path::{Path, PathBuf};

const STASIS_TEST_PATH: &str = "tests/stasis/draw_text_ascii.test.stasis";
const STASIS_TESTS: &str = include_str!("../../../tests/stasis/draw_text_ascii.test.stasis");

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

#[test]
fn draw_text_ascii_stasis_tests_pass_in_the_production_jit_test_shape() {
    let (rewritten, tests) =
        rewrite_top_level_test_declarations(STASIS_TESTS).expect("discover Stasis tests");
    assert_eq!(tests.len(), 2, "focused behavior test count");
    let mut process = JitProcess::new();
    process
        .set_project_root(repository_root().to_string_lossy())
        .expect("set Stasis test project root");
    process.set_required_emit_roots(
        &tests
            .iter()
            .map(|test| test.generated_function_name.clone())
            .collect::<Vec<_>>(),
    );
    process.upsert_file(STASIS_TEST_PATH, rewritten);
    process.compile().expect("compile draw_text ascii tests");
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
