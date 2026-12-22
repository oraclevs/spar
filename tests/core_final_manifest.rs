use std::fs;
use std::path::Path;

use spar::package::PackageManifest;
use spar::{CompileOptions, Compiler, ConfigValue};

#[test]
fn bootstrap_reads_literals_without_running_helper_code() {
    let source = r#"
        fn failIfRun() -> string { return "unused"; };
        var sparConfig: Record = {
            name: "sample"; version: "1.0.0"; kind: "application";
            dependencies: { util: "path:../util"; };
            build: { mode: failIfRun(); };
        };
    "#;
    let manifest = PackageManifest::parse(source, Path::new("SparManifest.spar")).unwrap();
    assert_eq!(manifest.name, "sample");
    assert_eq!(manifest.dependencies["util"], "path:../util");
    assert!(manifest.config.contains_key("build"));
    let dynamic_name = source.replace("name: \"sample\"", "name: failIfRun()");
    assert!(PackageManifest::parse(&dynamic_name, Path::new("SparManifest.spar")).is_err());
}

#[test]
fn compiler_checks_manifest_imports_without_evaluating_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    fs::write(
        temp.path().join("helper.spar"),
        "export fn mode() -> string { return \"dev\"; };\n",
    )
    .unwrap();
    let source = r#"
        use mod helper as helper;
        var runtimeOnly: int = 1 / 0;
        var sparConfig: Record = {
            name: "sample"; version: "1.0.0"; kind: "application";
            build: { mode: helper::mode(); };
        };
    "#;
    let compilation = Compiler::new(CompileOptions::for_path(&path)).compile(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert!(compilation.result.is_none());
    assert!(compilation.imports.contains_key("helper"));
}

#[test]
fn dependency_write_preserves_executable_manifest_source() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    let original = r#"// keep this comment
fn mode() -> string { return "dev"; };
var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    build: { mode: mode(); };
};
"#;
    fs::write(&path, original).unwrap();
    let mut manifest = PackageManifest::parse(original, &path).unwrap();
    manifest
        .dependencies
        .insert("util".into(), "path:../util".into());
    manifest.write(&path).unwrap();
    let updated = fs::read_to_string(&path).unwrap();
    assert!(updated.contains("// keep this comment"));
    assert!(updated.contains("fn mode()"));
    assert!(updated.contains("mode: mode()"));
    assert!(updated.contains("util: \"path:../util\""));
    assert_eq!(
        PackageManifest::parse(&updated, &path)
            .unwrap()
            .dependencies,
        manifest.dependencies
    );

    manifest.dependencies.remove("util");
    manifest.write(&path).unwrap();
    let removed = fs::read_to_string(&path).unwrap();
    assert!(removed.contains("fn mode()"));
    assert!(removed.contains("mode: mode()"));
    assert!(!removed.contains("path:../util"));
}

#[test]
fn dependency_edits_keep_comments_inside_the_record() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    let source = r#"var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    dependencies: {
        // keep the reason for this dependency
        util: "path:../util"; // keep the review note
    };
};
"#;
    fs::write(&path, source).unwrap();
    let mut manifest = PackageManifest::parse(source, &path).unwrap();
    manifest
        .dependencies
        .insert("util".into(), "path:../util2".into());
    manifest.write(&path).unwrap();
    let updated = fs::read_to_string(&path).unwrap();
    assert!(updated.contains("// keep the reason for this dependency"));
    assert!(updated.contains("// keep the review note"));
    assert!(updated.contains("util: \"path:../util2\""));
    manifest.dependencies.remove("util");
    manifest.write(&path).unwrap();
    let removed = fs::read_to_string(&path).unwrap();
    assert!(removed.contains("// keep the reason for this dependency"));
    assert!(removed.contains("// keep the review note"));
    assert!(!removed.contains("path:../util2"));
}

#[test]
fn pure_configuration_evaluates_constants_only_on_explicit_request() {
    let source = r#"
        const mode: string = "dev";
        var sparConfig: Record = {
            name: "sample"; version: "1.0.0"; kind: "application";
            build: { mode: mode; };
        };
    "#;
    let path = Path::new("SparManifest.spar");
    let evaluated = PackageManifest::evaluate_pure_config(source, path).unwrap();
    let ConfigValue::Object(build) = &evaluated["build"] else {
        panic!("build should be a Record");
    };
    assert_eq!(build["mode"], ConfigValue::Str("dev".into()));

    let effectful = source.replace(
        "mode: mode;",
        "mode: getEnvOr(key: \"MODE\", fallback: \"dev\");",
    );
    assert!(PackageManifest::parse(&effectful, path).is_ok());
    assert!(PackageManifest::evaluate_pure_config(&effectful, path).is_err());
}

#[test]
fn lint_policy_is_static_and_has_one_level_per_rule() {
    let path = Path::new("SparManifest.spar");
    let base = r#"var sparConfig: Record = {
        name: "sample"; version: "1.0.0"; kind: "application";
        lints: { errors: { unusedImport: true; }; warnings: { unusedVariable: true; }; };
    };"#;
    assert!(PackageManifest::parse(base, path).is_ok());
    let policy = PackageManifest::parse(base, path)
        .unwrap()
        .lint_policy()
        .unwrap();
    assert_eq!(policy["unusedImport"], spar::lints::LintLevel::Deny);
    assert_eq!(policy["unusedVariable"], spar::lints::LintLevel::Warn);
    let duplicate = base.replace("unusedVariable: true", "unusedImport: true");
    assert!(PackageManifest::parse(&duplicate, path)
        .unwrap_err()
        .to_string()
        .contains("multiple levels"));
    let dynamic = base.replace("unusedImport: true", "unusedImport: chooseLevel()");
    assert!(PackageManifest::parse(&dynamic, path)
        .unwrap_err()
        .to_string()
        .contains("literal bool"));
    let unknown = base.replace("unusedImport: true", "madeUpRule: true");
    assert!(PackageManifest::parse(&unknown, path)
        .unwrap_err()
        .to_string()
        .contains("unknown lint rule"));
}

#[test]
fn compiler_checks_legacy_environment_intrinsic_and_keeps_late_lookup() {
    let path = Path::new("SparManifest.spar");
    let source = r#"var sparConfig: Record = {
        name: "sample"; version: "1.0.0"; kind: "application";
        env: { PORT: getEnvOr(key: "PORT", fallback: 3000); };
    };"#;
    let compilation = Compiler::new(CompileOptions::for_path(path)).compile(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert!(compilation.result.is_none());
    let manifest = PackageManifest::parse(source, path).unwrap();
    assert_eq!(
        manifest.resolved_env_with(|_| None).unwrap()["PORT"],
        ConfigValue::Int(3000)
    );
    assert_eq!(
        manifest
            .resolved_env_with(|name| (name == "PORT").then(|| "8080".into()))
            .unwrap()["PORT"],
        ConfigValue::Int(8080)
    );
    let malformed = source.replace("fallback: 3000", "fallback: unknown()");
    assert!(PackageManifest::parse(&malformed, path).is_err());
    let grouped = source.replace(
        "getEnvOr(key: \"PORT\", fallback: 3000)",
        "(getEnvOr(key: \"SPAR_MANIFEST_LEGACY_PORT_TEST\", fallback: 3000))",
    );
    let evaluated =
        PackageManifest::evaluate_controlled_config(&grouped, path, CompileOptions::for_path(path))
            .unwrap();
    assert!(evaluated
        .build_input_names
        .contains("SPAR_MANIFEST_LEGACY_PORT_TEST"));
}

#[test]
fn controlled_config_runs_helper_and_tracks_only_environment_input_names() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    let source = r#"
        use pkg std::env::getOr;
        fn mode() -> string { return getOr(name: "SPAR_MANIFEST_TEST_MODE", fallback: "development"); };
        var sparConfig: Record = {
            name: "sample"; version: "1.0.0"; kind: "application";
            env: { MODE: mode(); };
        };
    "#;
    let manifest = PackageManifest::parse(source, &path).unwrap();
    assert_eq!(manifest.name, "sample");
    let result =
        PackageManifest::evaluate_controlled_config(source, &path, CompileOptions::for_path(&path))
            .unwrap();
    let ConfigValue::Object(env) = &result.fields["env"] else {
        panic!("env must be a Record")
    };
    assert_eq!(env["MODE"], ConfigValue::Str("development".into()));
    assert!(result.build_input_names.contains("SPAR_MANIFEST_TEST_MODE"));
    assert!(!format!("{:?}", result.build_input_names).contains("development"));
}

#[test]
fn controlled_config_evaluates_imported_pure_helper() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    fs::write(
        temp.path().join("helper.spar"),
        "export fn mode() -> string { return \"imported\"; };\n",
    )
    .unwrap();
    let source = r#"use mod helper as helper;
var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    build: { mode: helper::mode(); };
};"#;
    let result =
        PackageManifest::evaluate_controlled_config(source, &path, CompileOptions::for_path(&path))
            .unwrap();
    let ConfigValue::Object(build) = &result.fields["build"] else {
        panic!("build must be a Record")
    };
    assert_eq!(build["mode"], ConfigValue::Str("imported".into()));
}

#[test]
fn controlled_config_denies_effects_but_static_bootstrap_remains_readable() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("SparManifest.spar");
    let source = r#"
        use pkg std::env::set;
        fn mutate() -> string { set(name: "SPAR_MANIFEST_FORBIDDEN", value: "yes"); return "bad"; };
        var sparConfig: Record = {
            name: "sample"; version: "1.0.0"; kind: "application";
            env: { MODE: mutate(); };
        };
    "#;
    assert!(PackageManifest::parse(source, &path).is_ok());
    let error =
        PackageManifest::evaluate_controlled_config(source, &path, CompileOptions::for_path(&path))
            .unwrap_err();
    assert!(
        error.to_string().contains("manifest capability denied"),
        "{error}"
    );
    assert!(std::env::var("SPAR_MANIFEST_FORBIDDEN").is_err());
}

#[test]
fn exec_uses_evaluated_manifest_environment() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("src")).unwrap();
    fs::write(
        temp.path().join("SparManifest.spar"),
        r#"use pkg std::env::getOr;
fn selectedMode() -> string { return getOr(name: "SPAR_MANIFEST_TEST_MODE", fallback: "development"); };
var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    env: { MODE: selectedMode(); };
};
"#,
    )
    .unwrap();
    fs::write(
        temp.path().join("src/main.spar"),
        r#"use pkg std::env::getOr;
fn main() -> int {
    if getOr(name: "MODE", fallback: "missing") == "configured" { return 0; }
    return 1;
};
"#,
    )
    .unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .current_dir(temp.path())
        .env("SPAR_MANIFEST_TEST_MODE", "configured")
        .arg("exec")
        .arg("src/main.spar")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
