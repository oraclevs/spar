use spar::ast::{CallableParamType, SparType};
use spar::attributes::{CallableVisibility, RuntimeAttributeValue};
use spar::{CompileOptions, Engine, RuntimeContext, Value};

fn i32_handler_signature() -> SparType {
    SparType::Function {
        params: vec![CallableParamType {
            name: "value".into(),
            ty: SparType::Fixed(spar::numeric::FixedKind::I32),
        }],
        return_type: Box::new(SparType::Fixed(spar::numeric::FixedKind::I32)),
    }
}

const ROUTES: &str = r#"
    enum Method { Get, Post, };
    #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
    struct Route { path: string; method: Method = Method::Get; };
    #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Compiler)]
    struct CompileHint { label: string; };
    #[Route(path: "/users")]
    #[CompileHint(label: "skip")]
    export fn users(request: string) -> string { return request; };
    #[Route(path: "/private", method: Method::Post)]
    private fn hidden() -> int { return 0; };
    fn main() -> int { return 0; };
"#;

#[test]
fn discovers_checked_runtime_metadata_with_defaults_and_visibility() {
    let engine = Engine::default();
    let metadata = engine.discover_runtime_callables(ROUTES).unwrap();
    assert_eq!(metadata.len(), 2, "{metadata:#?}");

    let users = metadata.iter().find(|item| item.name == "users").unwrap();
    assert_eq!(users.module.to_string_lossy(), "<source>");
    assert_eq!(users.visibility, CallableVisibility::Public);
    assert!(!users.decorated);
    assert_eq!(
        spar::formatter::format_type(&users.signature),
        "fn(request: string) -> string"
    );
    assert_eq!(users.attributes.len(), 1);
    assert_eq!(users.attributes[0].identity, "local::Route");
    let options = &users.attributes[0].options;
    assert_eq!(options[0].name, "path");
    assert_eq!(
        options[0].value,
        RuntimeAttributeValue::String("/users".into())
    );
    assert!(!options[0].defaulted);
    assert_eq!(options[1].name, "method");
    assert_eq!(
        options[1].value,
        RuntimeAttributeValue::EnumVariant {
            type_name: "Method".into(),
            variant: "Get".into(),
        }
    );
    assert!(options[1].defaulted);

    let hidden = metadata.iter().find(|item| item.name == "hidden").unwrap();
    assert_eq!(hidden.visibility, CallableVisibility::Private);
    assert_eq!(
        hidden.attributes[0].options[1].value,
        RuntimeAttributeValue::EnumVariant {
            type_name: "Method".into(),
            variant: "Post".into(),
        }
    );
}

#[test]
fn decorated_callable_metadata_uses_public_callable_identity() {
    let source = r#"
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[decorator]
        fn wrap(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 1i32;
        };
        #[Route(path: "/sum")]
        #[decorator(wrap)]
        export fn calculate(value: i32) -> i32 { return value * 2i32; };
        fn main() -> int { return int(value: calculate(value: 3i32)); };
    "#;
    let engine = Engine::default();
    let program = engine.compile_source(source).unwrap();
    let metadata = program.runtime_callable_metadata();
    assert_eq!(metadata.len(), 1, "{metadata:#?}");
    assert_eq!(metadata[0].name, "calculate");
    assert_eq!(metadata[0].visibility, CallableVisibility::Public);
    assert!(metadata[0].decorated);
    assert_eq!(metadata[0].attributes[0].name, "Route");
    assert_eq!(
        metadata[0].attributes[0].options[0].value,
        RuntimeAttributeValue::String("/sum".into())
    );
    assert_eq!(engine.execute_compiled(&program).unwrap().exit_status, 7);
}

#[test]
fn imported_metadata_keeps_module_identity_and_private_visibility() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("handlers.spar");
    std::fs::write(
        &module,
        r#"
            #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
            struct Route { path: string; };
            #[Route(path: "/external")]
            export fn external() -> int { return 1; };
            #[Route(path: "/internal")]
            private fn internal() -> int { return 2; };
        "#,
    )
    .unwrap();
    let source = "use mod handlers as h; fn main() -> int { return h::external(); };";
    let engine = Engine::new(CompileOptions {
        base_dir: root.path().to_path_buf(),
        ..CompileOptions::default()
    });
    let metadata = engine.discover_runtime_callables(source).unwrap();
    let external = metadata
        .iter()
        .find(|item| item.name == "external")
        .unwrap();
    assert_eq!(external.module, module);
    assert_eq!(external.visibility, CallableVisibility::Public);
    let internal = metadata
        .iter()
        .find(|item| item.name == "internal")
        .unwrap();
    assert_eq!(internal.module, module);
    assert_eq!(internal.visibility, CallableVisibility::Private);
    assert_eq!(engine.execute_source(source).unwrap().exit_status, 1);
}

#[test]
fn compiled_cache_retains_metadata_without_reparsing_source() {
    let engine = Engine::default();
    let program = engine.compile_source(ROUTES).unwrap();
    let bytes = program.to_cache_bytes().unwrap();
    let restored =
        spar::compiled::CompiledProgram::from_cache_bytes(&bytes, CompileOptions::default())
            .unwrap();
    let metadata = restored.runtime_callable_metadata();
    assert_eq!(metadata.len(), 2);
    assert_eq!(metadata[0].attributes.len(), 1);
}

#[test]
fn generic_decorator_infers_callable_signature_and_captures_next() {
    let source = r#"
        #[decorator]
        fn twice<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
            return fn(value: T) => next(value: next(value: value));
        };
        #[decorator(twice)]
        fn addOne(value: i32) -> i32 { return value + 1i32; };
        fn main() -> int { return int(value: addOne(value: 3i32)); };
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
fn decorated_generic_target_keeps_signature_and_initializes_once_per_type() {
    let source = r#"
        var mut wraps: int = 0;
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[decorator]
        fn once<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
            wraps = wraps + 1;
            return fn(value: T) => next(value: value);
        };
        #[Route(path: "/generic")]
        #[decorator(once)]
        fn generic<T>(value: T) -> T { return value; };
        fn main() -> int {
            var first: i32 = generic(value: 3i32);
            var second: string = generic(value: "hi");
            var third: i32 = generic<i32>(value: 2i32);
            if second != "hi" { return 98; }
            if wraps != 2 { return 99; }
            return int(value: first + third);
        };
    "#;
    let engine = Engine::default();
    let program = engine.compile_source(source).unwrap();
    let metadata = program.runtime_callable_metadata();
    let generic = metadata.iter().find(|item| item.name == "generic").unwrap();
    assert!(generic.decorated);
    assert_eq!(generic.type_parameters.len(), 1);
    assert_eq!(generic.attributes[0].name, "Route");
    assert_eq!(engine.execute_compiled(&program).unwrap().exit_status, 5);
    let restored = spar::compiled::CompiledProgram::from_cache_bytes(
        &program.to_cache_bytes().unwrap(),
        CompileOptions::default(),
    )
    .unwrap();
    assert_eq!(engine.execute_compiled(&restored).unwrap().exit_status, 5);
}

#[test]
fn decorated_generic_target_rejects_incompatible_callable_signature() {
    let source = r#"
        #[decorator]
        fn onlyInt(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return next;
        };
        #[decorator(onlyInt)]
        fn generic<T>(value: T) -> T { return value; };
    "#;
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("callable signature does not match")),
        "{errors:#?}"
    );
}

#[test]
fn decorated_generic_target_preserves_runtime_type_bindings() {
    let source = r#"
        #[decorator]
        fn forward<T>(next: fn(value: Record, key: string) -> Option<T>) -> fn(value: Record, key: string) -> Option<T> {
            return fn(value: Record, key: string) => next(value: value, key: key);
        };
        #[decorator(forward)]
        fn read<T>(value: Record, key: string) -> Option<T> {
            return value.getAs<T>(key: key);
        };
        fn main() -> int {
            var item: Record = { number: 7; text: "hi"; };
            if read<string>(value: item, key: "text").unwrap() != "hi" { return 90; }
            return read<int>(value: item, key: "number").unwrap();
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
fn imported_decorated_generic_target_keeps_type_arguments() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("provider.spar"),
        r#"
            #[decorator]
            fn forward<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
                return fn(value: T) => next(value: value);
            };
            #[decorator(forward)]
            export fn identity<T>(value: T) -> T { return value; };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        fn main() -> int { return int(value: p::identity<i32>(value: 9i32)); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        9
    );
    let selective = r#"
        use mod provider::identity;
        fn main() -> int { return int(value: identity<i32>(value: 8i32)); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(selective)
            .unwrap()
            .exit_status,
        8
    );
}

#[test]
fn imported_decorated_generic_factory_is_shared_by_concrete_type() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("provider.spar"),
        r#"
            var mut wraps: int = 0;
            #[decorator]
            fn count<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
                wraps = wraps + 1;
                return next;
            };
            #[decorator(count)]
            export fn identity<T>(value: T) -> T { return value; };
            export fn wrapCount() -> int { return wraps; };
        "#,
    )
    .unwrap();
    std::fs::write(
        root.path().join("first.spar"),
        r#"
            use mod provider as p;
            export fn call() -> int {
                var items: List<int> = [1];
                var result: List<int> = p::identity<List<int>>(value: items);
                return p::identity<int>(value: result[0]);
            };
        "#,
    )
    .unwrap();
    std::fs::write(
        root.path().join("second.spar"),
        r#"
            use mod provider as p;
            export fn call() -> int {
                var items: List<int> = [2];
                var result: List<int> = p::identity<List<int>>(value: items);
                return p::identity<int>(value: result[0]);
            };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        use mod first as a;
        use mod second as b;
        fn main() -> int {
            var left: int = a::call();
            var right: int = b::call();
            if p::wrapCount() != 2 { return 99; }
            return left + right;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        3
    );
}

#[test]
fn imported_decorated_generic_factory_shares_injected_builtin_types() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("provider.spar"),
        r#"
            var mut wraps: int = 0;
            #[decorator]
            fn count<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
                wraps = wraps + 1;
                return next;
            };
            #[decorator(count)]
            export fn identity<T>(value: T) -> T { return value; };
            export fn wrapCount() -> int { return wraps; };
        "#,
    )
    .unwrap();
    for module in ["first", "second"] {
        std::fs::write(
            root.path().join(format!("{module}.spar")),
            r#"
                use mod provider as p;
                use pkg std::random::{ bytes };
                export fn call() -> int {
                    var blob: Bytes = bytes(count: 2);
                    var direct: Bytes = p::identity<Bytes>(value: blob);
                    var items: List<Bytes> = [direct];
                    var nested: List<Bytes> = p::identity<List<Bytes>>(value: items);
                    return nested[0].length();
                };
            "#,
        )
        .unwrap();
    }
    let source = r#"
        use mod provider as p;
        use mod first as a;
        use mod second as b;
        fn main() -> int {
            var left: int = a::call();
            var right: int = b::call();
            if p::wrapCount() != 2 { return 99; }
            return left + right;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        4
    );
}

#[test]
fn imported_decorated_generic_factory_distinguishes_nominal_origins() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("provider.spar"),
        r#"
            var mut wraps: int = 0;
            #[decorator]
            fn count<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
                wraps = wraps + 1;
                return next;
            };
            #[decorator(count)]
            export fn identity<T>(value: T) -> T { return value; };
            export fn wrapCount() -> int { return wraps; };
        "#,
    )
    .unwrap();
    for (module, value) in [("first", 1), ("second", 2)] {
        std::fs::write(
            root.path().join(format!("{module}.spar")),
            format!(
                r#"
                    use mod provider as p;
                    struct Item {{ value: int; }};
                    export fn call() -> int {{
                        var item: Item = Item(value: {value});
                        var items: List<Item> = [item];
                        var result: List<Item> = p::identity<List<Item>>(value: items);
                        return result[0].value;
                    }};
                "#
            ),
        )
        .unwrap();
    }
    let source = r#"
        use mod provider as p;
        use mod first as a;
        use mod second as b;
        fn main() -> int {
            var left: int = a::call();
            var right: int = b::call();
            if p::wrapCount() != 2 { return 99; }
            return left + right;
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        3
    );
}

#[test]
fn recursive_decorated_generic_calls_reuse_each_instantiation() {
    let source = r#"
        var mut wraps: int = 0;
        #[decorator]
        fn once<T>(next: fn(value: T, remaining: int) -> T) -> fn(value: T, remaining: int) -> T {
            wraps = wraps + 1;
            return next;
        };
        #[decorator(once)]
        fn countdown<T>(value: T, remaining: int) -> T {
            if remaining == 0 { return value; }
            return countdown<T>(value: value, remaining: remaining - 1);
        };
        fn main() -> int {
            if countdown<int>(value: 4, remaining: 3) != 4 { return 97; }
            if countdown<string>(value: "ok", remaining: 2) != "ok" { return 98; }
            if wraps != 2 { return 99; }
            return 0;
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
fn decorated_generic_void_target_executes() {
    let source = r#"
        var mut calls: int = 0;
        #[decorator]
        fn forward<T>(next: fn(value: T) -> void) -> fn(value: T) -> void {
            return next;
        };
        #[decorator(forward)]
        fn consume<T>(value: T) -> void {
            calls = calls + 1;
            return;
        };
        fn main() -> int {
            consume(value: 1i32);
            consume(value: "a");
            return calls;
        };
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
fn imported_generic_decorator_stacks_on_generic_target() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("provider.spar"),
        r#"
            #[decorator]
            export fn forward<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
                return fn(value: T) => next(value: value);
            };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        var mut wraps: int = 0;
        #[decorator]
        fn count<T>(next: fn(value: T) -> T) -> fn(value: T) -> T {
            wraps = wraps + 1;
            return next;
        };
        #[decorator(count)]
        #[decorator(p::forward)]
        fn identity<T>(value: T) -> T { return value; };
        fn main() -> int {
            var first: i32 = identity(value: 2i32);
            var second: i32 = identity(value: 4i32);
            if identity(value: "hi") != "hi" { return 90; }
            if wraps != 2 { return 91; }
            return int(value: first + second);
        };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(root.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        6
    );
}

#[test]
fn prepared_handles_call_public_functions_and_decorated_globals() {
    let source = r#"
        #[attribute(target: AttributeTarget::Function, retention: AttributeRetention::Runtime)]
        struct Route { path: string; };
        #[decorator]
        fn offset(next: fn(value: i32) -> i32) -> fn(value: i32) -> i32 {
            return fn(value: i32) => next(value: value) + 3i32;
        };
        #[Route(path: "/plain")]
        export fn plain(value: i32) -> i32 { return value + 1i32; };
        #[Route(path: "/wrapped")]
        #[decorator(offset)]
        export fn wrapped(value: i32) -> i32 { return value * 2i32; };
        #[Route(path: "/hidden")]
        private fn hidden(value: i32) -> i32 { return value; };
    "#;
    let engine = Engine::default();
    let program = engine.compile_source(source).unwrap();
    let handlers = engine
        .prepare_runtime_callables(
            &program,
            &i32_handler_signature(),
            RuntimeContext::new(".".into()),
        )
        .unwrap();
    assert_eq!(handlers.len(), 2);
    let plain = handlers
        .iter()
        .find(|item| item.metadata.name == "plain")
        .unwrap();
    let wrapped = handlers
        .iter()
        .find(|item| item.metadata.name == "wrapped")
        .unwrap();
    assert_eq!(
        plain
            .call(
                vec![Value::Fixed(spar::numeric::FixedValue::I32(4))],
                RuntimeContext::new(".".into()),
            )
            .unwrap(),
        Value::Fixed(spar::numeric::FixedValue::I32(5))
    );
    assert_eq!(
        wrapped
            .call(
                vec![Value::Fixed(spar::numeric::FixedValue::I32(4))],
                RuntimeContext::new(".".into()),
            )
            .unwrap(),
        Value::Fixed(spar::numeric::FixedValue::I32(11))
    );
    let wrong_signature = SparType::Function {
        params: vec![],
        return_type: Box::new(SparType::Int),
    };
    assert!(engine
        .prepare_runtime_callables(&program, &wrong_signature, RuntimeContext::new(".".into()),)
        .unwrap()
        .is_empty());
}
