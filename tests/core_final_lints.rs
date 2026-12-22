use spar::{CompileOptions, Compiler};

fn lint(source: &str) -> spar::Compilation {
    Compiler::new(CompileOptions {
        evaluate: false,
        lint_enabled: true,
        ..CompileOptions::default()
    })
    .compile(source)
}

#[test]
fn library_compiler_enforces_strict_lints_by_default() {
    let compiled = Compiler::new(CompileOptions::default())
        .compile("fn main() -> int { var ignored: int = 1; return 0; };");
    assert!(
        compiled
            .errors
            .iter()
            .any(|error| error.to_string().contains("SPAR-L1001")),
        "{:?}",
        compiled.errors
    );
}

#[test]
fn duplicate_and_wildcard_match_arms_are_policy_controlled_lints() {
    let duplicate =
        lint("fn main() -> int { return match true { true => 1, true => 2, false => 0 }; };");
    assert!(duplicate.errors.is_empty(), "{:?}", duplicate.errors);
    assert!(duplicate.lints.iter().any(
        |lint| lint.rule == "unreachablePattern" && lint.level == spar::lints::LintLevel::Warn
    ));
    let wildcard = lint("fn main() -> int { return match true { _ => 1, true => 2 }; };");
    assert!(wildcard.errors.is_empty(), "{:?}", wildcard.errors);
    assert!(wildcard
        .lints
        .iter()
        .any(|lint| lint.rule == "unreachablePattern"));
    let denied = lint("#[deny(unreachablePattern)] fn main() -> int { return match true { true => 1, true => 2, false => 0 }; };");
    assert!(denied
        .errors
        .iter()
        .any(|error| error.to_string().contains("SPAR-L1011")));
    let allowed = lint("#[allow(unreachablePattern)] fn main() -> int { return match true { true => 1, true => 2, false => 0 }; };");
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
    assert!(!allowed
        .lints
        .iter()
        .any(|lint| lint.rule == "unreachablePattern"));
    let legacy = Compiler::new(CompileOptions {
        evaluate: false,
        lint_enabled: false,
        ..CompileOptions::default()
    })
    .compile("fn main() -> int { return match true { true => 1, true => 2, false => 0 }; };");
    assert!(legacy
        .errors
        .iter()
        .any(|error| error.to_string().contains("duplicate match arm")));
}

#[test]
fn deprecated_calls_methods_fields_and_structs_are_reported() {
    let source = r#"
        #[deprecated] fn old() -> int { return 1; };
        #[deprecated] struct Legacy { #[deprecated] value: int; };
        impl Legacy { #[deprecated] fn read(self) -> int { return self.value; }; };
        fn main() -> int { var item: Legacy = Legacy(value: old()); return item.read() + item.value; };
    "#;
    let result = lint(source);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        result
            .lints
            .iter()
            .filter(|lint| lint.rule == "deprecatedApi")
            .count()
            >= 4,
        "{:?}",
        result.lints
    );
    let denied = lint("#[deprecated] fn old() -> int { return 1; }; #[deny(deprecatedApi)] fn main() -> int { return old(); };");
    assert!(denied
        .errors
        .iter()
        .any(|error| error.to_string().contains("SPAR-L1012")));
    let allowed = lint("#[deprecated] fn old() -> int { return 1; }; #[allow(deprecatedApi)] fn main() -> int { return old(); };");
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
    assert!(!allowed
        .lints
        .iter()
        .any(|lint| lint.rule == "deprecatedApi"));
}

#[test]
fn deprecated_marker_rejects_invalid_targets_and_arguments() {
    let args = lint("#[deprecated(reason: \"old\")] fn old() -> int { return 1; };");
    assert!(args
        .errors
        .iter()
        .any(|error| error.to_string().contains("takes no arguments")));
    let target = lint("#[deprecated] var old: int = 1;");
    assert!(target
        .errors
        .iter()
        .any(|error| error.to_string().contains("only valid")));
}

#[test]
fn private_function_is_reported_only_without_semantic_callers() {
    let unused = lint("fn spare() -> int { return 1; }; fn main() -> int { return 0; };");
    assert!(
        unused
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedFunction" && lint.message.contains("spare")),
        "{:?}",
        unused.errors
    );
    let used = lint("fn helper() -> int { return 1; }; fn main() -> int { return helper(); };");
    assert!(used.errors.is_empty(), "{:?}", used.errors);
    assert!(
        !used
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedFunction" || lint.rule == "deadCode"),
        "{:?}",
        used.lints
    );
    let exported = lint("export fn libraryApi() -> int { return 1; };");
    assert!(exported.errors.is_empty(), "{:?}", exported.errors);
    assert!(!exported
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedFunction"));
    let shadowed = lint(
        "fn spare() -> int { return 9; }; fn main() -> int { var spare: int = 3; return spare; };",
    );
    assert!(shadowed.errors.is_empty(), "{:?}", shadowed.errors);
    assert!(shadowed
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedFunction" && lint.message.contains("spare")));
}

#[test]
fn unreachable_private_function_cycle_is_dead_code() {
    let result = lint("fn a() -> int { return b(); }; fn b() -> int { return a(); }; fn main() -> int { return 0; };");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        result
            .lints
            .iter()
            .filter(|lint| lint.rule == "deadCode")
            .count(),
        2,
        "{:?}",
        result.lints
    );
    assert!(!result
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedFunction"));
}

#[test]
fn declaration_expectations_are_checked_after_reachability() {
    let fulfilled = lint("#[expect(unusedFunction)] fn spare() -> int { return 1; }; fn main() -> int { return 0; };");
    assert!(fulfilled.errors.is_empty(), "{:?}", fulfilled.errors);
    assert!(
        !fulfilled
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedFunction"),
        "{:?}",
        fulfilled.lints
    );
    let stale = lint("#[expect(unusedFunction)] fn used() -> int { return 1; }; fn main() -> int { return used(); };");
    assert!(stale.errors.is_empty(), "{:?}", stale.errors);
    assert_eq!(
        stale
            .lints
            .iter()
            .filter(|lint| lint
                .message
                .contains("expected lint `unusedFunction` did not occur"))
            .count(),
        1,
        "{:?}",
        stale.lints
    );
}

#[test]
fn private_method_is_reported_only_when_unreferenced() {
    let unused = lint("struct Cell { value: int; }; impl Cell { fn spare(self) -> int { return self.value; }; }; fn main() -> int { var cell: Cell = Cell(value: 1); return cell.value; };");
    assert!(unused.errors.is_empty(), "{:?}", unused.errors);
    assert!(unused
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedMethod" && lint.message.contains("spare")));
    let used = lint("struct Cell { value: int; }; impl Cell { fn read(self) -> int { return self.value; }; }; fn main() -> int { var cell: Cell = Cell(value: 1); return cell.read(); };");
    assert!(used.errors.is_empty(), "{:?}", used.errors);
    assert!(
        !used
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedMethod" || lint.rule == "deadCode"),
        "{:?}",
        used.lints
    );
}

#[test]
fn designated_constructor_is_not_an_unused_method() {
    let result = lint("struct Cell { value: int; }; impl Cell { #[constructor] fn initialize(mut self, value: int) -> void { self.value = value; }; }; fn main() -> int { var cell = Cell(value: 1); return cell.value; };");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        !result
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedMethod" && lint.message.contains("initialize")),
        "{:?}",
        result.lints
    );
}

#[test]
fn private_struct_field_requires_a_read() {
    let unused = lint("struct Cell { private secret: int; value: int; }; fn main() -> int { var cell: Cell = Cell(secret: 1, value: 2); return cell.value; };");
    assert!(unused.errors.is_empty(), "{:?}", unused.errors);
    assert!(unused
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedStructField" && lint.message.contains("secret")));
    let used = lint("struct Cell { private secret: int; value: int; }; fn main() -> int { var cell: Cell = Cell(secret: 1, value: 2); return cell.secret; };");
    assert!(used.errors.is_empty(), "{:?}", used.errors);
    assert!(!used
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedStructField"));
}

#[test]
fn local_type_annotation_counts_as_selective_import_use() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("main.spar");
    std::fs::write(dir.path().join("provider.spar"), "export struct Account { id: int; }; export fn make() -> Account { return Account(id: 1); };").unwrap();
    let result = Compiler::new(CompileOptions { evaluate: false, lint_enabled: true, ..CompileOptions::for_path(&entry) }).compile("use mod provider::{Account, make}; fn main() -> int { var account: Account = make(); return account.id; };");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        !result.lints.iter().any(|lint| lint.rule == "unusedImport"),
        "{:?}",
        result.lints
    );
}

#[test]
fn unused_local_is_denied_by_default() {
    let result = lint("fn main() -> int { var forgotten: int = 4; return 0; };");
    assert!(result
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedVariable" && lint.is_error()));
    assert!(result
        .errors
        .iter()
        .any(|error| error.to_string().contains("SPAR-L1001")));
}

#[test]
fn nested_closure_read_uses_lexical_binding_identity() {
    let result =
        lint("fn main() -> int { var x: int = 4; var get: fn() -> int = || x; return get(); };");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(!result
        .lints
        .iter()
        .any(|lint| lint.rule == "unusedVariable"));
}

#[test]
fn unused_mut_has_token_based_safe_fix() {
    let source = "fn main() -> int { var mut number: int = 4; return number; };";
    let result = lint(source);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let diagnostic = result
        .lints
        .iter()
        .find(|lint| lint.rule == "unusedMut")
        .unwrap();
    let fix = diagnostic.fix.as_ref().unwrap();
    assert_eq!(&source[fix.span.start..fix.span.end], "mut ");
}

#[test]
fn preexisting_resolver_rejects_unreachable_statement() {
    let result = lint("fn main() -> int { return 1; var later: int = 2; };");
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.to_string().contains("unreachable code")),
        "{:?}",
        result.errors
    );
}

#[test]
fn scoped_allow_suppresses_only_its_function() {
    let result = lint("#[allow(unusedVariable)] fn allowed() -> int { var spare: int = 1; return 0; }; fn denied() -> int { var spare: int = 2; return 0; };");
    let count = result
        .lints
        .iter()
        .filter(|lint| lint.rule == "unusedVariable")
        .count();
    assert_eq!(count, 1, "{:?}", result.errors);
}

#[test]
fn invalid_lint_attribute_name_is_rejected() {
    let result = lint("#[allow(madeUpRule)] fn main() -> int { return 0; };");
    assert!(result
        .errors
        .iter()
        .any(|error| error.to_string().contains("unknown lint rule")));
}

#[test]
fn overwritten_value_is_denied_only_without_intervening_read() {
    let dead = lint("fn main() -> int { var mut value: int = 1; value = 2; return value; };");
    assert!(
        dead.lints
            .iter()
            .any(|lint| lint.rule == "unusedAssignment" && lint.is_error()),
        "{:?}",
        dead.errors
    );
    let live = lint("fn main() -> int { var mut value: int = 1; var first: int = value; value = 2; return first + value; };");
    assert!(
        !live
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedAssignment"),
        "{:?}",
        live.errors
    );
}

#[test]
fn discarded_result_return_is_denied() {
    let source = r#"
        use pkg std::{ ok };
        fn answer() -> Result<int, string> { return ok(value: 4); };
        fn main() -> int { answer(); return 0; };
    "#;
    let result = lint(source);
    assert!(
        result
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedMustUse" && lint.is_error()),
        "{:?}",
        result.errors
    );
}

#[test]
fn explicit_namespace_import_is_checked_by_identity() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("main.spar");
    std::fs::write(
        dir.path().join("helper.spar"),
        "export fn answer() -> int { return 4; };",
    )
    .unwrap();
    let options = CompileOptions {
        evaluate: false,
        lint_enabled: true,
        ..CompileOptions::for_path(&entry)
    };
    let unused = Compiler::new(options.clone())
        .compile("use mod helper as helper; fn main() -> int { return 0; };");
    assert!(
        unused
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedImport" && lint.is_error()),
        "{:?}",
        unused.errors
    );
    let used = Compiler::new(options)
        .compile("use mod helper as helper; fn main() -> int { return helper::answer(); };");
    assert!(used.errors.is_empty(), "{:?}", used.errors);
    assert!(!used.lints.iter().any(|lint| lint.rule == "unusedImport"));
}

#[test]
fn selective_import_is_checked_in_struct_bearing_program() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("main.spar");
    std::fs::write(
        dir.path().join("helper.spar"),
        "export struct Cell { value: int; };",
    )
    .unwrap();
    let options = CompileOptions {
        evaluate: false,
        lint_enabled: true,
        ..CompileOptions::for_path(&entry)
    };
    let unused = Compiler::new(options.clone()).compile("use mod helper::{Cell as Item}; struct Wrapper { value: int; }; fn main() -> int { return 0; };");
    assert!(
        unused.lints.iter().any(|lint| lint.rule == "unusedImport"),
        "{:?}",
        unused.errors
    );
    let used = Compiler::new(options).compile("use mod helper::{Cell as Item}; struct Wrapper { value: Item; }; fn main() -> int { return 0; };");
    assert!(used.errors.is_empty(), "{:?}", used.errors);
    assert!(!used.lints.iter().any(|lint| lint.rule == "unusedImport"));
}

#[test]
fn mixed_shell_pipeline_counts_imported_transform_use() {
    let compiled = lint(
        r#"
        use pkg std::data::{ where, map };
        fn main() -> __shell {
            return __shell {
                printf '%s\n' '{"active":true}'
                    | from jsonl
                    | where(predicate: |value: Record| true)
                    | to jsonl
                    | cat;
            };
        };
    "#,
    );
    assert!(
        compiled
            .errors
            .iter()
            .all(|error| !error.to_string().contains("`where` is never used")),
        "{:?}",
        compiled.errors
    );
    assert!(
        !compiled
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedImport" && lint.message.contains("`where`")),
        "{:?}",
        compiled.lints
    );
    assert!(
        compiled
            .lints
            .iter()
            .any(|lint| lint.rule == "unusedImport" && lint.message.contains("`map`")),
        "{:?}",
        compiled.lints
    );
}

#[test]
fn manifest_policy_downgrades_default_deny() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("SparManifest.spar"),
        r#"var sparConfig: Record = {
        name: "sample"; version: "1.0.0"; kind: "application";
        lints: { warnings: { unusedVariable: true; }; };
    };"#,
    )
    .unwrap();
    let entry = dir.path().join("main.spar");
    let options = CompileOptions {
        evaluate: false,
        lint_enabled: true,
        ..CompileOptions::for_path(&entry)
    };
    let result =
        Compiler::new(options).compile("fn main() -> int { var forgotten: int = 4; return 0; };");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let lint = result
        .lints
        .iter()
        .find(|lint| lint.rule == "unusedVariable")
        .unwrap();
    assert_eq!(lint.level, spar::lints::LintLevel::Warn);
}

#[test]
fn cli_explain_and_fix_are_available() {
    let explain = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .args(["lint", "--explain", "unusedMut"])
        .output()
        .unwrap();
    assert!(explain.status.success());
    assert!(String::from_utf8_lossy(&explain.stdout).contains("SPAR-L1008"));
    let partial = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .args(["lint", "--explain", "unreachablePattern"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&partial.stdout).contains("partial"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.spar");
    std::fs::write(
        &path,
        "fn main() -> int { var mut number: int = 4; return number; };",
    )
    .unwrap();
    let fixed = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .args(["lint", "--fix", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        fixed.status.success(),
        "{}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("var number"));
}

#[test]
fn expect_suppresses_matching_finding_and_warns_when_stale() {
    let fulfilled =
        lint("#[expect(unusedVariable)] fn main() -> int { var spare: int = 1; return 0; };");
    assert!(fulfilled.errors.is_empty(), "{:?}", fulfilled.errors);
    assert!(fulfilled.lints.is_empty(), "{:?}", fulfilled.lints);
    let stale = lint("#[expect(unusedVariable)] fn main() -> int { return 0; };");
    assert!(stale
        .lints
        .iter()
        .any(|lint| lint.message.contains("did not occur")));
}

#[test]
fn forbid_cannot_be_downgraded_by_scoped_allow() {
    let mut policy = spar::lints::LintPolicy::default();
    policy
        .set("unusedVariable", spar::lints::LintLevel::Forbid)
        .unwrap();
    let result = Compiler::new(CompileOptions {
        evaluate: false,
        lint_enabled: true,
        lint_policy: policy,
        ..CompileOptions::default()
    })
    .compile("#[allow(unusedVariable)] fn main() -> int { var spare: int = 1; return 0; };");
    assert!(result
        .lints
        .iter()
        .any(|lint| lint.message.contains("cannot be downgraded")));
    assert!(!result.errors.is_empty());
}

#[test]
fn field_assignment_counts_as_mutation() {
    let source = "struct Cell { value: int; }; fn main() -> int { var mut cell: Cell = Cell(value: 1); cell.value = 2; return cell.value; };";
    let result = lint(source);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(
        !result.lints.iter().any(|lint| lint.rule == "unusedMut"),
        "{:?}",
        result.lints
    );
}

#[test]
fn fix_does_not_write_source_when_post_fix_lint_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("main.spar");
    let original =
        "fn main() -> int { var mut number: int = 4; var forgotten: int = 5; return number; };";
    std::fs::write(&path, original).unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
        .args(["lint", "--fix", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn discarded_result_method_and_marked_method_are_denied() {
    let source = r#"
        use pkg std::{ ok };
        struct Cell { value: int; };
        impl Cell {
            fn checked(self) -> Result<int, string> { return ok(value: self.value); };
            #[mustUse] fn marked(self) -> int { return self.value; };
        };
        fn main() -> int { var cell: Cell = Cell(value: 1); cell.checked(); cell.marked(); return 0; };
    "#;
    let result = lint(source);
    assert_eq!(
        result
            .lints
            .iter()
            .filter(|lint| lint.rule == "unusedMustUse")
            .count(),
        2,
        "{:?}",
        result.errors
    );
}

#[test]
fn discarded_marked_struct_construction_is_denied() {
    let source =
        "#[mustUse] struct Cell { value: int; }; fn main() -> int { Cell(value: 1); return 0; };";
    let result = lint(source);
    assert!(
        result.lints.iter().any(|lint| lint.rule == "unusedMustUse"),
        "{:?}",
        result.errors
    );
}
