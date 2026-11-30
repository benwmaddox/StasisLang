use stasis_compiler::backend::jit::JitProcess;

const SOURCE: &str = r#"
struct Enemy { hp: i32; }

global enemies: Enemy[5];
global tests: i32;

function count_to(limit: i32): i32 {
    let total: i32 = 0;
    for (let i: i32 = 0; i < limit; i += 1) {
        total += i;
    }
    return total;
}

function skip_odd(limit: i32): i32 {
    let total: i32 = 0;
    for (let i: i32 = 0; i < limit; i += 1) {
        if (i % 2 == 1) { continue; }
        if (i > 100) { return total + 1000; }
        total += i;
    }
    return total;
}

function counted_test(value: i32, limit: i32): bool {
    tests += 1;
    return value < limit;
}

function condition_runs(limit: i32): i32 {
    tests = 0;
    for (let i: i32 = 0; counted_test(i, limit); i += 1) {
    }
    return tests;
}

function living(limit: i32): i32 {
    foreach (let enemy, i in enemies) {
        enemy.hp = i - limit;
    }
    let count: i32 = 0;
    foreach (let enemy in enemies) {
        if (enemy.hp <= 0) { continue; }
        count += 1;
    }
    return count;
}

function main(): i32 {
    return 0;
}
"#;

fn compile() -> JitProcess {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(&[
        "main".to_string(),
        "count_to".to_string(),
        "skip_odd".to_string(),
        "condition_runs".to_string(),
        "living".to_string(),
    ]);
    process.upsert_file("main.stasis", SOURCE);
    process.compile().expect("compile loop fixture");
    process
}

#[test]
fn loops_run_the_same_iterations_and_condition_tests() {
    let process = compile();
    for (limit, expected) in [(-3, 0), (0, 0), (1, 0), (2, 1), (10, 45)] {
        assert_eq!(
            process.execute_i32_onearg_by_name("count_to", limit),
            Ok(expected),
            "count_to({limit})"
        );
    }
    assert_eq!(process.execute_i32_onearg_by_name("skip_odd", 7), Ok(12));
    assert_eq!(
        process.execute_i32_onearg_by_name("skip_odd", 200),
        Ok((0..=100).filter(|i| i % 2 == 0).sum::<i32>() + 1000)
    );
    // A loop of n iterations tests its condition n + 1 times, in order.
    for (limit, expected) in [(0, 1), (1, 2), (5, 6)] {
        assert_eq!(
            process.execute_i32_onearg_by_name("condition_runs", limit),
            Ok(expected),
            "condition_runs({limit})"
        );
    }
    for (limit, expected) in [(0, 4), (2, 2), (9, 0)] {
        assert_eq!(
            process.execute_i32_onearg_by_name("living", limit),
            Ok(expected),
            "living({limit})"
        );
    }
}

#[test]
fn a_loop_iteration_ends_in_one_conditional_branch() {
    let process = compile();
    let clif = process
        .clif_for_function_name("count_to")
        .expect("count_to CLIF");
    // One test before the loop and one after the step; the only plain jump
    // left is from the body to the step.
    assert_eq!(
        clif.lines().filter(|line| line.contains("brif")).count(),
        2,
        "expected an entry test and a repeat test:\n{clif}"
    );
    assert_eq!(
        clif.lines()
            .filter(|line| line.trim_start().starts_with("jump "))
            .count(),
        1,
        "the loop still jumps back to a test at the top:\n{clif}"
    );
}
