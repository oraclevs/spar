use std::collections::BTreeMap;
use std::fs;

use spar::formatter::format_source;
use spar::package::{
    LockedPackage, LockedSource, Lockfile, ModuleLocator, PackageStore, StorePaths,
};
use spar::{CompileOptions, Compiler, Engine};

#[test]
fn canonical_import_examples_compile() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        "export struct User { name: string; };",
    )
    .unwrap();
    fs::write(
        root.path().join("utils.spar"),
        "export function sortFiles() -> int { return 1; }; export function groupFiles() -> int { return 2; };",
    )
    .unwrap();
    let http = root.path().join("http");
    let jet = root.path().join("jet");
    fs::create_dir_all(&http).unwrap();
    fs::create_dir_all(&jet).unwrap();
    fs::write(http.join("lib.spar"), "export struct Client { id: int; };").unwrap();
    fs::write(
        jet.join("lib.spar"),
        "export var speed: int = 3; var secret: int = 9;",
    )
    .unwrap();

    let mut lockfile = Lockfile::default();
    for (alias, path) in [("http", &http), ("jet", &jet)] {
        let id = format!("{alias}-v1");
        lockfile.root.insert(alias.into(), id.clone());
        lockfile.packages.insert(
            id,
            LockedPackage {
                name: alias.into(),
                version: "1.0.0".into(),
                source: LockedSource::Path {
                    path: path.to_string_lossy().into_owned(),
                },
                integrity: None,
                entry: "lib.spar".into(),
                dependencies: BTreeMap::new(),
            },
        );
    }
    let store = PackageStore::new(StorePaths::new(
        root.path().join("data"),
        root.path().join("cache"),
    ));
    let source = r#"
use pkg std::fs::{readText, writeText};
use pkg std::path::join;
use pkg http::Client;
use pkg jet::*;
use mod models as md;
use mod utils::{sortFiles, groupFiles as gp};
use mod models::User;
function main() -> int {
    var local: User = User(name: "a");
    var alias: md::User = md::User(name: "b");
    var remote: Client = Client(id: 1);
    var path: string = join(left: "a", right: "b");
    writeText(path: path, content: readText(path: path));
    return speed + sortFiles() + gp() + remote.id + local.name.length() + alias.name.length();
};
"#;
    let compilation = Compiler::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        locator: Some(ModuleLocator::for_root(lockfile, store)),
        evaluate: false,
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
}

#[test]
fn imported_namespace_resolves_in_types_and_calls() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        "export struct User { age: int; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod models as md; function main() -> int { var user: md::User = md::User(age: 7); return user.age; };",
        )
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn grouped_alias_conflict_and_private_member_are_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("first.spar"),
        "function visible() -> int { return 1; }; private function hidden() -> int { return 2; };",
    )
    .unwrap();
    fs::write(
        root.path().join("second.spar"),
        "function visible() -> int { return 3; };",
    )
    .unwrap();
    for source in [
        "use mod first::{visible as item}; use mod second::{visible as item};",
        "use mod first::hidden;",
    ] {
        let errors = Engine::default()
            .with_base_dir(root.path())
            .check_source(source)
            .unwrap_err();
        assert!(!errors.is_empty(), "{source}");
    }
}

#[test]
fn wildcard_import_exposes_only_exported_members() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("library.spar"),
        "export function visible() -> int { return 7; }; var secret: int = 99;",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let result = engine
        .execute_source("use mod library::*; function main() -> int { return visible(); };")
        .unwrap();
    assert_eq!(result.exit_status, 7);
    let errors = engine
        .check_source("use mod library::*; function main() -> int { return secret; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("secret")),
        "{errors:#?}"
    );
}

#[test]
fn module_cycle_and_missing_module_are_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("first.spar"), "use mod second as s;").unwrap();
    fs::write(root.path().join("second.spar"), "use mod first as f;").unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let cycle = engine.check_source("use mod first as f;").unwrap_err();
    assert!(
        cycle
            .iter()
            .any(|error| error.to_string().contains("import cycle detected")),
        "{cycle:#?}"
    );
    assert!(engine.check_source("use mod absent as a;").is_err());
}

#[test]
fn canonical_use_format_is_idempotent() {
    let source =
        "use pkg std::fs::{readText,writeText};\nuse mod models as md;\nuse mod models::*;\n";
    let formatted = format_source(source).unwrap();
    assert_eq!(format_source(&formatted).unwrap(), formatted);
    assert!(formatted.contains("use pkg std::fs::"), "{formatted}");
    assert!(formatted.contains("use mod models as md;"), "{formatted}");
}

#[test]
fn local_import_uses_spar_suffix_even_when_extensionless_file_exists() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("choice"),
        "function answer() -> int { return 1; };",
    )
    .unwrap();
    fs::write(
        root.path().join("choice.spar"),
        "export function answer() -> int { return 7; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source("use mod choice::answer; function main() -> int { return answer(); };")
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn nested_local_module_path_resolves_without_intermediate_files() {
    let root = tempfile::tempdir().unwrap();
    let source_root = root.path().join("src");
    fs::create_dir_all(source_root.join("services/users/handlers")).unwrap();
    fs::write(
        source_root.join("services/users/handlers/create.spar"),
        "export function answer() -> int { return 42; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(&source_root)
        .execute_source(
            "use mod services::users::handlers::create; function main() -> int { return create::answer(); };",
        )
        .unwrap();
    assert_eq!(result.exit_status, 42);
}

#[test]
fn nested_importer_uses_entry_source_root() {
    let root = tempfile::tempdir().unwrap();
    let source_root = root.path().join("src");
    fs::create_dir_all(source_root.join("controllers")).unwrap();
    fs::create_dir_all(source_root.join("services")).unwrap();
    fs::write(
        source_root.join("controllers/db.spar"),
        "export function answer() -> int { return 42; };",
    )
    .unwrap();
    fs::write(
        source_root.join("services/worker.spar"),
        "use mod controllers::db; export function run() -> int { return db::answer(); };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(&source_root)
        .execute_source(
            "use mod services::worker; function main() -> int { return worker::run(); };",
        )
        .unwrap();
    assert_eq!(result.exit_status, 42);
}

#[test]
fn app_self_super_and_source_root_imports_use_distinct_roots() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src/controllers")).unwrap();
    fs::create_dir_all(root.path().join("shared")).unwrap();
    fs::write(root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; entry: \"src/entry.spar\"; };").unwrap();
    fs::write(
        root.path().join("shared/config.spar"),
        "export function value() -> int { return 2; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/main.spar"),
        "export function value() -> int { return 3; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/controllers/helpers.spar"),
        "export function value() -> int { return 5; };",
    )
    .unwrap();
    fs::write(root.path().join("src/controllers/db.spar"),
        "use mod self::helpers; use mod super::main; use mod app::shared::config as cfg; export function value() -> int { return helpers::value() + main::value() + cfg::value(); };").unwrap();
    let result = Engine::default().with_base_dir(root.path().join("src")).execute_source(
        "use mod app::shared::config; use mod app::src::controllers::db as database; use mod controllers::db; function main() -> int { return config::value() + database::value() + db::value(); };"
    ).unwrap();
    assert_eq!(result.exit_status, 22);
}

#[test]
fn rooted_group_alias_and_wildcard_respect_visibility() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src/controllers")).unwrap();
    fs::create_dir(root.path().join("shared")).unwrap();
    fs::write(
        root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; };",
    )
    .unwrap();
    fs::write(
        root.path().join("shared/config.spar"),
        "export function first() -> int { return 2; }; export function second() -> int { return 3; }; private function secret() -> int { return 99; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path().join("src/controllers"));
    let result = engine
        .execute_source("use mod app::shared::config::{first as one, second}; function main() -> int { return one() + second(); };")
        .unwrap();
    assert_eq!(result.exit_status, 5);
    let result = engine
        .execute_source("use mod app::shared::config::*; function main() -> int { return first() + second(); };")
        .unwrap();
    assert_eq!(result.exit_status, 5);
    let errors = engine
        .check_source(
            "use mod app::shared::config::*; function main() -> int { return secret(); };",
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("secret")),
        "{errors:#?}"
    );
}

#[test]
fn super_cannot_leave_project_root() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("src/controllers")).unwrap();
    fs::write(
        root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; };",
    )
    .unwrap();
    fs::write(
        root.path().join("src/controllers/db.spar"),
        "use mod super::super::super::secret;",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path().join("src"))
        .check_source("use mod controllers::db;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("escapes")),
        "{errors:#?}"
    );
}

#[test]
fn local_module_and_symbol_collision_is_ambiguous() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("controllers")).unwrap();
    fs::write(
        root.path().join("controllers.spar"),
        "function db() -> int { return 1; };",
    )
    .unwrap();
    fs::write(
        root.path().join("controllers/db.spar"),
        "function answer() -> int { return 2; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source("use mod controllers::db;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("ambiguous")),
        "{errors:#?}"
    );
}

#[test]
fn selective_import_carries_private_called_helper() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("net.spar"), "fn helper(x: int) -> int { return x + 1; };\nexport fn publicFn(x: int) -> int { return helper(x: x); };\n").unwrap();
    let main = root.path().join("main.spar");
    let source = "use mod net::{ publicFn };\nfn main() -> int { return publicFn(x: 3); };\n";
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source);
    assert!(result.is_ok(), "{result:#?}");
    assert_eq!(result.unwrap().exit_status, 4);
    let compilation = Compiler::new(CompileOptions::for_path(&main)).compile(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
}

#[test]
fn old_import_syntax_has_migration_diagnostic() {
    let error = Engine::default()
        .check_source("import \"models.spar\" as md;")
        .unwrap_err()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(error.contains("use mod"), "{error}");
}

#[test]
fn old_str_type_has_migration_diagnostic() {
    let errors = Engine::default()
        .check_source("var value: str = \"old\";")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("use `string`")),
        "{errors:#?}"
    );
}

#[cfg(unix)]
#[test]
fn local_module_symlink_cannot_escape_source_directory() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(
        outside.path().join("secret.spar"),
        "export var token: int = 1;",
    )
    .unwrap();
    symlink(
        outside.path().join("secret.spar"),
        root.path().join("secret.spar"),
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source("use mod secret as s;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("escapes its source directory")),
        "{errors:#?}"
    );
}

#[cfg(unix)]
#[test]
fn app_import_rejects_intermediate_directory_symlink_escape() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(
        root.path().join("SparManifest.spar"),
        "var sparConfig: Record = { name: \"app\"; version: \"1.0.0\"; kind: \"application\"; };",
    )
    .unwrap();
    fs::write(
        outside.path().join("config.spar"),
        "function secret() -> int { return 7; };",
    )
    .unwrap();
    symlink(outside.path(), root.path().join("shared")).unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path().join("src"))
        .check_source("use mod app::shared::config;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("escapes")),
        "{errors:#?}"
    );
}
