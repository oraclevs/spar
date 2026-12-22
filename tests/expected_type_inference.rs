use spar::Engine;

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("should run: {errors:?}\n{source}"))
        .exit_status
}

fn error(source: &str) -> String {
    match Engine::default().execute_source(source) {
        Ok(outcome) => panic!("expected an error, got status {}", outcome.exit_status),
        Err(errors) => format!("{errors:?}"),
    }
}

#[test]
fn generic_constructors_take_their_type_from_the_return_type() {
    assert_eq!(
        status(
            r#"
            use pkg std::{ err, some, none };
            function safeDiv(a: int, b: int) -> Result<int, string> {
                if b == 0 { return err(error: "div by zero"); }
                return ok(value: a / b);
            };
            function firstOrNone(flag: bool) -> Option<string> {
                if flag { return some(value: "x"); }
                return none();
            };
            function main() -> int {
                var good: Result<int, string> = safeDiv(a: 9, b: 3);
                var bad: Result<int, string> = safeDiv(a: 1, b: 0);
                if !good.isOk() { return 1; }
                if !bad.isErr() { return 2; }
                if !firstOrNone(flag: false).isNone() { return 3; }
                return good.unwrap();
            };
            "#
        ),
        3
    );
}

#[test]
fn generic_constructors_take_their_type_from_declared_variables_and_assignments() {
    assert_eq!(
        status(
            r#"
            use pkg std::{ err, some, none };
            function main() -> int {
                var a: Option<int> = none();
                var b: Result<int, string> = err(error: "boom");
                var mut c: Option<int> = none();
                if !c.isNone() { return 3; }
                c = some(value: 7);
                if !a.isNone() { return 1; }
                if !b.isErr() { return 2; }
                return c.unwrapOr(fallback: 0);
            };
            "#
        ),
        7
    );
}

#[test]
fn an_expected_type_that_disagrees_is_still_an_error() {
    let message = error(
        r#"
        use pkg std::{ ok };
        function main() -> int {
            var r: Result<int, string> = ok(value: "not an int");
            return 0;
        };
        "#,
    );
    assert!(message.contains("TypeError"), "{message}");
}

#[test]
fn without_any_expected_type_inference_still_asks_for_explicit_arguments() {
    let message = error(
        r#"
        use pkg std::{ none };
        function main() -> int {
            var x: int = none().unwrapOr(fallback: 1);
            return x;
        };
        "#,
    );
    assert!(message.contains("cannot infer"), "{message}");
}
