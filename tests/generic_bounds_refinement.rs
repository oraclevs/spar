use spar::ast::TopLevelItem;
use spar::formatter::format_source;
use spar::{Engine, Lexer, Parser};

fn error_text(source: &str) -> String {
    Engine::default()
        .check_source(source)
        .expect_err("source should fail generic bound checking")
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn canonical_multiple_bounds_parse_and_format_without_changing_syntax() {
    let source = "fn cost<T: Clone + Debug + Eq, V: Debug>(props: T, value: V) -> void {};";
    let tokens = Lexer::new(source).tokenize().expect("lex generic bounds");
    let program = Parser::new(tokens).parse().expect("parse generic bounds");
    let TopLevelItem::Function(function) = &program.items[0] else {
        panic!("expected a function declaration")
    };
    assert_eq!(function.type_parameters.len(), 2);
    assert_eq!(function.type_parameters[0].name, "T");
    assert_eq!(
        function.type_parameters[0]
            .bounds
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["Clone", "Debug", "Eq"]
    );
    assert_eq!(function.type_parameters[1].name, "V");
    assert_eq!(
        function.type_parameters[1]
            .bounds
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["Debug"]
    );
    Engine::default()
        .check_source(source)
        .expect("core trait bounds should resolve");
    let formatted = format_source(source).expect("format generic bounds");
    assert!(
        formatted.contains("<T: Clone + Debug + Eq, V: Debug>"),
        "{formatted}"
    );
    assert_eq!(format_source(&formatted).unwrap(), formatted);
}

#[test]
fn multiple_bounds_substitute_through_forwarding_and_dispatch_methods() {
    let source = r#"
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Item { id: int; };
        fn cost<T: Clone + Debug + Eq, V: Debug>(props: T, value: V) -> int {
            var copied: T = props.clone();
            if copied.debug() == value.debug() { return 7; }
            return 0;
        };
        fn forward<U: Clone + Debug + Eq, W: Debug>(props: U, value: W) -> int {
            return cost(props: props, value: value);
        };
        fn main() -> int {
            return forward(props: Item(id: 1), value: Item(id: 1));
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );

    let unbounded = source.replace(
        "fn forward<U: Clone + Debug + Eq, W: Debug>",
        "fn forward<U: Debug + Eq, W: Debug>",
    );
    let errors = error_text(&unbounded);
    assert!(
        errors.contains("does not implement trait 'Clone'"),
        "{errors}"
    );
}

#[test]
fn generic_function_reports_missing_and_duplicate_constraints() {
    let source = r#"
        struct Plain { id: int; };
        fn cost<T: Clone + Debug + Eq, V: Debug>(props: T, value: V) -> int { return 1; };
        fn main() -> int { return cost(props: Plain(id: 1), value: 2); };
    "#;
    let errors = error_text(source);
    assert!(
        errors.contains("does not implement trait 'Clone'"),
        "{errors}"
    );
    assert!(errors.contains("required by 'T'"), "{errors}");

    let errors = error_text("fn invalid<T: Missing + Missing>(value: T) -> void {};");
    assert!(
        errors.contains("trait bound 'Missing' is not declared"),
        "{errors}"
    );
    assert!(
        errors.contains("duplicate trait bound 'Missing'"),
        "{errors}"
    );
}

#[test]
fn generic_struct_checks_every_bound_on_each_type_parameter() {
    let prelude = r#"
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Good { id: int; };
        struct Plain { id: int; };
        struct Holder<T: Clone + Debug + Eq, V: Debug> { props: T; value: V; };
    "#;
    let accepted = format!(
        "{prelude} fn main() -> int {{ var holder: Holder<Good, Good> = Holder<Good, Good>(props: Good(id: 3), value: Good(id: 4)); return holder.props.id; }};"
    );
    assert_eq!(
        Engine::default()
            .execute_source(&accepted)
            .unwrap()
            .exit_status,
        3
    );

    let missing_first = format!("{prelude} fn main() -> int {{ var bad: Holder<Plain, Good> = Holder<Plain, Good>(props: Plain(id: 1), value: Good(id: 2)); return 0; }};");
    let errors = error_text(&missing_first);
    assert!(
        errors.contains("does not implement trait 'Clone'"),
        "{errors}"
    );
    assert!(errors.contains("required by 'T'"), "{errors}");

    let missing_second = format!("{prelude} fn main() -> int {{ var bad: Holder<Good, Plain> = Holder<Good, Plain>(props: Good(id: 1), value: Plain(id: 2)); return 0; }};");
    let errors = error_text(&missing_second);
    assert!(
        errors.contains("does not implement trait 'Debug'"),
        "{errors}"
    );
    assert!(errors.contains("required by 'V'"), "{errors}");
}

#[test]
fn imported_traits_resolve_in_combined_bounds_and_dispatch() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("contracts.spar"),
        r#"
            export trait Describe { fn describe(self) -> string; };
            export trait Numbered { fn number(self) -> int; };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod contracts::{Describe, Numbered};
        struct User { name: string; id: int; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        impl Numbered for User { fn number(self) -> int { return self.id; }; };
        fn read<T: Describe + Numbered>(value: T) -> int {
            if value.describe() == "Ada" { return value.number(); }
            return 0;
        };
        fn main() -> int { return read(value: User(name: "Ada", id: 9)); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        9
    );

    let missing_impl = source.replace(
        "impl Numbered for User { fn number(self) -> int { return self.id; }; };",
        "",
    );
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(&missing_impl)
        .expect_err("missing imported trait implementation");
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Numbered'")),
        "{errors:#?}"
    );
}
