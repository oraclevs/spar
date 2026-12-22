use spar::Engine;
use std::fs;

#[test]
fn captured_callable_can_be_stored_in_a_runtime_global() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            var mut callback: fn(value: int) -> int;
            fn install(base: int) -> int {
                callback = |value: int| value + base;
                return 0;
            };
            fn main() -> int {
                install(base: 3);
                return callback(value: 5);
            };
            "#,
        )
        .expect("a runtime global should retain its callable and capture");
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn uninitialized_runtime_callable_reports_a_runtime_error() {
    let errors = Engine::default()
        .execute_source("var mut callback: fn(value: int) -> int; fn main() -> int { return callback(value: 1); };")
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("global 'callback' is unavailable")),
        "{errors:#?}"
    );
}

#[test]
fn imported_runtime_callable_keeps_its_module_storage() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        export var mut callback: fn(value: int) -> int;
        export function install(base: int) -> int {
            callback = |value: int| value + base;
            return 0;
        };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod provider::{callback, install};
        fn main() -> int {
            install(base: 3);
            return callback(value: 5);
        };
    "#;
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn nested_callable_global_stays_runtime_only() {
    let source = r#"
        var mut callbacks: List<fn(value: int) -> int> = [];
        var sparOutput: Record = { safe: 1; };
        fn install(base: int) -> int {
            var callback: fn(value: int) -> int = |value: int| value + base;
            callbacks = [callback];
            return 0;
        };
        fn main() -> int {
            install(base: 4);
            var callback: fn(value: int) -> int = callbacks[0];
            return callback(value: 5);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        9
    );
    let json = spar::emit::emit_to_json(source).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        serde_json::json!({"safe": 1})
    );
}

#[test]
fn callable_global_initializer_runs_once_and_keeps_capture() {
    let source = r#"
        var mut calls: int = 0;
        fn makeAdder(base: int) -> fn(value: int) -> int {
            calls = calls + 1;
            return |value: int| value + base;
        };
        var callback: fn(value: int) -> int = makeAdder(base: 3);
        fn main() -> int {
            if calls != 1 { return 100; }
            return callback(value: 4) + callback(value: 5);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        15
    );
}

#[test]
fn direct_global_closure_captures_initialized_value() {
    let source = r#"
        var sparOutput: Record = { safe: 1; };
        var offset: int = 7;
        var callback: fn(value: int) -> int = |value: int| value + offset;
        fn main() -> int { return callback(value: 5); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        12
    );
    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&emitted).unwrap(),
        serde_json::json!({"safe": 1})
    );
}

#[test]
fn imported_initialized_callable_keeps_its_capture() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        fn make(base: int) -> fn(value: int) -> int {
            return |value: int| value + base;
        };
        export var callback: fn(value: int) -> int = make(base: 6);
    "#,
    )
    .unwrap();
    let source = "use mod provider::callback; fn main() -> int { return callback(value: 4); };";
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        10
    );
}

#[test]
fn callable_initializer_forward_read_and_cycle_are_diagnosed() {
    let forward = "var first: fn(value: int) -> int = second; var second: fn(value: int) -> int = |value: int| value; fn main() -> int { return first(value: 1); };";
    let errors = Engine::default().execute_source(forward).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("second")
                && error.to_string().contains("unavailable")),
        "{errors:#?}"
    );

    let cycle = "var first: fn(value: int) -> int = second; var second: fn(value: int) -> int = first; fn main() -> int { return first(value: 1); };";
    let errors = Engine::default().check_source(cycle).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("cyclic")),
        "{errors:#?}"
    );
}
