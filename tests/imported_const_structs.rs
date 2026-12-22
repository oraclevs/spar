use spar::Engine;
use std::fs;

#[test]
fn namespace_constant_struct_works_in_initializers_and_fixed_list_lengths() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("limits.spar"),
        "export struct Limit { value: int; }; export const DEFAULT: Limit = Limit(value: 7);",
    )
    .unwrap();
    let source = "use mod limits as lim; const X: int = lim::DEFAULT.value; fn main() -> int { var values: FixedList<int, lim::DEFAULT.value> = [1, 2, 3, 4, 5, 6, 7]; return X + values.length(); };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 14);
}

#[test]
fn private_namespace_constant_does_not_enter_const_evaluation() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("limits.spar"), "const SECRET: int = 7;").unwrap();
    let source = "use mod limits as lim; const X: int = lim::SECRET;";
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(source)
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("not exported")),
        "{errors:?}"
    );
}

#[test]
fn exported_constant_can_refer_to_another_modules_constant() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("limits.spar"),
        "export struct Limit { value: int; }; export const DEFAULT: Limit = Limit(value: 7);",
    )
    .unwrap();
    fs::write(
        root.path().join("policy.spar"),
        "use mod limits as lim; export const SIZE: int = lim::DEFAULT.value;",
    )
    .unwrap();
    let source = "use mod policy as p; const X: int = p::SIZE; fn main() -> int { return X; };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn imported_constant_struct_keeps_provider_identity() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("limits.spar"),
        "export struct Limit { value: int; }; export const DEFAULT: Limit = Limit(value: 7);",
    )
    .unwrap();
    let source = "use mod limits as lim; fn main() -> int { var value: Dynamic = lim::DEFAULT; if value.is<lim::Limit>() { return lim::DEFAULT.value; } return 0; };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}
