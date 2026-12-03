//! A struct array has one storage lane per field, one value per element. Text
//! needs bytes plus `.length` and `.char_length` per element, which no backend
//! stores, so an array of structs with a text field is a compile error in JIT,
//! AOT and Wasm. (It used to compile and store the literal's name hash.)

use stasis_compiler::backend::aot::AotProcess;
use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::backend::wasm::WasmProcess;

const SOURCE: &str = r#"
struct Label { id: i32; value: utf8[8]; }

global labels: Label[3];

function main(): i32 {
    labels[1].value = "aba";
    return labels[1].id;
}
"#;

const EXPECTED: &str = "an array of 'Label' cannot hold text field 'value'";

fn assert_rejected(backend: &str, error: String) {
    assert!(
        error.contains(EXPECTED),
        "{backend} error does not name the text field: {error}"
    );
}

#[test]
fn jit_rejects_text_fields_in_struct_arrays() {
    let mut process = JitProcess::new();
    process.upsert_file("main.stasis", SOURCE);
    let error = process
        .compile()
        .expect_err("JIT must reject the text field");
    assert_rejected("JIT", format!("{error:?}"));
}

#[test]
fn aot_rejects_text_fields_in_struct_arrays() {
    let mut process = AotProcess::new();
    process.upsert_file("main.stasis", SOURCE);
    let error = process
        .compile()
        .expect_err("AOT must reject the text field");
    assert_rejected("AOT", format!("{error:?}"));
}

#[test]
fn wasm_rejects_text_fields_in_struct_arrays() {
    let mut process = WasmProcess::new();
    process.upsert_file("main.stasis", SOURCE);
    let error = process
        .compile()
        .expect_err("Wasm must reject the text field");
    assert_rejected("Wasm", format!("{error:?}"));
}

#[test]
fn a_single_struct_keeps_its_text_field() {
    let mut process = JitProcess::new();
    process.upsert_file(
        "main.stasis",
        r#"
struct Label { id: i32; value: utf8[8]; }
global label: Label;
function count_byte(text: utf8[], b: i32): i32 {
    let count: i32 = 0;
    for (let i: i32 = 0; i < text.length; i += 1) {
        if (text[i] == b) { count += 1; }
    }
    return count;
}
function main(): i32 {
    label.value[0] = 97;
    label.value[1] = 98;
    label.value[2] = 97;
    label.value.length = 3;
    return count_byte(label.value, 97);
}
"#,
    );
    process.compile().expect("a single struct may hold text");
    assert_eq!(process.execute_i32_noarg_by_name("main"), Ok(2));
}
