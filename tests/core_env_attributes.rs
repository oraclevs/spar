use spar::formatter::format_source;
use spar::Engine;

#[test]
fn load_env_and_no_env_have_distinct_runtime_effects() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(".env"), "SPAR_CORE_ENV_FILE=loaded\n").unwrap();
    let engine = Engine::default().with_base_dir(directory.path());
    let loaded = engine
        .execute_source("#![LoadEnv]\nuse pkg std::env::getOr;\nfn main() -> int { if getOr(name: \"SPAR_CORE_ENV_FILE\", fallback: \"missing\") == \"loaded\" { return 1; } return 0; };")
        .unwrap();
    assert_eq!(loaded.exit_status, 1);

    std::env::set_var("SPAR_CORE_NO_ENV_TEST_9327", "ambient");
    let isolated = engine
        .execute_source("#![no_env]\nuse pkg std::env::getOr;\nfn main() -> int { if getOr(name: \"SPAR_CORE_NO_ENV_TEST_9327\", fallback: \"missing\") == \"missing\" { return 1; } return 0; };")
        .unwrap();
    std::env::remove_var("SPAR_CORE_NO_ENV_TEST_9327");
    assert_eq!(isolated.exit_status, 1);
}

#[test]
fn file_attribute_conflicts_and_legacy_pragma_are_rejected() {
    for (source, message) in [
        ("#![no_env]\n#![LoadEnv]", "conflicting"),
        ("#![LoadEnv]\n#![LoadEnv]", "duplicate"),
        ("@LoadEnv", "was removed"),
        (
            "#![LoadEnv(path:\"../secrets\")]",
            "inside the source directory",
        ),
    ] {
        let errors = Engine::default().emit_source(source).errors;
        assert!(!errors.is_empty(), "{source}");
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains(message)),
            "{source}: {errors:#?}"
        );
    }
}

#[test]
fn file_attributes_format_idempotently() {
    for source in [
        "#![no_env]\nfn main() -> int { return 0; };",
        "#![LoadEnv(path:\".env.local\")]\nfn main() -> int { return 0; };",
    ] {
        let formatted = format_source(source).unwrap();
        assert_eq!(format_source(&formatted).unwrap(), formatted);
    }
}
