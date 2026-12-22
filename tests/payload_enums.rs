use spar::{CompileOptions, Compiler, Engine};

fn run(source: &str) -> i32 {
    Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program failed: {errors:?}"))
        .exit_status
}

fn errors_of(source: &str) -> String {
    match Engine::new(CompileOptions::default()).execute_source(source) {
        Ok(_) => String::new(),
        Err(errors) => format!("{errors:?}"),
    }
}

const RULE: &str = r#"
enum Rule { File(name: string), Env(name: string, value: int), Any(rules: [Rule]), Always };
fn score(rule: Rule) -> int {
    return match rule {
        Rule::File(name) => name.length(),
        Rule::Env(name, value: v) => v + 100,
        Rule::Any(rules) => rules.length(),
        Rule::Always => 7,
    };
};
"#;

#[test]
fn construct_and_match_every_variant_including_recursive_list() {
    let src = format!(
        r#"{RULE}
        fn main() -> int {{
            var a: Rule = Rule::File(name: "abc");
            var c: Rule = Rule::Any(rules: [a, Rule::Always]);
            return score(rule: a) + score(rule: Rule::Env(name: "X", value: 5)) + score(rule: c) + score(rule: Rule::Always);
        }};"#
    );
    assert_eq!(run(&src), 3 + 105 + 2 + 7);
}

#[test]
fn wildcard_covers_remaining_variants() {
    let src = r#"
        enum Rule { File(name: string), Always, Never };
        fn main() -> int {
            var r: Rule = Rule::Never;
            return match r { Rule::File(name) => 1, _ => 9 };
        };"#;
    assert_eq!(run(src), 9);
}

#[test]
fn non_exhaustive_match_names_missing_variants() {
    let errors = errors_of(
        "enum Rule { File(name: string), Always };\nfn f(r: Rule) -> int { return match r { Rule::File(name) => 1 }; };\nfn main() -> int { return 0; };",
    );
    assert!(
        errors.contains("non-exhaustive match: missing Rule::Always"),
        "{errors}"
    );
}

#[test]
fn duplicate_arm_and_arm_after_wildcard_are_lints() {
    let duplicate = Compiler::new(CompileOptions { evaluate: false, ..CompileOptions::default() }).compile(
        "enum Rule { A, B };\nfn f(r: Rule) -> int { return match r { Rule::A => 1, Rule::A => 2, Rule::B => 3 }; };\nfn main() -> int { return 0; };",
    );
    assert!(duplicate.errors.is_empty(), "{:?}", duplicate.errors);
    assert!(
        duplicate
            .lints
            .iter()
            .any(|lint| lint.rule == "unreachablePattern"),
        "{:?}",
        duplicate.lints
    );
    let after = Compiler::new(CompileOptions { evaluate: false, ..CompileOptions::default() }).compile(
        "enum Rule { A, B };\nfn f(r: Rule) -> int { return match r { _ => 1, Rule::A => 2 }; };\nfn main() -> int { return 0; };",
    );
    assert!(after.errors.is_empty(), "{:?}", after.errors);
    assert!(
        after
            .lints
            .iter()
            .any(|lint| lint.rule == "unreachablePattern"),
        "{:?}",
        after.lints
    );
}

#[test]
fn unknown_variant_field_and_wrong_field_type_are_errors() {
    let field = errors_of(
        "enum Rule { File(name: string), Always };\nfn f(r: Rule) -> int { return match r { Rule::File(nope) => 1, Rule::Always => 2 }; };\nfn main() -> int { return 0; };",
    );
    assert!(field.contains("has no field `nope`"), "{field}");
    let ty = errors_of(
        "enum Rule { File(name: string), Always };\nfn main() -> int { var r: Rule = Rule::File(name: 5); return 0; };",
    );
    assert!(!ty.is_empty(), "wrong field type must be rejected");
}

#[test]
fn scalar_matches_are_allowed_and_incompatible_patterns_are_rejected() {
    assert!(errors_of("fn main() -> int { return match 3 { _ => 1 }; };").is_empty());
    let errors = errors_of("fn main() -> int { return match 3 { true => 1, _ => 0 }; };");
    assert!(errors.contains("does not match `int`"), "{errors}");
}

#[test]
fn unit_only_enums_still_work_as_before() {
    let src = r#"
        enum Color { Red, Green };
        fn main() -> int {
            var c: Color = Color::Green;
            if c == Color::Red { return 1; }
            return match c { Color::Red => 2, Color::Green => 0 };
        };"#;
    assert_eq!(run(src), 0);
}

#[test]
fn match_in_a_hot_loop_survives_tiering() {
    let src = format!(
        r#"{RULE}
        fn main() -> int {{
            var mut total: int = 0;
            var mut i: int = 0;
            while i < 20000 {{
                total = total + score(rule: Rule::Env(name: "a", value: 1));
                i = i + 1;
            }}
            return total - 20000 * 101;
        }};"#
    );
    assert_eq!(run(&src), 0);
}

#[test]
fn payload_variants_compare_by_value_also_in_a_hot_loop() {
    let src = r#"
        enum R { F(name: string), A };
        fn same(a: R, b: R) -> bool { return a == b; };
        fn main() -> int {
            if !same(a: R::F(name: "x"), b: R::F(name: "x")) { return 1; }
            if same(a: R::F(name: "x"), b: R::F(name: "y")) { return 2; }
            if same(a: R::F(name: "x"), b: R::A) { return 3; }
            var mut i: int = 0;
            var mut hits: int = 0;
            while i < 20000 {
                if same(a: R::F(name: "x"), b: R::F(name: "x")) { hits = hits + 1; }
                i = i + 1;
            }
            return hits - 20000;
        };"#;
    assert_eq!(run(src), 0);
}

#[test]
fn match_result_type_is_inferred_when_an_arm_is_an_empty_list() {
    let src = r#"
        enum R { A, B(n: int) };
        fn items(r: R) -> [int] {
            return match r { R::A => [], R::B(n) => [n, n] };
        };
        fn main() -> int { return items(r: R::A).length() + items(r: R::B(n: 3)).length() - 2; };"#;
    assert_eq!(run(src), 0);
}
