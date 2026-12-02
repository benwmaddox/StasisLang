use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::compiler::CompileError;

#[test]
fn unrelated_enum_return_context_is_rejected() {
    let mut process = JitProcess::new();
    process.upsert_file(
        "sample.stasis",
        "enum Horizontal { Left, }\nenum Vertical { Top, }\nfunction horizontal(): Horizontal { return Horizontal.Left; }\nfunction vertical(): Vertical { return horizontal(); }\nfunction main(): i32 { vertical(); return 0; }\n",
    );

    let error = process
        .compile()
        .expect_err("a Horizontal result must not satisfy a Vertical return");
    // Semantic analysis reports it first: an enum only exchanges values with itself.
    match error {
        CompileError::Frontend(message) => assert!(
            message.contains("expected Vertical expression but found Horizontal"),
            "unexpected diagnostic: {message}"
        ),
        other => panic!("expected frontend rejection, got {other:?}"),
    }
}
