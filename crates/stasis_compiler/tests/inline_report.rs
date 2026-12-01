use stasis_compiler::backend::jit::JitProcess;
use stasis_compiler::performance::{InlineExpansion, InlineFunctionReport, InlineNote};

const SOURCE: &str = r#"
global total: i32;

function tiny(value: i32): i32 {
    return value + 1;
}

function @inline marked(value: i32): i32 {
    return value * 3;
}

function medium(value: i32): i32 {
    let a: i32 = value * 3 + 1;
    let b: i32 = a * a - value;
    let c: i32 = b + a * 2;
    if (c > 100) {
        c = c - 100;
    }
    return a + b + c;
}

function @inline heavy(value: i32): i32 {
    let a: i32 = value * 3 + 1;
    let b: i32 = a * a - value;
    let c: i32 = b + a * 2;
    let d: i32 = c * b - a;
    let e: i32 = d + c * 5 - b;
    if (c > 100) {
        c = c - 100;
    }
    if (d > 200) {
        d = d - 200;
    }
    if (e > 300) {
        e = e - 300;
    }
    return a + b + c + d + e;
}

function countdown(value: i32): i32 {
    let a: i32 = value * 3 + 1;
    let b: i32 = a * a - value;
    let c: i32 = b + a * 2;
    if (value <= 0) {
        return a + b + c;
    }
    return countdown(value - 1);
}

function unused(value: i32): i32 {
    return value;
}

function main(): i32 {
    total = tiny(1) + marked(2);
    total += medium(1) + medium(2) + medium(3) + medium(4);
    total += heavy(1) + heavy(2) + heavy(3) + heavy(4) + heavy(5) + heavy(6);
    total += heavy(7) + heavy(8) + heavy(9) + heavy(10) + heavy(11) + heavy(12);
    total += countdown(3) + countdown(4) + countdown(5) + countdown(6);
    return total;
}
"#;

fn report() -> Vec<InlineFunctionReport> {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(&["main".to_string()]);
    process.upsert_file("main.stasis", SOURCE);
    process.compile().expect("compile inline report fixture");
    let report = process.inline_report().expect("inline report");
    assert_eq!(report.schema_version, 1);
    assert_eq!(report.automatic_body_nodes, 16);
    report.functions
}

fn entry<'a>(functions: &'a [InlineFunctionReport], name: &str) -> &'a InlineFunctionReport {
    functions
        .iter()
        .find(|function| function.function == name)
        .unwrap_or_else(|| panic!("no report for '{name}'"))
}

#[test]
fn the_report_classifies_every_called_function() {
    let functions = report();

    let tiny = entry(&functions, "tiny");
    assert_eq!(tiny.expansion, InlineExpansion::Automatic);
    assert_eq!((tiny.call_sites, tiny.note), (1, None));
    assert_eq!(tiny.copied_nodes, tiny.body_nodes);

    let marked = entry(&functions, "marked");
    assert!(marked.marked_inline);
    assert_eq!(
        (marked.expansion, marked.note),
        (InlineExpansion::Always, None)
    );

    // Too large to expand on its own, small enough to be worth marking.
    let medium = entry(&functions, "medium");
    assert!(
        medium.body_nodes > 16 && medium.body_nodes <= 48,
        "{medium:?}"
    );
    assert_eq!(medium.call_sites, 4);
    assert_eq!(medium.expansion, InlineExpansion::Call);
    assert_eq!(medium.copied_nodes, 0);
    assert_eq!(medium.note, Some(InlineNote::Candidate));

    let heavy = entry(&functions, "heavy");
    assert_eq!(heavy.call_sites, 12);
    assert_eq!(heavy.expansion, InlineExpansion::Always);
    assert_eq!(heavy.copied_nodes, heavy.body_nodes * 12);
    assert!(heavy.copied_nodes >= 512, "{heavy:?}");
    assert_eq!(heavy.note, Some(InlineNote::Costly));

    // `@inline` on a recursive function is an error, so it is never a candidate.
    let countdown = entry(&functions, "countdown");
    assert!(
        countdown.body_nodes > 16 && countdown.body_nodes <= 48,
        "{countdown:?}"
    );
    assert_eq!(countdown.call_sites, 5);
    assert_eq!(countdown.expansion, InlineExpansion::Call);
    assert_eq!(countdown.note, None);

    // Functions nobody calls have nothing to report.
    for name in ["main", "unused"] {
        assert!(
            functions.iter().all(|function| function.function != name),
            "'{name}' has no call sites and should be left out"
        );
    }
    // Largest potential copy first.
    assert_eq!(functions[0].function, "heavy");
}
