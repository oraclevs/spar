use spar::Engine;
use std::fs;

#[test]
fn derives_default_only_user_trait_and_runs_its_methods() {
    let source = r#"
        trait Cleaner {
            fn clean(self) -> string { return "clean"; };
            fn count() -> int { return 3; };
        };
        #[derive(Cleaner)] struct Major { name: string; };
        fn main() -> int {
            var major: Major = Major(name: "occ");
            if major.clean() != "clean" { return 1; }
            return Major::count();
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        3
    );
}

#[test]
fn custom_derive_rejects_required_methods_and_conflicting_impls() {
    let required = "trait Serializer { fn serialize(self) -> string; }; #[derive(Serializer)] struct User { name: string; };";
    let errors = Engine::default().check_source(required).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("serialize")),
        "{errors:#?}"
    );

    let conflict = "trait Cleaner { fn clean(self) -> string { return \"clean\"; }; }; #[derive(Cleaner)] struct User {}; impl Cleaner for User {};";
    let errors = Engine::default().check_source(conflict).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("already implemented")),
        "{errors:#?}"
    );
}

#[test]
fn derives_imported_default_only_trait() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        "export trait Cleaner { fn clean(self) -> int { return 7; }; };",
    )
    .unwrap();
    let source = "use mod contracts::Cleaner; #[derive(Cleaner)] struct User {}; fn main() -> int { return User().clean(); };";
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}
