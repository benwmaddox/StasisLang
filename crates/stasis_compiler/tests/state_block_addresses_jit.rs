use stasis_compiler::backend::jit::{JitProcess, JitScalarValue};
use std::sync::{Mutex, MutexGuard};

static JIT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn jit_test_lock() -> MutexGuard<'static, ()> {
    JIT_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const SOURCE: &str = r#"
struct Enemy { hp: i32; speed: f32; }
struct Player { x: i32; lives: u8; scores: i32[4]; }

global player: Player;
global enemies: Enemy[__ENEMIES__];
global loose: i32;

function player_x(): i32 {
    return player.x;
}

function set_player_x(value: i32): i32 {
    player.x = value;
    player.lives = 3;
    player.scores[2] = value + 1;
    return player.x + player.lives + player.scores[2];
}

function enemy_hp(index: i32): i32 {
    return enemies[index].hp;
}

function hp_of(self: Enemy): i32 {
    return self.hp + __BIAS__;
}

function third_enemy_hp(): i32 {
    return enemies[2].hp_of();
}

function bump_loose(value: i32): i32 {
    loose += value;
    return loose;
}

function main(): i32 {
    return 0;
}
"#;

const ROOTS: &[&str] = &[
    "main",
    "player_x",
    "set_player_x",
    "enemy_hp",
    "third_enemy_hp",
    "bump_loose",
];

fn source(enemies: i32, bias: i32) -> String {
    SOURCE
        .replace("__ENEMIES__", &enemies.to_string())
        .replace("__BIAS__", &bias.to_string())
}

fn compile(enemies: i32) -> JitProcess {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(
        &ROOTS
            .iter()
            .map(|root| root.to_string())
            .collect::<Vec<_>>(),
    );
    process.upsert_file("main.stasis", source(enemies, 0));
    process.compile().expect("compile state block fixture");
    process
}

fn pointer_loads(clif: &str) -> usize {
    clif.lines()
        .filter(|line| line.contains("load.i64"))
        .count()
}

#[test]
fn a_struct_global_field_is_reached_without_loading_its_address() {
    let _lock = jit_test_lock();
    let process = compile(4);
    for function in ["player_x", "set_player_x", "enemy_hp", "hp_of"] {
        let clif = process
            .clif_for_function_name(function)
            .unwrap_or_else(|| panic!("{function} CLIF"));
        assert_eq!(
            pointer_loads(clif),
            0,
            "{function} loads a storage address before the value:\n{clif}"
        );
    }
    // A global outside any struct keeps its slot.
    let loose = process
        .clif_for_function_name("bump_loose")
        .expect("bump_loose CLIF");
    assert!(
        pointer_loads(loose) >= 1,
        "a plain global is expected to load its slot:\n{loose}"
    );
}

#[test]
fn compiled_code_and_the_host_share_block_storage() {
    let _lock = jit_test_lock();
    let process = compile(4);
    assert_eq!(
        process.execute_i32_onearg_by_name("set_player_x", 40),
        Ok(84)
    );
    assert_eq!(
        process.read_global_scalar("player.x"),
        Ok(JitScalarValue::I32(40))
    );
    process
        .write_global_scalar("player.x", JitScalarValue::I32(-9))
        .expect("write player.x");
    assert_eq!(process.execute_i32_noarg_by_name("player_x"), Ok(-9));

    process
        .write_global_collection_scalar("enemies", "hp", 2, JitScalarValue::I32(77))
        .expect("write enemies[2].hp");
    assert_eq!(process.execute_i32_onearg_by_name("enemy_hp", 2), Ok(77));
    assert_eq!(process.execute_i32_noarg_by_name("third_enemy_hp"), Ok(77));
    assert_eq!(process.execute_i32_onearg_by_name("bump_loose", 5), Ok(5));
    assert_eq!(process.execute_i32_onearg_by_name("bump_loose", 5), Ok(10));
}

#[test]
fn a_layout_change_moves_code_to_the_new_block_and_keeps_values() {
    let _lock = jit_test_lock();
    let mut process = compile(4);
    process
        .write_global_scalar("player.x", JitScalarValue::I32(12))
        .expect("write player.x");
    for index in 0..4 {
        process
            .write_global_collection_scalar(
                "enemies",
                "hp",
                index,
                JitScalarValue::I32(100 + index),
            )
            .expect("write enemy hp");
    }

    // More enemies: a new block for `enemies`, and every function lowered again.
    process.upsert_file("main.stasis", source(9, 0));
    process.compile().expect("compile grown fixture");
    assert_eq!(process.execute_i32_noarg_by_name("player_x"), Ok(12));
    for index in 0..4 {
        assert_eq!(
            process.execute_i32_onearg_by_name("enemy_hp", index),
            Ok(100 + index),
            "enemy {index} after growth"
        );
    }
    assert_eq!(process.execute_i32_noarg_by_name("third_enemy_hp"), Ok(102));
    process
        .write_global_collection_scalar("enemies", "hp", 8, JitScalarValue::I32(55))
        .expect("write the new last enemy");
    assert_eq!(process.execute_i32_onearg_by_name("enemy_hp", 8), Ok(55));

    // A body-only change keeps the layout: untouched functions keep their code
    // and still reach the same block.
    process.upsert_file("main.stasis", source(9, 1000));
    process.compile().expect("compile body change");
    assert_eq!(
        process.execute_i32_noarg_by_name("third_enemy_hp"),
        Ok(1102)
    );
    assert_eq!(process.execute_i32_onearg_by_name("enemy_hp", 8), Ok(55));
    assert_eq!(process.execute_i32_noarg_by_name("player_x"), Ok(12));
}

#[test]
fn returning_to_an_earlier_layout_keeps_current_values() {
    let _lock = jit_test_lock();
    let mut process = compile(4);
    process
        .write_global_collection_scalar("enemies", "hp", 1, JitScalarValue::I32(10))
        .expect("write under the first layout");

    process.upsert_file("main.stasis", source(9, 0));
    process.compile().expect("compile grown fixture");
    process
        .write_global_collection_scalar("enemies", "hp", 1, JitScalarValue::I32(20))
        .expect("write under the grown layout");
    process
        .write_global_scalar("player.x", JitScalarValue::I32(7))
        .expect("write player.x");

    // The first layout's block still exists; it must not bring its old values back.
    process.upsert_file("main.stasis", source(4, 0));
    process.compile().expect("compile the first layout again");
    assert_eq!(process.execute_i32_onearg_by_name("enemy_hp", 1), Ok(20));
    assert_eq!(
        process.read_global_collection_scalar("enemies", "hp", 1),
        Ok(JitScalarValue::I32(20))
    );
    assert_eq!(process.execute_i32_noarg_by_name("player_x"), Ok(7));
}

#[test]
fn a_struct_outside_blocks_cannot_be_reached_through_a_parameter() {
    let _lock = jit_test_lock();
    let mut process = JitProcess::new();
    process.set_required_emit_roots(&["main".to_string()]);
    process.upsert_file(
        "main.stasis",
        "struct S { x: i32; pool: Pool<i32, 4>; }\nglobal s: S;\n\
         function f(v: S): i32 { return v.x; }\nfunction main(): i32 { return f(s); }\n",
    );
    let error = format!("{:?}", process.compile().expect_err("a pool has no layout"));
    assert!(
        error.contains("fields of struct 'S' cannot be reached") && error.contains("'S.pool'"),
        "{error}"
    );
}
