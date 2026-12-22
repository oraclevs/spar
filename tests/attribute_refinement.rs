use spar::ast::TopLevelItem;
use spar::attributes::{AttributeRegistry, AttributeRetention};
use spar::{CompileOptions, Compiler, Engine};

fn compile(source: &str) -> spar::Compilation {
    Compiler::new(CompileOptions {
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source)
}

#[test]
fn typed_attribute_retention_and_defaults_are_checked() {
    let source = r#"
        enum Method { Get, Post, };
        /// Route metadata.
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; method: Method = Method::Get; };
        #[Route(path: "/users")]
        fn users() -> int { return 2; };
        fn main() -> int { return users(); };
    "#;
    let result = compile(source);
    assert!(result.errors.is_empty(), "{:#?}", result.errors);
    let (registry, errors) =
        AttributeRegistry::collect_with_source(result.program.as_ref().unwrap(), Some(source));
    assert!(errors.is_empty(), "{errors:#?}");
    let route = &registry.custom["Route"];
    assert_eq!(route.retention, AttributeRetention::Runtime);
    assert_eq!(route.documentation, "Route metadata.");
    assert_eq!(route.options.len(), 2);
    assert!(route.options[1].default.is_some());
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn invalid_retention_and_duplicate_schema_options_are_rejected() {
    for (options, expected) in [
        (
            "target: AttributeTarget::Function, retention: AttributeRetention::Never",
            "retention must be",
        ),
        (
            "target: AttributeTarget::Function, target: AttributeTarget::Struct",
            "duplicate `target`",
        ),
        (
            "retention: AttributeRetention::Runtime",
            "requires a `target`",
        ),
        (
            "target: AttributeTarget::Function, unknown: true",
            "unknown option `unknown`",
        ),
    ] {
        let source = format!("#[attribute({options})] struct Route {{ path: string; }};");
        let errors = compile(&source).errors;
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains(expected)),
            "{source}: {errors:#?}"
        );
    }
}

#[test]
fn decorated_function_keeps_metadata_on_callable_identity() {
    let source = r#"
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[decorator]
        fn wrap(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 { return next; };
        #[Route(path: "/users")]
        #[decorator(wrap)]
        fn users(value: i32) -> i32 { return value; };
        fn main() -> int { return int(value: users(value: 2i32)); };
    "#;
    let result = compile(source);
    assert!(result.errors.is_empty(), "{:#?}", result.errors);
    let program = result.program.as_ref().unwrap();
    let callable = program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Var(decl) if decl.name == "users" => Some(decl),
            _ => None,
        })
        .expect("decorated callable");
    assert!(callable
        .attributes
        .iter()
        .any(|attribute| attribute.name == "Route"));
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn imported_parameterized_decorator_captures_named_option() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("decorators.spar"),
        r#"
        #[decorator]
        export fn offset(amount: i32 = 3i32, next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + amount;
        };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod decorators as d;
        #[decorator(d::offset(amount: 5i32))]
        fn run(value: i32) -> i32 { return value * 2i32; };
        fn main() -> int { return int(value: run(value: 4i32)); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        13
    );
}

#[test]
fn stacked_decorators_preserve_function_metadata_once() {
    let source = r#"
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[decorator]
        fn add(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 1i32;
        };
        #[Route(path: "/stacked")]
        #[decorator(add)]
        #[decorator(add)]
        fn run(value: i32) -> i32 { return value; };
        fn main() -> int { return int(value: run(value: 3i32)); };
    "#;
    let result = compile(source);
    assert!(result.errors.is_empty(), "{:#?}", result.errors);
    let program = result.program.as_ref().unwrap();
    let callable = program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Var(decl) if decl.name == "run" => Some(decl),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        callable
            .attributes
            .iter()
            .filter(|attribute| attribute.name == "Route")
            .count(),
        1
    );
    let private_body = program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Function(decl) if decl.name.starts_with("sparDecoratorBody") => {
                Some(decl)
            }
            _ => None,
        })
        .unwrap();
    assert!(!private_body
        .attributes
        .iter()
        .any(|attribute| attribute.name == "Route"));
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        5
    );
}
