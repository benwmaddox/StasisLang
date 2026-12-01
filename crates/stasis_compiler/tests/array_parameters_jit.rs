use stasis_compiler::backend::jit::{JitProcess, JitScalarValue};
use std::sync::{Mutex, MutexGuard};

static JIT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn jit_test_lock() -> MutexGuard<'static, ()> {
    JIT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const SOURCE: &str = r#"
extern function sys_memcpy_i32(dst: i32[], dst_index: i32, src: i32[], src_index: i32, count: i32): void;

struct Player { x: i32; scores: i32[4]; }

global values: i32[8];
global other: i32[4];
global ratios: f32[4];
global precise: f64[4];
global flags: bool[4];
global player: Player;

function sum(items: i32[]): i32 {
    let total: i32 = 0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        total += items[i];
    }
    return total;
}

function fill(items: i32[], start: i32): void {
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        items[i] = start + i;
    }
}

function bump(items: i32[], index: i32, amount: i32): void {
    items[index] += amount;
    items[index] *= 2;
}

function sum_through(items: i32[]): i32 {
    return sum(items);
}

function at(items: i32[], index: i32): i32 {
    return items[index];
}

function scale(items: f32[], factor: f32): f32 {
    let total: f32 = 0.0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        items[i] *= factor;
        total += items[i];
    }
    return total;
}

function add_precise(items: f64[], amount: f64): f64 {
    let total: f64 = 0.0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        items[i] += amount;
        total += items[i];
    }
    return total;
}

function count_set(items: bool[]): i32 {
    let count: i32 = 0;
    for (let i: i32 = 0; i < items.max_length; i += 1) {
        if (items[i]) { count += 1; }
    }
    return count;
}

function fixed_sum(items: i32[4]): i32 {
    return items[0] + items[1] + items[2] + items[3];
}

function run_ints(start: i32): i32 {
    fill(values, start);
    bump(values, 3, 5);
    return sum(values) + sum_through(values);
}

function run_alias(start: i32): i32 {
    fill(other, start);
    let borrowed: i32[] = other;
    let first: i32 = sum(borrowed) + borrowed[1] + borrowed.max_length;
    borrowed = values;
    borrowed[0] = 100;
    return first + borrowed.max_length + values[0];
}

function run_field(start: i32): i32 {
    fill(player.scores, start);
    return sum(player.scores) + fixed_sum(player.scores) + fixed_sum(other);
}

function run_floats(start: i32): i32 {
    ratios[0] = 1.0; ratios[1] = 2.0; ratios[2] = 3.0; ratios[3] = 4.0;
    precise[0] = 1.0; precise[1] = 2.0; precise[2] = 3.0; precise[3] = 4.0;
    flags[0] = true; flags[1] = false; flags[2] = true; flags[3] = true;
    let scaled: f32 = scale(ratios, 2.0);
    let added: f64 = add_precise(precise, 0.5);
    let result: i32 = count_set(flags) + start;
    if (scaled == 20.0) { result += 20000; }
    if (added == 12.0) { result += 120; }
    if (ratios[3] == 8.0) { result += 1000000; }
    return result;
}

function read_at(index: i32): i32 {
    return at(other, index);
}

function copy_through(items: i32[]): void {
    sys_memcpy_i32(items, 0, values, 0, 4);
}

function run_extern(start: i32): i32 {
    fill(values, start);
    copy_through(other);
    return other[0] + other[3];
}

function main(): i32 {
    return 0;
}
"#;

const ROOTS: &[&str] = &[
    "main",
    "sum",
    "fill",
    "run_ints",
    "run_alias",
    "run_field",
    "run_floats",
    "read_at",
    "at",
    "run_extern",
];

fn compile() -> JitProcess {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(
        &ROOTS
            .iter()
            .map(|root| root.to_string())
            .collect::<Vec<_>>(),
    );
    process.upsert_file("main.stasis", SOURCE);
    process.compile().expect("compile array parameter fixture");
    process
}

#[test]
fn array_parameters_read_and_write_the_callers_array() {
    let _lock = jit_test_lock();
    let process = compile();
    // values = 10..=17, then values[3] = (13 + 5) * 2 = 36; sum = 115 + 23 = 123... computed below.
    let expected: i32 = (10..18).sum::<i32>() - 13 + 36;
    assert_eq!(
        process.execute_i32_onearg_by_name("run_ints", 10),
        Ok(expected * 2)
    );
    assert_eq!(
        process.read_global_collection_scalar("values", "", 3),
        Ok(JitScalarValue::I32(36))
    );

    // other = 5..=8: sum 26, other[1] = 6, length 4; then values[0] = 100, length 8.
    assert_eq!(
        process.execute_i32_onearg_by_name("run_alias", 5),
        Ok(26 + 6 + 4 + 8 + 100)
    );

    // player.scores = 2..=5: 14 twice, plus other (5..=8) = 26.
    assert_eq!(process.execute_i32_onearg_by_name("run_field", 2), Ok(54));
    assert_eq!(
        process.read_global_scalar("player.x"),
        Ok(JitScalarValue::I32(0))
    );

    // 2 x (1+2+3+4) = 20; (1+2+3+4) + 4 x 0.5 = 12; three flags set.
    assert_eq!(
        process.execute_i32_onearg_by_name("run_floats", 7),
        Ok(1_000_000 + 20 * 1000 + 12 * 10 + 3 + 7)
    );

    // A host extern still receives the array.
    assert_eq!(process.execute_i32_onearg_by_name("run_extern", 40), Ok(83));
}

#[test]
fn an_array_parameter_access_keeps_its_bounds_check() {
    let _lock = jit_test_lock();
    let process = compile();
    process
        .execute_i32_onearg_by_name("run_alias", 5)
        .expect("fill other");
    assert_eq!(process.execute_i32_onearg_by_name("read_at", 3), Ok(8));
    let clif = process.clif_for_function_name("at").expect("at CLIF");
    assert!(
        clif.contains("heap_oob"),
        "an index into an array parameter lost its bounds check:
{clif}"
    );
}

#[test]
fn an_array_parameter_is_reached_by_address() {
    let _lock = jit_test_lock();
    let process = compile();
    for function in ["sum", "fill"] {
        let clif = process
            .clif_for_function_name(function)
            .unwrap_or_else(|| panic!("{function} CLIF"));
        assert!(
            !clif.lines().any(|line| line.contains(" call ")),
            "{function} still calls the runtime for its array:\n{clif}"
        );
    }
}
