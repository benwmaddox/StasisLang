use stasis_compiler::backend::wasm::WasmProcess;
use std::fs;
use std::process::Command;

/// The bounds check the web backend emits: `i32.ge_u; if; unreachable; end`.
const BOUNDS_CHECK: [u8; 5] = [0x4f, 0x04, 0x40, 0x00, 0x0b];

const GLOBALS: &str = "struct Enemy { hp: i32; }
global values: i32[64];
global enemies: Enemy[8];
global cursor: i32;
";

/// Indexes the range pass proves: counted loops, a mask, and `max_length`.
const PROVEN: &str = r#"
    let total: i32 = 0;
    for (let i: i32 = 0; i < 64; i += 1) {
        values[i] = i;
        total += values[i];
    }
    for (let i: i32 = 0; i < values.max_length; i += 1) {
        total += values[i & 63];
    }
    for (let i: i32 = 0; i < 8; i += 1) {
        enemies[i].hp = i;
        total += enemies[i].hp;
    }
    return total;
"#;

/// Compiles a module whose `main` is the given body.
fn compile(main_body: &str) -> WasmProcess {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file(
        "main.stasis",
        format!(
            "{GLOBALS}function main(): i32 {{
{main_body}
}}
"
        ),
    );
    wasm.compile().expect("compile range-proof fixture");
    wasm
}

/// The code-section body of an exported function.
fn exported_body<'a>(module: &'a [u8], export: &str) -> &'a [u8] {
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
    let mut index = None;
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
                    assert_eq!(section[cursor], 0, "the fixture imports only functions");
                    cursor += 1;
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
                    let function = uleb(section, &mut cursor);
                    if kind == 0 && name == export.as_bytes() {
                        index = Some(function);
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
    let index = index.unwrap_or_else(|| panic!("export '{export}'"));
    bodies[(index - imported_functions) as usize]
}

fn bounds_checks(body: &[u8]) -> usize {
    body.windows(BOUNDS_CHECK.len())
        .filter(|window| *window == BOUNDS_CHECK)
        .count()
}

#[test]
fn proven_indexes_lose_their_bounds_check_and_others_keep_it() {
    let proven = compile(PROVEN);
    assert_eq!(
        bounds_checks(exported_body(proven.module_bytes(), "main")),
        0,
        "an index proven in range kept its bounds check"
    );
    assert_eq!(run(&proven), "4060");

    for (label, body) in [
        ("an index read from a global", "cursor = 5; return values[cursor];"),
        (
            "an index that can reach the length",
            "let total: i32 = 0; for (let i: i32 = 0; i <= 64; i += 1) { total += values[i]; } return total;",
        ),
        (
            "a struct index read from a global",
            "cursor = 3; enemies[cursor].hp = 9; return 0;",
        ),
    ] {
        let wasm = compile(body);
        assert!(
            bounds_checks(exported_body(wasm.module_bytes(), "main")) >= 1,
            "{label} must keep its bounds check"
        );
    }
}

/// Runs the exported `main` in Node and prints its result, or `trap`.
fn run(wasm: &WasmProcess) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_range_proofs_{}_{}.wasm",
        std::process::id(),
        stamp
    ));
    fs::write(&path, wasm.module_bytes()).expect("write range-proof Wasm module");
    let output = Command::new("node")
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const imports={};for(const i of WebAssembly.Module.imports(m)){(imports[i.module]??={})[i.name]=()=>0}const i=new WebAssembly.Instance(m,imports);try{process.stdout.write(String(i.exports.main()))}catch(e){process.stdout.write('trap')}",
        ])
        .arg(&path)
        .output()
        .expect("run Node Wasm range-proof fixture");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn out_of_range_indexes_still_trap() {
    for (body, expected) in [
        ("cursor = 5; values[5] = 7; return values[cursor];", "7"),
        ("cursor = 64; return values[cursor];", "trap"),
        ("cursor = 0 - 1; return values[cursor];", "trap"),
        (
            "let total: i32 = 0; for (let i: i32 = 0; i <= 64; i += 1) { total += values[i]; } return total;",
            "trap",
        ),
        ("cursor = 8; enemies[cursor].hp = 1; return 0;", "trap"),
    ] {
        assert_eq!(run(&compile(body)), expected, "main: {body}");
    }
}

#[test]
fn checked_addresses_use_the_static_memory_offset() {
    let wasm = compile("cursor = 3; values[cursor] = 91; return values[cursor];");
    let body = exported_body(wasm.module_bytes(), "main");
    let offset = wasm.memory_layout()["values"].offset;
    assert!((1..128).contains(&offset), "fixture offset {offset}");
    for op in [0x28, 0x36] {
        assert!(body.windows(3).any(|w| w == [op, 2, offset as u8]));
    }
    assert_eq!(run(&wasm), "91");
}
