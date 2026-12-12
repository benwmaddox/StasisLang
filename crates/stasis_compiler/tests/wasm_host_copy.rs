use stasis_compiler::backend::wasm::WasmProcess;
use std::io::Write;
use std::process::{Command, Stdio};

fn compile(bulk: bool, step: i32) -> WasmProcess {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.set_replay_state_snapshot(false);
    wasm.upsert_file(
        "internal/host_frame_raw.stasis",
        include_str!("../../../src/stdlib/internal/host_frame_raw.stasis"),
    );
    wasm.upsert_file(
        "host_frame.stasis",
        include_str!("../../../src/stdlib/host_frame.stasis").replacen(
            "index += 1",
            &format!("index += {step}"),
            1,
        ),
    );
    let (imports, fill) = if bulk {
        wasm.upsert_file(
            "memory.stasis",
            include_str!("../../../src/stdlib/memory.stasis"),
        );
        (
            "import \"memory.stasis\"; global data: u8[8];",
            "data.fill_bytes(0, 8, 1);",
        )
    } else {
        ("", "")
    };
    wasm.upsert_file(
        "main.stasis",
        format!(
            r#"
        import "host_frame.stasis";
        {imports}
        global frame: HostFrame;
        function main(): i32 {{
            {fill}
            frame.refresh();
            let total: i32 = 0;
            for (let i: i32 = 0; i < 512; i += 1) {{
                if (frame.keys[i] != i * 3 + 7) {{ total += 1; }}
            }}
            return total;
        }}"#
        ),
    );
    wasm.compile().expect("compile HostFrame");
    wasm
}

#[test]
fn host_frame_copies_the_full_key_range_on_both_targets() {
    for (bulk, step) in [(false, 1), (true, 1), (true, 2)] {
        let wasm = compile(bulk, step);
        let bytes = wasm.module_bytes();
        assert_eq!(
            bytes.windows(4).any(|w| w == [0xfc, 10, 0, 0]),
            bulk && step == 1
        );
        if !bulk {
            assert!(bytes.windows(3).any(|w| w == [0x37, 2, 8]));
        }
        let mut node = Command::new("node").args(["-e", r#"
            const m = new WebAssembly.Module(require('fs').readFileSync(0));
            const imports = {};
            for (const i of WebAssembly.Module.imports(m)) (imports[i.module] ??= {})[i.name] = () => 0;
            const e = new WebAssembly.Instance(m, imports).exports;
            const keys = new Int32Array(e.memory.buffer, Number(process.argv[1]) + 32 * 4, 512);
            for (let i = 0; i < keys.length; i++) keys[i] = i * 3 + 7;
            console.log(e.main());
        "#]).arg(wasm.memory_layout()["host_i32"].offset.to_string()).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        node.stdin.take().unwrap().write_all(bytes).unwrap();
        let result = node.wait_with_output().unwrap();
        assert!(result.status.success());
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().trim(),
            if step == 1 { "0" } else { "256" }
        );
    }
}
