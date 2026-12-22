use spar::Engine;

#[test]
fn record_get_returns_optional_dynamic_fields() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var response: Record = {
                    name: "Ada";
                    count: 7;
                    address: { city: "Lagos"; };
                    enabled: true;
                };
                var name: Option<Dynamic> = response.get(key: "name");
                var count: Option<Dynamic> = response.get(key: "count");
                var address: Option<Dynamic> = response.get(key: "address");
                if name.unwrap().tryAs<string>().unwrap() != "Ada" { return 91; }
                if count.unwrap().tryAs<int>().unwrap() != 7 { return 92; }
                if address.unwrap().tryAs<Record>().unwrap()
                    .getAs<string>(key: "city").unwrap() != "Lagos" { return 93; }
                if !response.get(key: "missing").isNone() { return 94; }
                if response.get(key: "enabled").unwrap().tryAs<string>().isSome() { return 95; }
                return 0;
            };
        "#,
        )
        .expect("raw Record reads should preserve heterogeneous values");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn record_get_preserves_union_typed_field_value() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var mixed: string | int = 7;
                var response: Record = { mixed: mixed };
                var raw: Option<Dynamic> = response.get(key: "mixed");
                if raw.unwrap().tryAs<int>().unwrap() != 7 { return 91; }
                if raw.unwrap().tryAs<string>().isSome() { return 92; }
                return 0;
            };
        "#,
        )
        .expect("union-valued Record fields should retain their runtime variant");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn record_reads_preserve_nested_values_and_missing_fields() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var response: Record = {
                    postalCode: "00123";
                    address: { number: 7; };
                };
                if !response.has(name: "postalCode") { return 91; }
                if !response.get(key: "absent").isNone() { return 92; }
                var postalCode: string = response.getAs<string>(key: "postalCode").unwrap();
                var number: int = response.getAs<Record>(key: "address").unwrap()
                    .getAs<int>(key: "number").unwrap();
                if postalCode != "00123" { return 93; }
                return response.count() + number;
            };
        "#,
        )
        .expect("nested record reads should execute");
    assert_eq!(outcome.exit_status, 9);
}

#[test]
fn record_mutation_and_entries_preserve_value_semantics() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var mut response: Record = { first: 1; };
                var copy: Record = response;
                response.set(key: "second", value: "two");
                if response.isEmpty() || response.count() != 2 { return 91; }
                if copy.count() != 1 { return 92; }
                var entries: List<Record> = response.entries();
                var firstKey: string = entries.get(index: 0).unwrap()
                    .getAs<string>(key: "key").unwrap();
                if firstKey != "first" { return 93; }
                var removed: Option<Dynamic> = response.remove(key: "first");
                if removed.unwrap().tryAs<int>().unwrap() != 1 { return 94; }
                if !response.remove(key: "missing").isNone() { return 95; }
                return response.count();
            };
        "#,
        )
        .expect("record mutation should execute");
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn record_strict_extraction_rejects_wrong_runtime_type() {
    let error = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var response: Record = { postalCode: "00123"; };
                return response.getAs<int>(key: "postalCode").unwrap();
            };
        "#,
        )
        .expect_err("string postcode cannot be read as int");
    assert!(format!("{error:?}").contains("getAs"), "{error:?}");
}

#[test]
fn heterogeneous_json_record_round_trips_without_coercing_string_postcodes() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::json::{ parse, stringify };

            fn main() -> int {
                var response: Record = parse<Record>(
                    text: "{\"postalCode\":\"00123\",\"count\":9007199254740991,\"address\":{\"city\":\"Lagos\"}}"
                );
                var encoded: string = stringify(value: response);
                var decoded: Record = parse<Record>(text: encoded);
                if decoded.getAs<string>(key: "postalCode").unwrap() != "00123" { return 91; }
                if decoded.getAs<int>(key: "count").unwrap() != 9007199254740991 { return 92; }
                if decoded.getAs<Record>(key: "address").unwrap().getAs<string>(key: "city").unwrap() != "Lagos" { return 93; }
                return 0;
            };
        "#,
        )
        .expect("heterogeneous Record JSON round trip");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn record_keys_and_entries_share_insertion_order() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            fn main() -> int {
                var response: Record = { z: 1; a: 2; };
                var keys: List<string> = response.keys();
                var entries: List<Record> = response.entries();
                if keys.get(index: 0).unwrap() != "z" { return 91; }
                if keys.get(index: 1).unwrap() != "a" { return 92; }
                if entries.get(index: 0).unwrap().getAs<string>(key: "key").unwrap() != keys.get(index: 0).unwrap() { return 93; }
                if entries.get(index: 1).unwrap().getAs<string>(key: "key").unwrap() != keys.get(index: 1).unwrap() { return 94; }
                return 0;
            };
        "#,
        )
        .expect("Record key and entry iteration should agree");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn record_json_round_trip_preserves_u64_max() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::json::{ parse, stringify };

            fn main() -> int {
                var response: Record = parse<Record>(text: "{\"id\":18446744073709551615}");
                var encoded: string = stringify(value: response);
                if encoded != "{\"id\":18446744073709551615}" { return 91; }
                return 0;
            };
        "#,
        )
        .expect("Record JSON should preserve unsigned integers exactly");
    assert_eq!(outcome.exit_status, 0);
}
