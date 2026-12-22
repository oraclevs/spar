use spar::package::{
    LockedPackage, LockedSource, Lockfile, ModuleLocator, PackageStore, StorePaths,
};
use spar::Engine;
use std::collections::BTreeMap;
use std::fs;

#[test]
fn trait_impl_dispatches_through_existing_method_runtime() {
    let outcome = Engine::default()
        .execute_source(
            r#"
trait Describe {
    function describe(self) -> string;
};
struct User { name: string; age: int; };
impl Describe for User {
    function describe(self) -> string { return self.name; };
};
impl User {
    function isAdult(self) -> bool { return self.age >= 18; };
};
function main() -> int {
    var user: User = User(name: "Ada", age: 24);
    if user.isAdult() && user.describe() == "Ada" { return 1; }
    return 0;
};
"#,
        )
        .expect("trait method should use checked static dispatch");
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn generic_struct_trait_impl_dispatches_with_substituted_self() {
    let source = r#"
        trait Rebuild { fn rebuild(self) -> Self; };
        struct Box<T> { value: T; };
        impl<T> Rebuild for Box<T> {
            fn rebuild(self) -> Box<T> { return self; };
        };
        fn main() -> int {
            var boxed: Box<i32> = Box<i32>(value: 7i32);
            return int(value: boxed.rebuild().value);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn generic_trait_bounds_check_concrete_call_types() {
    let prefix = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        struct Other { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn accept<T: Describe>(value: T) -> int { return 1; };
    "#;
    let accepted = format!("{prefix} fn main() -> int {{ var user: User = User(name: \"Ada\"); return accept(value: user); }};");
    assert_eq!(
        Engine::default()
            .execute_source(&accepted)
            .unwrap()
            .exit_status,
        1
    );
    let rejected = format!("{prefix} fn main() -> int {{ var other: Other = Other(name: \"Ada\"); return accept(value: other); }};");
    let errors = Engine::default().check_source(&rejected).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Describe'")),
        "{errors:#?}"
    );
    let missing = Engine::default()
        .check_source("fn accept<T: Missing>(value: T) -> int { return 1; };")
        .unwrap_err();
    assert!(
        missing.iter().any(|error| error
            .to_string()
            .contains("trait bound 'Missing' is not declared")),
        "{missing:#?}"
    );
    let formatted = spar::formatter::format_source(&accepted).unwrap();
    assert!(formatted.contains("<T: Describe>"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}

#[test]
fn generic_trait_bound_is_preserved_through_forwarding_call() {
    let source = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn accept<T: Describe>(value: T) -> int { return 7; };
        fn forward<T: Describe>(value: T) -> int { return accept(value: value); };
        fn main() -> int { return forward(value: User(name: "Ada")); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
    let unbounded = source.replace("fn forward<T: Describe>", "fn forward<T>");
    let errors = Engine::default().check_source(&unbounded).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Describe'")),
        "{errors:#?}"
    );
}

#[test]
fn bound_method_dispatches_for_concrete_type() {
    let source = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn render<T: Describe>(value: T) -> string { return value.describe(); };
        fn main() -> int {
            if render(value: User(name: "Ada")) == "Ada" { return 1; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn async_bound_method_keeps_concrete_type_on_worker() {
    let source = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        async fn render<T: Describe>(value: T) -> string { return value.describe(); };
        async fn main() -> int {
            var result: string = await render(value: User(name: "Ada"));
            if result == "Ada" { return 1; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn imported_generic_bound_method_dispatches_to_callers_impl() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        r#"
        export trait Describe { fn describe(self) -> string; };
        export fn render<T: Describe>(value: T) -> string { return value.describe(); };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod contracts::{Describe, render};
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        fn forward<T: Describe>(value: T) -> string { return render(value: value); };
        fn main() -> int {
            if forward(value: User(name: "Ada")) == "Ada" { return 1; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn overlapping_bound_methods_need_qualification() {
    let errors = Engine::default()
        .check_source(
            r#"
        trait First { fn describe(self) -> string; };
        trait Second { fn describe(self) -> string; };
        fn render<T: First + Second>(value: T) -> string { return value.describe(); };
    "#,
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("ambiguous")),
        "{errors:#?}"
    );
}

#[test]
fn imported_trait_bound_uses_the_imported_impl_identity() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        "export trait Describe { fn describe(self) -> string; };",
    )
    .unwrap();
    let source = r#"
        use mod contracts::Describe;
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn accept<T: Describe>(value: T) -> int { return 1; };
        fn main() -> int { return accept<User>(value: User(name: "Ada")); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn imported_generic_function_keeps_its_private_trait_bound() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        r#"
        trait Describe { fn describe(self) -> string; };
        export struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn accept<T: Describe>(value: T) -> int { return 1; };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod models::{User, accept};
        fn main() -> int { return accept<User>(value: User(name: "Ada")); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn generic_struct_bound_rejects_invalid_type_argument() {
    let prefix = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        struct Other { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        struct Holder<T: Describe> { value: T; };
    "#;
    let accepted = format!("{prefix} fn main() -> int {{ var holder: Holder<User> = Holder<User>(value: User(name: \"Ada\")); if holder.value.name == \"Ada\" {{ return 1; }} return 0; }};");
    assert_eq!(
        Engine::default()
            .execute_source(&accepted)
            .unwrap()
            .exit_status,
        1
    );
    let rejected = format!("{prefix} fn main() -> int {{ var holder: Holder<Other> = Holder<Other>(value: Other(name: \"Ada\")); return 1; }};");
    let errors = Engine::default().check_source(&rejected).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Describe'")),
        "{errors:#?}"
    );
}

#[test]
fn trait_impl_rejects_missing_and_wrong_methods() {
    for (source, expected) in [
        ("trait Describe { function describe(self) -> string; }; struct User { name: string; }; impl Describe for User { };", "missing method 'describe'"),
        ("trait Describe { function describe(self) -> string; }; struct User { name: string; }; impl Describe for User { function describe(self) -> int { return 1; }; };", "does not match trait 'Describe' signature"),
        ("trait Describe { function describe(self) -> string; }; struct User { name: string; }; impl Describe for User { function describe(mut self) -> string { return self.name; }; };", "does not match trait 'Describe' signature"),
        ("trait Describe { function describe(self, prefix: string) -> string; }; struct User { name: string; }; impl Describe for User { function describe(self, label: string) -> string { return label; }; };", "does not match trait 'Describe' signature"),
        ("struct User { name: string; }; impl Missing for User { };", "trait 'Missing' is not declared"),
        ("trait Describe { function describe(self) -> string; }; struct User { name: string; }; impl Describe for User { function describe(self) -> string { return self.name; }; }; impl Describe for User { function describe(self) -> string { return self.name; }; };", "already implemented"),
        ("trait First { fn show(self) -> int; }; trait Second { fn show(self) -> int; }; struct User { age: int; }; impl First for User { fn show(self) -> int { return self.age; }; }; impl Second for User { fn show(self) -> int { return self.age; }; };", "already defined for struct"),
        ("trait Describe { fn show(self) -> int; }; struct User { age: int; }; impl User { fn show(self) -> int { return self.age; }; }; impl Describe for User { fn show(self) -> int { return self.age; }; };", "already defined for struct"),
    ] {
        let errors = Engine::default().check_source(source).unwrap_err();
        assert!(errors.iter().any(|error| error.to_string().contains(expected)), "{source}: {errors:#?}");
    }
}

#[test]
fn trait_signature_types_are_diagnosed() {
    let missing = Engine::default()
        .check_source("trait Bad { fn value(self) -> Missing; };")
        .unwrap_err();
    assert!(
        missing
            .iter()
            .any(|error| error.to_string().contains("undefined type")),
        "{missing:#?}"
    );
}

#[test]
fn trait_default_method_executes_and_can_be_overridden() {
    let source = r#"
        trait Answer {
            fn value(self) -> int { return self.required() + 6; };
            fn required(self) -> int;
        };
        struct First {};
        struct Second {};
        impl Answer for First { fn required(self) -> int { return 1; }; };
        impl Answer for Second {
            fn value(self) -> int { return 9; };
            fn required(self) -> int { return 2; };
        };
        fn main() -> int {
            return First().value() + First().required() + Second().value() + Second().required();
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        19
    );
}

#[test]
fn generic_trait_default_method_binds_self_to_owner() {
    let source = r#"
        trait Identity { fn copy(self) -> Self { return self; }; };
        struct Box<T> { value: T; };
        impl<T> Identity for Box<T> {};
        fn main() -> int { return int(value: Box<int>(value: 4).copy().value); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        4
    );
}

#[test]
fn imported_trait_default_method_executes() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("contracts.spar"),
        "private fn greeting() -> string { return \"hello\"; }; export trait Greeting { fn greet(self) -> string { return greeting(); }; };",
    ).unwrap();
    let source = "use mod contracts::Greeting; struct User {}; impl Greeting for User {}; fn main() -> int { if User().greet() == \"hello\" { return 1; } return 0; };";
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn default_trait_method_checks_body_and_static_dispatch() {
    let source = r#"
        trait Value { fn get() -> int { return 7; }; };
        struct Holder {};
        impl Value for Holder {};
        fn main() -> int { return Holder::get(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        7
    );
    let invalid = "trait Value { fn get() -> int { return \"wrong\"; }; }; struct Holder {}; impl Value for Holder {};";
    let errors = Engine::default().check_source(invalid).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("return type 'int'")),
        "{errors:#?}"
    );
}

#[test]
fn unused_trait_default_body_is_checked_at_declaration() {
    let errors = Engine::default()
        .check_source("trait Broken { fn value(self) -> int { return \"wrong\"; }; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("return type 'int'")),
        "{errors:#?}"
    );
}

#[test]
fn trait_formatting_is_idempotent() {
    let source = "trait Describe{function describe(self)->string;}; impl Describe for User{function describe(self)->string{return self.name;};};";
    let formatted = spar::formatter::format_source(source).unwrap();
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
    assert!(formatted.contains("impl Describe for User"), "{formatted}");
    let with_default = "trait Answer{fn value(self)->int{return 7;};};";
    let formatted = spar::formatter::format_source(with_default).unwrap();
    assert!(formatted.contains("return 7;"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}

#[test]
fn imported_trait_can_be_implemented_by_local_type() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        "export trait Describe { function describe(self) -> string; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            r#"
        use mod contracts::Describe;
        struct User { name: string; };
        impl Describe for User { function describe(self) -> string { return self.name; }; };
        function main() -> int {
            var user: User = User(name: "Ada");
            if user.describe() == "Ada" { return 1; }
            return 0;
        };
    "#,
        )
        .expect("local module trait should be visible to static impl validation");
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn imported_struct_retains_its_private_trait_implementation() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        r#"
        trait Describe { function describe(self) -> string; };
        export struct User { name: string; };
        impl Describe for User {
            function describe(self) -> string { return self.name; };
        };
        "#,
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            r#"
        use mod models::User;
        function main() -> int {
            var user: User = User(name: "Ada");
            if user.describe() == "Ada" { return 1; }
            return 0;
        };
        "#,
        )
        .expect("imported impl should retain its private trait requirement");
    assert_eq!(outcome.exit_status, 1);
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source("use mod models::Describe;")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("not exported")),
        "{errors:#?}"
    );
    let qualified = Engine::default().with_base_dir(root.path()).check_source(
        "use mod models::User; fn main() -> int { var user: User = User(name: \"Ada\"); Describe::describe(self: user); return 0; };"
    ).unwrap_err();
    assert!(
        qualified.iter().any(|error| error
            .to_string()
            .contains("undefined function 'Describe::describe'")),
        "{qualified:#?}"
    );
}

#[test]
fn trait_and_type_from_local_modules_can_be_implemented() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        "export trait Describe { function describe(self) -> string; };",
    )
    .unwrap();
    fs::write(
        root.path().join("models.spar"),
        "export struct User { name: string; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            r#"
        use mod contracts::Describe;
        use mod models::User;
        impl Describe for User { function describe(self) -> string { return self.name; }; };
        function main() -> int {
            var user: User = User(name: "Ada");
            if user.describe() == "Ada" { return 1; }
            return 0;
        };
    "#,
        )
        .expect("two local modules belong to the importing package");
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn aliases_of_one_trait_share_implementation_identity() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("contracts.spar"),
        "export trait Describe { function describe(self) -> string; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(
            r#"
        use mod contracts::{Describe as First, Describe as Second};
        struct User { name: string; };
        impl First for User { function describe(self) -> string { return self.name; }; };
        impl Second for User { function describe(self) -> string { return self.name; }; };
    "#,
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("already implemented")),
        "{errors:#?}"
    );
}

#[test]
fn aliases_of_one_struct_reject_duplicate_trait_implementations() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        "export struct User { name: string; };",
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(
            r#"
        use mod models::{User as First, User as Second};
        trait Describe { fn describe(self) -> string; };
        impl Describe for First { fn describe(self) -> string { return self.name; }; };
        impl Describe for Second { fn describe(self) -> string { return self.name; }; };
    "#,
        )
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("already implemented")),
        "{errors:#?}"
    );
}

#[test]
fn self_in_trait_return_type_is_bound_to_implementing_type() {
    let outcome = Engine::default()
        .execute_source(
            r#"
        trait Rebuild { fn rebuild(self) -> Self; };
        struct User { age: int; };
        impl Rebuild for User {
            fn rebuild(self) -> User { return User(age: self.age + 1); };
        };
        fn main() -> int {
            var user: User = User(age: 4);
            return user.rebuild().age;
        };
    "#,
        )
        .expect("Self should bind to User at static dispatch");
    assert_eq!(outcome.exit_status, 5);
}

#[test]
fn self_in_fixed_list_and_union_trait_signatures_matches_implementation() {
    Engine::default()
        .check_source(
            r#"
        trait Rebuild {
            fn pair(self, others: FixedList<Self, 2>) -> FixedList<Self, 2>;
            fn choose(self, other: Self | int) -> Self | int;
        };
        struct User {};
        impl Rebuild for User {
            fn pair(self, others: FixedList<User, 2>) -> FixedList<User, 2> { return others; };
            fn choose(self, other: User | int) -> User | int { return other; };
        };
    "#,
        )
        .expect("Self should substitute through FixedList and union signatures");
}

#[test]
fn generic_static_default_dispatches_for_structs_and_primitives() {
    let source = r#"
        #[derive(Default)] struct Count { value: i32; };
        fn make<T: Default>() -> T { return T::default(); };
        fn main() -> int {
            var count: Count = make<Count>();
            var number: i32 = make<i32>();
            return int(value: count.value + number);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
    let invalid = r#"
        struct Missing { value: i32; };
        fn make<T: Default>() -> T { return T::default(); };
        fn main() -> int { var value: Missing = make<Missing>(); return value.value; };
    "#;
    let errors = Engine::default().check_source(invalid).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("does not implement trait 'Default'")),
        "{errors:#?}"
    );
}

#[test]
fn trait_qualified_call_dispatches_for_concrete_and_bounded_receivers() {
    let source = r#"
        trait Describe { fn describe(self) -> string; };
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        export fn render<T: Describe>(value: T) -> string { return Describe::describe(self: value); };
        fn main() -> int {
            var user: User = User(name: "Ada");
            if Describe::describe(self: user) == render(value: user) { return 1; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn trait_qualified_call_checks_implementation_and_mutability() {
    let prefix = r#"
        trait Bump { fn bump(mut self) -> int; };
        struct Counter { value: int; };
        struct Other { value: int; };
        impl Bump for Counter {
            fn bump(mut self) -> int { self.value = self.value + 1; return self.value; };
        };
    "#;
    let valid = format!("{prefix} fn main() -> int {{ var mut count: Counter = Counter(value: 1); Bump::bump(self: count); return count.value; }};");
    assert_eq!(
        Engine::default()
            .execute_source(&valid)
            .unwrap()
            .exit_status,
        2
    );
    for (body, expected) in [
        (
            "var count: Counter = Counter(value: 1); Bump::bump(self: count);",
            "requires mutable binding",
        ),
        (
            "var other: Other = Other(value: 1); Bump::bump(self: other);",
            "does not implement trait",
        ),
        (
            "var count: Counter = Counter(value: 1); Bump::bump();",
            "missing required argument 'self'",
        ),
        (
            "var count: Counter = Counter(value: 1); Bump::missing(self: count);",
            "has no method",
        ),
    ] {
        let source = format!("{prefix} fn main() -> int {{ {body} return 0; }};");
        let errors = Engine::default().check_source(&source).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains(expected)),
            "{body}: {errors:#?}"
        );
    }
}

#[test]
fn imported_trait_qualified_call_uses_imported_implementation() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("model.spar"),
        r#"
        export trait Describe { fn describe(self) -> string; };
        export struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod model::{Describe as Contract, User};
        fn main() -> int {
            if Contract::describe(self: User(name: "Ada")) == "Ada" { return 1; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        1
    );
}

#[test]
fn direct_dependency_trait_can_be_implemented_for_local_type() {
    let root = tempfile::tempdir().unwrap();
    let dependency = root.path().join("contracts_pkg");
    fs::create_dir(&dependency).unwrap();
    fs::write(
        dependency.join("lib.spar"),
        "export trait Describe { fn describe(self) -> string; };",
    )
    .unwrap();
    let mut lockfile = Lockfile::default();
    lockfile
        .root
        .insert("contracts".into(), "contracts-v1".into());
    lockfile.packages.insert(
        "contracts-v1".into(),
        LockedPackage {
            name: "contracts".into(),
            version: "1.0.0".into(),
            source: LockedSource::Path {
                path: dependency.to_string_lossy().into_owned(),
            },
            integrity: None,
            entry: "lib.spar".into(),
            dependencies: BTreeMap::new(),
        },
    );
    let models = root.path().join("models_pkg");
    fs::create_dir(&models).unwrap();
    fs::write(
        models.join("lib.spar"),
        "export struct User { name: string; };",
    )
    .unwrap();
    lockfile.root.insert("models".into(), "models-v1".into());
    lockfile.packages.insert(
        "models-v1".into(),
        LockedPackage {
            name: "models".into(),
            version: "1.0.0".into(),
            source: LockedSource::Path {
                path: models.to_string_lossy().into_owned(),
            },
            integrity: None,
            entry: "lib.spar".into(),
            dependencies: BTreeMap::new(),
        },
    );
    let store = PackageStore::new(StorePaths::new(
        root.path().join("data"),
        root.path().join("cache"),
    ));
    let locator = ModuleLocator::for_root(lockfile, store);
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .with_locator(locator.clone())
        .execute_source(
            r#"
        use pkg contracts::Describe;
        struct User { name: string; };
        impl Describe for User { fn describe(self) -> string { return self.name; }; };
        fn main() -> int {
            var user: User = User(name: "Ada");
            if user.describe() == "Ada" { return 1; }
            return 0;
        };
    "#,
        )
        .expect("direct dependency trait must resolve and dispatch");
    assert_eq!(outcome.exit_status, 1);

    let errors = Engine::default()
        .with_base_dir(root.path())
        .with_locator(locator)
        .check_source("use pkg contracts::Describe; use pkg models::User; impl Describe for User { fn describe(self) -> string { return self.name; }; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("orphan impl")),
        "{errors:#?}"
    );
}
