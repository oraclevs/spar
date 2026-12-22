use spar::{CompileOptions, Compiler, ConfigValue, Engine};

#[test]
fn top_level_match_evaluates_literals_and_scoped_guards() {
    let source = r#"
        export var answer: int = match 8 {
            8 if false => 1,
            int(value) if value > 5 => value + 2,
            _ => 0,
        };
        export var later: int = match true { true => 4, false => 0 };
    "#;
    let result = Engine::default().emit_source(source).into_result().unwrap();
    let globals = &result.result.unwrap().globals;
    assert_eq!(globals["answer"], ConfigValue::Int(10));
    assert_eq!(globals["later"], ConfigValue::Int(4));
}

#[test]
fn transparent_alias_type_pattern_matches_its_runtime_value() {
    let source = r#"
        typeDef Code = int;
        fn classify(value: Code | string) -> int {
            return match value { Code(number) => number, string(text) => text.length() };
        };
        fn main() -> int { return classify(value: 7) - 7; };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn guards_do_not_make_a_match_exhaustive() {
    let source = "fn main() -> int { return match true { true if true => 1, false => 0 }; };";
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("non-exhaustive match")),
        "{errors:?}"
    );
}

#[test]
fn guards_must_be_boolean() {
    let source =
        "fn main() -> int { return match true { true if 1 => 1, true => 2, false => 0 }; };";
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("match guard must have type `bool`")),
        "{errors:?}"
    );
}

#[test]
fn unknown_struct_pattern_fields_are_rejected() {
    let source = r#"
        struct Pair { left: int; };
        fn read(pair: Pair) -> int { return match pair { Pair { right } => right }; };
    "#;
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("has no field `right`")),
        "{errors:?}"
    );
}

#[test]
fn nominal_enum_type_patterns_are_accepted() {
    let source = r#"
        enum Flag { On, Off };
        fn read(flag: Flag) -> int { return match flag { Flag(value) => 1 }; };
    "#;
    Engine::default().check_source(source).unwrap();
}

#[test]
fn match_patterns_and_guards_format_idempotently() {
    let source = r#"
        fn read(value: int | string) -> int {
            return match value { int(number) if number > 0 => number,
                string(text) => text.length(), _ => 0 };
        };
    "#;
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(
        formatted.contains("int(number) if number > 0 => number"),
        "{formatted}"
    );
    assert!(
        formatted.contains("string(text) => text.length()"),
        "{formatted}"
    );
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}

#[test]
fn enum_payload_binding_in_union_keeps_its_field_type() {
    let source = r#"
        enum Signal { Number(value: int) };
        fn read(input: Signal | int) -> int {
            return match input { Signal::Number(value) => value, int(number) => number };
        };
        fn main() -> int { return read(input: Signal::Number(value: 3)) - 3; };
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
fn option_and_result_payloads_in_unions_keep_their_types() {
    let source = r#"
        use pkg std::{ some, none, ok, err };
        fn readOption(input: Option<int> | string) -> int {
            return match input { Some(value) => value, None => 0, string(text) => text.length() };
        };
        fn readResult(input: Result<int, string> | bool) -> int {
            return match input { Ok(value) => value, Err(error) => error.length(), true => 1, false => 0 };
        };
        fn main() -> int {
            return readOption(input: some<int>(value: 4))
                + readOption(input: none<int>())
                + readOption(input: "x")
                + readResult(input: ok<int, string>(value: 3))
                + readResult(input: err<int, string>(error: "no"))
                + readResult(input: true) - 11;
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
fn duplicate_scalar_patterns_are_linted_but_wildcard_needs_no_enum_identity() {
    let duplicate = "fn main() -> int { return match 1 { 1 => 1, 1 => 2, _ => 0 }; };";
    let compilation = Compiler::new(CompileOptions {
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(duplicate);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert!(
        compilation
            .lints
            .iter()
            .any(|lint| lint.rule == "unreachablePattern"),
        "{:?}",
        compilation.lints
    );

    let wildcard = r#"
        enum First { Shared };
        enum Second { Shared };
        fn classify(value: First | Second) -> int { return match value { _ => 1 }; };
        fn main() -> int { return 0; };
    "#;
    Engine::default().check_source(wildcard).unwrap();
}

#[test]
fn enum_and_string_union_narrowing_is_accepted() {
    let source = r#"
        enum Greeting { Hello };
        fn classify(value: Greeting | string) -> int {
            return match value { string(text) => text.length(), Greeting::Hello => 1 };
        };
    "#;
    Engine::default().check_source(source).unwrap();
}

#[test]
fn payload_enum_and_record_union_narrowing_is_accepted() {
    let source = r#"
        enum Counter { Count(value: int) };
        fn classify(value: Counter | Record) -> int {
            return match value { Record(record) => 1, Counter::Count(value) => value };
        };
    "#;
    Engine::default().check_source(source).unwrap();
}

#[test]
fn ordinary_record_with_variant_named_field_remains_a_record() {
    let source = r#"
        fn main() -> int {
            var record: Record = { "$variant": "Hello"; };
            return match record { Record(found) => 0 };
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
fn negative_fixed_width_patterns_parse_match_and_format() {
    let source = r#"
        fn main() -> int {
            var a: int = match -1i8 { -1i8 => 1, _ => 0 };
            var b: int = match -1.0f32 { -1.0f32 => 2, _ => 0 };
            return a + b - 3;
        };
    "#;
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(formatted.contains("-1i8"), "{formatted}");
    assert!(formatted.contains("-1f32"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn dynamic_string_and_record_patterns_allow_nominal_values() {
    for pattern in ["string(text)", "\"Hello\"", "Record(record)"] {
        let source = format!(
            "enum Greeting {{ Hello, Count(value: int) }}; fn classify(value: Dynamic) -> int {{ return match value {{ {pattern} => 1, _ => 0 }}; }};"
        );
        Engine::default().check_source(&source).unwrap();
    }
}
