use spar::Engine;

fn run(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("match program failed: {errors:?}\n{source}"))
        .exit_status
}

#[test]
fn enum_payloads_struct_fields_and_guards_produce_values() {
    assert_eq!(
        run(r#"
            enum Event { Count(value: int), Reset };
            struct Pair { left: int; right: int; };
            fn eventValue(event: Event) -> int {
                return match event {
                    Event::Count(value) if value > 5 => value,
                    Event::Count(value) => value + 1,
                    Event::Reset => 0,
                };
            };
            fn pairValue(pair: Pair) -> int {
                return match pair {
                    Pair { left, right: other } if left > other => left - other,
                    _ => 0,
                };
            };
            fn main() -> int {
                return eventValue(event: Event::Count(value: 7))
                    + eventValue(event: Event::Count(value: 2))
                    + pairValue(pair: Pair(left: 9, right: 4));
            };
            "#),
        15
    );
}

#[test]
fn literals_option_result_and_union_members_match() {
    assert_eq!(
        run(r#"
            use pkg std::{ some, none, ok, err };
            fn classify(code: int | string) -> int {
                return match code {
                    int(number) if number > 10 => number,
                    string(text) => text.length(),
                    _ => 0,
                };
            };
            fn main() -> int {
                var present: Option<int> = some<int>(value: 3);
                var absent: Option<int> = none<int>();
                var success: Result<int, string> = ok<int, string>(value: 5);
                var failure: Result<int, string> = err<int, string>(error: "bad");
                var a: int = match true { true => 1, false => 0 };
                var b: int = match 7 { 7 => 2, _ => 0 };
                var c: int = match "yes" { "no" => 0, "yes" => 3, _ => 0 };
                var d: int = match present { Some(value) => value, None => 0 };
                var e: int = match absent { Some(value) => value, None => 4 };
                var f: int = match success { Ok(value) => value, Err(error) => 0 };
                var g: int = match failure { Ok(value) => value, Err(error) => error.length() };
                return a + b + c + d + e + f + g
                    + classify(code: 11) + classify(code: "hi") + classify(code: 1);
            };
            "#),
        34
    );
}

#[test]
fn bytecode_fallback_matches_the_tree_walker_in_a_hot_loop() {
    assert_eq!(
        run(r#"
            fn bucket(value: int) -> int {
                return match value {
                    0 => 1,
                    int(number) if number > 0 => 2,
                    _ => 3,
                };
            };
            fn main() -> int {
                var mut total: int = 0;
                var mut index: int = 0;
                while index < 20000 {
                    total = total + bucket(value: index);
                    index = index + 1;
                }
                return total - 39999;
            };
            "#),
        0
    );
}

#[test]
fn overlapping_enum_variant_tags_in_a_union_remain_distinct() {
    assert_eq!(
        run(r#"
            enum First { Shared };
            enum Second { Shared };
            fn classify(value: First | Second) -> int {
                return match value {
                    First::Shared => 1,
                    Second::Shared => 2,
                };
            };
            fn main() -> int { return classify(value: First::Shared) + classify(value: Second::Shared); };
            "#),
        3
    );
}

#[test]
fn nominal_struct_binding_patterns_distinguish_same_shape_types() {
    assert_eq!(
        run(r#"
            struct First { id: int; };
            struct Second { id: int; };
            fn classify(value: First | Second) -> int {
                return match value {
                    First(item) => item.id,
                    Second(item) => item.id + 10,
                };
            };
            fn main() -> int { return classify(value: First(id: 2)) + classify(value: Second(id: 3)); };
            "#),
        15
    );
}

#[test]
fn enum_values_do_not_match_string_or_record_patterns() {
    assert_eq!(
        run(r#"
            enum Greeting { Hello, Count(value: int) };
            fn classify(value: Greeting | string | Record) -> int {
                return match value {
                    string(text) => 1,
                    Record(record) => 2,
                    Greeting::Hello => 3,
                    Greeting::Count(value) => value + 3,
                };
            };
            fn main() -> int {
                var fake: Record = { "$variant": "Count"; value: 5; };
                return classify(value: Greeting::Hello)
                    + classify(value: Greeting::Count(value: 4))
                    + classify(value: "Hello")
                    + classify(value: fake);
            };
        "#),
        13
    );
}
