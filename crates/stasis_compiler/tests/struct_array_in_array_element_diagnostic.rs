//! An array of structs inside an element of a global array has no state block
//! storage (docs/state_blocks.md, "Not in blocks"). JIT, AOT and Wasm must say
//! which struct and field are in the way and how to restructure the data.

use stasis_compiler::backend::aot::AotProcess;
use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::backend::wasm::WasmProcess;

const TYPES: &str = "struct Cell { w: i32; }\nstruct Row { id: i32; cells: Cell[4]; }\n";

fn compile_errors(source: &str) -> [(&'static str, String); 3] {
    let mut jit = JitProcess::new();
    jit.upsert_file("main.stasis", source);
    let jit = jit.compile().expect_err("JIT must reject the program");
    let mut aot = AotProcess::new();
    aot.upsert_file("main.stasis", source);
    let aot = aot.compile().expect_err("AOT must reject the program");
    let mut wasm = WasmProcess::new();
    wasm.upsert_file("main.stasis", source);
    let wasm = wasm.compile().expect_err("Wasm must reject the program");
    [
        ("JIT", format!("{jit:?}")),
        ("AOT", format!("{aot:?}")),
        ("Wasm", format!("{wasm:?}")),
    ]
}

fn assert_explained(source: &str, owner: &str, array: &str, workaround: &str) {
    let obstacle = format!(
        "struct '{owner}' field 'cells' is an array of 'Cell' inside each element of global array '{array}'"
    );
    for (backend, error) in compile_errors(source) {
        assert!(
            error.contains(&obstacle),
            "{backend} error does not name the struct, field and array: {error}"
        );
        assert!(
            error.contains(workaround),
            "{backend} error does not give the workaround: {error}"
        );
    }
}

const WORKAROUND: &str =
    "move 'cells' out of 'Row' into its own global array 'Cell[32]' and index it with row * 4 + cell";

#[test]
fn an_element_passed_to_a_function_is_explained() {
    let source = format!(
        "{TYPES}global rows: Row[8];
function f(self: Row): void {{ self.cells[0].w = 1; }}
function main(): i32 {{ f(rows[1]); return 0; }}"
    );
    assert_explained(&source, "Row", "rows", WORKAROUND);
}

#[test]
fn an_element_held_in_a_local_is_explained() {
    let source = format!(
        "{TYPES}global rows: Row[8];
function main(): i32 {{ let row = rows[1]; return row.id; }}"
    );
    assert_explained(&source, "Row", "rows", WORKAROUND);
}

#[test]
fn a_struct_that_holds_the_array_is_explained() {
    let source = format!(
        "{TYPES}struct Game {{ score: i32; rows: Row[8]; }}
global game: Game;
function f(self: Game): void {{ self.score = 5; }}
function main(): i32 {{ f(game); return game.score; }}"
    );
    assert_explained(&source, "Row", "game.rows", WORKAROUND);
}

#[test]
fn the_struct_that_declares_the_field_is_named_when_it_is_nested() {
    let source = "struct Cell { w: i32; }
struct Grid { cells: Cell[4]; }
struct Row { grid: Grid; }
global rows: Row[8];
function f(self: Row): void { self.grid.cells[0].w = 1; }
function main(): i32 { f(rows[1]); return 0; }";
    assert_explained(
        source,
        "Grid",
        "rows",
        "move 'cells' out of 'Grid' into its own global array 'Cell[32]'",
    );
}

fn assert_runs_everywhere(source: &str, expected: i32) {
    let mut jit = JitProcess::new();
    jit.upsert_file("main.stasis", source);
    jit.compile().expect("JIT compiles");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(expected));
    let mut aot = AotProcess::new();
    aot.upsert_file("main.stasis", source);
    aot.compile().expect("AOT compiles");
    let mut wasm = WasmProcess::new();
    wasm.upsert_file("main.stasis", source);
    wasm.compile().expect("Wasm compiles");
}

#[test]
fn the_suggested_separate_array_works() {
    assert_runs_everywhere(
        "struct Cell { w: i32; }
struct Row { id: i32; }
global rows: Row[8];
global row_cells: Cell[32];
function f(row: Row, cell: Cell): void { row.id = 1; cell.w = 9; }
function main(): i32 { f(rows[1], row_cells[1 * 4 + 2]); return row_cells[6].w + rows[1].id; }",
        10,
    );
}

#[test]
fn a_single_struct_keeps_its_array_of_structs() {
    assert_runs_everywhere(
        &format!(
            "{TYPES}global row: Row;
function f(self: Row): void {{ self.cells[2].w = 5; }}
function main(): i32 {{ f(row); return row.cells[2].w; }}"
        ),
        5,
    );
}

/// Native targets keep the other fields of such an array usable.
#[test]
fn jit_still_reads_and_writes_the_other_fields_directly() {
    let mut jit = JitProcess::new();
    jit.upsert_file(
        "main.stasis",
        format!(
            "{TYPES}global rows: Row[8];
function main(): i32 {{ foreach (let row in rows) {{ row.id = 2; }} rows[1].id += 5; return rows[1].id; }}"
        ),
    );
    jit.compile().expect("JIT compiles");
    assert_eq!(jit.execute_i32_noarg_by_name("main"), Ok(7));
}
