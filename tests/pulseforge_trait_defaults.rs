use spar::Engine;
use std::fs;

#[test]
fn unused_namespace_import_with_trait_default_is_linted() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contract.spar"),
        "export trait Value { fn value(self) -> int { return 7; }; }; export struct Box {}; impl Value for Box {};",
    )
    .unwrap();
    let source = "use mod contract as contract; fn main() -> int { return 0; };";
    let engine = Engine::default().with_base_dir(root.path());
    let errors = engine.check_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("import `contract` is never used")),
        "{errors:#?}"
    );
}

#[test]
fn imported_module_executes_default_method_body() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contract.spar"),
        "export trait Value { fn value(self) -> int { return 7; }; }; export struct Box {}; impl Value for Box {}; export fn answer() -> int { return Box().value(); };",
    )
    .unwrap();
    let source = "use mod contract as contract; fn main() -> int { return contract::answer(); };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}
