use spar::Engine;

fn run(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

#[test]
fn reports_runtime_kind_type_name_and_type_info() {
    assert_eq!(
        run(r#"
            fn main() -> int {
                var number: Dynamic = 7;
                var text: Dynamic = "00123";
                var record: Dynamic = { city: "Lagos"; };
                if number.kind() != "number" || number.typeName() != "int" { return 1; }
                if text.kind() != "string" || text.typeName() != "string" { return 2; }
                if record.kind() != "record" || record.typeName() != "Record" { return 3; }
                var info: Record = text.typeInfo();
                if info.getAs<string>(key: "kind").unwrap() != "string" { return 4; }
                if info.getAs<string>(key: "typeName").unwrap() != "string" { return 5; }
                if info.getAs<bool>(key: "native").unwrap() { return 6; }
                if text.isNative() || number.isNative() { return 7; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn extracts_existing_type_without_conversion_or_trapping_on_mismatch() {
    assert_eq!(
        run(r#"
            fn main() -> int {
                var text: Dynamic = "00123";
                var number: Dynamic = 7;
                if text.tryAs<string>().unwrap() != "00123" { return 1; }
                if !text.tryAs<int>().isNone() { return 2; }
                if number.tryAs<int>().unwrap() != 7 { return 3; }
                if !number.tryAs<string>().isNone() { return 4; }
                if text.tryAs<string | int>().isNone() { return 5; }
                if number.tryAs<string | int>().isNone() { return 6; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn is_checks_reified_types_in_direct_and_tree_calls() {
    assert_eq!(
        run(r#"
            fn main() -> int {
                var text: Dynamic = "00123";
                var number: Dynamic = 7;
                if !text.is<string>() || text.is<int>() { return 1; }
                if !number.is<int>() || number.is<string>() { return 2; }
                if !text.is<string | int>() || !number.is<string | int>() { return 3; }
                if !scope { text.is<string>() } { return 4; }
                if scope { text.is<int>() } { return 5; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn explicit_only_generic_wrappers_preserve_dynamic_targets() {
    assert_eq!(
        run(r#"
            fn hasType<T>(value: Dynamic) -> bool {
                return value.is<T>();
            };
            fn extract<T>(value: Dynamic) -> bool {
                return value.tryAs<T>().isSome();
            };
            fn main() -> int {
                var text: Dynamic = "00123";
                if !hasType<string>(value: text) { return 1; }
                if hasType<int>(value: text) { return 2; }
                if !extract<string>(value: text) { return 3; }
                if extract<int>(value: text) { return 4; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn validates_nested_values_and_null_like_values() {
    assert_eq!(
        run(r#"
            use pkg std::json::parse;
            fn main() -> int {
                var nested: Dynamic = { address: { city: "Lagos"; }; };
                var record: Record = nested.tryAs<Record>().unwrap();
                if record.getAs<Record>(key: "address").unwrap()
                    .getAs<string>(key: "city").unwrap() != "Lagos" { return 1; }
                if !nested.tryAs<string>().isNone() { return 2; }

                var decoded: Record = parse<Record>(text: "{\"value\":null}");
                var nullValue: Dynamic = decoded.get(key: "value").unwrap();
                if nullValue.kind() != "void" || nullValue.typeName() != "void" { return 3; }
                if !nullValue.tryAs<string | int>().isNone() { return 4; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn tree_runtime_uses_the_reified_generic_target() {
    assert_eq!(
        run(r#"
            fn matches<T>(sample: T, value: Dynamic) -> bool {
                return scope { value.tryAs<T>().isSome() };
            };
            fn main() -> int {
                var text: Dynamic = "00123";
                if !matches<string>(sample: "", value: text) { return 1; }
                if matches<int>(sample: 0, value: text) { return 2; }
                return 0;
            };
        "#),
        0
    );
}

#[test]
fn declared_nominal_target_rejects_plain_record() {
    assert_eq!(
        run(r#"
        struct Address { city: string; };
        fn main() -> int {
            var value: Dynamic = { city: "Lagos"; };
            if value.is<Address>() || value.tryAs<Address>().isSome() { return 1; }
            var address: Dynamic = Address(city: "Lagos");
            if !address.is<Address>() || address.tryAs<Address>().isNone() { return 2; }
            if address.typeName() != "Address" || address.kind() != "struct" { return 3; }
            return 0;
        };
        "#),
        0
    );
}

#[test]
fn generic_struct_instantiations_keep_their_type_arguments() {
    assert_eq!(
        run(r#"
        use pkg std::json::parse;
        struct Box<T> { value: T; };
        fn main() -> int {
            var integer: Dynamic = Box<int>(value: 7);
            var text: Dynamic = Box<string>(value: "seven");
            if !integer.is<Box<int>>() || integer.is<Box<string>>() { return 1; }
            if !text.is<Box<string>>() || text.is<Box<int>>() { return 2; }
            var decoded: Dynamic = parse<Box<int>>(text: "{\"value\":7}");
            if !decoded.is<Box<int>>() || decoded.is<Box<string>>() { return 3; }
            if decoded.tryAs<Box<int>>().unwrap().value != 7 { return 4; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn generic_constructor_reifies_type_arguments_inside_generic_functions() {
    assert_eq!(
        run(r#"
        struct Box<T> { value: T; };
        fn wrap<T>(value: T) -> Box<T> { return Box<T>(value: value); };
        fn main() -> int {
            var integer: Dynamic = wrap<int>(value: 7);
            if !integer.is<Box<int>>() || integer.is<Box<string>>() { return 1; }
            if integer.tryAs<Box<int>>().unwrap().value != 7 { return 2; }
            if !integer.tryAs<Box<string>>().isNone() { return 3; }
            return 0;
        };
    "#),
        0
    );
}
