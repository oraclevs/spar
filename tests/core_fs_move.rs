use spar::Engine;

#[test]
fn public_move_preserves_both_files_on_collision() {
    let directory = tempfile::tempdir().unwrap();
    let from = directory.path().join("from");
    let to = directory.path().join("to");
    std::fs::write(&from, "source").unwrap();
    std::fs::write(&to, "target").unwrap();
    let source = format!(
        "use pkg std::fs::move; fn main() -> void {{ move(from: {}, to: {}); return; }};",
        serde_json::to_string(&from.to_string_lossy()).unwrap(),
        serde_json::to_string(&to.to_string_lossy()).unwrap(),
    );
    let errors = Engine::default().execute_source(&source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("cannot move")),
        "{errors:#?}"
    );
    assert_eq!(std::fs::read_to_string(&from).unwrap(), "source");
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "target");
}
