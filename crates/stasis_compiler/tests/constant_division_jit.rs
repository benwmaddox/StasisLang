use stasis_compiler::backend::jit::JitProcess;

/// Divisors that exercise every lowering: powers of two, small and large odd
/// and even values, values next to a power of two, and the largest i32.
const DIVISORS: &[i32] = &[
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    9,
    10,
    12,
    16,
    17,
    25,
    60,
    100,
    127,
    128,
    129,
    255,
    256,
    641,
    1000,
    1024,
    65_521,
    65_535,
    65_536,
    65_537,
    1 << 20,
    1_000_000_007,
    (1 << 30) - 1,
    1 << 30,
    (1 << 30) + 1,
    i32::MAX - 1,
    i32::MAX,
];

fn dividends(divisor: i32) -> Vec<i32> {
    let mut values = vec![
        i32::MIN,
        i32::MIN + 1,
        i32::MIN + 2,
        -65_537,
        -65_536,
        -2,
        -1,
        0,
        1,
        2,
        65_535,
        65_536,
        i32::MAX - 2,
        i32::MAX - 1,
        i32::MAX,
    ];
    // Values on both sides of multiples of the divisor, where a wrong rounding shows.
    for multiple in [1i64, 2, 3, 7, 1000, 65_536, -1, -2, -3, -7, -1000, -65_536] {
        for offset in [-1i64, 0, 1] {
            if let Ok(value) = i32::try_from(multiple * i64::from(divisor) + offset) {
                values.push(value);
            }
        }
    }
    // A fixed pseudo-random spread over the whole i32 range.
    let mut state = 0x9e37_79b9u32 ^ divisor as u32;
    for _ in 0..3000 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        values.push(state as i32);
    }
    values
}

fn source(divisor: i32) -> String {
    format!(
        "const D: i32 = {divisor};\n\
         function quotient(value: i32): i32 {{ return value / {divisor}; }}\n\
         function remainder(value: i32): i32 {{ return value % {divisor}; }}\n\
         function named_quotient(value: i32): i32 {{ return value / D; }}\n\
         function masked_quotient(value: i32): i32 {{ let masked: i32 = value & 2147483647; return masked / {divisor}; }}\n\
         function masked_remainder(value: i32): i32 {{ let masked: i32 = value & 2147483647; return masked % {divisor}; }}\n\
         function main(): i32 {{ return 0; }}\n"
    )
}

fn compile(divisor: i32) -> JitProcess {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(&[
        "main".to_string(),
        "quotient".to_string(),
        "remainder".to_string(),
        "named_quotient".to_string(),
        "masked_quotient".to_string(),
        "masked_remainder".to_string(),
    ]);
    process.upsert_file("main.stasis", source(divisor));
    process
        .compile()
        .unwrap_or_else(|error| panic!("compile divisor {divisor}: {error:?}"));
    process
}

#[test]
fn division_by_a_constant_matches_the_divide_instruction() {
    for &divisor in DIVISORS {
        let process = compile(divisor);
        for value in dividends(divisor) {
            let expected_quotient = value.wrapping_div(divisor);
            let expected_remainder = value.wrapping_rem(divisor);
            for (function, expected) in [
                ("quotient", expected_quotient),
                ("named_quotient", expected_quotient),
                ("remainder", expected_remainder),
            ] {
                assert_eq!(
                    process.execute_i32_onearg_by_name(function, value),
                    Ok(expected),
                    "{function}({value}) with divisor {divisor}"
                );
            }
            let masked = value & i32::MAX;
            assert_eq!(
                process.execute_i32_onearg_by_name("masked_quotient", value),
                Ok(masked / divisor),
                "masked_quotient({value}) with divisor {divisor}"
            );
            assert_eq!(
                process.execute_i32_onearg_by_name("masked_remainder", value),
                Ok(masked % divisor),
                "masked_remainder({value}) with divisor {divisor}"
            );
        }
    }
}

#[test]
fn division_by_a_constant_emits_no_divide_instruction() {
    for divisor in [8, 10, 128, 641] {
        let process = compile(divisor);
        for function in [
            "quotient",
            "remainder",
            "named_quotient",
            "masked_quotient",
            "masked_remainder",
        ] {
            let clif = process
                .clif_for_function_name(function)
                .unwrap_or_else(|| panic!("{function} CLIF"));
            for divide in ["sdiv", "srem", "udiv", "urem"] {
                assert!(
                    !clif.contains(divide),
                    "{function} with divisor {divisor} kept {divide}:\n{clif}"
                );
            }
        }
    }
    // A value proven non-negative divides by a power of two with one shift or mask.
    let process = compile(128);
    let quotient = process
        .clif_for_function_name("masked_quotient")
        .expect("masked_quotient CLIF");
    assert!(
        quotient.contains("ushr_imm") && !quotient.contains("sshr_imm"),
        "non-negative power-of-two quotient is not a single shift:\n{quotient}"
    );
    let remainder = process
        .clif_for_function_name("masked_remainder")
        .expect("masked_remainder CLIF");
    assert!(
        !remainder.contains("isub") && !remainder.contains("sshr_imm"),
        "non-negative power-of-two remainder is not a single mask:\n{remainder}"
    );
}

#[test]
fn division_by_other_values_keeps_the_divide_instruction_and_its_traps() {
    let mut process = JitProcess::new();
    process.set_required_emit_roots(&[
        "main".to_string(),
        "by_variable".to_string(),
        "by_one".to_string(),
        "by_negative".to_string(),
    ]);
    process.upsert_file(
        "main.stasis",
        "function by_variable(value: i32): i32 { let divisor: i32 = value + 1; return 100 / divisor; }\n\
         function by_one(value: i32): i32 { return value / 1; }\n\
         function by_negative(value: i32): i32 { return value / (0 - 3); }\n\
         function main(): i32 { return 0; }\n",
    );
    process.compile().expect("compile fallback fixture");
    for function in ["by_variable", "by_one", "by_negative"] {
        let clif = process
            .clif_for_function_name(function)
            .unwrap_or_else(|| panic!("{function} CLIF"));
        assert!(clif.contains("sdiv"), "{function} lost its divide:\n{clif}");
    }
    assert_eq!(process.execute_i32_onearg_by_name("by_variable", 4), Ok(20));
    assert_eq!(process.execute_i32_onearg_by_name("by_one", -7), Ok(-7));
    assert_eq!(
        process.execute_i32_onearg_by_name("by_negative", 10),
        Ok(-3)
    );
}
