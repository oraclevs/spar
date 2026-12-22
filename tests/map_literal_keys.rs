use spar::{formatter::format_source, Engine};

fn run(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("{errors:#?}"))
        .exit_status
}

#[test]
fn expression_keys_construct_maps_and_duplicate_keys_replace_values() {
    let source = r#"
        enum State { Ready, Running, };
        #[derive(PartialEq, Eq, Hash)] struct Key { id: int; };
        fn main() -> int {
            var numbers: Map<int, string> = { 9: "first", 9: "hello" };
            var flags: Map<bool, int> = { true: 7; false: 8; };
            var states: Map<State, int> = { State::Ready: 3; State::Running: 4; };
            var keys: Map<Key, string> = { Key(id: 2): "two"; };
            var labels: Map<string, int> = { answer: 42; "other": 5; };
            if numbers.length() != 1 || numbers.get(key: 9).unwrap() != "hello" { return 91; }
            if flags.get(key: true).unwrap() != 7 || flags.get(key: false).unwrap() != 8 { return 92; }
            if states.get(key: State::Ready).unwrap() != 3 { return 93; }
            if keys.get(key: Key(id: 2)).unwrap() != "two" { return 94; }
            if labels.get(key: "answer").unwrap() != 42 { return 95; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
    let formatted = format_source(source).unwrap();
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert_eq!(run(&formatted), 0);
}

#[test]
fn map_values_use_expected_type_for_nested_literals() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            var nested: Map<int, Map<string, int>> = { 9: { count: 7; }; };
            return nested.get(key: 9).unwrap().get(key: "count").unwrap() - 7;
        };
    "#),
        0
    );
}

#[test]
fn string_keyed_map_literals_accept_commas_and_final_entry_without_separator() {
    let source = r#"
        fn main() -> int {
            var labels: Map<string, int> = { "hello": 1, "world": 2 };
            if labels.get(key: "hello").unwrap() != 1 { return 91; }
            return labels.get(key: "world").unwrap() - 2;
        };
    "#;
    assert_eq!(run(source), 0);
    let formatted = format_source(source).unwrap();
    assert_eq!(run(&formatted), 0);
}

#[test]
fn map_equality_uses_bindings_independent_of_insertion_order() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            var first: Map<int, int> = { 1: 7, 2: 8 };
            var reversed: Map<int, int> = { 2: 8, 1: 7 };
            var changed: Map<int, int> = { 2: 9, 1: 7 };
            if first != reversed || first == changed { return 1; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn expression_keys_require_a_compatible_hashable_map_type() {
    for source in [
        "fn main() -> int { var m: Map<int, string> = { true: \"bad\"; }; return 0; };",
        "fn main() -> int { var m: Record = { 9: \"bad\"; }; return 0; };",
        "fn main() -> int { var m: Map<List<int>, string> = { [1]: \"bad\"; }; return 0; };",
    ] {
        assert!(Engine::default().check_source(source).is_err(), "{source}");
    }
}
