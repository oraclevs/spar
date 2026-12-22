use spar::Engine;

fn run(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

fn error(source: &str) -> String {
    format!(
        "{:?}",
        Engine::default()
            .execute_source(source)
            .expect_err("program should fail")
    )
}

#[test]
fn retrieves_primitive_and_union_fields_without_conversion() {
    assert_eq!(
        run(r#"
            fn main() -> int {
                var response: Record = { postalCode: "00123"; count: 7; enabled: true; };
                var postalCode: string = response.getAs<string>(key: "postalCode").unwrap();
                var count: int = response.getAs<int>(key: "count").unwrap();
                var enabled: bool = response.getAs<bool>(key: "enabled").unwrap();
                if postalCode != "00123" || !enabled { return 91; }
                if response.getAs<string | int>(key: "postalCode").isNone() { return 92; }
                if response.getAs<string | int>(key: "count").isNone() { return 93; }
                if !response.getAs<string | int>(key: "missing").isNone() { return 94; }
                return count;
            };
            "#,),
        7
    );
}

#[test]
fn validates_nested_records_and_list_elements() {
    assert_eq!(
        run(r#"
            fn main() -> int {
                var response: Record = { address: { city: "Lagos"; }; scores: [2, 3]; };
                var city: string = response.getAs<Record>(key: "address").unwrap()
                    .getAs<string>(key: "city").unwrap();
                var scores: List<int> = response.getAs<List<int>>(key: "scores").unwrap();
                if city != "Lagos" { return 91; }
                return scores.get(index: 0).unwrap() + scores.get(index: 1).unwrap();
            };
            "#,),
        5
    );

    let message = error(
        r#"
        fn main() -> int {
            var response: Record = { values: [1, "two"]; };
            var values: List<int> = response.getAs<List<int>>(key: "values").unwrap();
            return values.length();
        };
        "#,
    );
    assert!(
        message.contains("Record.getAs") && message.contains("List<int>"),
        "{message}"
    );
}

#[test]
fn rejects_wrong_present_type_and_null_without_coercion() {
    let message = error(
        r#"
        fn main() -> int {
            var response: Record = { postalCode: "00123"; };
            return response.getAs<int>(key: "postalCode").unwrap();
        };
        "#,
    );
    assert!(
        message.contains("Record.getAs")
            && message.contains("expected int")
            && message.contains("found string"),
        "{message}"
    );

    let message = error(
        r#"
        use pkg std::json::parse;
        fn main() -> int {
            var response: Record = parse<Record>(text: "{\"postalCode\":null}");
            if response.getAs<string | int>(key: "postalCode").isSome() { return 1; }
            return 0;
        };
        "#,
    );
    assert!(
        message.contains("Record.getAs") && message.contains("found void"),
        "{message}"
    );

    let message = error(
        r#"
        fn main() -> int {
            var response: Record = { enabled: true; };
            if response.getAs<string | int>(key: "enabled").isSome() { return 1; }
            return 0;
        };
        "#,
    );
    assert!(
        message.contains("Record.getAs") && message.contains("found bool"),
        "{message}"
    );

    let message = error(
        r#"
        struct Address { city: string; };
        fn main() -> int {
            var response: Record = { address: { city: "Lagos"; }; };
            var address: Address = response.getAs<Address>(key: "address").unwrap();
            return address.city.length();
        };
        "#,
    );
    assert!(
        message.contains("Record.getAs") && message.contains("expected Address, found Record"),
        "{message}"
    );
}

#[test]
fn heterogeneous_json_fields_survive_typed_reads_and_serialization() {
    assert_eq!(
        run(r#"
            use pkg std::json::{ parse, stringify };
            fn main() -> int {
                var response: Record = parse<Record>(
                    text: "{\"postalCode\":\"00123\",\"numericPostalCode\":123,\"count\":9007199254740991,\"address\":{\"city\":\"Lagos\"}}"
                );
                if response.getAs<string>(key: "postalCode").unwrap() != "00123" { return 91; }
                if response.getAs<string | int>(key: "numericPostalCode").isNone() { return 92; }
                if response.getAs<int>(key: "count").unwrap() != 9007199254740991 { return 95; }
                var encoded: string = stringify(value: response);
                var decoded: Record = parse<Record>(text: encoded);
                var address: Record = decoded.getAs<Record>(key: "address").unwrap();
                if address.getAs<string>(key: "city").unwrap() != "Lagos" { return 93; }
                if !decoded.getAs<int>(key: "missing").isNone() { return 94; }
                return 0;
            };
            "#,),
        0
    );
}

#[test]
fn tree_runtime_reifies_generic_union_target() {
    assert_eq!(
        run(r#"
            fn hasField<T>(sample: T, response: Record, key: string) -> bool {
                var found: Option<T | int> = scope {
                    response.getAs<T | int>(key: key)
                };
                return found.isSome();
            };
            fn main() -> int {
                var response: Record = { postalCode: "00123"; count: 7; };
                if !hasField<string>(sample: "", response: response, key: "postalCode") { return 91; }
                if !hasField<string>(sample: "", response: response, key: "count") { return 92; }
                if hasField<string>(sample: "", response: response, key: "missing") { return 93; }
                return 0;
            };
            "#,),
        0
    );
}

#[test]
fn explicit_generic_wrapper_reifies_target_without_value_argument() {
    assert_eq!(
        run(r#"
            fn hasField<T>(response: Record, key: string) -> bool {
                return response.getAs<T>(key: key).isSome();
            };
            fn main() -> int {
                var response: Record = { postalCode: "00123"; };
                if !hasField<string>(response: response, key: "postalCode") { return 1; }
                if hasField<int>(response: response, key: "missing") { return 2; }
                return 0;
            };
        "#),
        0
    );
}
