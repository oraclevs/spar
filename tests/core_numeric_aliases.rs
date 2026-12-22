use spar::formatter::format_source;
use spar::{CompileOptions, Engine};

#[test]
fn i64_and_f64_share_the_existing_int_and_float_runtime_contracts() {
    let source = r#"
        struct Pair { left: i64; right: f64; };
        fn identity(value: i64) -> i64 { return value; };
        fn main() -> int {
            var pair: Pair = Pair(left: 42, right: 0.25);
            var values: List<i64> = [pair.left];
            var answer: i64 = identity(value: values.get(index: 0).unwrap());
            var half: f64 = pair.right + 0.25;
            if half != 0.5 { return 1; }
            return answer;
        };
    "#;
    let result = Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 42);
    let formatted = format_source(source).unwrap();
    assert_eq!(format_source(&formatted).unwrap(), formatted);
}

#[test]
fn i64_alias_preserves_checked_integer_overflow() {
    let errors = Engine::default()
        .execute_source(
            "fn main() -> i64 { var maximum: i64 = 9223372036854775807; return maximum + 1; };",
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("overflow")),
        "{errors:#?}"
    );
}

#[test]
fn u64_max_keeps_its_full_value_through_execution_and_emission() {
    let source = r#"
        var maximum: u64 = 18446744073709551615u64;
        var sparOutput: Record = { maximum: maximum; };
        fn main() -> int {
            if maximum > 18446744073709551614u64 { return 0; }
            return 1;
        };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 0);
    let emitted = spar::emit::emit_to_json(source).unwrap();
    let json: serde_json::Value = serde_json::from_str(&emitted).unwrap();
    assert_eq!(json["maximum"].as_u64(), Some(u64::MAX));
}

#[test]
fn u64_overflow_reports_an_error_instead_of_wrapping() {
    let errors = Engine::default()
        .execute_source(
            "fn main() -> int { var maximum: u64 = 18446744073709551615u64; var next: u64 = maximum + 1u64; if next == next { return 0; } return 0; };",
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("overflow")),
        "{errors:#?}"
    );
}

#[test]
fn nonnegative_unsuffixed_literal_fits_u64_but_negative_does_not() {
    let source = "var value: u64 = 12; var sparOutput: Record = { value: value; };";
    let emitted = spar::emit::emit_to_json(source).unwrap();
    let json: serde_json::Value = serde_json::from_str(&emitted).unwrap();
    assert_eq!(json["value"].as_u64(), Some(12));

    let errors = Engine::default()
        .execute_source("fn main() -> int { var value: u64 = -1; return 0; };")
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error.to_string().contains("u64")),
        "{errors:#?}"
    );
}

#[test]
fn u64_globals_use_checked_arithmetic_and_unsigned_comparison() {
    let source = r#"
        var maximum: u64 = 18446744073709551615u64;
        var previous: u64 = maximum - 1u64;
        var correct: bool = previous < maximum;
        var sparOutput: Record = { previous: previous; correct: correct; };
    "#;
    let emitted = spar::emit::emit_to_json(source).unwrap();
    let json: serde_json::Value = serde_json::from_str(&emitted).unwrap();
    assert_eq!(json["previous"].as_u64(), Some(u64::MAX - 1));
    assert_eq!(json["correct"].as_bool(), Some(true));
}

#[test]
fn u64_cache_round_trip_preserves_full_range() {
    let bytes = spar::Value::UInt(u64::MAX).to_cache_bytes().unwrap();
    assert_eq!(
        spar::Value::from_cache_bytes(&bytes).unwrap(),
        spar::Value::UInt(u64::MAX)
    );
}

#[test]
fn u64_map_keys_do_not_alias_signed_integer_keys() {
    let source = r#"
        fn main() -> int {
            var mut unsigned: Map<u64, string> = {};
            unsigned.insert(key: 18446744073709551615u64, value: "largest");
            if unsigned.get(key: 18446744073709551615u64).unwrap() != "largest" { return 1; }
            return unsigned.length() - 1;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn narrow_integer_boundaries_and_f32_rounding_execute() {
    let source = r#"
        fn main() -> int {
            var a: i8 = 127i8;
            var b: i16 = 32767i16;
            var c: i32 = 2147483647i32;
            var d: u8 = 255u8;
            var e: u16 = 65535u16;
            var f: u32 = 4294967295u32;
            var rounded: f32 = 16777216f32 + 1f32;
            if a != 127i8 || b != 32767i16 || c != 2147483647i32 { return 1; }
            if d != 255u8 || e != 65535u16 || f != 4294967295u32 { return 2; }
            if rounded != 16777216f32 { return 3; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn narrow_integer_overflow_is_checked() {
    let errors = Engine::default()
        .execute_source("fn main() -> int { var a: i8 = 127i8; var b: i8 = a + 1i8; if b == b { return 0; } return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("overflow")),
        "{errors:#?}"
    );
}

#[test]
fn signed_minimums_and_literal_ranges_are_checked() {
    let source = r#"
        fn main() -> int {
            var a: i8 = -128i8;
            var b: i16 = -32768i16;
            var c: i32 = -2147483648i32;
            if a < -127i8 && b < -32767i16 && c < -2147483647i32 { return 0; }
            return 1;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
    let errors = Engine::default()
        .execute_source("fn main() -> int { var tooLarge: u8 = 256u8; return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("out of range")),
        "{errors:#?}"
    );
}

#[test]
fn unsuffixed_literals_are_contextual_and_checked_for_narrow_types() {
    let source = "fn main() -> int { var low: i8 = -128; var high: u8 = 255; if low < -127i8 && high == 255u8 { return 0; } return 1; };";
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
    let errors = Engine::default()
        .execute_source("fn main() -> int { var bad: i8 = 128; return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("out of range")),
        "{errors:#?}"
    );
}

#[test]
fn narrow_values_round_trip_through_cache_and_config_emission() {
    let value = spar::Value::Fixed(spar::numeric::FixedValue::U32(u32::MAX));
    let bytes = value.to_cache_bytes().unwrap();
    assert_eq!(spar::Value::from_cache_bytes(&bytes).unwrap(), value);
    let source = "var count: u32 = 4294967295u32; var sparOutput: Record = { count: count; };";
    let emitted: serde_json::Value =
        serde_json::from_str(&spar::emit::emit_to_json(source).unwrap()).unwrap();
    assert_eq!(emitted["count"].as_u64(), Some(u32::MAX as u64));
}

#[test]
fn narrow_integer_keys_are_distinct_and_replaced_consistently() {
    let source = r#"
        fn main() -> int {
            var mut counts: Map<u32, string> = {};
            counts.insert(key: 4294967295u32, value: "first");
            counts.insert(key: 4294967295u32, value: "second");
            if counts.length() != 1 { return 1; }
            if counts.get(key: 4294967295u32).unwrap() != "second" { return 2; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn fixed_width_values_deserialize_with_their_rust_widths() {
    #[derive(serde::Deserialize)]
    struct Numbers {
        small: i8,
        count: u32,
        rounded: f32,
        maximum: u64,
    }
    let source = r#"
        var small: i8 = 127i8;
        var count: u32 = 4294967295u32;
        var rounded: f32 = 0.25f32;
        var maximum: u64 = 18446744073709551615u64;
        var sparOutput: Record = { small: small; count: count; rounded: rounded; maximum: maximum; };
    "#;
    let values: Numbers = spar::from_str(source).unwrap();
    assert_eq!(
        (values.small, values.count, values.rounded, values.maximum),
        (i8::MAX, u32::MAX, 0.25, u64::MAX)
    );
}

#[test]
fn explicit_numeric_conversions_check_integer_range() {
    let source = r#"
        fn main() -> int {
            var small: u8 = u8(value: 255u16);
            var large: u64 = u64(value: 12);
            var rounded: f32 = f32(value: 16777217.0);
            if small == 255u8 && large == 12u64 && rounded == 16777216f32 { return 0; }
            return 1;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
    let errors = Engine::default()
        .execute_source("fn main() -> int { var bad: u8 = u8(value: 256u16); if bad == bad { return 0; } return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("out of range")),
        "{errors:#?}"
    );

    let globals = "var count: u8 = u8(value: 255u16); var sparOutput: Record = { count: count; };";
    let emitted: serde_json::Value =
        serde_json::from_str(&spar::emit::emit_to_json(globals).unwrap()).unwrap();
    assert_eq!(emitted["count"].as_u64(), Some(255));

    let formatted = format_source(source).unwrap();
    assert_eq!(format_source(&formatted).unwrap(), formatted);
}

#[test]
fn unsuffixed_extreme_literals_keep_their_range() {
    let source = r#"
        var maximum: u64 = 18446744073709551615;
        var minimum: i64 = -9223372036854775808;
        var sparOutput: Record = { maximum: maximum; minimum: minimum; };
    "#;
    let json: serde_json::Value =
        serde_json::from_str(&spar::emit::emit_to_json(source).unwrap()).unwrap();
    assert_eq!(json["maximum"].as_u64(), Some(u64::MAX));
    assert_eq!(json["minimum"].as_i64(), Some(i64::MIN));
}

#[test]
fn mixed_width_arithmetic_is_rejected_and_u64_narrowing_is_checked() {
    for source in [
        "fn main() -> int { var value: i8 = 1i8 + 1u8; return 0; };",
        "fn main() -> int { var value: f32 = 1f32 + 1.0; return 0; };",
    ] {
        assert!(Engine::default().check_source(source).is_err(), "{source}");
    }
    let errors = Engine::default()
        .execute_source("fn main() -> int { return int(value: 18446744073709551615u64); };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("out of range")),
        "{errors:#?}"
    );
}

#[test]
fn fixed_width_types_survive_generics_structs_lists_and_any_map_values() {
    let source = r#"
        struct Box<T> { value: T; };
        function identity<T>(value: T) -> T { return value; };
        fn main() -> int {
            var boxed: Box<u32> = Box<u32>(value: 4294967295u32);
            var values: List<i8> = [-128i8, 127i8];
            var mut map: Map<u32, Any> = {};
            map.insert(key: boxed.value, value: values);
            map.insert(key: 1u32, value: identity<u64>(value: 18446744073709551615u64));
            if !map.get(key: boxed.value).isSome() { return 1; }
            if map.length() != 2 { return 2; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn f32_map_keys_normalize_signed_zero_and_nan_payloads() {
    let source = r#"
        fn main() -> int {
            var mut values: Map<f32, int> = {};
            values.insert(key: 0f32, value: 1);
            values.insert(key: -0f32, value: 2);
            var nan: f32 = f32(value: "NaN");
            values.insert(key: nan, value: 3);
            values.insert(key: f32(value: "NaN"), value: 4);
            if values.length() != 2 { return 1; }
            if values.get(key: 0f32).unwrap() != 2 { return 2; }
            if values.get(key: nan).unwrap() != 4 { return 3; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn nonfinite_float_config_output_is_rejected() {
    let source =
        "var invalid: f32 = f32(value: \"NaN\"); var sparOutput: Record = { invalid: invalid; };";
    let errors = spar::emit::emit_to_json(source).unwrap_err();
    assert!(
        errors.iter().any(|error| error.contains("non-finite")),
        "{errors:#?}"
    );
}

#[test]
fn every_integer_width_accepts_its_bounds_and_rejects_out_of_range_literals() {
    let bounds = [
        ("i8", "-128i8", "127i8"),
        ("i16", "-32768i16", "32767i16"),
        ("i32", "-2147483648i32", "2147483647i32"),
        ("i64", "-9223372036854775808i64", "9223372036854775807i64"),
        ("u8", "0u8", "255u8"),
        ("u16", "0u16", "65535u16"),
        ("u32", "0u32", "4294967295u32"),
        ("u64", "0u64", "18446744073709551615u64"),
    ];
    for (ty, low, high) in bounds {
        let source = format!("fn main() -> int {{ var low: {ty} = {low}; var high: {ty} = {high}; if low <= high {{ return 0; }} return 1; }};");
        assert_eq!(
            Engine::default()
                .execute_source(&source)
                .unwrap()
                .exit_status,
            0,
            "{ty}"
        );
    }
    for (ty, value) in [
        ("i8", "128i8"),
        ("i16", "32768i16"),
        ("i32", "2147483648i32"),
        ("u8", "256u8"),
        ("u16", "65536u16"),
        ("u32", "4294967296u32"),
        ("u64", "18446744073709551616u64"),
    ] {
        let source = format!("fn main() -> int {{ var value: {ty} = {value}; return 0; }};");
        assert!(Engine::default().check_source(&source).is_err(), "{ty}");
    }
}

#[test]
fn fixed_integer_underflow_and_division_by_zero_are_errors() {
    for source in [
        "fn main() -> int { var n: u8 = 0u8; var bad: u8 = n - 1u8; if bad == bad { return 0; } return 0; };",
        "fn main() -> int { var n: i16 = -32768i16; var bad: i16 = n - 1i16; if bad == bad { return 0; } return 0; };",
        "fn main() -> int { var n: u64 = 1u64; var bad: u64 = n / 0u64; if bad == bad { return 0; } return 0; };",
        "fn main() -> int { var n: i32 = 1i32; var bad: i32 = n / 0i32; if bad == bad { return 0; } return 0; };",
    ] {
        let errors = Engine::default().execute_source(source).unwrap_err();
        assert!(
            errors.iter().any(|error| {
                let message = error.to_string();
                message.contains("overflow") || message.contains("division by zero")
            }),
            "{source}: {errors:#?}"
        );
    }
}

#[test]
fn fixed_width_constants_fold_with_checked_arithmetic() {
    let source = r#"
        const LIMIT: u8 = 254u8 + 1u8;
        const MAXIMUM: u64 = 18446744073709551614u64 + 1u64;
        const ROUNDED: f32 = 16777216f32 + 1f32;
        fn main() -> int {
            if LIMIT == 255u8 && MAXIMUM == 18446744073709551615u64 && ROUNDED == 16777216f32 {
                return 0;
            }
            return 1;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
    let errors = Engine::default()
        .check_source("const BAD: u8 = 255u8 + 1u8; fn main() -> int { return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("overflow")),
        "{errors:#?}"
    );
}
