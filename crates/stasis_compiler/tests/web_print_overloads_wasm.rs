use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};
use std::fs;
use std::process::Command;

// Regression: the stdlib `print(value: string)` and `print(value: ascii[])`
// overloads forward text to the host `print_string` import. The web
// backend typed that import as plain i32 and rejected the handle with
// "web call argument type mismatch: expected 1, found <text type>".
const SOURCE: &str = r#"
import "src/stdlib/stdlib.stasis";

struct Game { tick: i32; }
struct Player { x: i32; on_ground: bool; }
global game: Game;
global player: Player;

function tick(): i32 {
    print("t ");
    print(game.tick);
    print(" tile ");
    print(player.x / 128);
    print(",");
    if (player.on_ground) { print(1); } else { print(0); }
    print("\n");
    return 0;
}

function main(): i32 {
    game.tick = 7;
    player.x = 300;
    player.on_ground = true;
    return tick();
}
"#;

fn stdlib_files() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    ["stdlib", "memory"]
        .iter()
        .map(|module| {
            let path = format!("src/stdlib/{module}.stasis");
            let text = fs::read_to_string(root.join(&path)).expect("read stdlib module");
            (path, text)
        })
        .collect()
}

#[test]
fn a_run_of_mixed_print_overloads_compiles_and_prints_on_web() {
    let roots = vec!["main".to_string()];
    let mut jit = JitProcess::new();
    jit.set_required_emit_roots(&roots);
    for (path, text) in stdlib_files() {
        jit.upsert_file(&path, text);
    }
    jit.upsert_file("main.stasis", SOURCE);
    jit.compile().expect("compile mixed prints for JIT");

    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&roots);
    for (path, text) in stdlib_files() {
        wasm.upsert_file(&path, text);
    }
    wasm.upsert_file("main.stasis", SOURCE);
    wasm.compile().expect("compile mixed prints for web");

    // Each host call is logged as `[kind, value]`; text arrives as its
    // address words and is read from memory.
    let printed: Vec<String> =
        serde_json::from_str::<Vec<(String, serde_json::Value)>>(&run_node_logging_prints(&wasm))
            .expect("JSON print log")
            .into_iter()
            .map(|(_, value)| match value {
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            })
            .collect();
    assert_eq!(printed, ["t ", "7", " tile ", "2", ",", "1", "\n"]);
}

fn run_node_logging_prints(wasm: &WasmProcess) -> String {
    let path = std::env::temp_dir().join(format!(
        "stasis_web_print_overloads_{}.wasm",
        std::process::id()
    ));
    fs::write(&path, wasm.module_bytes()).expect("write Wasm module");
    let node = std::env::var_os("STASIS_NODE").unwrap_or_else(|| "node".into());
    let output = Command::new(node)
        .args([
            "-e",
            "const fs=require('node:fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[1]));const log=[];const imports={};let i;for(const entry of WebAssembly.Module.imports(m)){if(entry.kind!=='function'||!entry.name.startsWith('print_')){throw new Error('unexpected import: '+JSON.stringify(entry))}(imports[entry.module]??={})[entry.name]=entry.name==='print_string'?(data,len,lengthAddr)=>{const n=new DataView(i.exports.memory.buffer).getInt32(lengthAddr,true);if(n<0||n>len){throw new Error('bad text length')}log.push([entry.name,new TextDecoder('utf-8',{fatal:true}).decode(new Uint8Array(i.exports.memory.buffer,data,n))])}:value=>{log.push([entry.name,value])}}i=new WebAssembly.Instance(m,imports);const code=i.exports.main();if(code!==0){throw new Error('main returned '+code)}process.stdout.write(JSON.stringify(log));",
        ])
        .arg(&path)
        .output()
        .expect("run Node web print fixture");
    let _ = fs::remove_file(path);
    assert!(
        output.status.success(),
        "Node failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
