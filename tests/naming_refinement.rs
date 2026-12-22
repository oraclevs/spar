use std::fs;

use spar::package::{PACKAGE_LOCK_FILE, PACKAGE_MANIFEST_FILE};
use spar::{Engine, SparError};

fn expect_name_error(source: &str, message: &str, hint: &str) {
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| matches!(error,
            SparError::ResolveError { message: actual, hint: Some(actual_hint), .. }
                if actual.contains(message) && actual_hint == hint
        )),
        "expected {message:?} with {hint:?}, got {errors:#?}"
    );
}

#[test]
fn functions_methods_and_parameters_require_lower_camel_case() {
    expect_name_error(
        "fn read_value() -> int { return 1; };",
        "function name 'read_value' must be lowerCamelCase",
        "rename to 'readValue'",
    );
    expect_name_error(
        "fn readValue(input_value: int) -> int { return input_value; };",
        "param 'input_value' must be lowerCamelCase",
        "rename to 'inputValue'",
    );
    expect_name_error(
        "struct Box { value: int; }; impl Box { fn read_value(self) -> int { return self.value; }; };",
        "function name 'read_value' must be lowerCamelCase",
        "rename to 'readValue'",
    );
    expect_name_error(
        "trait ReadValue { fn read_value(self) -> int; };",
        "method name 'read_value' must be lowerCamelCase",
        "rename to 'readValue'",
    );
    expect_name_error(
        "fn main() -> int { var f = |input_value: int| input_value; return f(input_value: 1); };",
        "param 'input_value' must be lowerCamelCase",
        "rename to 'inputValue'",
    );
}

#[test]
fn top_level_and_local_variables_require_lower_camel_case() {
    expect_name_error(
        "var base_url: string = \"x\";",
        "variable 'base_url' must be lowerCamelCase",
        "rename to 'baseUrl'",
    );
    expect_name_error(
        "fn main() -> int { var base_url: int = 1; return base_url; };",
        "local variable 'base_url' must be lowerCamelCase",
        "rename to 'baseUrl'",
    );
    expect_name_error(
        "fn main() -> int { for current_value in [1] { return current_value; } return 0; };",
        "local variable 'current_value' must be lowerCamelCase",
        "rename to 'currentValue'",
    );
    expect_name_error(
        "fn main() -> int { return scope { var inner_value: int = 1; inner_value }; };",
        "local variable 'inner_value' must be lowerCamelCase",
        "rename to 'innerValue'",
    );
}

#[test]
fn approved_types_constants_and_legacy_fields_remain_valid() {
    let source = r#"
        struct ServerConfig { pool_size: int = 2; };
        trait ReadValue { fn readValue(self) -> int; };
        enum Mode { Ready, };
        const MAX_RETRIES: int = 3;
        const localLimit: int = 4;
        var serverConfig: ServerConfig = ServerConfig();
        fn main() -> int { return serverConfig.pool_size + MAX_RETRIES + localLimit; };
    "#;
    let checked = Engine::default().check_source(source);
    assert!(checked.is_ok(), "{checked:#?}");
}

#[test]
fn legacy_constant_names_produce_source_spanned_warnings() {
    let source = "const retryLimit: int = 3;\nfn main() -> int { const localCount: int = 2; return scope { const scopeValue: int = 4; retryLimit + localCount + scopeValue }; };";
    assert!(Engine::default().check_source(source).is_ok());
    let compilation = Engine::default().emit_source(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(compilation.warnings.len(), 3, "{:?}", compilation.warnings);
    for (name, hint) in [
        ("retryLimit", "RETRY_LIMIT"),
        ("localCount", "LOCAL_COUNT"),
        ("scopeValue", "SCOPE_VALUE"),
    ] {
        let warning = compilation
            .warnings
            .iter()
            .find(|warning| warning.message.contains(name))
            .expect("missing naming warning");
        assert_eq!(warning.hint, format!("rename to '{hint}'"));
        assert_eq!(&source[warning.span.start..warning.span.end], "const");
        assert_eq!(warning.span.file, 0);
    }
}

#[test]
fn comments_and_strings_do_not_produce_constant_warnings() {
    let source = "// const oldName: int = 1;\nvar note: string = \"const hiddenName: int = 2;\";\nconst MAX_VALUE: int = 3;\nfn main() -> int { return MAX_VALUE; };";
    let compilation = Engine::default().emit_source(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert!(
        compilation.warnings.is_empty(),
        "{:?}",
        compilation.warnings
    );
}

#[test]
fn naming_warning_survives_an_unrelated_resolve_error() {
    let compilation = Engine::default()
        .emit_source("const retryLimit: int = 3;\nfn main() -> int { return missingValue; };");
    assert!(!compilation.errors.is_empty());
    assert!(compilation
        .errors
        .iter()
        .any(|error| error.to_string().contains("missingValue")));
    assert_eq!(compilation.warnings.len(), 1);
    assert!(compilation.warnings[0].message.contains("retryLimit"));
}

#[test]
fn imported_constant_warning_points_to_its_source_file() {
    let root = tempfile::tempdir().unwrap();
    let library = root.path().join("legacy_values.spar");
    fs::write(&library, "export const legacyValue: int = 4;\n").unwrap();
    let compilation = Engine::default().with_base_dir(root.path()).emit_source(
        "use mod legacy_values::{legacyValue};\nfn main() -> int { return legacyValue; };",
    );
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let warning = compilation
        .warnings
        .iter()
        .find(|warning| warning.message.contains("legacyValue"))
        .expect("missing imported warning");
    assert_eq!(warning.hint, "rename to 'LEGACY_VALUE'");
    assert_ne!(warning.span.file, 0);
    let origin = spar::source_map::lookup(warning.span.file).unwrap();
    assert_eq!(std::path::Path::new(&origin.path), library.as_path());
}

#[test]
fn cli_check_reports_const_warnings_without_failing() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("legacy.spar");
    fs::write(
        &source,
        "const retryLimit: int = 3;\nvar sparOutput: Record = { retryLimit: retryLimit; };\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("check")
        .arg(&source)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("warning: constant 'retryLimit' should be ALL_UPPER_CASE"),
        "{stderr}"
    );
    assert!(stderr.contains("rename to 'RETRY_LIMIT'"), "{stderr}");
    assert!(stderr.contains(&source.display().to_string()), "{stderr}");
}

#[test]
fn cli_check_reports_const_warning_alongside_resolve_error() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("broken.spar");
    fs::write(
        &source,
        "const retryLimit: int = 3;\nfn main() -> int { return missingValue; };\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("check")
        .arg(&source)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("warning: constant 'retryLimit' should be ALL_UPPER_CASE"),
        "{stderr}"
    );
    assert!(stderr.contains("missingValue"), "{stderr}");
}

#[test]
fn cli_exec_reports_const_warning_and_preserves_exit_status() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("legacy.spar");
    fs::write(
        &source,
        "use pkg std::process::{ args };\nconst retryLimit: int = 3;\nfn main() -> int { return retryLimit + args().length(); };\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("exec")
        .arg(&source)
        .arg("one")
        .arg("two")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("warning: constant 'retryLimit' should be ALL_UPPER_CASE"),
        "{stderr}"
    );
    assert!(stderr.contains("rename to 'RETRY_LIMIT'"), "{stderr}");
    assert!(stderr.contains(&source.display().to_string()), "{stderr}");
}

#[test]
fn cli_exec_reports_const_warning_alongside_resolve_error() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("broken.spar");
    fs::write(
        &source,
        "const retryLimit: int = 3;\nfn main() -> int { return missingValue; };\n",
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .arg("exec")
        .arg(&source)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("warning: constant 'retryLimit' should be ALL_UPPER_CASE"),
        "{stderr}"
    );
    assert!(stderr.contains("missingValue"), "{stderr}");
}

#[test]
fn canonical_metadata_files_and_module_imports_remain_supported() {
    assert_eq!(PACKAGE_MANIFEST_FILE, "SparManifest.spar");
    assert_eq!(PACKAGE_LOCK_FILE, "SparLock.spar");

    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("value_helpers.spar"),
        "export fn readValue() -> int { return 7; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod value_helpers::{readValue}; use pkg std::path::join; fn main() -> int { if join(left: \"x\", right: \"y\") == \"x/y\" { return readValue(); } return 0; };",
        )
        .unwrap();
    assert_eq!(result.exit_status, 7);
}
