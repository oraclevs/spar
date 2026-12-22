use spar::formatter::format_source;
use spar::resolver::GlobalEntry;
use spar::{CompileOptions, Compiler, Engine};
use std::fs;

#[test]
fn inferred_module_variables_flow_through_execution_and_emit() {
    let source = r#"
        var doubled = count * 2;
        export var count = 100;
        var sparOutput: Record = { answer: doubled; };
        fn main() -> int { return doubled; };
    "#;
    let compilation = Compiler::new(CompileOptions {
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let symbols = compilation.symbols.unwrap();
    assert!(matches!(
        symbols.globals.get("count"),
        Some(GlobalEntry::Var {
            ty: spar::ast::SparType::Int,
            exported: true,
            ..
        })
    ));
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        200
    );
    let emitted: serde_json::Value =
        serde_json::from_str(&spar::emit::emit_to_json(source).unwrap()).unwrap();
    assert_eq!(emitted["answer"], 200);
}

#[test]
fn inferred_module_type_can_be_generic_or_union_result() {
    let source = r#"
        fn identity<T>(value: T) -> T { return value; };
        var number = identity(value: 7);
        var input: int | string = 9;
        var choice = input;
        fn main() -> int { return number; };
    "#;
    let compilation = Compiler::new(CompileOptions {
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    let symbols = compilation.symbols.unwrap();
    assert!(matches!(
        symbols.globals.get("number"),
        Some(GlobalEntry::Var {
            ty: spar::ast::SparType::Int,
            ..
        })
    ));
    assert!(matches!(
        symbols.globals.get("choice"),
        Some(GlobalEntry::Var {
            ty: spar::ast::SparType::Union(_),
            ..
        })
    ));
}

#[test]
fn inferred_module_variables_keep_omitted_annotations_when_formatted() {
    let source = "var count=100;\nexport var label=\"ok\";\nvar typed:int=3;\n";
    let formatted = format_source(source).unwrap();
    assert!(formatted.contains("var count = 100;"), "{formatted}");
    assert!(
        formatted.contains("export var label = \"ok\";"),
        "{formatted}"
    );
    assert!(formatted.contains("var typed: int = 3;"), "{formatted}");
    assert_eq!(format_source(&formatted).unwrap(), formatted);
}

#[test]
fn inferred_module_variables_need_a_determinable_type() {
    let missing = Compiler::default().compile("var count;");
    assert!(missing
        .errors
        .iter()
        .any(|error| error.to_string().contains("needs an initializer")));
    let empty = Compiler::default().compile("var items = [];");
    assert!(empty
        .errors
        .iter()
        .any(|error| error.to_string().contains("cannot infer type")));
    let cycle = Compiler::default().compile("var left = right; var right = left;");
    assert!(cycle
        .errors
        .iter()
        .any(|error| error.to_string().contains("cyclic inferred variable types")));
}

#[test]
fn inferred_exported_variable_survives_selective_import() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("provider.spar"), "export var count = 40;").unwrap();
    let source =
        "use mod provider::count; var total = count + 2; fn main() -> int { return total; };";
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(outcome.exit_status, 42);
}

#[test]
fn inferred_callable_global_is_initialized_by_compiled_runtime() {
    let source =
        "var double = |value: int| value * 2; fn main() -> int { return double(value: 21); };";
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 42);
}

#[test]
fn inferred_callable_global_uses_later_capture_type_without_eager_runtime_dependency() {
    let source = r#"
        var later = 5;
        var double = |value: int| value + later;
        fn main() -> int { return double(value: 1); };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 6);
}

#[test]
fn inferred_module_variable_uses_aliased_exported_global_type() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        "export var count: int = 40;",
    )
    .unwrap();
    let source =
        "use mod provider as p; var total = p::count + 2; fn main() -> int { return total; };";
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(outcome.exit_status, 42);

    fs::write(root.path().join("provider.spar"), "export var count = 40;").unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap();
    assert_eq!(outcome.exit_status, 42);
}
