use spar::Engine;

#[test]
fn fieldless_struct_forms_have_same_runtime_behavior() {
    let source = r#"
        #[derive(PartialEq, Eq)] export struct Marker;
        #[derive(PartialEq, Eq)] struct Braced {};
        impl Marker { fn make() -> Self { return Self(); }; };
        fn main() -> int {
            if Marker() == Marker::make() && Braced() == Braced() { return 1; }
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
    let formatted = spar::formatter::format_source(source).unwrap();
    Engine::default().check_source(&formatted).unwrap();
}

#[test]
fn self_binds_in_inherent_generic_and_trait_impls() {
    let source = r#"
        trait CloneValue { fn copy(self) -> Self; };
        export struct Box<T> { value: T; };
        impl<T> Box<T> {
            fn make(value: T) -> Self { return Self(value: value); };
            fn change(self, value: T) -> Self { return Self(value: value); };
        };
        impl<T> CloneValue for Box<T> {
            fn copy(self) -> Self { return self; };
        };
        fn main() -> int {
            var box: Box<int> = Box::make(value: 4);
            return box.change(value: 7).copy().value;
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
fn self_in_associated_calls_and_parameter_types() {
    let source = r#"
        struct Point { x: int; };
        impl Point {
            fn origin() -> Self { return Self(x: 1); };
            fn copy(value: Self) -> Self { return value; };
            fn doubled(self) -> Self {
                var result: Self = Self::copy(value: Self(x: self.x * 2));
                return result;
            };
            fn twice() -> int { return Self::origin().doubled().x; };
        };
        fn main() -> int { return Point::twice(); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        2
    );
}

#[test]
fn generic_fieldless_struct_constructs_and_implements_trait() {
    let source = r#"
        trait Value { fn get(self) -> int; };
        struct Marker<T>;
        impl<T> Value for Marker<T> { fn get(self) -> int { return 3; }; };
        fn main() -> int { return Marker<int>().get(); };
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
fn imported_empty_struct_keeps_methods_and_identity() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("markers.spar"),
        "export struct Marker; impl Marker { export fn make() -> Self { return Self(); }; export fn value(self) -> int { return 5; }; };",
    )
    .unwrap();
    let source = r#"
        use mod markers::{ Marker as Badge };
        fn main() -> int { return Badge::make().value(); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(directory.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        5
    );
}

#[test]
fn imported_method_signatures_bind_self_to_nominal_owner() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("provider.spar"),
        r#"
        export struct Point { value: int; };
        impl Point {
            export fn copy(value: Self) -> Self { return value; };
            export fn next(self) -> Self { return Self(value: self.value + 1); };
        };
        export struct Box<T> { value: T; };
        impl<T> Box<T> {
            export fn wrap(value: T) -> Self { return Self(value: value); };
            export fn replace(self, value: T) -> Self { return Self(value: value); };
        };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        fn main() -> int {
            var point: p::Point = p::Point::copy(value: p::Point(value: 2)).next();
            var box: p::Box<int> = p::Box::wrap(value: 4).replace(value: 5);
            return point.value + box.value;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(directory.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        8
    );
}

#[test]
fn self_outside_impl_or_trait_reports_context_error() {
    for source in [
        "fn bad(value: Self) -> Self { return value; };",
        "struct Holder { value: Self; };",
        "fn main() -> int { var value = Self(); return 0; };",
        "struct Self;",
    ] {
        let errors = Engine::default().check_source(source).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("Self")),
            "{errors:#?}"
        );
    }
}
