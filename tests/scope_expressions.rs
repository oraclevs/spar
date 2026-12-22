use spar::formatter::format_source;
use spar::Engine;

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

fn diagnostic(source: &str) -> String {
    let errors = Engine::default()
        .check_source(source)
        .expect_err("source should be rejected");
    format!("{errors:?}")
}

#[test]
fn tail_expression_returns_a_value_and_semicolon_discards_it() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var total: int = scope {
                    var a: int = 10;
                    var b: int = 20;
                    a + b
                };
                return total;
            };
            "#,
        ),
        30
    );

    let error = diagnostic("fn main() -> int { var total: int = scope { 30; }; return total; };");
    assert!(error.contains("void") && error.contains("int"), "{error}");
}

#[test]
fn scope_without_tail_is_void_and_runs_its_statements() {
    assert_eq!(
        status(
            r#"
            var mut hits: int = 0;
            fn mark() -> void { hits = hits + 1; return; };
            fn main() -> int {
                scope {
                    mark();
                    mark();
                };
                return hits;
            };
            "#,
        ),
        2
    );
}

#[test]
fn scope_locals_do_not_leak_and_shadowing_preserves_outer_bindings() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var value: int = 5;
                var result: int = scope {
                    var value: int = 10;
                    var nested: int = scope {
                        var value: int = 20;
                        value + 1
                    };
                    value + nested
                };
                return result + value;
            };
            "#,
        ),
        36
    );

    let error = diagnostic(
        "fn main() -> int { var result: int = scope { var inner: int = 5; inner }; return inner; };",
    );
    assert!(error.contains("inner"), "{error}");
}

#[test]
fn return_inside_scope_exits_the_enclosing_function() {
    assert_eq!(
        status(
            r#"
            fn calculate(value: int) -> int {
                var result: int = scope {
                    if value < 0 { return 0; }
                    value * 2
                };
                return result;
            };
            fn main() -> int {
                return calculate(value: -1) + calculate(value: 7);
            };
            "#,
        ),
        14
    );
}

#[test]
fn scope_loop_control_targets_the_enclosing_loop() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var mut total: int = 0;
                for value in [1, 2, 3, 4] {
                    scope {
                        scope {
                            if value == 2 { continue; }
                        };
                        if value == 4 { break; }
                        total += value;
                    };
                }
                return total;
            };
            "#,
        ),
        4
    );

    let error = diagnostic("fn main() -> int { scope { break; }; return 0; };");
    assert!(error.contains("only valid inside a loop"), "{error}");
}

#[test]
fn scope_return_bypasses_catch_while_scope_errors_are_caught() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                try {
                    scope { return 7; 9 };
                } catch error {
                    if error.message == "" { return 98; }
                    return 99;
                }
                return 0;
            };
            "#,
        ),
        7
    );
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                try {
                    scope { 1 / 0 };
                } catch error {
                    if error.message == "" { return 98; }
                    return 5;
                }
                return 0;
            };
            "#,
        ),
        5
    );
}

#[test]
fn scope_composes_as_initializer_argument_and_return_expression() {
    assert_eq!(
        status(
            r#"
            fn addOne(value: int) -> int { return value + 1; };
            fn calculate(value: int) -> int {
                return scope {
                    var doubled: int = value * 2;
                    doubled + 1
                };
            };
            fn main() -> int {
                var initialized: int = scope { 3 };
                return addOne(value: scope { initialized + 2 }) + calculate(value: 4);
            };
            "#,
        ),
        15
    );
}

#[test]
fn scope_composes_with_pipeline_and_conditional_branches() {
    assert_eq!(
        status(
            r#"
            fn double(input: int) -> int { return input * 2; };
            fn choose(flag: bool) -> int {
                if flag { return scope { 3 | double() }; }
                else { return scope { 4 | double() }; }
            };
            fn main() -> int {
                var piped: int = scope { var base: int = 5; base + 1 } | double();
                return piped + choose(flag: true) + choose(flag: false);
            };
            "#,
        ),
        26
    );
}

#[test]
fn generic_scope_result_and_escaped_closure_keep_their_values() {
    assert_eq!(
        status(
            r#"
            fn identity<T>(value: T) -> T { return scope { value }; };
            fn makeAdder() -> fn(value: int) -> int {
                return scope {
                    var offset: int = 7;
                    var add: fn(value: int) -> int = |value: int| value + offset;
                    add
                };
            };
            fn main() -> int {
                var add: fn(value: int) -> int = makeAdder();
                return identity<int>(value: add(value: 5));
            };
            "#,
        ),
        12
    );
}

#[test]
fn constant_scope_uses_compile_time_operations_only() {
    assert_eq!(
        status(
            r#"
            const ANSWER: int = scope {
                const HALF: int = 21;
                HALF * 2
            };
            fn main() -> int { return ANSWER; };
            "#,
        ),
        42
    );
}

#[test]
fn formatter_preserves_tail_expression_and_is_idempotent() {
    let source =
        "fn main() -> int { var value: int = scope { var x: int = 5; x * 2 }; return value; };";
    let formatted = format_source(source).expect("scope expression should format");
    assert!(formatted.contains("scope {"), "{formatted}");
    assert!(formatted.contains("x * 2\n"), "{formatted}");
    assert!(!formatted.contains("x * 2;"), "{formatted}");
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert_eq!(status(&formatted), 10);
}

#[test]
fn config_evaluator_keeps_scope_writes_to_outer_locals() {
    let source = r#"
        fn compute() -> int {
            var mut x: int = 1;
            var y: int = scope { x = 2; x };
            if y != 2 { return 0; }
            return x;
        };
        var sparOutput: Record = { value: compute(); };
        fn main() -> int { return compute(); };
    "#;
    assert_eq!(status(source), 2);
    let json = spar::emit::emit_to_json(source).expect("scope write should emit");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap()["value"],
        2
    );
}

#[test]
fn config_evaluator_preserves_nested_scope_and_argument_writes() {
    let source = r#"
        fn identity(input: int) -> int { return input; };
        fn compute() -> int {
            var mut x: int = 1;
            var nested: int = scope {
                var inner: int = scope { x = 2; x };
                inner + x
            };
            var argument: int = identity(input: scope { x = 4; x });
            var next: int = identity(input: scope { x = 5; x });
            return x * 100 + nested * 10 + argument + next;
        };
        var sparOutput: Record = { value: compute(); };
        fn main() -> int { return compute(); };
    "#;
    assert_eq!(status(source), 549);
    let json = spar::emit::emit_to_json(source).expect("nested scope writes should emit");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap()["value"],
        549
    );
}

#[test]
fn void_scope_cannot_be_a_record_field() {
    let error = diagnostic("var sparOutput: Record = { value: scope { 1; }; };");
    assert!(error.contains("void") && error.contains("value"), "{error}");
}

#[test]
fn top_level_scope_cannot_return_from_a_function() {
    for source in [
        "scope { return; };",
        "scope { if true { return; } };",
        "var mut x: int = 1; x = scope { return 3; 4 };",
        "var mut x: int = 1; if true { x = scope { return 3; 4 }; }",
    ] {
        let error = diagnostic(source);
        assert!(error.contains("only valid inside a function"), "{error}");
    }
}
