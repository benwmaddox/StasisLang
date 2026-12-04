use stasis_compiler::backend::jit::{JitProcess, JitScalarValue};
use std::sync::{Mutex, MutexGuard};

static JIT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn jit_test_lock() -> MutexGuard<'static, ()> {
    JIT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const SOURCE: &str = r#"
extern function sys_memcpy_u8(dst: u8[], dst_index: i32, src: u8[], src_index: i32, count: i32): void;

struct Player { lives: i32; name: ascii[8]; }

global bytes: u8[8];
global after_bytes: u8[4];
global word: ascii[__WORD__];
global other: ascii[16];
global wide: utf8[12];
global player: Player;
global halves: u16[4];
enum Shade { Light, Dark, Deep }
global shades: Shade[3];

function fill(items: u8[], start: i32): void {
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        items[i] = start + i;
    }
}

function sum(items: u8[]): i32 {
    let total: i32 = 0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        total += items[i];
    }
    return total;
}

function at(items: u8[], index: i32): i32 {
    return items[index];
}

function count_byte(text: ascii[], b: i32): i32 {
    let count: i32 = 0;
    for (let i: i32 = 0; i < text.length; i += 1) {
        if (text[i] == b) { count += 1; }
    }
    return count;
}

function set_text(dst: ascii[], value: ascii[]): i32 {
    let n: i32 = value.max_length;
    if (n > dst.max_length) { n = dst.max_length; }
    for (let i: i32 = 0; i < n; i += 1) {
        dst[i] = value[i];
    }
    dst.length = n;
    return n;
}

function shout(dst: ascii[]): void {
    for (let i: i32 = 0; i < dst.length; i += 1) {
        let b: u8 = dst[i];
        if (b >= 97 && b <= 122) { dst[i] -= 32; }
    }
}

function set_through(dst: ascii[], value: ascii[]): i32 {
    return set_text(dst, value);
}

function count_utf8(text: utf8[], b: i32): i32 {
    let count: i32 = 0;
    for (let i: i32 = 0; i < text.max_length; i += 1) {
        if (text[i] == b) { count += 1; }
    }
    return count;
}

function label(kind: i32): string {
    if (kind == 0) { return "zero"; }
    return "many";
}

function byte_len(text: utf8[]): i32 {
    return text.max_length * 100 + text.length;
}

function run_bytes(start: i32): i32 {
    after_bytes[0] = 77;
    fill(bytes, start);
    let borrowed: u8[] = bytes;
    return sum(bytes) * 1000 + at(borrowed, 7) + after_bytes[0] * 100000;
}

function run_text(): i32 {
    let first: i32 = set_text(word, "hello");
    shout(word);
    let second: i32 = set_through(other, "llama");
    return first * 10000 + second * 1000 + count_byte(word, 76) * 100 + count_byte(other, 108) * 10 + word.length;
}

function run_literals(): i32 {
    return count_byte("banana", 97) * 100 + count_utf8(label(0), 111) * 10 + count_utf8(label(1), 110);
}

function poke(text: ascii[]): void {
    text[0] = 90;
}

function run_literal_write(): i32 {
    poke("qq");
    return count_byte("qq", 113) * 10 + count_byte("qq", 90);
}

function run_field(): i32 {
    set_text(player.name, "abcdefghij");
    return player.name.length * 100 + count_byte(player.name, 104) * 10 + player.name.max_length;
}

function first3(items: u8[]): i32 {
    return items[0] + items[1] + items[2];
}

function run_text_as_bytes(): i32 {
    set_text(word, "ABC");
    return first3(word) * 100 + at(word, 1);
}

function run_utf8(): i32 {
    wide.length = 3;
    return byte_len(wide);
}

function set_chars(text: utf8[], chars: i32): i32 {
    text.char_length = chars;
    text.length += 1;
    return text.char_length * 100 + text.length;
}

function run_char_length(): i32 {
    wide.length = 4;
    wide.char_length = 2;
    let through: i32 = set_chars(wide, 3);
    return through * 10000 + wide.char_length * 100 + wide.length;
}

function widen(items: u16[], start: i32): i32 {
    let total: i32 = 0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        items[i] = start + i;
        total += items[i];
    }
    return total;
}

function run_u16(start: i32): i32 {
    return widen(halves, start);
}

function darken(items: Shade[]): i32 {
    let deep: i32 = 0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        if (items[i] == Shade.Dark) { items[i] = Shade.Deep; }
        if (items[i] == Shade.Deep) { deep += 1; }
    }
    return deep;
}

function run_enum(): i32 {
    shades[0] = Shade.Dark;
    shades[2] = Shade.Dark;
    return darken(shades);
}

function pick(kind: i32): ascii[] {
    if (kind == 0) { return word; }
    return "spare";
}

function pass_on(text: ascii[]): ascii[] {
    return text;
}

function run_returned(): i32 {
    set_text(word, "hello");
    let first: ascii[] = pick(0);
    first.length = 2;
    let again: ascii[] = pass_on(word);
    return word.length * 1000 + count_byte(pass_on(pick(1)), 101) * 100 + first.length * 10 + again.length;
}

function copy_through(dst: u8[]): void {
    sys_memcpy_u8(dst, 0, bytes, 0, 4);
}

function run_extern(start: i32): i32 {
    fill(bytes, start);
    copy_through(after_bytes);
    return after_bytes[0] * 1000 + after_bytes[3];
}

function main(): i32 {
    return 0;
}
"#;

const ROOTS: &[&str] = &[
    "main",
    "sum",
    "fill",
    "at",
    "count_byte",
    "run_bytes",
    "run_text",
    "run_literals",
    "run_literal_write",
    "run_field",
    "run_text_as_bytes",
    "run_utf8",
    "run_extern",
    "run_char_length",
    "run_u16",
    "run_returned",
    "run_enum",
];

fn source(word_capacity: i32) -> String {
    SOURCE.replace("__WORD__", &word_capacity.to_string())
}

fn compile_with(word_capacity: i32) -> JitProcess {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(
        &ROOTS
            .iter()
            .map(|root| root.to_string())
            .collect::<Vec<_>>(),
    );
    process.upsert_file("main.stasis", source(word_capacity));
    process.compile().expect("compile byte parameter fixture");
    process
}

fn compile() -> JitProcess {
    compile_with(16)
}

#[test]
fn byte_parameters_read_and_write_the_callers_bytes() {
    let _lock = jit_test_lock();
    let process = compile();
    // bytes = 10..=17: sum 108; at(7) = 17; the neighbor keeps 77.
    assert_eq!(
        process.execute_i32_onearg_by_name("run_bytes", 10),
        Ok(77 * 100_000 + 108 * 1000 + 17)
    );
    assert_eq!(
        process.read_global_collection_scalar("bytes", "", 7),
        Ok(JitScalarValue::U8(17))
    );
    assert_eq!(
        process.read_global_collection_scalar("after_bytes", "", 0),
        Ok(JitScalarValue::U8(77))
    );
    // Bytes wrap like any u8 store.
    process
        .execute_i32_onearg_by_name("run_bytes", 250)
        .expect("wrap");
    assert_eq!(
        process.read_global_collection_scalar("bytes", "", 7),
        Ok(JitScalarValue::U8(1))
    );
}

#[test]
fn text_parameters_share_the_callers_text_and_length() {
    let _lock = jit_test_lock();
    let process = compile();
    // "hello" is 5 bytes; "HELLO" has two L; "llama" has two l; length 5.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_text"),
        Ok(5 * 10000 + 5 * 1000 + 2 * 100 + 2 * 10 + 5)
    );
    assert_eq!(
        process.read_global_scalar("word.length"),
        Ok(JitScalarValue::I32(5))
    );
    assert_eq!(
        process.read_global_collection_scalar("word", "", 0),
        Ok(JitScalarValue::U8(b'H'))
    );
    // A struct field: capped at its 8 bytes.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_field"),
        Ok(8 * 100 + 10 + 8)
    );
    // Text passed where u8[] is expected: "ABC" sums to 198; at(1) is 'B'.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_text_as_bytes"),
        Ok(198 * 100 + 66)
    );
    assert_eq!(
        process.execute_i32_noarg_by_name("run_utf8"),
        Ok(12 * 100 + 3)
    );
}

#[test]
fn string_literals_are_readable_through_parameters() {
    let _lock = jit_test_lock();
    let process = compile();
    // "banana" has three a; label(0) = "zero" has one o; label(1) = "many" has one n.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_literals"),
        Ok(3 * 100 + 10 + 1)
    );
    // Twice: the literal bytes stay intact.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_literals"),
        Ok(3 * 100 + 10 + 1)
    );
}

#[test]
fn a_write_into_a_literal_argument_is_deterministic() {
    let _lock = jit_test_lock();
    let process = compile();
    let first = process
        .execute_i32_noarg_by_name("run_literal_write")
        .expect("write into a literal");
    assert_eq!(
        process.execute_i32_noarg_by_name("run_literal_write"),
        Ok(first)
    );
    // Other literals are untouched.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_literals"),
        Ok(3 * 100 + 10 + 1)
    );
}

#[test]
fn a_host_extern_still_receives_byte_parameters() {
    let _lock = jit_test_lock();
    let process = compile();
    assert_eq!(
        process.execute_i32_onearg_by_name("run_extern", 40),
        Ok(40 * 1000 + 43)
    );
}

#[test]
fn byte_parameter_access_keeps_its_bounds_check_and_skips_the_runtime() {
    let _lock = jit_test_lock();
    let process = compile();
    let at = process.clif_for_function_name("at").expect("at CLIF");
    assert!(at.contains("heap_oob"), "bounds check lost:\n{at}");
    for function in ["sum", "fill"] {
        let clif = process
            .clif_for_function_name(function)
            .unwrap_or_else(|| panic!("{function} CLIF"));
        assert!(
            !clif.lines().any(|line| line.contains(" call ")),
            "{function} still calls the runtime for its bytes:\n{clif}"
        );
    }
    let fill = process.clif_for_function_name("fill").expect("fill CLIF");
    assert!(
        fill.contains("istore8"),
        "byte store is not one byte wide:\n{fill}"
    );
    let sum = process.clif_for_function_name("sum").expect("sum CLIF");
    assert!(
        sum.contains("uload8"),
        "byte load is not one byte wide:\n{sum}"
    );
}

#[test]
fn growing_text_capacity_keeps_text_reachable_through_parameters() {
    let _lock = jit_test_lock();
    let mut process = compile_with(16);
    process
        .execute_i32_noarg_by_name("run_text")
        .expect("first layout");
    process.upsert_file("main.stasis", source(40));
    process.compile().expect("compile grown text");
    assert_eq!(
        process.read_global_scalar("word.max_length"),
        Ok(JitScalarValue::I32(40))
    );
    assert_eq!(
        process.execute_i32_noarg_by_name("run_text"),
        Ok(5 * 10000 + 5 * 1000 + 2 * 100 + 2 * 10 + 5)
    );
}

#[test]
fn length_cells_are_reached_by_address() {
    let _lock = jit_test_lock();
    let process = compile();
    // set_chars sees char_length 2 and length 4, sets 3 and 5; the global sees both.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_char_length"),
        Ok((3 * 100 + 5) * 10000 + 3 * 100 + 5)
    );
    // count_byte loops on `text.length`: a load, not a runtime call.
    let count = process
        .clif_for_function_name("count_byte")
        .expect("count_byte CLIF");
    assert!(
        !count.lines().any(|line| line.contains(" call fn")),
        "text.length still calls the runtime:
{count}"
    );
}

#[test]
fn u16_parameters_use_two_byte_elements() {
    let _lock = jit_test_lock();
    let process = compile();
    assert_eq!(
        process.execute_i32_onearg_by_name("run_u16", 7),
        Ok(7 + 8 + 9 + 10)
    );
    // Wraps like a u16 store.
    assert_eq!(
        process.execute_i32_onearg_by_name("run_u16", 65534),
        Ok(65534 + 65535 + 0 + 1)
    );
    assert_eq!(
        process.read_global_collection_scalar("halves", "", 3),
        Ok(JitScalarValue::U16(1))
    );
    let widen = process.clif_for_function_name("widen").expect("widen CLIF");
    assert!(
        widen.contains("istore16"),
        "u16 store is not two bytes wide:
{widen}"
    );
    assert!(
        !widen.lines().any(|line| line.contains(" call fn")),
        "{widen}"
    );
}

#[test]
fn enum_array_parameters_are_passed_by_address() {
    let _lock = jit_test_lock();
    let process = compile();
    assert_eq!(process.execute_i32_noarg_by_name("run_enum"), Ok(2));
    let darken = process
        .clif_for_function_name("darken")
        .expect("darken CLIF");
    assert!(
        !darken.lines().any(|line| line.contains(" call fn")),
        "{darken}"
    );
}

#[test]
fn returned_text_keeps_its_storage() {
    let _lock = jit_test_lock();
    let process = compile();
    // pick(0) is `word`: setting its length through the returned view sets the
    // global's. "spare" has one e.
    assert_eq!(
        process.execute_i32_noarg_by_name("run_returned"),
        Ok(2 * 1000 + 100 + 2 * 10 + 2)
    );
    assert_eq!(
        process.read_global_scalar("word.length"),
        Ok(JitScalarValue::I32(2))
    );
}
