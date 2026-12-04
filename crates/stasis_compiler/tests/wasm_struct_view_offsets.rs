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

/// `instances` globals of one struct type, each set directly in `main`. With
/// `views`, `main` also passes the first one to a function that reads and
/// writes its fields through a view.
fn source(instances: usize, views: bool) -> String {
    let mut out = String::from(
        "enum Mode { Idle, Moving, }
struct Inner { a: i32; b: f32; }
struct Point { x: i32; y: f64; mode: Mode; inner: Inner; items: Inner[4]; }
",
    );
    for index in 0..instances {
        out.push_str(&format!("global p{index}: Point;\n"));
    }
    out.push_str(
        "function bump(self: Point, slot: i32): i32 {
    self.x += 1;
    self.y = self.y + 0.5;
    self.inner.a = self.x;
    self.items[slot].a = self.inner.a + slot;
    if (self.mode == Mode.Idle) { self.mode = Mode.Moving; }
    return self.items[slot].a;
}
function main(): i32 {
",
    );
    for index in 0..instances {
        out.push_str(&format!("    p{index}.x = {index};\n"));
    }
    if views {
        out.push_str("    return bump(p0, 2) + bump(p0, 3);\n}\n");
    } else {
        out.push_str("    return 0;\n}\n");
    }
    out
}

fn code_len(instances: usize, views: bool) -> usize {
    let mut wasm = WasmProcess::new();
    wasm.set_required_emit_roots(&["main".to_string()]);
    wasm.upsert_file("views.stasis", source(instances, views));
    wasm.compile().expect("compile struct view program to Wasm");
    code_section_len(wasm.module_bytes())
}

#[test]
fn struct_view_code_does_not_grow_with_instance_count() {
    // A view field is block offset arithmetic, so adding instances of the
    // struct adds only their own direct stores, with or without view code.
    // A per-instance compare chain would add a branch per instance to each of
    // the view's field accesses (hundreds of bytes here); a few bytes of slack
    // allow for LEB128 lengths and offsets that cross a size boundary.
    let direct = code_len(8, false) - code_len(2, false);
    let with_views = code_len(8, true) - code_len(2, true);
    assert!(
        with_views.abs_diff(direct) <= 4,
        "view code grew with the number of struct instances (a per-instance chain): \
         {with_views} bytes with views, {direct} without"
    );
}
