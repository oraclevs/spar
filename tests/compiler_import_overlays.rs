use spar::{CompileOptions, Engine};
use std::fs;

#[test]
fn overlay_reaches_selective_and_nested_namespace_imports_without_writing_disk() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider.spar");
    fs::write(&provider, "export fn score() -> int { return 1; };").unwrap();
    fs::write(
        root.path().join("middle.spar"),
        "use mod provider::{score}; export fn value() -> int { return score(); };",
    )
    .unwrap();
    let mut options = CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..CompileOptions::default()
    };
    options.import_overlays.insert(
        provider.canonicalize().unwrap(),
        "export fn score() -> int { return 9; };".into(),
    );
    let engine = Engine::new(options);
    let direct = "use mod provider::{score}; fn main() -> int { return score(); };";
    engine.check_source(direct).unwrap();
    assert_eq!(engine.execute_source(direct).unwrap().exit_status, 9);

    let nested = "use mod middle as m; fn main() -> int { return m::value(); };";
    engine.check_source(nested).unwrap();
    assert_eq!(engine.execute_source(nested).unwrap().exit_status, 9);
    assert_eq!(
        fs::read_to_string(provider).unwrap(),
        "export fn score() -> int { return 1; };"
    );
}

#[test]
fn overlay_changes_imported_type_metadata() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider.spar");
    fs::write(&provider, "export struct Gauge { value: int; };").unwrap();
    let source = "use mod provider as p; fn main() -> int { var g: p::Gauge = p::Gauge(value: 7); return g.value; };";
    let options = CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..CompileOptions::default()
    };
    Engine::new(options.clone()).check_source(source).unwrap();

    let mut overlay_options = options;
    overlay_options.import_overlays.insert(
        provider.canonicalize().unwrap(),
        "export struct Gauge { value: string; };".into(),
    );
    assert!(Engine::new(overlay_options).check_source(source).is_err());
}
