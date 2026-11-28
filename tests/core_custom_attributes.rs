use spar::{CompileOptions, Compiler, Engine};

const PREFIX: &str = r#"
    enum HttpMethod { Get, Post, };
    #[attribute(target:AttributeTarget::Function)]
    struct Route {
        path: string;
        method: HttpMethod = HttpMethod::Get;
    };
"#;

fn check(source: &str) -> spar::Compilation {
    Compiler::new(CompileOptions {
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source)
}

#[test]
fn typed_custom_metadata_attaches_without_running_handlers() {
    let source = format!(
        "{PREFIX} #[Route(path:\"/users\", method:HttpMethod::Post)] fn getUsers() -> string {{ return \"users\"; }}; fn main() -> int {{ return 1; }};"
    );
    assert!(check(&source).errors.is_empty());
    assert_eq!(
        Engine::default()
            .execute_source(&source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn custom_metadata_rejects_invalid_options_and_targets() {
    for (application, expected) in [
        (
            "#[Route] fn f() -> int { return 1; };",
            "missing required option `path`",
        ),
        (
            "#[Route(path:1)] fn f() -> int { return 1; };",
            "expected string",
        ),
        (
            "#[Route(path:\"x\", path:\"y\")] fn f() -> int { return 1; };",
            "duplicate option `path`",
        ),
        (
            "#[Route(path:\"x\", method:HttpMethod::Missing)] fn f() -> int { return 1; };",
            "method",
        ),
        (
            "#[Route(path:\"x\", wrong:1)] fn f() -> int { return 1; };",
            "unknown option `wrong`",
        ),
        (
            "#[Route(path:\"x\")] struct Wrong { value: int; };",
            "not valid on struct",
        ),
    ] {
        let source = format!("{PREFIX} {application}");
        let errors = check(&source).errors;
        assert!(
            errors.iter().any(|e| e.to_string().contains(expected)),
            "{application}: {errors:#?}"
        );
    }
}

#[test]
fn unknown_custom_attribute_is_rejected_during_check() {
    let errors = check("#[Missing] fn f() -> int { return 1; };").errors;
    assert!(errors
        .iter()
        .any(|e| e.to_string().contains("unknown attribute `#[Missing]`")));
}

#[test]
fn imported_custom_attribute_keeps_its_typed_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("metadata.spar"),
        "export enum Method { Get, Post, };\n/// Imported route metadata.\n#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; method: Method = Method::Get; };",
    )
    .unwrap();
    let source = "use mod metadata::{Method, Route}; #[Route(path:\"/ready\", method:Method::Post)] fn ready() -> int { return 1; }; fn main() -> int { return ready(); };";
    let outcome = Engine::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .execute_source(source)
    .unwrap();
    assert_eq!(outcome.exit_status, 1);
    let compilation = Compiler::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    let (registry, _) = spar::attributes::AttributeRegistry::collect_with_source(
        compilation.program.as_ref().unwrap(),
        Some(source),
    );
    assert_eq!(
        registry.custom["Route"].documentation,
        "Imported route metadata."
    );
}

#[test]
fn attribute_defaults_must_be_compile_time_constants() {
    let source = "#[attribute(target:AttributeTarget::Function)] struct Route { path: string = string(value:1); }; #[Route] fn ready() -> int { return 1; };";
    let errors = check(source).errors;
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("default must be a compile-time string constant")),
        "{errors:#?}"
    );
}

#[test]
fn custom_attribute_schema_carries_source_documentation() {
    let source = "/// Route metadata for handlers.\n#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };\n#[Route(path:\"/\")] fn ready() -> int { return 1; };";
    let compilation = check(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let (registry, errors) = spar::attributes::AttributeRegistry::collect_with_source(
        compilation.program.as_ref().unwrap(),
        Some(source),
    );
    assert!(errors.is_empty());
    assert_eq!(
        registry.custom["Route"].documentation,
        "Route metadata for handlers."
    );
}
