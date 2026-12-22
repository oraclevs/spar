use spar::{formatter::format_source, CompileOptions, Compiler, Engine};

fn check_for_target(source: &str, target: &str) -> spar::Compilation {
    Compiler::new(CompileOptions {
        target_triple: Some(target.into()),
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source)
}

fn run_for_target(source: &str, target: &str) -> i32 {
    Engine::new(CompileOptions {
        target_triple: Some(target.into()),
        ..CompileOptions::default()
    })
    .execute_source(source)
    .unwrap()
    .exit_status
}

#[test]
fn cfg_selects_target_before_name_resolution_and_execution() {
    let source = r#"
        #[cfg(os:OsTypes::Linux)]
        fn platform() -> int { return 1; };
        #[cfg(os:OsTypes::Windows)]
        fn platform() -> int { return missingWindowsSymbol; };
        fn main() -> int { return platform(); };
    "#;
    assert_eq!(run_for_target(source, "x86_64-unknown-linux-gnu"), 1);
    let invalid_enabled = check_for_target(source, "x86_64-pc-windows-msvc");
    assert!(invalid_enabled
        .errors
        .iter()
        .any(|error| error.to_string().contains("missingWindowsSymbol")));
    let windows = source.replace("missingWindowsSymbol", "2");
    assert_eq!(run_for_target(&windows, "x86_64-pc-windows-msvc"), 2);
}

#[test]
fn cfg_unix_family_and_android_precedence() {
    let source = r#"
        #[cfg(os:OsTypes::Unix)]
        fn family() -> int { return 1; };
        #[cfg(os:OsTypes::Android)]
        fn exact() -> int { return 2; };
        #[cfg(os:OsTypes::Linux)]
        fn linuxOnly() -> int { return 3; };
        fn main() -> int { return family() + exact(); };
    "#;
    assert_eq!(run_for_target(source, "aarch64-linux-android"), 3);
    let compilation = check_for_target(source, "x86_64-unknown-linux-gnu");
    assert!(compilation
        .errors
        .iter()
        .any(|e| e.to_string().contains("exact")));
    let unix = "#[cfg(os:OsTypes::Unix)] fn main() -> int { return 4; };";
    assert_eq!(run_for_target(unix, "aarch64-apple-darwin"), 4);
    assert_eq!(run_for_target(unix, "x86_64-unknown-freebsd"), 4);
    assert!(check_for_target(unix, "x86_64-pc-windows-msvc")
        .errors
        .is_empty());
}

#[test]
fn cfg_rejects_invalid_options_and_formats_idempotently() {
    for (source, expected) in [
        (
            "#[cfg(os:\"Linux\")] fn x() -> int { return 1; };",
            "OsTypes",
        ),
        (
            "#[cfg(os:OsTypes::Missing)] fn x() -> int { return 1; };",
            "unknown OS",
        ),
        (
            "#[cfg(wrong:OsTypes::Linux)] fn x() -> int { return 1; };",
            "os",
        ),
        (
            "#[cfg(os:OsTypes::Linux, os:OsTypes::Windows)] fn x() -> int { return 1; };",
            "duplicate",
        ),
    ] {
        let errors = check_for_target(source, "x86_64-unknown-linux-gnu").errors;
        assert!(
            errors.iter().any(|e| e.to_string().contains(expected)),
            "{source}: {errors:#?}"
        );
    }
    let source = "#[cfg(os:OsTypes::Linux)] fn main() -> int { return 1; };";
    let formatted = format_source(source).unwrap();
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    let disabled_var =
        "#[cfg(os:OsTypes::Windows)] var wrong: int = missing; fn main() -> int { return 1; };";
    assert_eq!(run_for_target(disabled_var, "x86_64-unknown-linux-gnu"), 1);
}

#[test]
fn cfg_filters_imported_declarations_at_the_same_target() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("platform.spar"),
        "#[cfg(os:OsTypes::Linux)] export fn selected() -> int { return 7; }; #[cfg(os:OsTypes::Windows)] export fn selected() -> int { return 8; };",
    )
    .unwrap();
    let source = "use mod platform::selected; fn main() -> int { return selected(); };";
    for (target, expected) in [
        ("x86_64-unknown-linux-gnu", 7),
        ("x86_64-pc-windows-msvc", 8),
    ] {
        assert_eq!(
            Engine::new(CompileOptions {
                target_triple: Some(target.into()),
                base_dir: root.path().to_path_buf(),
                ..CompileOptions::default()
            })
            .execute_source(source)
            .unwrap()
            .exit_status,
            expected
        );
    }
}
