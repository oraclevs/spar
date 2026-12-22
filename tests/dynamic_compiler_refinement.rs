use spar::formatter::format_source;
use spar::Engine;

#[test]
fn dynamic_is_canonical_type_spelling_and_any_remains_compatible() {
    let source = "var current: Dynamic = 1; var legacy: Any = current;";
    let formatted = format_source(source).expect("Dynamic and Any should parse");
    assert!(formatted.contains("current: Dynamic"), "{formatted}");
    assert!(formatted.contains("legacy: Dynamic"), "{formatted}");
    Engine::default()
        .check_source(&formatted)
        .expect("canonical Dynamic annotations should typecheck");
}

#[test]
fn dynamic_type_tests_require_an_explicit_target() {
    for method in ["is", "tryAs"] {
        let source =
            format!("fn main() -> int {{ var value: Dynamic = 1; value.{method}(); return 0; }};");
        let errors = Engine::default()
            .check_source(&source)
            .expect_err("a targetless Dynamic type test should fail");
        assert!(
            errors.iter().any(|error| error
                .to_string()
                .contains("requires exactly one type argument")),
            "{method}: {errors:#?}"
        );
    }
}
