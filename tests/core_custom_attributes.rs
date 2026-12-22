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
fn imported_custom_attribute_alias_keeps_its_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("metadata.spar"),
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };",
    )
    .unwrap();
    let source = "use mod metadata::{Route as Page}; #[Page(path:\"/ready\")] fn ready() -> int { return 1; };";
    let compilation = Compiler::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let (registry, errors) =
        spar::attributes::AttributeRegistry::collect(compilation.program.as_ref().unwrap());
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(registry.custom["Page"].options[0].name, "path");
}

#[test]
fn qualified_imported_attribute_keeps_its_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("metadata.spar"),
        "#[attribute(target:AttributeTarget::Function)] export struct Route { path: string; };",
    )
    .unwrap();
    let source =
        "use mod metadata as md; #[md::Route(path:\"/ready\")] fn ready() -> int { return 1; };";
    let compilation = Compiler::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
}

#[test]
fn metadata_targets_fields_enums_variants_and_methods() {
    let source = r#"
        #[attribute(target:AttributeTarget::Field)] struct FieldNote { text: string; };
        #[attribute(target:AttributeTarget::Enum)] struct EnumNote { text: string; };
        #[attribute(target:AttributeTarget::Variant)] struct VariantNote { text: string; };
        #[attribute(target:AttributeTarget::Method)] struct MethodNote { text: string; };
        struct User { #[FieldNote(text:"id")] id: int; };
        #[EnumNote(text:"state")]
        enum State { #[VariantNote(text:"on")] On, Off, };
        impl User { #[MethodNote(text:"read")] fn read(self) -> int { return self.id; }; };
        fn main() -> int { return User(id: 3).read(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        3
    );
    let formatted = spar::formatter::format_source(source).unwrap();
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
    for (from, expected) in [
        (
            "#[FieldNote(text:\"id\")] id: int",
            "#[EnumNote(text:\"id\")] id: int",
        ),
        (
            "#[VariantNote(text:\"on\")] On",
            "#[FieldNote(text:\"on\")] On",
        ),
    ] {
        let errors = check(&source.replace(from, expected)).errors;
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("not valid on")),
            "{errors:#?}"
        );
    }
}

#[test]
fn imported_struct_keeps_private_field_attribute_schema() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("models.spar"),
        r#"
        #[attribute(target:AttributeTarget::Field)] struct Label { text: string; };
        export struct User { #[Label(text:"id")] id: int; };
    "#,
    )
    .unwrap();
    let source = "use mod models::User; fn main() -> int { return User(id: 4).id; };";
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        4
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
