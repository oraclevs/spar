use spar::Engine;

fn runs(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap()
        .exit_status
}

fn rejects(source: &str, needle: &str) {
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains(needle)),
        "expected {needle:?}, got {errors:#?}"
    );
}

#[test]
fn designated_constructor_initializes_private_fields_and_defaults() {
    let source = r#"
        struct Circle { radius: int; private area: int; perimeter: int = 7; };
        impl Circle {
            #[constructor]
            fn initialize(mut self, radius: int) -> void {
                self.radius = radius;
                self.area = radius * radius;
            };
            fn area(self) -> int { return self.area; };
        };
        fn main() -> int {
            var circle = Circle(radius: 4);
            return circle.area() + circle.perimeter;
        };
    "#;
    assert_eq!(runs(source), 23);
    let formatted = spar::formatter::format_source(source).unwrap();
    assert_eq!(runs(&formatted), 23);
}

#[test]
fn emitted_top_level_constructor_runs_its_body() {
    let source = r#"
        struct Circle { radius: int; area: int; };
        impl Circle {
            #[constructor]
            fn initialize(mut self, radius: int) -> void {
                self.radius = radius;
                self.area = radius * radius;
            };
        };
        export var circle: Circle = Circle(radius: 5);
        var sparOutput: Record = { area: circle.area; };
    "#;
    let compilation = Engine::default().emit_source(source);
    assert!(compilation.errors.is_empty(), "{:#?}", compilation.errors);
    // The source evaluator also serves direct compilation and config clients.
    let evaluated = spar::evaluator::Evaluator::evaluate(
        compilation.program.as_ref().unwrap(),
        compilation.symbols.as_ref().unwrap(),
    )
    .unwrap();
    let result = &evaluated;
    let spar::evaluator::ConfigValue::Nominal(circle) = &result.globals["circle"] else {
        panic!("top-level circle must remain nominal");
    };
    let spar::evaluator::ConfigValue::Object(fields) = &circle.value else {
        panic!("constructed circle must have fields");
    };
    assert_eq!(fields["area"], spar::evaluator::ConfigValue::Int(25));
    let json =
        spar::emit::build_emit_json(&evaluated, compilation.symbols.as_ref().unwrap()).unwrap();
    assert_eq!(json["area"], 25);
}

#[test]
fn const_function_and_constructor_modifiers_round_trip() {
    let source = r#"
        export const fn twice(value: int) -> int { return value * 2; };
        export struct Value { number: int; };
        impl Value {
            #[constructor]
            export const fn initialize(mut self, number: int) -> void {
                self.number = number;
            };
        };
    "#;
    let formatted = spar::formatter::format_source(source).unwrap();
    assert!(formatted.contains("export const fn twice"), "{formatted}");
    assert!(
        formatted.contains("export const fn initialize"),
        "{formatted}"
    );
}

#[test]
fn constructor_defaults_and_named_arguments_have_deterministic_order() {
    let source = r#"
        var mut sequence = 0;
        fn next() -> int { sequence = sequence + 1; return sequence; };
        struct Pair { first: int = next(); second: int; };
        impl Pair {
            #[constructor]
            fn build(mut self, second: int) -> void { self.second = second; };
        };
        fn main() -> int { var pair = Pair(second: next()); return pair.first * 10 + pair.second; };
    "#;
    assert_eq!(runs(source), 21);
    let overwrite = r#"
        struct Setting { value: int = 1; };
        impl Setting {
            #[constructor]
            fn set(mut self, value: int) -> void { self.value = value; };
        };
        fn main() -> int { return Setting(value: 8).value; };
    "#;
    assert_eq!(runs(overwrite), 8);
}

#[test]
fn generic_constructor_preserves_nominal_type() {
    let source = r#"
        struct Box<T> { value: T; };
        impl<T> Box<T> {
            #[constructor]
            fn wrap(mut self, value: T) -> void { self.value = value; };
            fn get(self) -> T { return self.value; };
        };
        fn main() -> int { var box: Box<int> = Box<int>(value: 9); return box.get(); };
    "#;
    assert_eq!(runs(source), 9);
}

#[test]
fn imported_constructor_and_visibility_bind_to_owner() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("provider.spar"),
        r#"
            export struct Box<T> { private value: T; };
            impl<T> Box<T> {
                #[constructor]
                export fn create(mut self, value: T) -> void { self.value = value; };
                export fn get(self) -> T { return self.value; };
            };
        "#,
    )
    .unwrap();
    let source = r#"
        use mod provider as p;
        fn main() -> int { return p::Box<int>(value: 13).get(); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(directory.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        13
    );
    let alias_source = r#"
        use mod provider::{ Box as Crate };
        fn main() -> int { return Crate<int>(value: 17).get(); };
    "#;
    assert_eq!(
        Engine::default()
            .with_base_dir(directory.path())
            .execute_source(alias_source)
            .unwrap()
            .exit_status,
        17
    );
}

#[test]
fn private_imported_constructor_cannot_be_bypassed() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("provider.spar"),
        r#"
            export struct Account { id: int; private balance: int; };
            impl Account {
                #[constructor]
                fn initialize(mut self, id: int) -> void {
                    self.id = id;
                    self.balance = 5;
                };
            };
        "#,
    )
    .unwrap();
    for source in [
        "use mod provider as p; fn main() -> int { var a = p::Account(id: 1); return 0; };",
        "use mod provider as p; fn main() -> int { var a = p::Account(id: 1, balance: 2); return 0; };",
    ] {
        let errors = Engine::default()
            .with_base_dir(directory.path())
            .check_source(source)
            .unwrap_err();
        assert!(errors.iter().any(|error| error.to_string().contains("private")), "{errors:#?}");
    }
}

#[test]
fn imported_constructor_evaluates_owner_module_field_defaults() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("provider.spar"),
        r#"
            var seed = 6;
            fn initial() -> int { return seed; };
            export struct Settings { value: int = initial(); };
            impl Settings {
                #[constructor]
                export fn create(mut self) -> void {};
            };
        "#,
    )
    .unwrap();
    let source = "use mod provider as p; fn main() -> int { return p::Settings().value; };";
    assert_eq!(
        Engine::default()
            .with_base_dir(directory.path())
            .execute_source(source)
            .unwrap()
            .exit_status,
        6
    );
}

#[test]
fn invalid_constructor_declarations_are_rejected() {
    rejects(
        "#[constructor] fn make() -> void {};",
        "only valid on an inherent struct method",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(self, x: int) -> void {}; };",
        "requires `mut self`",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self, x: int) -> int { self.x = x; return 0; }; };",
        "must explicitly return void",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn a(mut self, x: int) -> void { self.x = x; }; }; impl S { #[constructor] fn b(mut self, x: int) -> void { self.x = x; }; };",
        "more than one #[constructor]",
    );
}

#[test]
fn constructor_definite_assignment_and_escape_are_rejected() {
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self) -> void {}; };",
        "does not initialize field 'x'",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self) -> void { var x = self.x; self.x = 1; }; };",
        "read before initialization",
    );
    rejects(
        "struct S { x: int; }; fn leak(value: S) -> void {}; impl S { #[constructor] fn make(mut self) -> void { leak(value: self); self.x = 1; }; };",
        "partially initialized self cannot escape",
    );
    rejects(
        "struct S { x: int; }; impl S { fn value(self) -> int { return self.x; }; #[constructor] fn make(mut self) -> void { var x = self.value(); self.x = 1; }; };",
        "cannot call an instance method before self is fully initialized",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self, flag: bool) -> void { if flag { self.x = 1; } }; };",
        "does not initialize field 'x'",
    );
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self, flag: bool) -> void { if flag { return; } self.x = 1; }; };",
        "returns before initializing field 'x'",
    );
}

#[test]
fn marked_method_cannot_be_called_directly() {
    rejects(
        "struct S { x: int; }; impl S { #[constructor] fn make(mut self, x: int) -> void { self.x = x; }; }; fn main() -> int { var mut s = S(x: 1); s.make(x: 2); return s.x; };",
        "can only be invoked through",
    );
}
