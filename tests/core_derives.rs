use spar::Engine;
use std::fs;

#[test]
fn manual_struct_equality_is_checked() {
    let source = r#"
        struct Key { id: i32; };
        fn main() -> int {
            var a: Key = Key(id: 7i32);
            var b: Key = Key(id: 7i32);
            if a == b { return 1; }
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
fn derived_clone_and_equality_execute() {
    let source = r#"
        #[derive(Clone, PartialEq, Eq, Hash)]
        struct Key { id: i32; name: string; };
        fn main() -> int {
            var a: Key = Key(id: 7i32, name: "Ada");
            var b: Key = a.clone();
            if !a.eq(other: b) { return 0; }
            var mut keys: Map<Key, string> = {};
            keys.insert(key: a, value: "ok");
            if keys.get(key: b).unwrap() == "ok" { return 1; }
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
fn derive_accepts_a_field_with_a_handwritten_trait_impl() {
    let source = r#"
        struct Inner { value: i32; };
        impl Clone for Inner { fn clone(self) -> Inner { return self; }; };
        #[derive(Clone)] struct Outer { inner: Inner; };
        fn main() -> int { return int(value: Outer(inner: Inner(value: 7i32)).clone().inner.value); };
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
fn derived_default_and_debug_execute() {
    let source = r#"
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
        struct Key { id: i32; name: string; };
        fn main() -> int {
            var key: Key = Key::default();
            if key.id != 0i32 || key.name != "" { return 0; }
            if key.debug() == "Key(id: 0, name: )" { return 1; }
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
fn derived_default_calls_nested_derived_default() {
    let source = r#"
        #[derive(Default)] struct Inner { value: i32; };
        #[derive(Default)] struct Outer { inner: Inner; };
        fn main() -> int { return int(value: Outer::default().inner.value); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn derived_default_uses_bounded_type_parameter() {
    let source = r#"
        #[derive(Default)] struct Inner { value: i32; };
        #[derive(Default)] struct Boxed<T: Default> { inner: T; };
        fn main() -> int {
            var boxed: Boxed<Inner> = Boxed::default();
            var number: Boxed<i32> = Boxed::default();
            return int(value: boxed.inner.value + number.inner);
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn derived_default_uses_nested_generic_field() {
    let source = r#"
        #[derive(Default)] struct Boxed<T: Default> { value: T; };
        #[derive(Default)] struct Outer { inner: Boxed<i32>; };
        fn main() -> int { return int(value: Outer::default().inner.value); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn derived_default_uses_handwritten_generic_field_default() {
    let source = r#"
        struct Inner<T: Default> { value: T; };
        impl<T: Default> Default for Inner<T> {
            fn default() -> Inner<T> { return Inner<T>(value: T::default()); };
        };
        #[derive(Default)] struct Outer { inner: Inner<i32>; };
        fn main() -> int { return int(value: Outer::default().inner.value); };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        0
    );
}

#[test]
fn derived_generic_struct_is_a_map_key_when_bounds_hold() {
    let source = r#"
        #[derive(Clone, PartialEq, Eq, Hash)]
        struct Boxed<T: Clone + PartialEq + Eq + Hash> { value: T; };
        fn main() -> int {
            var first: Boxed<i32> = Boxed<i32>(value: 7i32);
            var mut keys: Map<Boxed<i32>, string> = {};
            keys.insert(key: first, value: "seven");
            return int(value: keys.get(key: Boxed<i32>(value: 7i32)).unwrap().length());
        };
    "#;
    assert_eq!(
        Engine::default()
            .execute_source(source)
            .unwrap()
            .exit_status,
        5
    );
}

#[test]
fn nested_generic_derived_struct_is_a_map_key() {
    let source = r#"
        #[derive(PartialEq, Eq, Hash)]
        struct Boxed<T: PartialEq + Eq + Hash> { value: T; };
        #[derive(PartialEq, Eq, Hash)]
        struct Outer { inner: Boxed<i32>; };
        fn main() -> int {
            var mut keys: Map<Outer, int> = {};
            keys.insert(key: Outer(inner: Boxed<i32>(value: 3i32)), value: 7);
            return keys.get(key: Outer(inner: Boxed<i32>(value: 3i32))).unwrap();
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
fn derives_reject_invalid_fields_and_conflicts() {
    for (source, expected) in [
        ("#[derive(PartialEq, Eq)] struct Bad { value: f32; };", "does not support derived Eq"),
        ("#[derive(Unknown)] struct Bad { value: i32; };", "unknown derive"),
        ("#[derive(Clone, Clone)] struct Bad { value: i32; };", "duplicate derive"),
        ("#[derive(Eq)] struct Bad { value: i32; };", "requires PartialEq"),
        ("#[derive(PartialEq, Eq, Hash)] struct Bad { value: Any; };", "does not support derived"),
        ("#[derive(Clone)] struct Bad { value: i32; }; impl Clone for Bad { fn clone(self) -> Bad { return self; }; };", "already implemented"),
        ("#[derive(Clone)] struct Inner<T: Clone> { value: T; }; #[derive(Clone)] struct Outer<U> { inner: Inner<U>; };", "does not support derived Clone"),
    ] {
        let errors = Engine::default().check_source(source).unwrap_err();
        assert!(errors.iter().any(|error| error.to_string().contains(expected)), "{source}: {errors:#?}");
    }
}

#[test]
fn imported_derived_struct_keeps_key_contract() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        r#"
        #[derive(Clone, PartialEq, Eq, Hash)]
        export struct Key { value: i32; };
    "#,
    )
    .unwrap();
    let source = r#"
        use mod models::Key;
        fn main() -> int {
            var mut keys: Map<Key, string> = {};
            keys.insert(key: Key(value: 3i32), value: "first");
            keys.insert(key: Key(value: 3i32), value: "second");
            if keys.length() != 1 { return 0; }
            if keys.remove(key: Key(value: 3i32)).unwrap() != "second" { return 0; }
            return 1;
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
fn imported_debug_and_clone_support_generic_calls_without_affecting_assignment() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("models.spar"),
        r#"#[derive(Debug, Clone)] export struct Key { value: int; };"#,
    )
    .unwrap();
    let source = r#"
        use mod models::Key;
        fn describe<T: Debug + Clone>(item: T) -> string {
            return item.clone().debug();
        };
        fn main() -> int {
            var original: Key = Key(value: 7);
            var assigned: Key = original;
            if describe(item: assigned) != "Key(value: 7)" { return 91; }
            if original.value != 7 { return 92; }
            return 0;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap_or_else(|errors| panic!("{errors:#?}"))
            .exit_status,
        0
    );
}

#[test]
fn handwritten_eq_and_hash_enable_struct_keys_with_checked_fields() {
    let valid = r#"
        struct Key { id: i32; };
        impl PartialEq for Key { fn eq(self, other: Key) -> bool { return self == other; }; };
        impl Eq for Key {};
        impl Hash for Key {};
        fn main() -> int {
            var mut keys: Map<Key, int> = {};
            keys.insert(key: Key(id: 1i32), value: 3);
            return keys.get(key: Key(id: 1i32)).unwrap();
        };
    "#;
    assert_eq!(
        Engine::default().execute_source(valid).unwrap().exit_status,
        3
    );
    let invalid = r#"
        struct Key { value: float; };
        impl Eq for Key {};
        impl Hash for Key {};
    "#;
    let errors = Engine::default().check_source(invalid).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("stable Eq and Hash")),
        "{errors:#?}"
    );
}
