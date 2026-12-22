use spar::formatter::format_source;
use spar::{CompileOptions, Compiler, Engine};

fn status(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("program should run: {errors:?}\n{source}"))
        .exit_status
}

#[test]
fn transparent_alias_is_interchangeable_with_its_target() {
    assert_eq!(
        status(
            r#"
            typeDef UserId = int;
            fn increment(value: int) -> int { return value + 1; };
            fn main() -> int {
                var aliased: UserId = 41;
                var plain: int = aliased;
                return increment(value: plain);
            };
            "#,
        ),
        42
    );
}

#[test]
fn duplicate_union_members_normalize_for_assignability() {
    assert_eq!(
        status(
            r#"
            typeDef Code = string | int | string;
            fn accept(value: string | int) -> int { return 1; };
            fn main() -> int {
                var value: Code = 42;
                return accept(value: value);
            };
            "#,
        ),
        1
    );
}

#[test]
fn union_members_flow_through_variables_parameters_and_returns() {
    assert_eq!(
        status(
            r#"
            fn choose(flag: bool) -> string | int {
                if flag { return "0012"; }
                return 12;
            };
            fn accept(value: string | int) -> int { return 1; };
            fn main() -> int {
                var textCode: string | int = choose(flag: true);
                var numericCode: string | int = choose(flag: false);
                return accept(value: textCode) + accept(value: numericCode);
            };
            "#,
        ),
        2
    );
}

#[test]
fn invalid_union_member_is_rejected_at_assignment() {
    let errors = Engine::default()
        .check_source("fn main() -> int { var code: string | int = true; return 0; };")
        .expect_err("bool must not be assigned to string | int");
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("bool") && message.contains("string") && message.contains("int")
        }),
        "{errors:?}"
    );
}

#[test]
fn generic_union_alias_substitutes_type_parameters() {
    assert_eq!(
        status(
            r#"
            typeDef Maybe<T> = T | string;
            fn carry<T>(value: T) -> Maybe<T> { return value; };
            fn main() -> int {
                var value: Maybe<int> = carry<int>(value: 42);
                var other: int | string = value;
                if other != value { return 1; }
                return 0;
            };
            "#,
        ),
        0
    );
}

#[test]
fn formatter_preserves_type_union_and_alias_syntax() {
    let source = "typeDef Code=string|int; fn keep(value: Code)->Code { return value; }; fn main()->int { var code: Code = keep(value: 42); keep(value: code); return 0; };";
    let formatted = format_source(source).expect("type aliases and unions should format");
    assert!(
        formatted.contains("typeDef Code = string | int;"),
        "{formatted}"
    );
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert_eq!(status(&formatted), 0);
}

#[test]
fn recursive_alias_is_rejected_with_a_cycle_path() {
    let errors = Engine::default()
        .check_source(
            "typeDef First = Second; typeDef Second = First; fn main() -> int { return 0; };",
        )
        .expect_err("recursive aliases must fail");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("recursive typeDef")),
        "{errors:?}"
    );
}

#[test]
fn recursive_generic_alias_is_rejected_without_panicking() {
    let errors = Engine::default()
        .check_source("typeDef Nest<T> = List<Nest<T>>; fn main() -> int { return 0; };")
        .expect_err("generic alias cycle must be diagnosed");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("recursive typeDef")),
        "{errors:?}"
    );
}

#[test]
fn imported_generic_alias_stays_transparent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export typeDef Maybe<T> = T | string;",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            "use mod models::{ Maybe }; fn main() -> int { var value: Maybe<int> = 42; var plain: int | string = value; if plain != value { return 1; } return 0; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn alias_symbol_keeps_definition_span_for_navigation() {
    let compilation = Compiler::new(CompileOptions::default())
        .compile("typeDef Code = string | int; fn main() -> int { return 0; };");
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let symbols = compilation.symbols.unwrap();
    let entry = symbols.lookup_type("Code").expect("typeDef symbol");
    assert_eq!(entry.span.start, 0);
    assert!(entry.alias.is_some());
}

#[test]
fn generic_alias_enforces_declared_trait_bound() {
    let errors = Engine::default()
        .check_source(
            "struct Plain { id: int; }; typeDef Tagged<T: Debug> = T; fn main() -> int { var value: Tagged<Plain> = Plain(id: 1); return 0; };",
        )
        .expect_err("Plain does not implement Debug");
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Debug'")),
        "{errors:?}"
    );
}

#[test]
fn alias_chains_normalize_union_members_after_substitution() {
    let source = r#"
        typeDef Base = int;
        typeDef Maybe<T> = T | Base | int;
        typeDef Code = Maybe<string>;
        fn accept(value: int | string) -> int { return 8; };
        fn main() -> int {
            var code: Code = 42;
            return accept(value: code);
        };
    "#;
    assert_eq!(status(source), 8);
}

#[test]
fn union_cannot_flow_into_a_single_member_without_narrowing() {
    let source = r#"
        fn choose(flag: bool) -> int | string {
            if flag { return 42; }
            return "42";
        };
        fn main() -> int {
            var code: int | string = choose(flag: true);
            var number: int = code;
            return number;
        };
    "#;
    let errors = Engine::default()
        .check_source(source)
        .expect_err("union must not be implicitly narrowed to int");
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("declared as 'int' but assigned a value of type 'int | string'")),
        "{errors:?}"
    );
}

#[test]
fn non_exported_alias_is_unavailable_to_selective_imports() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("models.spar"), "typeDef Hidden = int;").unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod models::{ Hidden }; fn main() -> int { return 0; };")
        .expect_err("private alias must not be imported");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("Hidden")),
        "{errors:?}"
    );
}
