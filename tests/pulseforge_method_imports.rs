use spar::Engine;
use std::fs;

fn run(provider: &str, caller: &str, expected: i32) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("contract.spar"), provider).unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(caller).unwrap();
    assert_eq!(engine.execute_source(caller).unwrap().exit_status, expected);
}

fn reject(provider: &str, caller: &str, diagnostic: &str) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("contract.spar"), provider).unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(caller)
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains(diagnostic)),
        "expected {diagnostic:?}, got {errors:#?}"
    );
}

const TRAIT_PROVIDER: &str = r#"
    export trait Value { fn value(self) -> int; };
    export struct Box { number: int; };
    impl Value for Box { fn value(self) -> int { return self.number; }; };
"#;

#[test]
fn namespace_import_exposes_trait_implementation_method() {
    run(
        TRAIT_PROVIDER,
        "use mod contract as contract; fn main() -> int { return contract::Box(number: 7).value(); };",
        7,
    );
}

#[test]
fn selective_trait_import_does_not_change_namespace_method_dispatch() {
    run(
        TRAIT_PROVIDER,
        "use mod contract as contract; use mod contract::{ Value }; fn probe<T: Value>(value: T) -> T { return value; }; fn main() -> int { return contract::Box(number: 7).value() - 7; };",
        0,
    );
}

#[test]
fn namespace_import_exposes_default_trait_method() {
    run(
        "export trait Value { fn value(self) -> int { return 7; }; }; export struct Box {}; impl Value for Box {};",
        "use mod contract as contract; fn main() -> int { return contract::Box().value(); };",
        7,
    );
}

#[test]
fn namespace_import_exposes_inherent_method() {
    run(
        "export struct Box { number: int; }; impl Box { export fn value(self) -> int { return self.number; }; };",
        "use mod contract as contract; fn main() -> int { return contract::Box(number: 7).value(); };",
        7,
    );
}

#[test]
fn namespace_import_exposes_associated_method() {
    run(
        "export struct Box { number: int; }; impl Box { export fn make() -> Box { return Box(number: 7); }; };",
        "use mod contract as contract; fn main() -> int { return contract::Box::make().number; };",
        7,
    );
}

#[test]
fn namespace_aliases_target_the_same_owner_without_method_collisions() {
    run(
        "export struct Box { number: int; }; impl Box { export fn value(self) -> int { return self.number; }; };",
        "use mod contract as left; use mod contract as right; fn main() -> int { return left::Box(number: 3).value() + right::Box(number: 4).value(); };",
        7,
    );
}

#[test]
fn imported_generic_owner_method_uses_provider_body() {
    run(
        "export struct Box<T> { value: T; }; impl<T> Box<T> { export fn read(self) -> T { return self.value; }; };",
        "use mod contract as contract; fn main() -> int { return int(value: contract::Box<i32>(value: 7i32).read()); };",
        7,
    );
}

#[test]
fn unrelated_same_name_types_do_not_share_methods() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("contract.spar"), "export struct Box { number: int; }; impl Box { export fn value(self) -> int { return self.number; }; };").unwrap();
    fs::write(root.path().join("other.spar"), "export struct Box { number: int; }; impl Box { export fn other(self) -> int { return self.number; }; };").unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let good = "use mod contract as left; use mod other as right; fn main() -> int { return left::Box(number: 3).value() + right::Box(number: 4).other(); };";
    engine.check_source(good).unwrap();
    assert_eq!(engine.execute_source(good).unwrap().exit_status, 7);
    let bad = "use mod contract as left; use mod other as right; fn main() -> int { return right::Box(number: 4).value(); };";
    let errors = engine.check_source(bad).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("has no method 'value'")),
        "{errors:#?}"
    );
}

#[test]
fn missing_imported_method_is_rejected() {
    reject(TRAIT_PROVIDER, "use mod contract as contract; fn main() -> int { return contract::Box(number: 7).missing(); };", "has no method 'missing'");
}

#[test]
fn private_imported_method_is_rejected() {
    reject(
        "export struct Box { number: int; }; impl Box { private fn secret(self) -> int { return self.number; }; };",
        "use mod contract as contract; fn main() -> int { return contract::Box(number: 7).secret(); };",
        "private to struct",
    );
}

#[test]
fn associated_method_requires_a_type_receiver() {
    reject(
        "export struct Box { number: int; }; impl Box { export fn make() -> Box { return Box(number: 7); }; };",
        "use mod contract as contract; fn main() -> int { return contract::Box(number: 7).make().number; };",
        "static method 'make'",
    );
}

#[test]
fn overlapping_imported_trait_bounds_keep_ambiguity_diagnostic() {
    reject(
        "export trait First { fn value(self) -> int; }; export trait Second { fn value(self) -> int; };",
        "use mod contract::{ First, Second }; fn read<T: First + Second>(value: T) -> int { return value.value(); };",
        "ambiguous",
    );
}

#[test]
fn imported_method_return_keeps_foreign_struct_fields() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        "export struct Inner { number: int; };",
    )
    .unwrap();
    fs::write(
        root.path().join("contract.spar"),
        "use mod models as md; export struct Box {}; impl Box { export fn make(self) -> md::Inner { return md::Inner(number: 7); }; };",
    )
    .unwrap();
    let source =
        "use mod contract as contract; fn main() -> int { return contract::Box().make().number; };";
    let engine = Engine::default().with_base_dir(root.path());
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}
