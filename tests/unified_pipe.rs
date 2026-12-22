use std::fs;

use spar::formatter::format_source;
use spar::Engine;
use spar::{RuntimeContext, RuntimeOutput};
use std::sync::{Arc, Mutex};

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

fn errors(source: &str) -> Vec<spar::SparError> {
    Engine::default()
        .check_source(source)
        .expect_err("source should be rejected")
}

#[test]
fn canonical_multiline_chain_matches_nested_calls() {
    let source = r#"
        fn startUp() -> int { return 5; };
        fn extract(input: int, value: int) -> int { return input + value; };
        fn compile(input: int) -> int { return input * 2; };
        fn formatResult(input: int) -> int { return input - 1; };
        fn main() -> int {
            var piped: int = startUp()
                | extract(value: 65)
                | compile()
                | formatResult();
            var nested: int = formatResult(input: compile(input: extract(input: startUp(), value: 65)));
            if piped != nested { return 1; }
            return piped;
        };
    "#;
    assert_eq!(status(source), 139);

    let formatted = format_source(source).expect("unified pipe should format");
    assert!(!formatted.contains("|>"), "{formatted}");
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert_eq!(status(&formatted), 139);
}

#[test]
fn bare_callable_and_block_closure_stages_preserve_capture() {
    assert_eq!(
        status(
            r#"
            fn double(input: int) -> int { return input * 2; };
            fn main() -> int {
                var extra: int = 4;
                var transform: fn(input: int) -> int = double;
                return 3 | transform | |value: int| -> int {
                    return value + extra;
                };
            };
            "#,
        ),
        10
    );
}

#[test]
fn generic_stage_infers_input_and_output_types() {
    assert_eq!(
        status(
            r#"
            fn identity<T>(value: T) -> T { return value; };
            fn length(value: string) -> int { return value.length(); };
            fn main() -> int {
                var text: string = "spar" | identity();
                return text | length;
            };
            "#,
        ),
        4
    );
}

#[test]
fn imported_function_can_be_a_pipeline_stage() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "export fn twice(value: int) -> int { return value * 2; };\n",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            r#"
            use mod math::{twice};
            fn main() -> int { return 21 | twice(); };
            "#,
        )
        .expect("an imported callable should receive the piped value");
    assert_eq!(outcome.exit_status, 42);
}

#[test]
fn global_initializer_pipe_runs_named_and_bare_stages() {
    let source = r#"
        fn choose(value: int) -> int { return value + 4; };
        var answer: int = 3 | choose() | choose;
        fn main() -> int { return answer; };
    "#;
    assert_eq!(status(source), 11);

    let emitted = spar::emit::emit_to_json(
        "fn choose(value: int) -> int { return value + 4; }; var sparOutput: Record = { answer: 3 | choose(); };",
    )
    .unwrap();
    assert!(emitted.contains("\"answer\": 7"), "{emitted}");
}

#[test]
fn global_initializer_pipe_selects_group_overload() {
    let source = r#"
        functionGroup Math {
            fn choose(value: string) -> int { return 99; }
            fn choose(value: int) -> int { return value + 4; }
        };
        var answer: int = 3 | Math::choose;
        fn main() -> int { return answer; };
    "#;
    assert_eq!(status(source), 7);
}

#[test]
fn global_initializer_pipe_selects_plain_overload_and_explicit_generic_call() {
    let source = r#"
        fn choose(value: string) -> int { return 99; };
        fn choose(value: int) -> int { return value + 4; };
        fn identity<T>(value: T) -> T { return value; };
        var answer: int = 3 | choose() | identity<int>();
        fn main() -> int { return answer; };
    "#;
    assert_eq!(status(source), 7);
}

#[test]
fn global_initializer_pipe_calls_imported_group() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "functionGroup Math { fn choose(value: int) -> int { return value + 4; } };",
    )
    .unwrap();
    let source =
        "use mod math as m; var answer: int = 3 | m::Math::choose; fn main() -> int { return answer; };";
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn global_initializer_pipe_selects_imported_group_overload() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        r#"
        functionGroup Math {
            fn choose(value: string) -> int { return 99; }
            fn choose(value: int) -> int { return value + 4; }
        };
    "#,
    )
    .unwrap();
    let source =
        "use mod math as m; var answer: int = 3 | m::Math::choose; fn main() -> int { return answer; };";
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn global_initializer_pipe_invokes_callable_global_and_closure_stage() {
    let source = r#"
        fn double(value: int) -> int { return value * 2; };
        var handler: fn(value: int) -> int = double;
        var answer: int = 3 | handler;
        fn main() -> int { return answer; };
    "#;
    assert_eq!(status(source), 6);

    let called = source.replace("3 | handler;", "3 | handler();");
    assert_eq!(status(&called), 6);

    let closure = r#"
        var offset: int = 4;
        var answer: int = 3 | |value: int| -> int { return value + offset; };
        fn main() -> int { return answer; };
    "#;
    assert_eq!(status(closure), 7);
}

#[test]
fn global_callable_pipe_respects_dependencies_and_runs_once() {
    let source = r#"
        var mut calls: int = 0;
        fn makeAdder(base: int) -> fn(value: int) -> int {
            calls = calls * 10 + 1;
            return |value: int| value + base;
        };
        fn source() -> int { calls = calls * 10 + 2; return 3; };
        var handler: fn(value: int) -> int = makeAdder(base: 4);
        var answer: int = source() | handler;
        var sparOutput: Record = { answer: answer; };
        fn main() -> int { return calls * 100 + answer; };
    "#;
    assert_eq!(status(source), 1_207);

    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert!(emitted.contains("\"answer\": 7"), "{emitted}");
}

#[test]
fn global_callable_initializer_preserves_later_scalar_effect_order() {
    let source = r#"
        var mut trace: int = 0;
        fn mark(value: int) -> int {
            trace = trace * 10 + value;
            return value;
        };
        fn make() -> fn(value: int) -> int {
            trace = trace * 10 + 2;
            return |value: int| value;
        };
        var first: int = mark(value: 1);
        var handler: fn(value: int) -> int = make();
        var last: int = mark(value: 3);
        var sparOutput: Record = { trace: trace; };
        fn main() -> int { return trace; };
    "#;
    assert_eq!(status(source), 123);
    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert!(emitted.contains("\"trace\": 123"), "{emitted}");
}

#[test]
fn global_pipe_rejects_forward_callable_read_at_source() {
    let source = r#"
        fn double(value: int) -> int { return value * 2; };
        var answer: int = 3 | handler;
        var handler: fn(value: int) -> int = double;
        fn main() -> int { return answer; };
    "#;
    let errors = Engine::default().execute_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| {
            error.to_string().contains("handler")
                && error.to_string().contains("unavailable")
                && !error.to_string().contains("internal")
        }),
        "{errors:#?}"
    );
}

#[test]
fn global_pipe_reports_closure_induced_initializer_cycle() {
    let source = r#"
        var handler: fn(value: int) -> int = |value: int| value + answer;
        var answer: int = 3 | handler;
        fn main() -> int { return answer; };
    "#;
    let errors = Engine::default().execute_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| {
            error.to_string().contains("cyclic global initializer")
                && error.to_string().contains("answer")
                && error.span().line > 0
        }),
        "{errors:#?}"
    );
}

#[test]
fn global_initializer_pipe_calls_selectively_imported_function() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "export fn twice(value: int) -> int { return value * 2; };",
    )
    .unwrap();
    let source =
        "use mod math::{twice}; var answer: int = 21 | twice; fn main() -> int { return answer; };";
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(result.exit_status, 42);
}

#[test]
fn global_initializer_pipe_evaluates_source_and_named_arguments_once_in_order() {
    let source = r#"
        var mut trace: int = 0;
        fn source() -> int { trace = trace * 10 + 1; return 2; };
        fn option() -> int { trace = trace * 10 + 2; return 3; };
        fn combine(input: int, extra: int) -> int { return trace * 10 + input + extra; };
        var answer: int = source() | combine(extra: option());
        var sparOutput: Record = { answer: answer; };
        fn main() -> int { return trace * 1000 + answer; };
    "#;
    let emitted = spar::emit::emit_to_json(source).unwrap();
    assert!(emitted.contains("\"answer\": 125"), "{emitted}");
    assert_eq!(status(source), 12_125);
}

#[test]
fn global_initializer_pipe_rejects_invalid_stage_bindings() {
    for source in [
        "fn choose(value: int) -> int { return value; }; var answer: int = 3 | choose(value: 4);",
        "var answer: int = 3 | 4;",
        "fn choose(value: int) -> int { return 1; }; fn choose<T>(value: T) -> int { return 2; }; var answer: int = 3 | choose();",
    ] {
        assert!(Engine::default().check_source(source).is_err(), "{source}");
    }
}

#[test]
fn pipe_is_left_associative_and_binds_below_arithmetic_and_comparison() {
    assert_eq!(
        status(
            r#"
            fn add(value: int, by: int) -> int { return value + by; };
            fn double(value: int) -> int { return value * 2; };
            fn keep(value: bool) -> bool { return value; };
            fn main() -> int {
                var left: int = 2 | add(by: 3) | double();
                var arithmetic: int = 10 + 5 | double();
                var parenthesized: int = 10 + (5 | double());
                if !(1 < 2 | keep()) { return 1; }
                return left + arithmetic + parenthesized;
            };
            "#,
        ),
        60
    );
}

#[test]
fn logical_or_remains_distinct_from_the_value_pipe() {
    assert_eq!(
        status(
            r#"
            fn flip(value: bool) -> bool { return !value; };
            fn main() -> int {
                var logical: bool = true || false;
                var piped: bool = false || true | flip();
                if logical && !piped { return 0; }
                return 1;
            };
            "#,
        ),
        0
    );
}

#[test]
fn source_and_explicit_arguments_evaluate_once_in_order() {
    assert_eq!(
        status(
            r#"
            var mut trace: int = 0;
            fn source() -> int { trace = trace * 10 + 1; return 2; };
            fn option() -> int { trace = trace * 10 + 2; return 3; };
            fn combine(input: int, extra: int) -> int {
                trace = trace * 10 + 3;
                return input + extra;
            };
            fn main() -> int {
                var result: int = source() | combine(extra: option());
                return trace * 10 + result;
            };
            "#,
        ),
        1235
    );
}

#[test]
fn source_precedes_parenthesized_callable_factory_and_each_runs_once() {
    assert_eq!(
        status(
            r#"
            var mut trace: int = 0;
            fn source() -> int {
                trace = trace * 10 + 1;
                return 5;
            };
            fn factory() -> fn(value: int) -> int {
                trace = trace * 10 + 2;
                return |value: int| -> int {
                    trace = trace * 10 + 3;
                    return value + 4;
                };
            };
            fn main() -> int {
                var result: int = source() | (factory());
                return trace * 10 + result;
            };
            "#,
        ),
        1239
    );
}

#[test]
fn duplicate_first_parameter_and_noncallable_stage_are_rejected() {
    let duplicate = errors(
        "fn add(value: int, by: int) -> int { return value + by; }; fn main() -> int { return 1 | add(value: 2, by: 3); };",
    );
    assert!(
        duplicate.iter().any(|error| {
            let message = error.to_string();
            message.contains("value")
                && (message.contains("duplicate")
                    || message.contains("already")
                    || message.contains("twice"))
        }),
        "{duplicate:?}"
    );

    let noncallable = errors("fn main() -> int { return 1 | 2; };");
    assert!(
        noncallable
            .iter()
            .any(|error| error.to_string().contains("callable")),
        "{noncallable:?}"
    );
}

#[test]
fn pipe_does_not_implicitly_await_or_unwrap_or_convert_dynamic_values() {
    for (kind, source) in [
        (
            "Promise",
            "async fn pending() -> int { return 3; }; fn take(value: int) -> int { return value; }; fn main() -> int { return pending() | take(); };",
        ),
        (
            "Result",
            "use pkg std::{ok}; fn take(value: int) -> int { return value; }; fn main() -> int { var wrapped: Result<int, string> = ok<int, string>(value: 3); return wrapped | take(); };",
        ),
        (
            "Option",
            "use pkg std::{some}; fn take(value: int) -> int { return value; }; fn main() -> int { var wrapped: Option<int> = some<int>(value: 3); return wrapped | take(); };",
        ),
        (
            "Dynamic",
            "fn take(value: int) -> int { return value; }; fn main() -> int { var dynamicValue: Any = 3; return dynamicValue | take(); };",
        ),
    ] {
        let diagnostics = errors(source);
        assert!(
            diagnostics.iter().any(|error| {
                let message = error.to_string();
                message.contains("take") && message.contains(kind) && message.contains("int")
            }),
            "{kind}: {diagnostics:?}"
        );
    }
}

#[test]
fn piping_a_shell_value_does_not_execute_its_command() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("should-not-exist");
    let source = format!(
        r#"
        fn keep(input: __shell) -> __shell {{ return input; }};
        fn main() -> int {{
            var plan: __shell = __shell {{ printf x > '{}'; }} | keep();
            return 0;
        }};
        "#,
        output.display()
    );
    assert_eq!(status(&source), 0);
    assert!(
        !output.exists(),
        "the shell command ran without an explicit exec"
    );
}

#[test]
fn legacy_structured_pipe_reports_source_aware_migration_error() {
    let source = "fn main() -> int { return 1 |> identity(); };";
    let errors = errors(source);
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("|>") && message.contains("use `|`") && error.span().col > 0
        }),
        "{errors:?}"
    );
}

#[test]
fn union_type_uses_its_own_pipe_context() {
    Engine::default()
        .check_source(
            r#"
            typeDef PostalCode = string | int;
            fn keep(value: PostalCode) -> PostalCode { return value; };
            fn main() -> int {
                var postalCode: PostalCode = 42;
                var result: PostalCode = postalCode | keep();
                if result != postalCode { return 1; }
                return 0;
            };
            "#,
        )
        .expect("union type pipes and value pipes must parse in context");
}

#[test]
fn shell_pipe_changes_from_bytes_to_typed_stages_and_back() {
    let engine = Engine::default();
    let source = r#"
        use pkg std::data::{ take };
        fn firstOnly(rows: Stream<Record>) -> Stream<Record> {
            return rows | take(count: 1);
        };
        fn main() -> __shell {
            return __shell {
                printf '%s\n' '{"name":"Obi"}' '{"name":"Ada"}'
                    | from jsonl
                    | firstOnly()
                    | to jsonl
                    | cat;
            };
        };
    "#;
    let program = engine
        .compile_source(source)
        .expect("canonical shell pipe compiles");
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let mut context = RuntimeContext::for_base_dir(program.base_dir());
    context.set_stdout(RuntimeOutput::Buffer(stdout.clone()));
    let outcome = engine
        .execute_compiled_with_context(&program, context)
        .expect("mixed shell pipe executes");
    assert_eq!(outcome.exit_status, 0);
    assert_eq!(&*stdout.lock().unwrap(), b"{\"name\":\"Obi\"}\n");
}

#[test]
fn shell_legacy_pipe_has_a_source_aware_migration_error() {
    let source = "fn main() -> __shell { return __shell { printf x | from lines |> to lines; }; };";
    let errors = errors(source);
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("|>") && message.contains("use `|`") && error.span().col > 0
        }),
        "{errors:?}"
    );
}

#[test]
fn shell_command_uses_its_own_pipe_context() {
    Engine::default()
        .check_source("fn main() -> __shell { return __shell { printf x | cat; }; };")
        .expect("shell command pipe grammar should remain intact");
}
