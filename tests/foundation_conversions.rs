use spar::Engine;

#[test]
fn parsing_casting_extraction_and_display_have_distinct_contracts() {
    let source = r#"
        fn main() -> int {
            var text: string = "123";
            var parsed: Result<i32, ParseError> = text.parse<i32>();
            if parsed.unwrap() != 123i32 { return 1; }
            var raw: Dynamic = text;
            if raw.tryAs<i32>().isSome() { return 2; }
            if raw.tryAs<string>().unwrap() != "123" { return 3; }
            if (raw as? i32).isSome() { return 4; }
            var wide: i64 = 123i32 as i64;
            if wide != 123 { return 5; }
            if (128 as? i8).isSome() { return 6; }
            if (123 as? i8).unwrap() != 123i8 { return 7; }
            if 123i32.toString() != "123" { return 8; }
            if true.toString() != "true" { return 9; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap_or_else(|errors| panic!("conversion fixture failed: {errors:#?}"))
            .exit_status,
        0
    );
}

#[test]
fn casts_never_parse_text_or_silently_convert_dynamic_values() {
    for source in [
        "fn main() -> int { return \"123\" as int; };",
        "fn main() -> int { var raw: Dynamic = \"123\"; return raw as int; };",
    ] {
        let rejected = Engine::default().execute_source(source).is_err();
        assert!(rejected, "unexpected conversion: {source}");
    }
}
