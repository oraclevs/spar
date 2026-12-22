use spar::Engine;

#[test]
fn selective_import_keeps_hidden_type_alias_dependency() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("model.spar"),
        "export typeDef Code = string | int; export struct Event { code: Code; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("rules.spar"),
        "use mod model::{ Event }; export trait Rule { fn accept(self, event: Event) -> int; }; export struct Sample {}; impl Rule for Sample { fn accept(self, event: Event) -> int { return 7; }; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod model::{ Event }; use mod rules::{ Sample }; fn main() -> int { return Sample().accept(event: Event(code: 7)); };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn hidden_type_alias_is_not_an_explicit_export() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("model.spar"),
        "export typeDef Code = string | int; export struct Event { code: Code; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("rules.spar"),
        "use mod model::{ Code, Event }; export struct Sample { event: Event; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod rules::{ Code };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("not exported")),
        "{errors:#?}"
    );
}

#[test]
fn namespace_return_uses_original_struct_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Inner { number: int; }; export struct Outer { inner: Inner; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod models::{ Inner }; export fn make() -> Inner { return Inner(number: 7); };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod models::{ Outer }; use mod provider as provider; fn main() -> int { var value: Outer = Outer(inner: provider::make()); return value.inner.number; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn same_named_structs_from_other_modules_stay_distinct() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Inner { number: int; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("other.spar"),
        "export struct Inner { number: int; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod other::{ Inner }; export fn make() -> Inner { return Inner(number: 7); };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod models::{ Inner }; use mod provider as provider; fn main() -> int { var value: Inner = provider::make(); return value.number; };")
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("declared as 'Inner' but assigned")),
        "{errors:#?}"
    );
}

#[test]
fn selective_alias_keeps_nominal_argument_without_importing_option() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Inner { number: int; }; export typeDef Maybe = Option<Inner>; export typeDef Index = Map<int, Inner>; export typeDef Outcome = Result<Inner, string>; export fn make() -> Maybe { return some(value: Inner(number: 7)); };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod models::{ Maybe, make }; fn main() -> int { var value: Maybe = make(); return value.unwrap().number; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
    engine
        .check_source("use mod models::{ Index, Outcome }; fn indexIdentity(index: Index) -> Index { return index; }; fn outcomeIdentity(outcome: Outcome) -> Outcome { return outcome; }; fn main() -> int { return 0; };")
        .unwrap();
}

#[test]
fn namespace_qualified_return_uses_source_origin() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Inner { number: int; }; export struct Outer { inner: Inner; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod models as md; export fn make() -> md::Inner { return md::Inner(number: 7); };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod models::{ Outer }; use mod provider as provider; fn main() -> int { var value: Outer = Outer(inner: provider::make()); return value.inner.number; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn namespace_qualified_return_exposes_fields_without_an_independent_import() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Inner { number: int; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod models as md; export fn make() -> md::Inner { return md::Inner(number: 7); };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source =
        "use mod provider as provider; fn main() -> int { return provider::make().number; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn namespace_return_retains_nested_source_scoped_field_types() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Leaf { number: int; }; export struct Inner { leaf: Leaf; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod models as md; export fn make() -> md::Inner { return md::Inner(leaf: md::Leaf(number: 7)); };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source =
        "use mod provider as provider; fn main() -> int { return provider::make().leaf.number; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn private_nominal_type_cannot_escape_in_exported_field() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "private struct Inner { number: int; }; export struct Outer { inner: Inner; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let errors = engine
        .check_source("use mod models::{ Outer };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("exposes private type 'Inner'")),
        "{errors:#?}"
    );
    let direct = engine
        .check_source("use mod models::{ Inner };")
        .unwrap_err();
    assert!(
        direct
            .iter()
            .any(|error| error.to_string().contains("not exported")),
        "{direct:#?}"
    );
    let namespace = engine
        .check_source("use mod models as models;")
        .unwrap_err();
    assert!(
        namespace
            .iter()
            .any(|error| error.to_string().contains("exposes private type 'Inner'")),
        "{namespace:#?}"
    );
}

#[test]
fn private_nominal_type_cannot_escape_in_public_function_return() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "private struct Inner { number: int; }; export fn make() -> Inner { return Inner(number: 7); };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod models as models;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("exposes private type 'Inner'")),
        "{errors:#?}"
    );
}

#[test]
fn private_nominal_type_cannot_escape_in_public_method_return() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "private struct Inner { number: int; }; export struct Outer {}; impl Outer { export fn make(self) -> Inner { return Inner(number: 7); }; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod models as models;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("exposes private type 'Inner'")),
        "{errors:#?}"
    );
}

#[test]
fn same_declaration_imported_twice_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("score.spar"),
        "export fn score(value: int) -> int { return value; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod score::{ score }; use mod score::{ score }; fn main() -> int { return score(value: 7); };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 7);
}

#[test]
fn namespace_function_can_return_exported_enum() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export enum Status { Ready, Failed }; export fn make() -> Status { return Status::Ready; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    let source = "use mod models as models; fn identity(value: models::Status) -> models::Status { return value; }; fn main() -> int { var status: models::Status = models::make(); identity(value: status); return 0; };";
    engine.check_source(source).unwrap();
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 0);
}

#[test]
fn same_named_functions_from_different_modules_collide() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("first.spar"),
        "export fn score(value: int) -> int { return value; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("second.spar"),
        "export fn score(value: string) -> int { return 0; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source(
            "use mod first::{ score }; use mod second::{ score }; fn main() -> int { return 0; };",
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("collides")),
        "{errors:#?}"
    );
}
