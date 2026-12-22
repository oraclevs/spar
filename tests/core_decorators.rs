use spar::Engine;
use std::fs;

#[test]
fn decorator_wraps_once_with_default_and_named_options() {
    let source = r#"
        var mut wraps: int = 0;
        #[decorator]
        fn add(base: int = 3, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            wraps = wraps + 1;
            return fn(value: i32) => next(value: value) + i32(value: base);
        };
        #[decorator(add)]
        fn one(value: i32) -> i32 { return value * 2i32; };
        #[decorator(add(base: 5))]
        fn two(value: i32) -> i32 { return value * 2i32; };
        fn main() -> int {
            if wraps != 2 { return 100; }
            return int(value: one(value: 2i32) + two(value: 2i32) + i32(value: wraps));
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        18
    );
}

#[test]
fn decorator_rejects_invalid_application() {
    for (application, expected) in [
        ("#[decorator(missing)]", "unknown decorator"),
        ("#[decorator(add(next: 1))]", "next"),
        ("#[decorator(add(base: true))]", "expected int"),
        ("#[decorator(add(base: 1, base: 2))]", "duplicate"),
        (
            "#[decorator(add(base: sideEffect()))]",
            "compile-time constant",
        ),
    ] {
        let source = format!(
            r#"
            #[decorator]
            fn add(base: int = 3, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {{
                return next;
            }};
            {application}
            fn run(value: i32) -> i32 {{ return value; }};
        "#
        );
        let errors = Engine::default().check_source(&source).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains(expected)),
            "{application}: {errors:#?}"
        );
    }
}

#[test]
fn decorator_signature_mismatch_and_missing_required_option_are_rejected() {
    let mismatch = r#"
        #[decorator]
        fn wrap(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };
        #[decorator(wrap)]
        fn run(value: string) -> string { return value; };
    "#;
    let errors = Engine::default().check_source(mismatch).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("callable signature does not match")),
        "{errors:#?}"
    );

    let missing = r#"
        #[decorator]
        fn wrap(base: i32, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };
        #[decorator(wrap)]
        fn run(value: i32) -> i32 { return value; };
    "#;
    let errors = Engine::default().check_source(missing).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("missing arguments")
                && error.to_string().contains("base")),
        "{errors:#?}"
    );
}

#[test]
fn stacked_decorators_apply_bottom_first() {
    let source = r#"
        #[decorator]
        fn double(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) * 2i32;
        };
        #[decorator]
        fn addOne(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 1i32;
        };
        #[decorator(double)]
        #[decorator(addOne)]
        fn calculate(value: i32) -> i32 { return value; };
        fn main() -> int { return int(value: calculate(value: 3i32)); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        8
    );
}

#[test]
fn selectively_imported_decorated_function_retains_wrapper() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        #[decorator]
        export fn add(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 4i32;
        };
        #[decorator(add)]
        export fn calculate(value: i32) -> i32 { return value * 2i32; };
    "#,
    )
    .unwrap();
    let source = "use mod provider::calculate; fn main() -> int { return int(value: calculate(value: 3i32)); };";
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
fn namespace_imported_decorator_wraps_function() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        #[decorator]
        export fn add(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 4i32;
        };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        #[decorator(p::add)]
        fn calculate(value: i32) -> i32 { return value * 2i32; };
        fn main() -> int { return int(value: calculate(value: 3i32)); };
    "#;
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
fn namespace_imported_decorated_function_executes_wrapper() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        #[decorator]
        fn add(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 4i32;
        };
        #[decorator(add)]
        export fn calculate(value: i32) -> i32 { return value * 2i32; };
    "#,
    )
    .unwrap();
    let source = "use mod provider as p; fn main() -> int { return int(value: p::calculate(value: 3i32)); };";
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
fn unnamed_callable_type_in_approved_decorator_shape_works() {
    let source = r#"
        #[decorator]
        fn trace(maxdepth: int = 2, next: fn(i32) -> i32) -> fn(i32) -> i32 {
            return fn(value: i32) => next(value: value) + i32(value: maxdepth);
        };
        #[decorator(trace(maxdepth: 4))]
        fn calculate(value: i32) -> i32 { return value * 2i32; };
        fn main() -> int { return int(value: calculate(value: 3i32)); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        10
    );
}

#[test]
fn recursive_decorated_calls_reuse_initialized_wrapper() {
    let source = r#"
        var mut wraps: int = 0;
        #[decorator]
        fn addOne(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            wraps = wraps + 1;
            return fn(value: i32) => next(value: value) + 1i32;
        };
        #[decorator(addOne)]
        fn count(value: i32) -> i32 {
            if value == 0i32 { return 0i32; }
            return count(value: value - 1i32) + value;
        };
        fn main() -> int {
            var result: i32 = count(value: 3i32);
            if wraps != 1 { return 100; }
            return int(value: result);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        10
    );
}

#[test]
fn decorated_callable_is_not_configuration_output() {
    let source = r#"
        var sparOutput: Record = { safe: true; };
        #[decorator]
        fn identity(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };
        #[decorator(identity)]
        fn calculate(value: i32) -> i32 { return value; };
    "#;
    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&emitted).unwrap(),
        serde_json::json!({"safe": true})
    );
}
