#[path = "support/cargo_layout.rs"]
mod cargo_layout;

use stasis_compiler::backend::{aot::AotProcess, jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

/// Returns 0 when every case holds, otherwise the number of the first case
/// that failed. Each helper is expanded at its call sites (`@inline`, or small
/// enough to expand automatically) except `countdown`, which is recursive.
const ORACLE_SOURCE: &str = r#"
struct Enemy { hp: i32; armor: i32; }

global enemies: Enemy[4];
global boss: Enemy;
global values: i32[8];
global calls: i32;

function @inline clamp(value: i32, low: i32, high: i32): i32 {
    if (value < low) { return low; }
    if (value > high) { return high; }
    return value;
}

function @inline sum_to(limit: i32): i32 {
    let total: i32 = 0;
    for (let i: i32 = 1; i <= limit; i += 1) {
        if (i == 3) { continue; }
        if (i > 6) { return total + 1000; }
        total += i;
    }
    return total;
}

function next(): i32 {
    calls += 1;
    return calls;
}

function @inline twice(value: i32): i32 {
    let doubled: i32 = value + value;
    return doubled;
}

function @inline reduce(amount: i32, armor: i32): i32 {
    let value: i32 = amount - armor;
    if (value < 0) { return 0; }
    return value;
}

function @inline damage(self: Enemy, amount: i32): void {
    if (self.hp <= 0) { return; }
    let value: i32 = reduce(amount, self.armor);
    self.hp -= value;
    if (self.hp < 0) { self.hp = 0; }
}

function @inline total_hp(all: Enemy[4]): i32 {
    let total: i32 = 0;
    foreach (let enemy in all) {
        if (enemy.hp == 0) { continue; }
        total += enemy.hp;
    }
    return total;
}

function @inline spread(seed: i32): i32 {
    let scratch: i32[4];
    for (let i: i32 = 0; i < 4; i += 1) {
        scratch[i] = seed + i;
    }
    return scratch[0] + scratch[3];
}

function @inline slot(index: i32): i32 {
    return clamp(index, 0, 7);
}

function countdown(value: i32): i32 {
    if (value <= 0) { return 0; }
    return countdown(value - 1) + 1;
}

function main(): i32 {
    let value: i32 = 1000;
    if (clamp(50, 0, 9) + clamp(0 - 4, 1, 9) + clamp(5, 0, 9) != 15) { return 1; }
    if (sum_to(4) != 7) { return 2; }
    if (sum_to(9) != 1018) { return 3; }

    // The argument is evaluated once, before the body.
    if (twice(next()) != 2) { return 4; }
    if (calls != 1) { return 5; }

    boss.hp = 50;
    boss.armor = 5;
    foreach (let enemy, i in enemies) {
        enemy.hp = 10 + i;
        enemy.armor = i;
    }
    boss.damage(20);
    foreach (let enemy, i in enemies) {
        enemy.damage(12);
    }
    enemies[3].damage(100);
    enemies[3].damage(100);
    if (boss.hp != 35) { return 6; }
    if (enemies[0].hp != 0 || enemies[1].hp != 0 || enemies[2].hp != 2 || enemies[3].hp != 0) { return 7; }
    if (total_hp(enemies) != 2) { return 8; }

    // Expansions inside an index, on both sides of an assignment, and in a condition.
    for (let i: i32 = 0; i < 8; i += 1) {
        values[i] = i * 10;
    }
    values[slot(1)] = values[slot(20)] + twice(values[slot(2)]) + spread(3);
    if (values[1] != 70 + 40 + 9) { return 9; }
    values[slot(0 - 5)] += twice(clamp(values[slot(3)], 0, 25));
    if (values[0] != 50) { return 10; }

    if (spread(1) != 5) { return 11; }
    if (countdown(5) != 5) { return 12; }
    if (value != 1000) { return 13; }
    return 0;
}
"#;

fn compile_oracle() -> (JitProcess, AotProcess, WasmProcess) {
    let roots = vec!["main".to_string()];

    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    jit.upsert_file("main.stasis", ORACLE_SOURCE);
    jit.compile().expect("compile inline oracle JIT");

    let mut aot = AotProcess::new();
    aot.set_required_emit_roots(&roots);
    aot.upsert_file("main.stasis", ORACLE_SOURCE);
    aot.compile().expect("compile inline oracle native AOT");

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    wasm.upsert_file("main.stasis", ORACLE_SOURCE);
    wasm.compile().expect("compile inline oracle WebAssembly");

    (jit, aot, wasm)
}

#[test]
fn inline_expansion_agrees_in_jit_and_node_wasm() {
    let (jit, _aot, wasm) = compile_oracle();
    assert_eq!(
        jit.execute_i32_noarg_by_name("main"),
        Ok(0),
        "inline oracle case id in JIT"
    );
    run_node_wasm(&wasm);
}

/// Counts `call` instructions to module-defined functions in the body of the
/// exported `main`, by walking the Wasm binary's export and code sections.
fn calls_in_wasm_main(module: &[u8]) -> (usize, usize) {
    fn uleb(bytes: &[u8], at: &mut usize) -> u32 {
        let mut value = 0u32;
        let mut shift = 0;
        loop {
            let byte = bytes[*at];
            *at += 1;
            value |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
    let mut at = 8;
    let mut imported_functions = 0u32;
    let mut main_index = None;
    let mut bodies: Vec<&[u8]> = Vec::new();
    while at < module.len() {
        let id = module[at];
        at += 1;
        let size = uleb(module, &mut at) as usize;
        let section = &module[at..at + size];
        at += size;
        let mut cursor = 0;
        match id {
            2 => {
                for _ in 0..uleb(section, &mut cursor) {
                    for _ in 0..2 {
                        let length = uleb(section, &mut cursor) as usize;
                        cursor += length;
                    }
                    let kind = section[cursor];
                    cursor += 1;
                    assert_eq!(kind, 0, "the oracle imports only functions");
                    uleb(section, &mut cursor);
                    imported_functions += 1;
                }
            }
            7 => {
                for _ in 0..uleb(section, &mut cursor) {
                    let length = uleb(section, &mut cursor) as usize;
                    let name = &section[cursor..cursor + length];
                    cursor += length;
                    let kind = section[cursor];
                    cursor += 1;
                    let index = uleb(section, &mut cursor);
                    if kind == 0 && name == b"main" {
                        main_index = Some(index);
                    }
                }
            }
            10 => {
                for _ in 0..uleb(section, &mut cursor) {
                    let length = uleb(section, &mut cursor) as usize;
                    bodies.push(&section[cursor..cursor + length]);
                    cursor += length;
                }
            }
            _ => {}
        }
    }
    let main_index = main_index.expect("exported main");
    let body = bodies[(main_index - imported_functions) as usize];
    (body.len(), bodies.len())
}

#[test]
fn wasm_expands_bodies_instead_of_emitting_calls() {
    // With expansion, `main` absorbs every helper, so its body is much larger
    // than the sum a call-only `main` would need, and the same source without
    // annotations and with large helpers stays small.
    let (_, _, wasm) = compile_oracle();
    let (expanded_main, _) = calls_in_wasm_main(wasm.module_bytes());

    let padding = (0..40)
        .map(|index| format!("total += value * {index};"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut called = WasmProcess::new();
    called.set_required_emit_roots(&["main".to_string()]);
    called.upsert_file(
        "main.stasis",
        format!(
            "function large(value: i32): i32 {{ let total: i32 = 0; {padding} return total; }}\n\
             function main(): i32 {{ return large(1) + large(2) + large(3); }}\n"
        ),
    );
    called.compile().expect("compile call-only fixture");
    let (called_main, _) = calls_in_wasm_main(called.module_bytes());
    assert!(
        called_main < 80,
        "a large unannotated helper was expanded into main ({called_main} bytes)"
    );
    assert!(
        expanded_main > 600,
        "main did not absorb its helpers ({expanded_main} bytes)"
    );
}

#[test]
fn recursive_inline_request_is_rejected_for_wasm() {
    let mut wasm = WasmProcess::new();
    wasm.upsert_file(
        "main.stasis",
        "function @inline loop_self(value: i32): i32 { if (value <= 0) { return 0; } return loop_self(value - 1); }\nfunction main(): i32 { return loop_self(3); }\n",
    );
    let error = format!("{:?}", wasm.compile().expect_err("recursive @inline"));
    assert!(
        error.contains("@inline function 'loop_self' calls itself"),
        "unexpected diagnostic: {error}"
    );
}

fn run_node_wasm(wasm: &WasmProcess) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_inline_{}_{}.wasm",
        std::process::id(),
        stamp
    ));
    fs::write(&path, wasm.module_bytes()).expect("write inline Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports={};for(const i of WebAssembly.Module.imports(m)){if(i.kind!=='function'){throw new Error('unexpected import: '+JSON.stringify(i))}(imports[i.module]??={})[i.name]=()=>0}const i=new WebAssembly.Instance(m,imports);process.stdout.write(String(i.exports.main()));",
        ])
        .arg(&path)
        .output()
        .expect("run Node Wasm inline oracle");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "0",
        "inline oracle case id in Wasm"
    );
    let _ = cargo_layout::cargo_deps_dir();
}
