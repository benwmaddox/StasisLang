#![cfg(all(windows, target_arch = "x86_64"))]

use stasis_compiler::backend::jit::JitProcess;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlLookupFunctionEntry(pc: u64, image_base: *mut u64, history: *mut u8) -> *const u32;
}

#[test]
fn windows_finds_unwind_data_for_every_jit_function() {
    let mut process = JitProcess::new();
    process.upsert_file(
        "main.stasis",
        "global value: i32;
function add(amount: i32): void { value += amount; }
function main(): i32 { add(2); return value; }
",
    );
    process.compile().expect("compile JIT fixture");
    let functions = process.function_code_ptrs();
    assert!(!functions.is_empty());
    for (function, code_ptr) in functions {
        let mut base = 0;
        // SAFETY: the lookup only reads registered tables and writes `base`.
        let entry = unsafe { RtlLookupFunctionEntry(code_ptr, &mut base, std::ptr::null_mut()) };
        assert!(!entry.is_null(), "{:?}", function);
        assert_eq!(base, code_ptr);
    }
}
