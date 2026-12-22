use std::path::Path;

use spar::package::{PackageKind, PackageManifest};

const MANIFEST_WITH_OVERRIDE: &str = r#"
var sparConfig: Record = {
    name: "my-app";
    version: "1.0.0";
    kind: "application";
    entry: "app/start.spar";
    dependencies: { http: "github:owner/http@1.4.0"; };
    overrides: { http: "path:../http"; };
};
"#;

#[test]
fn application_manifest_uses_explicit_entry_and_keeps_override_separate() {
    let manifest =
        PackageManifest::parse(MANIFEST_WITH_OVERRIDE, Path::new("SparManifest.spar")).unwrap();
    assert_eq!(manifest.name, "my-app");
    assert_eq!(manifest.kind, PackageKind::Application);
    assert_eq!(manifest.entry, Path::new("app/start.spar"));
    assert_eq!(manifest.dependencies["http"], "github:owner/http@1.4.0");
    assert_eq!(manifest.overrides["http"], "path:../http");
}

#[test]
fn conventional_entry_is_derived_from_kind_when_entry_is_omitted() {
    let src = r#"
        var sparConfig: Record = {
            name: "mylib";
            version: "0.1.0";
            kind: "library";
        };
    "#;
    let manifest = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap();
    assert_eq!(manifest.entry, Path::new("src/lib.spar"));

    let src = r#"
        var sparConfig: Record = {
            name: "myconfig";
            version: "0.1.0";
            kind: "config";
        };
    "#;
    let manifest = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap();
    assert_eq!(manifest.entry, Path::new("src/config.spar"));
}

#[test]
fn manifest_rejects_dynamic_bootstrap_dependencies() {
    let source = r#"
    var sparConfig: Record = {
        name: "x";
        version: "1.0.0";
        kind: "config";
        dependencies: { http: "github:owner/http@1.0.0${suffix}"; };
    };
    "#;
    let error = PackageManifest::parse(source, Path::new("SparManifest.spar"))
        .expect_err("bootstrap dependencies must be static");
    assert!(error.to_string().contains("literal"), "{error}");
}

#[test]
fn manifest_accepts_helper_declarations_during_static_metadata_inspection() {
    let source = r#"
    fn helper() -> int { return 1; };
    var sparConfig: Record = {
        name: "x";
        version: "1.0.0";
        kind: "config";
    };
    "#;
    let manifest = PackageManifest::parse(source, Path::new("SparManifest.spar")).unwrap();
    assert_eq!(manifest.name, "x");
}

#[test]
fn missing_required_package_fields_are_reported() {
    let error = PackageManifest::parse(
        r#"var sparConfig: Record = { name: "x"; };"#,
        Path::new("SparManifest.spar"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("version"), "{error}");
}

#[test]
fn invalid_semver_version_is_reported() {
    let src = r#"
        var sparConfig: Record = {
            name: "x";
            version: "not-a-version";
            kind: "config";
        };
    "#;
    let error = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap_err();
    assert!(error.to_string().contains("SemVer"), "{error}");
}

#[test]
fn invalid_kind_is_reported() {
    let src = r#"
        var sparConfig: Record = {
            name: "x";
            version: "1.0.0";
            kind: "daemon";
        };
    "#;
    let error = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap_err();
    assert!(error.to_string().contains("kind"), "{error}");
}

#[test]
fn override_naming_an_undeclared_dependency_is_rejected() {
    let src = r#"
        var sparConfig: Record = {
            name: "x";
            version: "1.0.0";
            kind: "config";
            overrides: { http: "path:../http"; };
        };
    "#;
    let error = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap_err();
    assert!(error.to_string().contains("http"), "{error}");
}

#[test]
fn invalid_dependency_request_syntax_is_reported_at_parse_time() {
    let src = r#"
        var sparConfig: Record = {
            name: "x";
            version: "1.0.0";
            kind: "config";
            dependencies: { http: "not-a-valid-request"; };
        };
    "#;
    let error = PackageManifest::parse(src, Path::new("SparManifest.spar")).unwrap_err();
    assert!(
        error.to_string().contains("invalid dependency request"),
        "{error}"
    );
}

#[test]
fn std_dependency_alias_is_reserved() {
    let source = r#"
        var sparConfig: Record = {
            name: "app";
            version: "1.0.0";
            kind: "application";
            dependencies: { std: "path:../std"; };
        };
    "#;
    let error = PackageManifest::parse(source, Path::new("SparManifest.spar")).unwrap_err();
    assert!(error.to_string().contains("reserved"), "{error}");
    assert!(error.to_string().contains("std"), "{error}");
}

#[test]
fn record_manifest_preserves_nested_custom_configuration() {
    let source = r#"var sparConfig: Record = {
        name: "wakanda";
        version: "0.1.0";
        kind: "application";
        dependencies: { utilities: "path:../utilities"; };
        metadata: { description: "Wakanda"; tags: ["demo", "app"]; };
        tools: { generator: { output: "generated"; }; };
        analytics: { enabled: true; sampleRate: 0.5; };
    };"#;
    let path = Path::new("SparManifest.spar");
    let manifest = PackageManifest::parse(source, path).unwrap();
    assert_eq!(manifest.dependencies["utilities"], "path:../utilities");
    let rendered = manifest.render();
    assert!(rendered.contains("description"), "{rendered}");
    assert!(rendered.contains("generator"), "{rendered}");
    let again = PackageManifest::parse(&rendered, path).unwrap();
    assert!(again.config.contains_key("metadata"));
    assert!(again.config.contains_key("tools"));
    assert!(again.config.contains_key("analytics"));
}

#[test]
fn record_manifest_rejects_unknown_core_fields_and_dynamic_dependencies() {
    let path = Path::new("SparManifest.spar");
    for source in [
        r#"var sparConfig: Record = { name: "app"; version: "1.0.0"; kind: "application"; versoin: "2.0.0"; };"#,
        r#"var sparConfig: Record = { name: "app"; version: "1.0.0"; kind: "application"; dependencies: { util: getEnvOr(key:"DEP", fallback:"path:../util"); }; };"#,
    ] {
        assert!(PackageManifest::parse(source, path).is_err(), "{source}");
    }
}

#[test]
fn old_section_manifest_is_rejected_with_record_migration_hint() {
    let error = PackageManifest::parse(
        "struct Package { name: string = \"old\"; version: string = \"1.0.0\"; kind: string = \"library\"; };",
        Path::new("SparManifest.spar"),
    ).unwrap_err();
    assert!(
        error.to_string().contains("var sparConfig: Record"),
        "{error}"
    );
}

#[test]
fn manifest_environment_is_late_typed_and_not_part_of_lock_identity() {
    let source = r#"var sparConfig: Record = {
        name: "app"; version: "1.0.0"; kind: "application";
        dependencies: { util: "path:../util"; };
        env: { PORT: getEnvOr(key:"PORT", fallback:3000); MODE: getEnvOr(key:"MODE", fallback:"dev"); };
    };"#;
    let manifest = PackageManifest::parse(source, Path::new("SparManifest.spar")).unwrap();
    let default = manifest.resolved_env_with(|_| None).unwrap();
    assert_eq!(default["PORT"], spar::evaluator::ConfigValue::Int(3000));
    let overridden = manifest
        .resolved_env_with(|key| match key {
            "PORT" => Some("8080".into()),
            "MODE" => Some("prod".into()),
            _ => None,
        })
        .unwrap();
    assert_eq!(overridden["PORT"], spar::evaluator::ConfigValue::Int(8080));
    assert_eq!(
        overridden["MODE"],
        spar::evaluator::ConfigValue::Str("prod".into())
    );
    let error = manifest
        .resolved_env_with(|key| (key == "PORT").then(|| "secret-invalid".into()))
        .unwrap_err();
    assert!(error.to_string().contains("PORT"));
    assert!(!error.to_string().contains("secret-invalid"));
    assert_eq!(manifest.dependencies["util"], "path:../util");
}
