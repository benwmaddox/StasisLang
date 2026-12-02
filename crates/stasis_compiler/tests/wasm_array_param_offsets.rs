use stasis_compiler::backend::wasm::WasmProcess;

/// Bytes of the Wasm code section (all function bodies).
fn code_section_len(module: &[u8]) -> usize {
    fn uleb(bytes: &[u8], at: &mut usize) -> usize {
        let mut value = 0usize;
        let mut shift = 0;
        loop {
            let byte = bytes[*at];
            *at += 1;
            value |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
    let mut at = 8;
    while at < module.len() {
        let id = module[at];
        at += 1;
        let size = uleb(module, &mut at);
        if id == 10 {
            return size;
        }
        at += size;
    }
    panic!("module has no code section");
}

/// `arrays` global byte arrays and as many string literals, each touched
/// directly in `main`. With `params`, `main` also passes the first array and a
/// literal to functions that read them through array parameters.
fn source(arrays: usize, params: bool) -> String {
    let mut out = String::new();
    for index in 0..arrays {
        out.push_str(&format!(
            "global a{index}: u8[16];
"
        ));
    }
    out.push_str(
        "extern function consume(value: string): i32;
function first_plus_len(bytes: u8[]): i32 {
    bytes[1] = bytes[0];
    return bytes[0] + bytes.max_length;
}
function text_len(text: string): i32 {
    return text.length + text.char_length;
}
function main(): i32 {
    let total: i32 = 0;
",
    );
    for index in 0..arrays {
        out.push_str(&format!(
            "    a{index}[0] = {index};
"
        ));
        out.push_str(&format!(
            "    total += consume(\"text {index}\");
"
        ));
    }
    if params {
        out.push_str(
            "    return total + first_plus_len(a0) + text_len(\"abc\");
}
",
        );
    } else {
        out.push_str(
            "    return total;
}
",
        );
    }
    out
}

fn code_len(arrays: usize, params: bool) -> usize {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("arrays.stasis", source(arrays, params));
    wasm.compile()
        .expect("compile array parameter program to Wasm");
    code_section_len(wasm.module_bytes())
}

#[test]
fn array_parameter_code_does_not_grow_with_array_or_literal_count() {
    // An array parameter carries its data address and length cells, so
    // reading it is one load at an offset. Adding arrays and literals adds
    // only their own direct uses. A lookup chain over registered arrays or
    // literals would add a branch per array to every parameter access.
    let direct = code_len(8, false) - code_len(2, false);
    let with_params = code_len(8, true) - code_len(2, true);
    assert!(
        with_params.abs_diff(direct) <= 4,
        "array parameter code grew with the number of arrays or literals:          {with_params} bytes with parameters, {direct} without"
    );
}
