use spar::Engine;
use std::fs;

#[test]
fn method_chains_follow_return_types_and_keep_source_values() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            struct Counter { value: int; };
            impl Counter {
                fn withAdded(self, amount: int) -> Counter {
                    return Counter(value: self.value + amount);
                };
                fn read(self) -> int { return self.value; };
            };
            struct Box<T> { value: T; };
            impl<T> Box<T> {
                fn same(self) -> Box<T> { return self; };
                fn read(self) -> T { return self.value; };
            };
            var mut calls: int = 0;
            fn seed() -> Counter {
                calls += 1;
                return Counter(value: calls);
            };
            fn main() -> int {
                var original = Counter(value: 1);
                var changed = original.withAdded(amount: 2).withAdded(amount: 3);
                if original.read() != 1 || changed.read() != 6 { return 1; }
                if Box<int>(value: 7).same().read() != 7 { return 2; }
                if seed().withAdded(amount: 4).read() != 5 || calls != 1 { return 3; }
                return 0;
            };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn void_and_result_methods_do_not_implicitly_chain() {
    let prefix = r#"
        struct Counter { value: int; };
        impl Counter {
            fn set(mut self, value: int) -> void { self.value = value; };
            fn read(self) -> int { return self.value; };
        };
        fn fallible() -> Result<Counter, string> {
            return ok<Counter, string>(value: Counter(value: 1));
        };
    "#;
    for body in [
        "var mut counter = Counter(value: 1); counter.set(value: 2).read();",
        "fallible().read();",
    ] {
        let source = format!("{prefix} fn main() -> int {{ {body} return 0; }};");
        assert!(Engine::default().check_source(&source).is_err(), "{source}");
    }
}

#[test]
fn chained_list_operations_preserve_shared_source_and_result_errors() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::{ err };
            fn main() -> int {
                var source: List<int> = [1, 2];
                var mut alias = source;
                alias.append(value: 3);
                var selected = alias.map(transform: |value: int| value + 1).take(count: 2);
                if source.length() != 2 || alias.length() != 3 { return 1; }
                if selected.length() != 2 || selected[0] != 2 { return 2; }
                var failure: Result<int, string> = err<int, string>(error: "bad");
                if failure.map(transform: |value: int| value + 1).unwrapOr(fallback: 9) != 9 { return 3; }
                return 0;
            };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn named_method_arguments_execute_in_source_order() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            var mut trace: int = 0;
            fn markA() -> int { trace = trace * 10 + 1; return 1; };
            fn markB() -> int { trace = trace * 10 + 2; return 2; };
            struct Counter { value: int; };
            impl Counter {
                fn combine(self, a: int, b: int) -> int { return self.value + a + b; };
            };
            fn main() -> int {
                var result = Counter(value: 3).combine(b: markB(), a: markA());
                if result != 6 { return 1; }
                if trace != 21 { return 2; }
                return 0;
            };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn native_method_arguments_execute_in_source_order() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            var mut trace: int = 0;
            fn markFrom() -> string { trace = trace * 10 + 1; return "a"; };
            fn markTo() -> string { trace = trace * 10 + 2; return "b"; };
            fn main() -> int {
                var text = "a".replace(to: markTo(), from: markFrom());
                if text != "b" || trace != 21 { return 1; }
                return 0;
            };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn imported_private_field_stays_encapsulated_through_chain() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("vault.spar"),
        r#"
        export struct Vault { private value: int = 1; };
        impl Vault {
            export fn withAdded(self, amount: int) -> Vault {
                return Vault(value: self.value + amount);
            };
            export fn read(self) -> int { return self.value; };
        };
        export fn makeVault() -> Vault { return Vault(); };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let outcome = engine
        .execute_source(
            "use mod vault::makeVault; fn main() -> int { var original = makeVault(); var changed = original.withAdded(amount: 2).withAdded(amount: 3); if original.read() != 1 { return 99; } return changed.read(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 6);
}
