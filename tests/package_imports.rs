use std::collections::BTreeMap;
use std::fs;

use spar::package::{
    LockedPackage, LockedSource, Lockfile, ModuleLocator, PackageStore, StorePaths,
};
use spar::{CompileOptions, Compiler};

/// Builds a store containing one package ("http", exporting `port`) and
/// the `Lockfile`/`ModuleLocator` a root project would use to depend on
/// it by the bare alias "http".
fn http_dependency_fixture(
    store_root: &std::path::Path,
) -> (Lockfile, PackageStore, ModuleLocator) {
    let store = PackageStore::new(StorePaths::new(
        store_root.join("data"),
        store_root.join("cache"),
    ));

    let http_source = tempfile::tempdir().unwrap();
    fs::write(
        http_source.path().join("lib.spar"),
        "export var port: int = 8080;\nexport function get(path: string) -> string { return path; };\n",
    )
    .unwrap();
    fs::write(
        http_source.path().join("fs.spar"),
        "export function readName() -> string { return \"package-submodule\"; };\n",
    )
    .unwrap();
    store
        .materialize("github-owner-http-abc123", http_source.path())
        .unwrap();

    let mut lockfile = Lockfile::default();
    lockfile
        .root
        .insert("http".to_string(), "github-owner-http-abc123".to_string());
    lockfile.packages.insert(
        "github-owner-http-abc123".to_string(),
        LockedPackage {
            name: "http".into(),
            version: "1.4.0".into(),
            source: LockedSource::Github {
                owner: "owner".into(),
                repo: "http".into(),
                revision: "abc123abc123abc123abc123abc123abc123abcd".into(),
            },
            integrity: Some(
                store
                    .read_integrity(&store.snapshot_path("github-owner-http-abc123"))
                    .unwrap(),
            ),
            entry: "lib.spar".into(),
            dependencies: BTreeMap::new(),
        },
    );

    let locator = ModuleLocator::for_root(lockfile.clone(), store.clone());
    (lockfile, store, locator)
}

#[test]
fn filesystem_like_import_keeps_current_relative_resolution() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("shared.spar"),
        "export var value: int = 7;\n",
    )
    .unwrap();
    // A ModuleLocator is configured, but the import string still looks
    // like a filesystem path, so it must never consult the locator.
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use mod shared as shared;\nexport var value: int = shared.value;\n");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["value"],
        spar::ConfigValue::Int(7)
    );
}

#[test]
fn normal_import_does_not_fall_back_to_a_package_dependency() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());

    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use mod http as http;\nexport var port: int = http::port;\n");

    assert!(!compilation.errors.is_empty());
    assert!(compilation
        .errors
        .iter()
        .any(|error| error.to_string().contains("cannot find import file 'http'")));
}

#[test]
fn normal_selective_import_does_not_fall_back_to_a_package_dependency() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());

    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use mod http::{ get };\nexport var routed: string = get(path: \"/x\");\n");

    assert!(!compilation.errors.is_empty());
    assert!(compilation
        .errors
        .iter()
        .any(|error| error.to_string().contains("cannot find import file 'http'")));
}

#[test]
fn explicit_package_import_loads_dependency_entry() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());

    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http::{ get };\nexport var routed: string = get(path: \"/pkg\");\n");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["routed"],
        spar::ConfigValue::Str("/pkg".to_string())
    );
}

#[test]
fn explicit_package_submodule_import_resolves_relative_to_entry_directory() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());

    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http::fs::{ readName };\nexport var name: string = readName();\n");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["name"],
        spar::ConfigValue::Str("package-submodule".to_string())
    );
}

#[test]
fn extensionless_local_import_appends_spar_extension() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("shared.spar"),
        "export var value: int = 11;\n",
    )
    .unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("use mod shared::{ value };\nexport var copied: int = value;\n");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["copied"],
        spar::ConfigValue::Int(11)
    );
}

#[test]
fn bare_import_with_no_locator_fails_as_a_missing_file_not_a_panic() {
    let temp = tempfile::tempdir().unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("use mod http as http;\nexport var port: int = http::port;\n");

    assert!(!compilation.errors.is_empty());
    assert!(compilation
        .errors
        .iter()
        .any(|e| e.to_string().contains("cannot find import file")));
}

#[test]
fn missing_store_snapshot_is_a_clear_diagnostic_not_a_panic() {
    let temp = tempfile::tempdir().unwrap();
    // Lockfile references a package the store was never told to
    // materialize (simulates "checked out the lockfile but never ran
    // `spar install`").
    let store = PackageStore::new(StorePaths::new(
        temp.path().join("data"),
        temp.path().join("cache"),
    ));
    let mut lockfile = Lockfile::default();
    lockfile
        .root
        .insert("http".to_string(), "github-owner-http-missing".to_string());
    lockfile.packages.insert(
        "github-owner-http-missing".to_string(),
        LockedPackage {
            name: "http".into(),
            version: "1.4.0".into(),
            source: LockedSource::Github {
                owner: "owner".into(),
                repo: "http".into(),
                revision: "0000000000000000000000000000000000000000".into(),
            },
            integrity: None,
            entry: "lib.spar".into(),
            dependencies: BTreeMap::new(),
        },
    );
    let locator = ModuleLocator::for_root(lockfile, store);

    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http as http;\nexport var port: int = http::port;\n");

    assert!(!compilation.errors.is_empty());
    assert!(compilation
        .errors
        .iter()
        .any(|e| e.to_string().contains("cannot find import file")));
}

#[test]
fn package_imports_inside_dependencies_use_that_dependencies_lock_edges() {
    let temp = tempfile::tempdir().unwrap();
    let store = PackageStore::new(StorePaths::new(
        temp.path().join("data"),
        temp.path().join("cache"),
    ));

    let json_source = tempfile::tempdir().unwrap();
    fs::write(
        json_source.path().join("lib.spar"),
        "export var name: string = \"json-from-transitive-package\";\n",
    )
    .unwrap();
    store
        .materialize("github-owner-json-def456", json_source.path())
        .unwrap();

    let http_source = tempfile::tempdir().unwrap();
    fs::write(
        http_source.path().join("lib.spar"),
        concat!(
            "use pkg json as json;\n",
            "export var dependencyName: string = json::name;\n",
        ),
    )
    .unwrap();
    store
        .materialize("github-owner-http-abc123", http_source.path())
        .unwrap();

    let mut lockfile = Lockfile::default();
    lockfile
        .root
        .insert("http".to_string(), "github-owner-http-abc123".to_string());
    lockfile.packages.insert(
        "github-owner-http-abc123".to_string(),
        LockedPackage {
            name: "http".into(),
            version: "1.4.0".into(),
            source: LockedSource::Github {
                owner: "owner".into(),
                repo: "http".into(),
                revision: "abc123abc123abc123abc123abc123abc123abcd".into(),
            },
            integrity: Some(
                store
                    .read_integrity(&store.snapshot_path("github-owner-http-abc123"))
                    .unwrap(),
            ),
            entry: "lib.spar".into(),
            dependencies: BTreeMap::from([(
                "json".to_string(),
                "github-owner-json-def456".to_string(),
            )]),
        },
    );
    lockfile.packages.insert(
        "github-owner-json-def456".to_string(),
        LockedPackage {
            name: "json".into(),
            version: "2.0.0".into(),
            source: LockedSource::Github {
                owner: "owner".into(),
                repo: "json".into(),
                revision: "def456def456def456def456def456def456defa".into(),
            },
            integrity: Some(
                store
                    .read_integrity(&store.snapshot_path("github-owner-json-def456"))
                    .unwrap(),
            ),
            entry: "lib.spar".into(),
            dependencies: BTreeMap::new(),
        },
    );

    let locator = ModuleLocator::for_root(lockfile, store);
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http as http;\nexport var value: string = http::dependencyName;\n");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["value"],
        spar::ConfigValue::Str("json-from-transitive-package".to_string())
    );
}

#[test]
fn bundled_std_import_needs_no_manifest_or_lockfile() {
    let temp = tempfile::tempdir().unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("use pkg std::{ version }; export var v: string = version();");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["v"],
        spar::ConfigValue::Str("0.3.0".to_string())
    );
}

#[test]
fn bundled_std_submodule_resolves_without_lockfile() {
    let temp = tempfile::tempdir().unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile("use pkg std::fs::{ exists }; export var present: bool = exists(path: \"./definitely-not-present\");");

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["present"],
        spar::ConfigValue::Bool(false)
    );
}

#[test]
fn selective_struct_import_carries_public_impl_methods_but_hides_private_helpers() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("user.spar"),
        r#"
        export struct User { name: string = "Obi"; };
        impl User {
            export function displayName(self) -> string { return self.normalized(); };
            private function normalized(self) -> string { return self.name; };
        };
        "#,
    )
    .unwrap();

    let public_call = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(
        r#"
        use mod user::{ User };
        function main() -> string {
            var user = User();
            return user.displayName();
        };
        "#,
    );
    assert!(public_call.errors.is_empty(), "{:?}", public_call.errors);

    let private_call = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(
        r#"
        use mod user::{ User };
        function main() -> string {
            var user = User();
            return user.normalized();
        };
        "#,
    );
    assert!(
        private_call.errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("private") && message.contains("normalized")
        }),
        "{:?}",
        private_call.errors
    );
}

fn error_text(compilation: &spar::Compilation) -> String {
    compilation
        .errors
        .iter()
        .map(|error| format!("{error:?}"))
        .collect()
}

#[test]
fn engine_with_locator_resolves_package_imports() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let engine = spar::Engine::default()
        .with_base_dir(temp.path())
        .with_locator(locator);
    let compilation =
        engine.emit_source("use pkg http::{ get };\nvar x: string = get(path: \"a\");\n");
    assert!(
        !error_text(&compilation).contains("cannot resolve package import"),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn unknown_package_alias_hint_names_the_configured_command() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let engine = spar::Engine::default()
        .with_base_dir(temp.path())
        .with_locator(locator)
        .with_package_command("pkg");
    let compilation = engine.emit_source("use pkg nope::{ x };\n");
    let text = error_text(&compilation);
    assert!(text.contains("pkg add nope"), "{text}");
    assert!(!text.contains("spar install"), "{text}");
}

#[test]
fn default_package_command_is_spar() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let engine = spar::Engine::default()
        .with_base_dir(temp.path())
        .with_locator(locator);
    let compilation = engine.emit_source("use pkg nope::{ x };\n");
    let text = error_text(&compilation);
    assert!(text.contains("spar add nope"), "{text}");
}

#[test]
fn named_whole_local_import_supports_dot_call() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("helper.spar"),
        "export fn answer() -> int { return 42; };\n",
    )
    .unwrap();
    let result = spar::Engine::default()
        .with_base_dir(temp.path())
        .execute_source("use mod helper; fn main() -> int { return helper.answer(); };");
    assert_eq!(result.unwrap().exit_status, 42);
}

#[test]
fn named_whole_package_import_supports_dot_call() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http; export var routed: string = http.get(path: \"/pkg\");");
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["routed"],
        spar::ConfigValue::Str("/pkg".into())
    );
}

#[test]
fn named_import_formatting_preserves_dot_calls() {
    let source = "use mod helper;\nfn main() -> int { return helper.answer(); };\n";
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(formatted.contains("use mod helper;"), "{formatted}");
    assert!(formatted.contains("helper.answer()"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}

#[test]
fn named_package_submodule_uses_last_segment_as_alias() {
    let temp = tempfile::tempdir().unwrap();
    let (_lockfile, _store, locator) = http_dependency_fixture(temp.path());
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        locator: Some(locator),
        ..CompileOptions::default()
    })
    .compile("use pkg http::fs as fs; export var name: string = fs.readName();");
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["name"],
        spar::ConfigValue::Str("package-submodule".into())
    );
}

#[test]
fn named_import_dot_call_rejects_shadowing_local() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("helper.spar"),
        "fn answer() -> int { return 42; };",
    )
    .unwrap();
    let result = spar::Engine::default()
        .with_base_dir(temp.path())
        .check_source("use mod helper; fn main(helper: int) -> int { return helper.answer(); };");
    let errors = result.expect_err("shadowed import should fail");
    let text = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("shadows an imported module"), "{text}");
}

#[test]
fn repeated_selective_import_of_one_enum_is_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("types.spar"),
        "export enum Kind { One, Two }; export fn first() -> int { return 1; }; export fn second() -> int { return 2; };",
    ).unwrap();
    let source = r#"use mod types::{ Kind, first };
                    use mod types::{ Kind, second };
                    fn main() -> int { var kind: Kind = Kind::One; if kind != Kind::One { return 4; } return first() + second(); };"#;
    let result = spar::Engine::default()
        .with_base_dir(temp.path())
        .execute_source(source);
    assert_eq!(result.unwrap().exit_status, 3);
}

#[test]
fn distinct_imported_enums_with_the_same_name_still_collide() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("a.spar"), "export enum Kind { One };").unwrap();
    fs::write(temp.path().join("b.spar"), "export enum Kind { Two };").unwrap();
    let source = "use mod a::{ Kind }; use mod b::{ Kind };";
    let errors = spar::Engine::default()
        .with_base_dir(temp.path())
        .check_source(source)
        .expect_err("distinct enums collide");
    let text = errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("collides"), "{text}");
}
