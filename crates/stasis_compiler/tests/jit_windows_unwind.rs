#![cfg(all(windows, target_arch = "x86_64"))]

use stasis_compiler::backend::jit::JitProcess;

fn compile(source: &str) -> JitProcess {
    let mut process = JitProcess::new();
    process.upsert_file("main.stasis", source);
    process.compile().expect("compile JIT fixture");
    process
}

#[test]
fn windows_finds_unwind_data_for_every_jit_function() {
    let process = compile(
        "global value: i32;
function add(amount: i32): void { value += amount; }
function main(): i32 { add(2); return value; }
",
    );
    let functions = process.function_code_ptrs();
    assert!(!functions.is_empty());
    for (function, code_ptr) in functions {
        assert!(
            stasis_dynload::has_jit_unwind_data_for_test(code_ptr),
            "{function:?}"
        );
    }
}

#[test]
fn unwinding_a_jit_function_restores_the_registers_it_saved() {
    // Locals that live across a call need registers that `main` must save first.
    let process = compile(
        "global value: i32;
global zero: i32;
global ratio: f32;
function next(): i32 { value += 3; return value; }
function next_ratio(): f32 { ratio += 1.5; return ratio; }
function divide(amount: i32): i32 { return amount / zero; }
function main(): i32 {
    let a: i32 = next();
    let b: i32 = next();
    let c: i32 = next();
    let d: i32 = next();
    let e: i32 = next();
    let f: i32 = next();
    let g: i32 = next();
    let x: f32 = next_ratio();
    let y: f32 = next_ratio();
    let z: f32 = next_ratio();
    let trap: i32 = divide(next());
    if (x * y < z) { return trap; }
    return a * b - c * d + e * f - g + trap;
}
",
    );
    let before = [11, 12, 13, 14, 15, 16, 17, 18];
    let (at_trap, after) =
        stasis_dynload::unwind_jit_trap_for_test(process.symbol_code_ptrs()["main"], before);
    let overwritten = |range: std::ops::Range<usize>| {
        range
            .filter(|&index| at_trap[index] != before[index])
            .count()
    };
    assert!(overwritten(0..6) >= 3, "integer registers: {at_trap:?}");
    assert!(overwritten(6..8) >= 1, "float registers: {at_trap:?}");
    assert_eq!(after, before);
}
