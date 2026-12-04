use std::process::Command;

use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};

// A host extern's struct parameter is one address per field, in field-name
// order (docs/host_extern_arrays.md). `Cell` declares width before count, so
// the host sees count first. JIT and AOT are covered with real host cells by
// the asset extern ABI probe (TextRun load/replace).
const SOURCE: &str = "struct Cell { width: f32; count: i32; }
global one: Cell;
global cells: Cell[3];
function @extern(\"poke\") poke(cell: Cell, count: i32): i32;
function main(): i32 {
    if (poke(one, 5) != 1) { return 1; }
    if (one.count != 5 || one.width != 2.5) { return 2; }
    if (poke(cells[2], 7) != 1) { return 3; }
    if (cells[2].count != 7 || cells[2].width != 2.5) { return 4; }
    if (cells[0].count != 0 || cells[1].count != 0 || cells[1].width != 0.0) { return 5; }
    return 0;
}
";

#[test]
fn wasm_host_extern_writes_struct_fields_through_their_addresses() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("main.stasis", SOURCE);
    wasm.compile().expect("compile struct extern fixture");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "stasis_struct_extern_{}_{stamp}.wasm",
        std::process::id()
    ));
    std::fs::write(&path, wasm.module_bytes()).expect("write struct extern module");
    // `poke` receives (count address, width address, count) and must see two
    // distinct, non-zero offsets.
    let script = "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));let i;const imports={};for(const entry of WebAssembly.Module.imports(m)){if(entry.kind!=='function'||entry.name!=='poke'){throw new Error('unexpected import: '+JSON.stringify(entry))}(imports[entry.module]??={}).poke=(countAddr,widthAddr,count)=>{if(countAddr<=0||widthAddr<=0||countAddr===widthAddr){throw new Error('bad addresses '+countAddr+','+widthAddr)}const v=new DataView(i.exports.memory.buffer);v.setInt32(countAddr,count,true);v.setFloat32(widthAddr,2.5,true);return 1}}i=new WebAssembly.Instance(m,imports);process.stdout.write(String(i.exports.main()));";
    let output = Command::new("node")
        .args(["-e", script])
        .arg(&path)
        .output()
        .expect("run node");
    let _ = std::fs::remove_file(path);
    assert!(
        output.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "0");
}

const NON_SCALAR: &str = "struct Bag { count: i32; items: i32[4]; } global bag: Bag; function @extern(\"time\") consume(bag: Bag): i32; function main(): i32 { return consume(bag); }";
const DIAGNOSTIC: &str =
    "host extern 'consume' cannot take struct type 'Bag': field 'items' is not a scalar";

#[test]
fn jit_rejects_a_struct_with_a_non_scalar_field() {
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&["main".to_string()]);
    jit.upsert_file("main.stasis", NON_SCALAR);
    let error = jit
        .compile()
        .expect_err("non-scalar struct field must not compile");
    assert!(
        format!("{error:?}").contains(DIAGNOSTIC),
        "unexpected diagnostic: {error:?}"
    );
}

#[test]
fn wasm_rejects_a_struct_with_a_non_scalar_field() {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("main.stasis", NON_SCALAR);
    let error = wasm
        .compile()
        .expect_err("non-scalar struct field must not compile");
    assert!(
        format!("{error:?}").contains(DIAGNOSTIC),
        "unexpected diagnostic: {error:?}"
    );
}
