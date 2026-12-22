use spar::ast::{CallableParamType, SparType};
use spar::{Engine, RuntimeContext, Value};
use std::fs;

#[test]
fn overloaded_calls_and_pipe_execute_selected_declaration() {
    let source = r#"
        fn transform(value: int) -> int { return value + 1; };
        fn transform(value: string) -> int { return value.length(); };
        fn main() -> int {
            var direct: int = transform(value: "abc");
            var piped: int = 4 | transform();
            return direct * 10 + piped;
        };
    "#;
    let result = Engine::default().execute_source(source).unwrap();
    assert_eq!(result.exit_status, 35);
}

#[test]
fn pipe_injects_each_overloads_first_parameter_even_when_names_differ() {
    let source = r#"
        fn render(value: int) -> int { return value + 1; };
        fn render(text: string) -> int { return 7; };
        fn main() -> int { return "abc" | render(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn pipe_selects_candidate_when_first_signature_conflicts_with_named_argument() {
    let source = r#"
        fn choose(value: string) -> int { return 1; };
        fn choose(input: int, value: int) -> int { return input + value; };
        fn main() -> int { return 3 | choose(value: 4); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn pipe_skips_overload_without_input_parameter() {
    let source = r#"
        fn choose() -> int { return 1; };
        fn choose(value: int) -> int { return value + 2; };
        fn main() -> int { return 3 | choose(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        5
    );
}

#[test]
fn pipe_preserves_explicit_generic_overload_arguments() {
    let source = r#"
        fn choose(value: int) -> int { return 1; };
        fn choose<T>(input: T) -> int { return 2; };
        fn main() -> int { return 3 | choose<int>(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn bare_named_pipe_stage_selects_overload_from_input() {
    let source = r#"
        fn choose(value: int) -> int { return value + 1; };
        fn choose(value: string) -> int { return value.length(); };
        fn main() -> int { return 3 | choose; };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        4
    );
}

#[test]
fn overload_requires_one_matching_signature() {
    let declarations = r#"
        fn transform(value: int) -> int { return 1; };
        fn transform(value: string) -> int { return 2; };
    "#;
    let none = Engine::default()
        .check_source(&format!(
            "{declarations} fn main() -> int {{ return transform(value: true); }};"
        ))
        .unwrap_err();
    assert!(
        none.iter()
            .any(|error| error.to_string().contains("no matching overload")),
        "{none:?}"
    );

    let ambiguous = Engine::default()
        .check_source("fn choose(value: int) -> int { return 1; }; fn choose<T>(value: T) -> int { return 2; }; fn main() -> int { return choose(value: 1); };")
        .unwrap_err();
    assert!(
        ambiguous
            .iter()
            .any(|error| error.to_string().contains("ambiguous overload")),
        "{ambiguous:?}"
    );

    let defaults = Engine::default()
        .check_source("fn choose(value: int) -> int { return 1; }; fn choose(value: int, extra: int = 1) -> int { return 2; }; fn main() -> int { return choose(value: 1); };")
        .unwrap_err();
    assert!(
        defaults
            .iter()
            .any(|error| error.to_string().contains("ambiguous overload")),
        "{defaults:?}"
    );
}

#[test]
fn overloads_keep_defaults_and_generic_bindings() {
    let source = r#"
        fn render(value: int, extra: int = 4) -> int { return value + extra; };
        fn render<T>(value: List<T>) -> int { return value.length(); };
        fn main() -> int {
            var first: int = render(value: 3);
            var second: int = render(value: [1, 2]);
            return first * 10 + second;
        };
    "#;
    let result = Engine::default().execute_source(source).unwrap();
    assert_eq!(result.exit_status, 72);
}

#[test]
fn imported_overloads_preserve_selected_body() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("math.spar"),
        r#"
        export fn transform(value: int) -> int { return value + 1; };
        export fn transform(value: string) -> int { return value.length(); };
    "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let namespaced = engine
        .execute_source(
            r#"
        use mod math as m;
        fn main() -> int { return m::transform(value: "abc") * 10 + m::transform(value: 4); };
    "#,
        )
        .unwrap();
    assert_eq!(namespaced.exit_status, 35);
    let selective = engine
        .execute_source(
            r#"
        use mod math::{transform};
        fn main() -> int { return transform(value: "abc") * 10 + transform(value: 4); };
    "#,
        )
        .unwrap();
    assert_eq!(selective.exit_status, 35);
}

#[test]
fn function_group_overloads_select_body() {
    let source = r#"
        functionGroup Math {
            fn render(value: int) -> int { return value + 1; }
            fn render(value: string) -> int { return value.length(); }
        };
        fn main() -> int {
            return Math::render(value: "abc") * 10 + Math::render(value: 4);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        35
    );
}

#[test]
fn bare_local_group_pipe_stage_uses_single_function() {
    let source = r#"
        functionGroup Math {
            fn choose(value: int) -> int { return value + 4; }
        };
        fn main() -> int { return 3 | Math::choose; };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn bare_local_group_pipe_stage_selects_overload() {
    let source = r#"
        functionGroup Math {
            fn choose(value: string) -> int { return 99; }
            fn choose(value: int) -> int { return value + 4; }
        };
        fn main() -> int { return 3 | Math::choose; };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn imported_group_overloads_select_body() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("math.spar"),
        r#"
        functionGroup Math {
            fn render(value: int) -> int { return value + 1; }
            fn render(value: string) -> int { return value.length(); }
        };
    "#,
    )
    .unwrap();
    let source = "use mod math as m; fn main() -> int { return m::Math::render(value: \"abc\") * 10 + m::Math::render(value: 4); };";
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 35);
}

#[test]
fn bare_imported_single_group_pipe_stage_calls_function() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("math.spar"),
        r#"
        functionGroup Math {
            fn choose(value: int) -> int { return value + 4; }
        };
    "#,
    )
    .unwrap();
    let source = "use mod math as m; fn main() -> int { return 3 | m::Math::choose; };";
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn emit_uses_selected_overload() {
    let source = r#"
        fn value(input: int) -> int { return input + 1; };
        fn value(input: string) -> int { return 3; };
        var sparOutput: Record = { result: value(input: "abc"); };
    "#;
    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert!(emitted.contains("\"result\": 3"), "{emitted}");
}

#[test]
fn explicit_generic_overload_selects_generic_body() {
    let source = r#"
        fn choose(value: int) -> int { return 1; };
        fn choose<T>(value: T) -> int { return 2; };
        fn main() -> int { return choose<string>(value: "ok"); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn parameter_names_distinguish_overloads() {
    let source = r#"
        fn choose(value: int) -> int { return 1; };
        fn choose(input: int) -> int { return 2; };
        fn main() -> int { return choose(input: 3); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn overloaded_callable_reference_requires_call_selection() {
    for source in [
        "fn choose(value: int) -> int { return 1; }; fn choose(value: string) -> int { return 2; }; fn main() -> int { var selected = choose; return selected(value: 3); };",
        "fn choose(value: int) -> int { return 1; }; fn choose(value: string) -> int { return 2; }; fn main() -> int { var selected: fn(value: int) -> int = choose; return selected(value: 3); };",
    ] {
        let errors = Engine::default().check_source(source).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("overloaded function 'choose' requires a call")),
            "{errors:?}"
        );
    }
}

#[test]
fn named_arguments_evaluate_in_source_order() {
    let source = r#"
        var mut trace: int = 0;
        fn source() -> int { trace = trace * 10 + 1; return 1; };
        fn markB() -> int { trace = trace * 10 + 2; return 2; };
        fn markA() -> int { trace = trace * 10 + 3; return 3; };
        fn choose(input: int, a: int, b: int) -> int { return trace; };
        fn choose(input: string, a: int, b: int) -> int { return 0; };
        fn main() -> int { return source() | choose(b: markB(), a: markA()); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        123
    );
}

#[test]
fn prepared_callable_uses_selected_declaration_identity() {
    let source = r#"
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[Route(path: "/int")]
        export fn choose(value: int) -> int { return 1; };
        #[Route(path: "/string")]
        export fn choose(value: string) -> int { return 2; };
    "#;
    let engine = Engine::default();
    let program = engine.compile_source(source).unwrap();
    assert!(program.function_entry("choose").is_none());
    let signature = SparType::Function {
        params: vec![CallableParamType {
            name: "value".into(),
            ty: SparType::Str,
        }],
        return_type: Box::new(SparType::Int),
    };
    let handlers = engine
        .prepare_runtime_callables(&program, &signature, RuntimeContext::new(".".into()))
        .unwrap();
    assert_eq!(handlers.len(), 1);
    assert_eq!(
        handlers[0]
            .call(
                vec![Value::String("abc".into())],
                RuntimeContext::new(".".into()),
            )
            .unwrap(),
        Value::Int(2)
    );
}
