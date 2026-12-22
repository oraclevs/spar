use spar::Engine;

#[test]
fn generic_calls_use_context_for_untyped_values() {
    let source = r#"
        struct Config { callback: Option<fn(value: int) -> int>; };
        fn plus(value: int) -> int { return value + 1; };
        fn main() -> int {
            var config: Config = Config(callback: some<fn(value: int) -> int>(value: plus));
            var result: ShellResult<Record, string> = ok(value: { v: "x"; });
            if config.callback.isNone() { return 1; }
            if result.isErr() { return 2; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}
