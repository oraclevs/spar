use spar::Engine;
use std::fs;

#[test]
fn free_functions_are_private_unless_exported() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        fn helper() -> int { return 4; };
        export fn publicValue() -> int { return helper() + 1; };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let outcome = engine
        .execute_source(
            "use mod provider::publicValue; fn main() -> int { return publicValue(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 5);
    assert!(engine
        .check_source("use mod provider::helper; fn main() -> int { return helper(); };")
        .is_err());
}

#[test]
fn private_fields_allow_owner_methods_but_block_external_access_and_construction() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("account.spar"),
        r#"
        export struct Account { private balance: int; owner: string; };
        impl Account {
            export fn read(self) -> int { return self.balance; };
            export fn add(mut self, amount: int) -> void { self.balance += amount; };
        };
        export fn make() -> Account { return Account(balance: 7, owner: "A"); };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let outcome = engine
        .execute_source(
            "use mod account::make; fn main() -> int { var mut a = make(); a.add(amount: 2); if a.owner != \"A\" { return 1; } return a.read(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 9);

    for body in [
        "var a = make(); return a.balance;",
        "var mut a = make(); a.balance = 10; return 0;",
        "var a = Account(balance: 10, owner: \"A\"); return a.read();",
    ] {
        let source = format!("use mod account::{{Account, make}}; fn main() -> int {{ {body} }};");
        assert!(engine.check_source(&source).is_err(), "{source}");
    }
}

#[test]
fn inherent_methods_are_private_unless_exported() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        r#"
        export struct Counter { value: int; };
        impl Counter {
            fn double(self) -> int { return self.value * 2; };
            export fn read(self) -> int { return self.double(); };
        };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let outcome = engine
        .execute_source(
            "use mod provider::Counter; fn main() -> int { return Counter(value: 3).read(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 6);
    assert!(engine
        .check_source(
            "use mod provider::Counter; fn main() -> int { return Counter(value: 3).double(); };"
        )
        .is_err());
}

#[test]
fn private_generic_fields_follow_the_defining_module_through_aliases() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("vault.spar"),
        r#"
        export struct Vault<T> { private secret: T; label: string; };
        export fn make() -> Vault<int> {
            return Vault<int>(secret: 12, label: "sample");
        };
        export fn reveal(value: Vault<int>) -> int { return value.secret; };
        impl<T> Vault<T> {
            export fn read(self) -> T { return self.secret; };
        };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let outcome = engine
        .execute_source(
            "use mod vault::{Vault as Storage, make, reveal}; fn main() -> int { var item: Storage<int> = make(); if item.label != \"sample\" { return 1; } return reveal(value: item) + item.read(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 24);

    for body in [
        "var item = make(); return item.secret;",
        "var mut item = make(); item.secret = 1; return 0;",
        "var item = Storage<int>(secret: 1, label: \"x\"); return 0;",
        "var item = make(); var copied: Record = { ...item; }; return 0;",
    ] {
        let source =
            format!("use mod vault::{{Vault as Storage, make}}; fn main() -> int {{ {body} }};");
        assert!(engine.check_source(&source).is_err(), "{source}");
    }
}

#[test]
fn private_nominals_do_not_escape_through_json_or_debug_output() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("account.spar"),
        r#"
        export struct Account { private balance: int; owner: string; };
        export fn make() -> Account { return Account(balance: 719, owner: "A"); };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let source = r#"
        use mod account::make;
        use pkg std::json::stringify;
        fn main() -> int {
            var account = make();
            var text = stringify(value: account);
            return 0;
        };
    "#;
    assert!(engine.execute_source(source).is_err());

    for body in [
        "var value: Dynamic = make(); return value.balance;",
        "var mut value: Dynamic = make(); value.balance = 1; return 0;",
        "var value: Dynamic = make(); var copied: Record = { ...value; }; return 0;",
    ] {
        let source = format!("use mod account::make; fn main() -> int {{ {body} }};");
        let outcome = engine.execute_source(&source);
        assert!(outcome.is_err(), "{source}: {outcome:?}");
    }
}

#[test]
fn data_projection_and_table_schema_hide_private_fields() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("account.spar"),
        r#"
        export struct Account { private balance: int; owner: string; };
        export fn make() -> Account { return Account(balance: 719, owner: "A"); };
        "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let source = r#"
        use mod account::{Account, make};
        use pkg std::data::{collectTable, select};
        fn main() -> int {
            var rows: List<Account> = [make()];
            var table: Table<Account> = rows | collectTable();
            var columns: List<string> = table.columns();
            if columns.length() != 1 || columns[0] != "owner" { return 1; }
            var projected: List<Record> = rows | select(fields: ["owner"]);
            if projected.length() != 1 { return 2; }
            return 0;
        };
    "#;
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 0);

    let source = r#"
        use mod account::{Account, make};
        use pkg std::data::select;
        fn main() -> int {
            var rows: List<Account> = [make()];
            var exposed: List<Record> = rows | select(fields: ["balance"]);
            return exposed.length();
        };
    "#;
    assert!(engine.execute_source(source).is_err());
}

#[test]
fn explicit_async_exports_are_visible_across_modules() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("provider.spar"),
        "async fn hidden() -> int { return 1; }; export async fn visible() -> int { return 2; };",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    assert!(engine
        .check_source(
            "use mod provider::visible; async fn main() -> int { return await visible(); };"
        )
        .is_ok());
    assert!(engine
        .check_source("use mod provider::hidden; fn main() -> int { return 0; };")
        .is_err());
}

#[test]
fn formatter_preserves_explicit_visibility() {
    let source = "export struct Account{private balance:int;owner:string;};fn hidden()->int{return 1;};export fn visible()->int{return hidden();};";
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(formatted.contains("private balance: int;"), "{formatted}");
    assert!(formatted.contains("fn hidden() -> int"), "{formatted}");
    assert!(!formatted.contains("private fn hidden"), "{formatted}");
    assert!(
        formatted.contains("export fn visible() -> int"),
        "{formatted}"
    );
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}
