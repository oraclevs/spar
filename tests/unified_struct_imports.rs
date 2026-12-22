use spar::Engine;

#[test]
fn unified_struct_repeated_imports_share_module_helpers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        var mut counter: int = 0;
        fn next() -> int { counter = counter + 1; return counter; };
        export struct First { value: int = next(); };
        export struct Second { value: int = next(); };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ First };
        use mod models::{ Second };
        fn main() -> int {
            var first: First = First();
            var second: Second = Second();
            return first.value + second.value;
        };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 3);
}

#[test]
fn unified_struct_aliased_recursive_type_keeps_its_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Node { value: int; next: Option<Node> = none(); };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Node as Link };
        fn main() -> int {
            var node: Link = Link(value: 9, next: some(value: Link(value: 2)));
            return node.next.unwrapOr(fallback: Link(value: 3)).value;
        };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 2);
}

#[test]
fn unified_struct_imports_generic_constructor_and_nested_dependency() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        export struct Person { name: string; };
        export struct Box<T> { value: T; };
        export struct Team { owner: Person; };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Box, Team, Person };
        fn main() -> int {
            var box: Box<int> = Box<int>(value: 9);
            var team: Team = Team(owner: Person(name: "Ada"));
            if team.owner.name != "Ada" { return 1; }
            return box.value;
        };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 9);
}

#[test]
fn unified_struct_import_rejects_private_declaration() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "private struct Hidden { value: int; };",
    )
    .unwrap();
    assert!(Engine::default()
        .with_base_dir(dir.path())
        .check_source("use mod models::{ Hidden };")
        .is_err());
}

#[test]
fn unified_struct_import_defaults_resolve_in_declaring_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        var seed: int = 10;
        fn label() -> int { return seed; };
        export struct Item { value: int = label(); };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Item };
        var seed: int = 99;
        fn main() -> int { var item: Item = Item(); return item.value; };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 10);
}

#[test]
fn unified_struct_aliased_imports_keep_distinct_shapes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("a.spar"),
        "export struct Item { number: int; };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.spar"),
        "export struct Item { text: string; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod a::{ Item as NumberItem };
        use mod b::{ Item as TextItem };
        fn main() -> int {
            var a: NumberItem = NumberItem(number: 9);
            var b: TextItem = TextItem(text: "nine");
            if b.text != "nine" { return 1; }
            return a.number;
        };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 9);
}

#[test]
fn unified_struct_nested_imports_reject_private_type_exposure() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.spar"), "private struct Detail { value: int = 7; }; export struct Item { detail: Detail = Detail(); };").unwrap();
    std::fs::write(dir.path().join("b.spar"), "private struct Detail { text: string = \"b\"; }; export struct Item { detail: Detail = Detail(); };").unwrap();
    let errors = Engine::default()
        .with_base_dir(dir.path())
        .check_source(
            r#"
        use mod a::{ Item as NumberItem };
        use mod b::{ Item as TextItem };
    "#,
        )
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("public signature of 'NumberItem' exposes private type 'Detail'")),
        "{errors:#?}"
    );
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("public signature of 'TextItem' exposes private type 'Detail'")),
        "{errors:#?}"
    );
}

#[test]
fn unified_struct_import_keeps_method_enum_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        export enum Kind { Credit, Adjustment };
        export struct Event { amount: int; };
        impl Event {
            export fn kind(self) -> Kind { return Kind::Credit; };
        };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Event };
        fn main() -> int { var event: Event = Event(amount: 3); event.kind(); return 0; };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 0);
}

#[test]
fn transitive_import_keeps_payload_enum_constructor_in_function_body() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("model.spar"),
        "export enum Kind { Payload(value: int) };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("provider.spar"),
        "use mod model::{ Kind }; export fn value() -> int { Kind::Payload(value: 7); return 7; };",
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source("use mod provider::{ value }; fn main() -> int { return value(); };")
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn unified_struct_diamond_imports_share_nominal_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        "export struct Event { amount: int; };\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("producer.spar"),
        r#"
        use mod models::{ Event };
        export fn make() -> Event { return Event(amount: 7); };
    "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("consumer.spar"),
        r#"
        use mod models::{ Event };
        export fn read(event: Event) -> int { return event.amount; };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Event };
        use mod producer::{ make };
        use mod consumer::{ read };
        fn main() -> int { var event: Event = make(); return read(event: event); };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn unified_struct_transitive_dependencies_keep_their_methods() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        export struct Inner { amount: int = 8; };
        impl Inner { export fn read(self) -> int { return self.amount; }; };
        export struct Outer { inner: Inner = Inner(); };
        export fn read(value: Outer) -> int { return value.inner.read(); };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Outer, read };
        fn main() -> int { return read(value: Outer()); };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 8);
}

#[test]
fn unified_struct_diamond_imports_deduplicate_source_methods() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        export struct Event { amount: int; };
        impl Event { export fn read(self) -> int { return self.amount; }; };
    "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("producer.spar"),
        r#"
        use mod models::{ Event };
        export fn make() -> Event { return Event(amount: 7); };
    "#,
    )
    .unwrap();
    let result = Engine::default()
        .with_base_dir(dir.path())
        .execute_source(
            r#"
        use mod models::{ Event };
        use mod producer::{ make };
        fn main() -> int { var event: Event = make(); return event.read(); };
    "#,
        )
        .unwrap();
    assert_eq!(result.exit_status, 7);
}

#[test]
fn private_dependency_cannot_be_constructed_by_implicit_short_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        private struct Hidden { value: int = 7; };
        export struct Visible { hidden: Hidden = Hidden(); };
    "#,
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(dir.path());
    assert!(engine
        .check_source(
            r#"
        use mod models::{ Visible };
        fn main() -> int { var hidden: Hidden = Hidden(value: 19); return hidden.value; };
    "#
        )
        .is_err());
    let errors = engine
        .check_source(
            r#"
        use mod models::{ Visible };
        fn main() -> int { var visible: Visible = Visible(); return visible.hidden.value; };
    "#,
        )
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("public signature of 'Visible' exposes private type 'Hidden'")),
        "{errors:#?}"
    );
}

#[test]
fn imported_closure_annotations_keep_module_type_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("models.spar"),
        r#"
        export struct Item { value: int; };
        export fn value() -> int {
            var read = |item: Item| -> int { return item.value; };
            return read(item: Item(value: 7));
        };
    "#,
    )
    .unwrap();
    assert_eq!(
        Engine::default()
            .with_base_dir(dir.path())
            .execute_source(
                r#"
        use mod models::{ value };
        fn main() -> int { return value(); };
    "#
            )
            .unwrap()
            .exit_status,
        7
    );
}

#[test]
fn callback_field_builtin_result_does_not_require_transitive_export() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("sdk.spar"),
        r#"
        export struct Context { cwd: string; };
        export struct Detector {
            callback: Option<fn(context: Context) -> ShellResult<Record, string>>;
        };
        "#,
    )
    .unwrap();
    let engine = spar::Engine::default().with_base_dir(temp.path());
    engine
        .check_source(
            "use mod sdk::{ Detector }; fn accepts(value: Detector) -> int { return 0; };",
        )
        .expect("built-in ShellResult must not be imported as a package type");
}
