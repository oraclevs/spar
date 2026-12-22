//! Closure capture semantics. Closures capture the enclosing function's variables *by value*, when
//! the closure is created. Assigning to such a variable inside the closure is a compile error
//! instead of a change that silently disappears. Module-level `var mut` bindings are shared state
//! and may be assigned from closures. Variables a closure declares itself are ordinary locals.

use spar::Engine;

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

fn error(source: &str) -> String {
    match Engine::default().execute_source(source) {
        Ok(outcome) => panic!("expected an error, got status {}", outcome.exit_status),
        Err(errors) => errors
            .iter()
            .map(|e| format!("{e}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[test]
fn captured_values_are_read_at_creation_time() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var mut base: int = 10;
                var add: fn(value: int) -> int = |n: int| n + base;
                base = 1000;
                return add(value: 5);
            };
            "#
        ),
        15
    );
}

#[test]
fn assigning_to_a_captured_local_is_rejected() {
    let message = error(
        r#"
        fn main() -> int {
            var mut counter: int = 0;
            var bump: fn(by: int) -> int = |step: int| { counter = counter + step; return counter; };
            return bump(by: 1);
        };
        "#,
    );
    assert!(
        message.contains("cannot assign to 'counter' inside a closure"),
        "{message}"
    );
}

#[test]
fn assigning_to_a_captured_parameter_is_rejected() {
    let message = error(
        r#"
        fn make(start: int) -> fn(by: int) -> int {
            return |step: int| { start = start + step; return start; };
        };
        fn main() -> int { var f: fn(by: int) -> int = make(start: 1); return f(by: 1); };
        "#,
    );
    assert!(message.contains("inside a closure"), "{message}");
}

#[test]
fn field_assignment_on_a_captured_record_is_rejected_too() {
    let message = error(
        r#"
        struct Box { value: int = 0; };
        fn main() -> int {
            var mut box: Box = Box(value: 1);
            var set: fn(v: int) -> int = |v: int| { box.value = v; return v; };
            return set(v: 3);
        };
        "#,
    );
    assert!(message.contains("inside a closure"), "{message}");
}

#[test]
fn rejection_reaches_into_nested_blocks_and_nested_closures() {
    let in_loop = error(
        r#"
        fn main() -> int {
            var mut total: int = 0;
            var f: fn(n: int) -> int = |n: int| { for i in [1, 2] { total = total + i; } return n; };
            return f(n: 1);
        };
        "#,
    );
    assert!(in_loop.contains("'total'"), "{in_loop}");
    let nested = error(
        r#"
        fn main() -> int {
            var mut hits: int = 0;
            var outer: fn(a: int) -> fn(b: int) -> int = |a: int| |b: int| { hits = hits + b; return hits; };
            var inner: fn(b: int) -> int = outer(a: 1);
            return inner(b: 2);
        };
        "#,
    );
    assert!(nested.contains("'hits'"), "{nested}");
}

#[test]
fn a_closure_may_declare_and_mutate_its_own_locals_and_shadow_outer_names() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var counter: int = 100;
                var sum: fn(limit: int) -> int = |limit: int| {
                    var mut counter: int = 0;
                    for i in [1, 2, 3] { counter = counter + i; }
                    return counter + limit;
                };
                return sum(limit: 10) + counter;
            };
            "#
        ),
        116
    );
}

#[test]
fn module_level_var_mut_is_shared_between_calls() {
    assert_eq!(
        status(
            r#"
            var mut total: int = 0;
            fn main() -> int {
                var bump: fn(by: int) -> int = |step: int| { total = total + step; return total; };
                var a: int = bump(by: 5);
                var b: int = bump(by: 1);
                return a * 100 + b * 10 + total;
            };
            "#
        ),
        566
    );
}

#[test]
fn returned_closures_keep_their_captures_after_the_defining_function_returns() {
    assert_eq!(
        status(
            r#"
            fn counterFrom(start: int) -> fn(by: int) -> int { return |step: int| start + step; };
            fn compose(f: fn(x: int) -> int, g: fn(x: int) -> int) -> fn(x: int) -> int { return |x: int| g(x: f(x: x)); };
            fn main() -> int {
                var add3: fn(by: int) -> int = counterFrom(start: 3);
                var twice: fn(x: int) -> int = compose(f: |x: int| add3(by: x), g: |x: int| x * 2);
                return twice(x: 4);
            };
            "#
        ),
        14
    );
}
