//! Arrays and text are addresses. Using one as a number must not compile.

use stasis_compiler::backend::{jit::JitProcess, wasm::WasmProcess};

const GLOBALS: &str = "global n: i32;\nglobal xs: i32[4];\nglobal ys: i32[4];\n";

#[rustfmt::skip]
const CASES: [(&str, &str); 18] = [
    ("assign text", "function main(): i32 { n = \"abc\"; return n; }"),
    ("let text", "function main(): i32 { let k: i32 = \"abc\"; return k; }"),
    ("return text", "function main(): i32 { return \"abc\"; }"),
    ("let text parameter", "function f(a: string): i32 { let k: i32 = a; return k; }\nfunction main(): i32 { return f(\"a\"); }"),
    ("assign array", "function main(): i32 { n = xs; return n; }"),
    ("return array", "function main(): i32 { return xs; }"),
    ("return array parameter", "function f(a: i32[]): i32 { return a; }\nfunction main(): i32 { return f(xs); }"),
    ("compare arrays", "function main(): i32 { if (xs == ys) { return 1; } return 0; }"),
    ("compare array with number", "function main(): i32 { if (xs == 0) { return 1; } return 0; }"),
    ("add array", "function main(): i32 { return xs + 1; }"),
    ("negate array", "function main(): i32 { return -xs; }"),
    ("complement array", "function main(): i32 { return ~xs; }"),
    ("index by array", "function main(): i32 { return xs[ys]; }"),
    ("store array in element", "function main(): i32 { xs[0] = ys; return 0; }"),
    ("array as i32 argument", "function f(a: i32): i32 { return a; }\nfunction main(): i32 { return f(xs); }"),
    ("text as i32 argument", "function f(a: i32): i32 { return a; }\nfunction main(): i32 { return f(\"a\"); }"),
    ("array of another element type", "global fs: f32[4];
function main(): i32 { let a: i32[] = fs; return a[0]; }"),
    ("array of text", "global ts: string[2];\nfunction main(): i32 { ts[0] = \"abc\"; return 0; }"),
];

#[test]
fn arrays_and_text_are_rejected_where_a_number_is_expected() {
    let roots = ["main".to_string()];
    let mut problems = Vec::new();
    for (name, source) in CASES {
        let source = format!("{GLOBALS}{source}");
        let mut jit = JitProcess::new();
        jit.set_required_emit_roots(&roots);
        jit.upsert_file("main.stasis", source.as_str());
        match jit.compile() {
            Ok(_) => problems.push(format!("JIT accepts: {name}")),
            Err(error) => {
                let error = format!("{error:?}");
                if error.contains("panicked") || error.contains("Verifier") {
                    problems.push(format!("JIT has no clear error: {name}: {error}"));
                }
            }
        }
        let mut wasm = WasmProcess::new();
        wasm.set_required_emit_roots(&roots);
        wasm.upsert_file("main.stasis", source.as_str());
        if wasm.compile().is_ok() {
            problems.push(format!("Wasm accepts: {name}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
