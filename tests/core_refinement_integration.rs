use spar::Engine;

#[test]
fn pipelines_scopes_unions_bounds_and_fixed_lists_execute_together() {
    let source = r#"
        typeDef Code = string | int;

        fn startUp() -> int { return 5; };
        fn extract(input: int, value: int) -> int { return input + value; };
        fn compile(input: int) -> int { return input * 2; };
        fn formatResult(input: int) -> int { return input - 1; };
        fn carry(value: Code) -> Code { return value; };
        fn score(value: Code) -> int { return 3; };
        fn cost<T: Clone + Debug + Eq, V: Debug>(props: T, value: V) -> int {
            return 2;
        };

        fn main() -> int {
            var piped: int = startUp()
                | extract(value: 65)
                | compile()
                | formatResult();
            var nested: int = formatResult(input: compile(input: extract(input: startUp(), value: 65)));
            var scoped: int = scope {
                var source: int = startUp();
                var extracted: int = source | extract(value: 65);
                extracted | compile() | formatResult()
            };
            var code: Code = 42;
            var unionScore: int = code | carry() | score();
            var mut values: FixedList<int, 4> = [1, 2, 3, 4];
            values.set(index: 1, value: 9);

            if piped != nested || scoped != piped { return 91; }
            if values.length() != 4 || values[1] != 9 { return 92; }
            return piped + scoped + unionScore
                + cost<int, string>(props: values[0], value: "ok")
                + values[3];
        };
    "#;

    let outcome = Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("integrated program failed: {errors:#?}"));
    assert_eq!(outcome.exit_status, 287);
}

#[test]
fn invalid_custom_derive_reports_the_required_method() {
    let errors = Engine::default()
        .check_source(
            "trait Serializer { fn serialize(self) -> string; }; #[derive(Serializer)] struct User { name: string; };",
        )
        .expect_err("a required trait method needs an implementation");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("serialize")),
        "{errors:#?}"
    );
}

#[test]
fn mixed_json_payload_preserves_dynamic_and_union_field_types() {
    let source = r#"
        use pkg std::json::{ parse, stringify };

        fn main() -> int {
            var response: Record = parse<Record>(
                text: "{\"postalCode\":\"00123\",\"numericPostalCode\":123,\"address\":{\"city\":\"Lagos\"}}"
            );
            var code: Option<string | int> = response.getAs<string | int>(key: "postalCode");
            var numericCode: Option<string | int> = response.getAs<string | int>(key: "numericPostalCode");
            if code.isNone() || numericCode.isNone() { return 91; }
            var raw: Dynamic = response.get(key: "postalCode").unwrap();
            if !raw.is<string>() || raw.is<int>() { return 92; }
            if raw.tryAs<string>().unwrap() != "00123" { return 93; }
            var encoded: string = stringify(value: response);
            var decoded: Record = parse<Record>(text: encoded);
            if decoded.getAs<Record>(key: "address").unwrap()
                .getAs<string>(key: "city").unwrap() != "Lagos" { return 94; }
            return decoded.getAs<int>(key: "numericPostalCode").unwrap();
        };
    "#;
    let outcome = Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("mixed payload failed: {errors:#?}"));
    assert_eq!(outcome.exit_status, 123);
}
