use spar::Engine;
use std::fs;

fn diagnostics(source: &str) -> String {
    Engine::default()
        .check_source(source)
        .unwrap_err()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn pulseforge_const_struct_compiles_and_executes() {
    let source = "struct Limit { value: int; }; const DEFAULT_LIMIT: Limit = Limit(value: 7); fn main() -> int { return DEFAULT_LIMIT.value - 7; };";
    let engine = Engine::default();
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 0);
}

#[test]
fn nested_structs_defaults_and_lists_are_constant() {
    let source = r#"
        const BASE: int = 7;
        struct Inner { value: int = BASE; };
        struct Outer { inner: Inner = Inner(); values: List<int> = [1, 2, 3]; };
        const DEFAULT: Outer = Outer();
        const LENGTH: int = DEFAULT.inner.value - 4;
        fn main() -> int {
            var values: FixedList<int, LENGTH> = [4, 5, 6];
            return DEFAULT.inner.value + DEFAULT.values[0] + values.length();
        };
    "#;
    let engine = Engine::default();
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 11);
}

#[test]
fn generic_struct_constant_keeps_its_type_arguments() {
    let source = "struct Box<T> { value: T; }; const DEFAULT: Box<int> = Box<int>(value: 7); fn main() -> int { return DEFAULT.value; };";
    let engine = Engine::default();
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn constant_struct_keeps_nominal_identity_at_runtime() {
    let source = "struct Limit { value: int; }; const DEFAULT: Limit = Limit(value: 7); fn main() -> int { var value: Dynamic = DEFAULT; if value.is<Limit>() { return 7; } return 0; };";
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn local_constant_struct_keeps_nominal_identity_in_bytecode() {
    let source = "struct Limit { value: int; }; fn main() -> int { const LOCAL: Limit = Limit(value: 7); var value: Dynamic = LOCAL; if value.is<Limit>() { return LOCAL.value; } return 0; };";
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn nested_constant_identity_survives_file_execution() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.spar");
    fs::write(&path, "struct Inner { value: int; }; struct Outer { inner: Inner; }; const DEFAULT: Outer = Outer(inner: Inner(value: 7)); fn main() -> int { var value: Dynamic = DEFAULT.inner; if value.is<Inner>() { return DEFAULT.inner.value; } return 0; };").unwrap();
    let engine = Engine::default();
    engine.check_path(&path).unwrap();
    assert_eq!(engine.execute_path(&path).unwrap().exit_status, 7);
}

#[test]
fn default_field_can_reference_a_later_constant() {
    let source = "struct Limit { value: int = BASE; }; const DEFAULT: Limit = Limit(); const BASE: int = 7; fn main() -> int { return DEFAULT.value; };";
    let engine = Engine::default();
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn constant_struct_serializes_as_ordinary_struct() {
    let source = "struct Limit { value: int; }; const DEFAULT: Limit = Limit(value: 7); var sparOutput: Record = { limit: DEFAULT; };";
    let compilation = Engine::default().emit_source(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let json = spar::emit::build_emit_json(
        compilation.result.as_ref().unwrap(),
        compilation.symbols.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(json["limit"]["value"], 7);
}

#[test]
fn function_calls_remain_invalid_in_struct_constants() {
    let source = "struct Limit { value: int; }; fn runtimeValue() -> int { return 7; }; const DEFAULT: Limit = Limit(value: runtimeValue());";
    assert!(diagnostics(source).contains("calls are not allowed in a const initializer"));
}

#[test]
fn cyclic_constructor_defaults_have_a_bounded_error() {
    let source = "struct Loop { value: Loop = Loop(); }; const DEFAULT: Loop = Loop();";
    assert!(diagnostics(source).contains("constant evaluation limit exceeded"));
}

#[test]
fn selected_import_of_const_struct_preserves_its_value() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("limits.spar"),
        "export struct Limit { value: int; }; export const DEFAULT: Limit = Limit(value: 7);",
    )
    .unwrap();
    let source = "use mod limits::{ DEFAULT }; fn main() -> int { return DEFAULT.value; };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}
