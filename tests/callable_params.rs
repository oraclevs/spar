//! Callables bind by position. A closure or function passed where a callable
//! is expected keeps its own parameter names; the callable *type's* names only
//! label arguments in an explicit call through that type (`f(value: 1)`).
//! Also pins the capture rules: closures capture a snapshot of the enclosing
//! variables when they are created.

use spar::Engine;

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

fn compile_error(source: &str) -> String {
    match Engine::default().execute_source(source) {
        Ok(outcome) => panic!("expected an error, got status {}", outcome.exit_status),
        Err(errors) => format!("{errors:?}"),
    }
}

const PRELUDE: &str = r#"
    import pkg { map, where, collect } from "std/data";
    struct User { name: str = ""; age: int = 0; };
"#;

fn main_body(body: &str) -> String {
    format!("{PRELUDE}\nfunction main() -> int {{\n{body}\n}};\n")
}

#[test]
fn collection_callbacks_accept_any_parameter_name() {
    // `user`, `person` and `u` all stand for the library's `value`.
    assert_eq!(
        status(&main_body(
            r#"
            var users: List<User> = [User(name: "a", age: 20), User(name: "b", age: 10)];
            var a: List<User> = users |> where(predicate: |user: User| user.age > 18) |> collect();
            var b: List<User> = users |> where(predicate: |person: User| person.age > 18) |> collect();
            var ages: List<int> = users |> map(transform: |u: User| u.age) |> collect();
            return a.length() * 100 + b.length() * 10 + ages.length();
            "#
        )),
        112
    );
}

#[test]
fn untyped_closure_parameters_are_inferred_under_any_name() {
    assert_eq!(
        status(&main_body(
            r#"
            var users: List<User> = [User(name: "a", age: 20), User(name: "b", age: 10)];
            var adults: List<User> = users |> where(predicate: |person| person.age > 18) |> collect();
            return adults.length();
            "#
        )),
        1
    );
}

#[test]
fn named_functions_are_callbacks_too() {
    assert_eq!(
        status(&format!(
            r#"{PRELUDE}
            fn isAdult(person: User) -> bool {{ return person.age > 18; }};
            fn main() -> int {{
                var users: List<User> = [User(name: "a", age: 20), User(name: "b", age: 10)];
                var adults: List<User> = users |> where(predicate: isAdult) |> collect();
                return adults.length();
            }};"#
        )),
        1
    );
}

#[test]
fn callable_types_label_explicit_calls_while_closures_keep_their_names() {
    assert_eq!(
        status(
            r#"
            fn twice(f: fn(value: int) -> int, x: int) -> int { return f(value: f(value: x)); };
            fn apply(g: fn(left: int, right: int) -> int) -> int { return g(left: 3, right: 4); };
            fn main() -> int {
                var viaType: fn(amount: int) -> int = |n: int| n * 2;
                return twice(f: |q: int| q + 1, x: 1) * 100 + apply(g: |a: int, b: int| a * b) + viaType(amount: 5);
            };
            "#
        ),
        // twice(+1, 1) = 3 -> 300, apply = 12, viaType(5) = 10
        322
    );
}

#[test]
fn functions_returned_from_functions_carry_their_captures() {
    assert_eq!(
        status(
            r#"
            fn makeAdder(n: int) -> fn(value: int) -> int { return |v: int| v + n; };
            fn main() -> int {
                var plusFive: fn(value: int) -> int = makeAdder(n: 5);
                var plusOne: fn(value: int) -> int = makeAdder(n: 1);
                return plusFive(value: 10) * 10 + plusOne(value: 10);
            };
            "#
        ),
        161
    );
}

#[test]
fn closures_nest_and_inner_parameters_shadow_outer_variables() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var shadow: int = 100;
                var outer: fn(x: int) -> fn(y: int) -> int = |p: int| |q: int| p * q;
                var middle: fn(y: int) -> int = outer(x: 3);
                var inner: fn(value: int) -> int = |shadow: int| shadow + 1;
                return middle(y: 4) + inner(value: 1) + shadow;
            };
            "#
        ),
        114
    );
}

#[test]
fn captured_variables_are_snapshots_so_assignment_never_reaches_the_enclosing_scope() {
    // The closure sees counter == 0 on every call, because it captured a copy;
    // the outer variable is unchanged.
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var mut counter: int = 0;
                var bump: fn(by: int) -> int = |step: int| { counter = counter + step; return counter; };
                var first: int = bump(by: 1);
                var second: int = bump(by: 2);
                return first * 100 + second * 10 + counter;
            };
            "#
        ),
        120
    );
}

#[test]
fn repeated_invocation_is_independent() {
    assert_eq!(
        status(
            r#"
            fn main() -> int {
                var base: int = 7;
                var addBase: fn(value: int) -> int = |n: int| n + base;
                var mut total: int = 0;
                for i in [1, 2, 3] { total = total + addBase(value: i); }
                return total;
            };
            "#
        ),
        27
    );
}

#[test]
fn arity_and_type_mismatches_are_still_rejected() {
    let arity = compile_error(&main_body(
        r#"var xs: List<int> = [1, 2] |> where(predicate: |a: int, b: int| a > b) |> collect(); return 0;"#,
    ));
    assert!(arity.contains("expected fn(value: T) -> bool"), "{arity}");
    let typed = compile_error(&main_body(
        r#"var xs: List<int> = [1, 2] |> where(predicate: |n: str| true) |> collect(); return 0;"#,
    ));
    assert!(typed.contains("conflicting inference"), "{typed}");
    // A named function with the wrong parameter *type* is rejected on the type, not the name.
    let wrong = compile_error(&format!(
        r#"{PRELUDE}
        fn bad(person: str) -> bool {{ return true; }};
        fn main() -> int {{
            var xs: List<int> = [1, 2] |> where(predicate: bad) |> collect();
            return 0;
        }};"#
    ));
    assert!(wrong.contains("str") && wrong.contains("int"), "{wrong}");
}

#[test]
fn an_error_inside_a_closure_surfaces_with_its_source_location() {
    let error = compile_error_or_runtime(&main_body(
        r#"var xs: List<int> = [1, 2, 0] |> map(transform: |n: int| 10 / n) |> collect(); return xs.length();"#,
    ));
    // The CLI adds the call trace ("in <closure>", "called from map"); the library error carries the span.
    assert!(error.contains("division by zero"), "{error}");
}

fn compile_error_or_runtime(source: &str) -> String {
    match Engine::default().execute_source(source) {
        Ok(outcome) => panic!("expected a failure, got status {}", outcome.exit_status),
        Err(errors) => errors
            .iter()
            .map(|error| format!("{error}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}
