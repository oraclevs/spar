use std::fs;

use spar::{CompileOptions, Compiler, Engine};

#[test]
fn record_is_a_builtin_dynamic_object_type() {
    let source = r#"
        var user: Record = { name: "Obi"; age: 24; active: true; };
        function main() -> int { return 0; };
    "#;

    Engine::default()
        .check_source(source)
        .expect("Record should accept ordinary object literals without a declared shape");
}

#[test]
fn record_type_does_not_disable_declared_struct_shape_checks() {
    // A bare `{ ... }` object literal can no longer implicitly construct a
    // named struct type at all (must call `User(...)`), a stricter, earlier
    // check than the old "missing field" one this test originally probed —
    // still a rejection, just for a more fundamental reason.
    let source = r#"
        struct User { name: string; age: int; };
        var user: User = { name: "Obi"; };
        function main() -> int { return 0; };
    "#;

    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("User")),
        "{errors:?}"
    );
}

#[test]
fn compiles_multi_file_project_end_to_end() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("shared.spar"),
        "export var port: int = 8080;\n",
    )
    .unwrap();
    let source = "use mod shared as shared;\nexport var port: int = shared.port;\n";
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(source);

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["port"],
        spar::ConfigValue::Int(8080)
    );
}

#[test]
fn imported_constructor_values_keep_their_origin_with_absolute_and_relative_entry_paths() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("model.spar"),
        "export struct Foo { id: int; };\nexport struct Bar { id: int; };\nexport fn make() -> Foo { return Foo(id: 1); };\n",
    )
    .unwrap();
    let entry = temp.path().join("main.spar");
    fs::write(
        &entry,
        concat!(
            "use mod model as model;\n",
            "fn main() -> int {\n",
            "    var fromModule: Dynamic = model::make();\n",
            "    var direct: Dynamic = model::Foo(id: 1);\n",
            "    var other: Dynamic = model::Bar(id: 1);\n",
            "    if !fromModule.is<model::Foo>() { return 1; }\n",
            "    if !direct.is<model::Foo>() { return 2; }\n",
            "    if fromModule != direct { return 3; }\n",
            "    if fromModule == other { return 4; }\n",
            "    return 0;\n",
            "};\n",
        ),
    )
    .unwrap();

    for path in [entry.as_os_str(), std::ffi::OsStr::new("main.spar")] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_spar"))
            .current_dir(temp.path())
            .arg("exec")
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: status={:?}, stderr={}",
            path.to_string_lossy(),
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn config_nominal_equality_ignores_source_file_metadata() {
    use spar::evaluator::{ConfigNominal, ConfigValue, NominalId, NominalKind};

    let first = ConfigNominal {
        identity: NominalId {
            module: "/model.spar".into(),
            name: "Foo".into(),
        },
        kind: NominalKind::Struct,
        type_arguments: vec![],
        private_fields: vec![],
        private_owner_file: 1,
        value: ConfigValue::Object([("id".into(), ConfigValue::Int(1))].into_iter().collect()),
    };
    let mut second = first.clone();
    second.private_owner_file = 0;
    assert_eq!(first, second);
    second.identity.name = "Bar".into();
    assert_ne!(first, second);
}

#[test]
fn evaluates_transitive_cross_file_function_call() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("values.spar"),
        "export function value() -> int { return 42; };\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("derived.spar"),
        concat!(
            "use mod values as values;\n",
            "export var answer: int = values::value();\n",
        ),
    )
    .unwrap();
    let source = concat!(
        "use mod derived as derived;\n",
        "export var result: int = derived::answer;\n",
    );
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(source);

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["result"],
        spar::ConfigValue::Int(42)
    );
}

#[test]
fn preserves_diagnostics_from_imported_evaluation() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("broken.spar"),
        "export var answer: int = 1 / 0;\n",
    )
    .unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(concat!(
        "use mod broken as broken;\n",
        "export var result: int = broken::answer;\n",
    ));

    assert!(compilation.result.is_none());
    assert!(
        compilation
            .errors
            .iter()
            .any(|error| error.to_string().contains("division by zero")),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn rejects_transitive_aliased_import_cycle() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("a.spar"),
        concat!("use mod b as b;\n", "export var a: int = b::b;\n",),
    )
    .unwrap();
    fs::write(
        temp.path().join("b.spar"),
        concat!("use mod a as a;\n", "export var b: int = a::a;\n",),
    )
    .unwrap();
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(concat!(
        "use mod a as a;\n",
        "export var result: int = a::a;\n",
    ));

    assert!(compilation.result.is_none());
    assert!(
        compilation
            .errors
            .iter()
            .any(|error| error.to_string().contains("import cycle detected")),
        "{:?}",
        compilation.errors
    );
}

#[test]
fn resolves_field_access_on_a_cross_file_plain_var() {
    // Regression: `alias::var::field` (3-segment field access into an
    // imported plain `var`, as opposed to `alias::EnumName::Variant`)
    // used to fall through to a bogus "cyclic reference" error — the
    // evaluator's 3+-segment namespace-ref arm assumed every extra
    // segment past the import alias was itself another namespace lookup,
    // when here it's ordinary field access on the imported var's value.
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("network.spar"),
        concat!(
            "export struct Network { name: string; driver: string; };\n",
            "export var appNetwork: Network = Network(name: \"app-net\", driver: \"bridge\");\n",
        ),
    )
    .unwrap();
    let source = concat!(
        "use mod network as net;\n",
        "export var netName: string = net::appNetwork::name;\n",
    );
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(source);

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["netName"],
        spar::ConfigValue::Str("app-net".to_string())
    );
}

#[test]
fn enum_unit_variant_interpolates_without_losing_nominal_identity() {
    let source = r#"enum E { A }; export var text: string = "value ${E::A}";"#;
    let result = spar::Engine::default()
        .emit_source(source)
        .into_result()
        .unwrap();
    assert_eq!(
        result.result.unwrap().globals["text"],
        spar::ConfigValue::Str("value A".into())
    );
}

#[test]
fn named_struct_interpolation_does_not_panic() {
    let source = r#"struct S { value: int; }; export var text: string = "value ${S(value: 7)}";"#;
    let result = spar::Engine::default()
        .emit_source(source)
        .into_result()
        .unwrap();
    assert_eq!(
        result.result.unwrap().globals["text"],
        spar::ConfigValue::Str("value S".into())
    );
}

#[test]
fn retains_program_for_rendered_diagnostics() {
    let source = "var port: int = \"wrong\";\nvar enabled: bool = 42;\n";
    let compilation = Compiler::default().compile(source);
    assert!(compilation.program.is_some());
    assert!(compilation.symbols.is_some());
    assert_eq!(compilation.errors.len(), 2);

    let rendered = spar::ErrorRenderer::new(source, "invalid.spar").render_all(&compilation.errors);
    assert!(rendered.contains("invalid.spar"));
    assert!(rendered.matches("error[type]").count() >= 2, "{rendered}");
}

#[test]
fn selective_import_brings_helpers_from_the_modules_own_imports() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("colors.spar"),
        "export function red() -> string { return \"#f00\"; };\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("toolkit.spar"),
        concat!(
            "use mod colors::{ red };\n",
            "function shade() -> string { return red(); };\n",
            "export function color() -> string { return shade(); };\n",
        ),
    )
    .unwrap();
    let source = concat!(
        "use mod toolkit::{ color };\n",
        "export var picked: string = color();\n",
    );
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(source);

    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    assert_eq!(
        compilation.result.unwrap().globals["picked"],
        spar::ConfigValue::Str("#f00".to_string())
    );
}

#[test]
fn shell_interpolation_spans_point_at_the_real_source() {
    let source =
        "function demo(input: string) -> __shell { return __shell { echo -n \"${input}\"; }; };\n";
    let tokens = spar::Lexer::new(source).tokenize().unwrap();
    let program = spar::Parser::new(tokens).parse().unwrap();
    let spar::ast::TopLevelItem::Function(function) = &program.items[0] else {
        panic!("expected a function");
    };
    let mut spans = Vec::new();
    fn walk_shell(shell: &spar::ast::ShellExpr, spans: &mut Vec<(usize, usize)>) {
        for (_, step) in &shell.steps {
            let spar::ast::ShellStep::Command(command) = step else {
                continue;
            };
            for word in std::iter::once(&command.program).chain(command.args.iter()) {
                for part in &word.parts {
                    if let spar::ast::ShellWordPart::Expr(spar::ast::Expr::NamespaceRef(
                        reference,
                    )) = part
                    {
                        spans.push((reference.span.start, reference.span.end));
                    }
                }
            }
        }
    }
    for statement in &function.body.stmts {
        if let spar::ast::Statement::Return(
            spar::ast::ReturnValue::Expr(spar::ast::Expr::Shell(shell)),
            _,
        ) = statement
        {
            walk_shell(shell, &mut spans);
        }
    }
    let start = source.find("input}").unwrap();
    assert_eq!(spans, vec![(start, start + "input".len())]);
}

#[test]
fn first_class_callable_types_accept_named_functions_and_infer_closure_parameters() {
    let source = r#"
        function inc(value: int) -> int { return value + 1; };
        function main() -> int {
            var named: fn(value: int) -> int = inc;
            var closure: fn(value: int) -> int = |value: int| value + 1;
            return named(value: 1) + closure(value: 1) - 4;
        };
    "#;
    spar::Engine::default()
        .check_source(source)
        .unwrap_or_else(|errors| panic!("{errors:?}"));
}

#[test]
fn callable_assignment_rejects_incompatible_named_function_signature() {
    let source = r#"
        function inc(value: int) -> int { return value + 1; };
        function main() -> int {
            var bad: fn(value: string) -> int = inc;
            return 0;
        };
    "#;
    let errors = spar::Engine::default().check_source(source).unwrap_err();
    assert!(
        errors.iter().any(
            |error| error.to_string().contains("fn(value: string) -> int")
                || error.to_string().contains("callable")
        ),
        "{errors:?}"
    );
}

#[test]
fn closure_without_expected_or_explicit_parameter_type_is_rejected() {
    let source = r#"
        function main() -> int {
            var unknown = |value| value;
            return 0;
        };
    "#;
    let errors = spar::Engine::default().check_source(source).unwrap_err();
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("cannot infer closure parameter 'value'")),
        "{errors:?}"
    );
}

#[test]
fn struct_constructor_rejects_unknown_and_duplicate_overrides() {
    let unknown = Engine::default()
        .check_source(
            r#"
            struct User { name: string = "Unknown"; age: int = 18; };
            function main() -> int {
                var user = User(email: "x@example.com");
                return user.age;
            };
            "#,
        )
        .expect_err("unknown constructor override must fail");
    assert!(
        unknown
            .iter()
            .any(|error| error.to_string().contains("email")),
        "{unknown:?}"
    );

    let duplicate = Engine::default()
        .check_source(
            r#"
            struct User { name: string = "Unknown"; age: int = 18; };
            function main() -> int {
                var user = User(name: "A", name: "B");
                return user.age;
            };
            "#,
        )
        .expect_err("duplicate constructor override must fail");
    assert!(
        duplicate
            .iter()
            .any(|error| error.to_string().contains("duplicate")
                && error.to_string().contains("name")),
        "{duplicate:?}"
    );
}

#[test]
fn immutable_struct_binding_rejects_field_assignment() {
    let errors = Engine::default()
        .check_source(
            r#"
            struct User { name: string = "Unknown"; age: int = 18; };
            function main() -> int {
                var user = User();
                user.age = 25;
                return user.age;
            };
            "#,
        )
        .expect_err("immutable struct binding must reject field mutation");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("immutable binding 'user'")),
        "{errors:?}"
    );
}

#[test]
fn impl_blocks_reject_non_struct_targets_and_duplicate_methods() {
    let non_struct = Engine::default()
        .check_source(
            r#"
            enum UserId { First, Second };
            impl UserId {
                function value(self) -> string { return self.value; };
            };
            "#,
        )
        .expect_err("impl on a non-struct type must fail");
    assert!(non_struct.iter().any(|error| error.to_string().contains("impl") && error.to_string().contains("struct")), "{non_struct:?}");

    let duplicate = Engine::default()
        .check_source(
            r#"
            struct User { name: string = "Unknown"; };
            impl User { function name(self) -> string { return self.name; }; };
            impl User { function name(self) -> string { return self.name; }; };
            "#,
        )
        .expect_err("duplicate method definitions must fail");
    assert!(
        duplicate.iter().any(
            |error| error.to_string().contains("name") && error.to_string().contains("already")
        ),
        "{duplicate:?}"
    );
}

#[test]
fn immutable_receiver_rejects_mut_self_method_call() {
    let errors = Engine::default()
        .check_source(
            r#"
            struct User { active: bool = true; };
            impl User {
                function deactivate(mut self) -> void { self.active = false; };
            };
            function main() -> int {
                var user = User();
                user.deactivate();
                return 0;
            };
            "#,
        )
        .expect_err("mut self must require a mutable receiver binding");
    assert!(
        errors.iter().any(
            |error| error.to_string().contains("mutable") && error.to_string().contains("user")
        ),
        "{errors:?}"
    );
}

#[test]
fn private_impl_method_is_not_available_to_external_callers() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("user.spar"),
        r#"
            export struct User { name: string = "Obi"; };
            impl User {
                export function publicName(self) -> string { return self.normalized(); };
                private function normalized(self) -> string { return self.name; };
            };
            "#,
    )
    .unwrap();
    let errors = Engine::default()
        .with_base_dir(root.path())
        .check_source(
            r#"
            use mod user::User;
            function main() -> int {
                var user = User();
                var value: string = user.normalized();
                return value.length();
            };
            "#,
        )
        .expect_err("private helper must not be callable from ordinary code");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("private")
                && error.to_string().contains("normalized")),
        "{errors:?}"
    );
}

#[test]
fn structured_pipe_does_not_skip_an_explicit_first_parameter() {
    let errors = Engine::default()
        .check_source(
            r#"
            fn decorate(prefix: string, value: int) -> int { return value; };
            fn main() -> int {
                var value: int = 5 | decorate(prefix: "value=");
                return value;
            };
            "#,
        )
        .expect_err("the piped value must bind the first declared parameter");
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("prefix")
                && (message.contains("duplicate")
                    || message.contains("already")
                    || message.contains("twice"))
        }),
        "{errors:?}"
    );
}

#[test]
fn structured_pipe_does_not_skip_an_incompatible_first_parameter() {
    let errors = Engine::default()
        .check_source(
            r#"
            fn decorate(prefix: string, value: int) -> int { return value; };
            fn main() -> int {
                return 5 | decorate(value: 7);
            };
            "#,
        )
        .expect_err("a later compatible parameter must not receive the piped value");
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("decorate") && message.contains("int") && message.contains("string")
        }),
        "{errors:?}"
    );
}

#[test]
fn structured_pipe_typechecks_function_calls_and_reports_input_mismatch() {
    Engine::default()
        .check_source(
            r#"
            function add(value: int, amount: int) -> int { return value + amount; };
            function main() -> int {
                var value: int = 5 | add(amount: 3);
                return value;
            };
            "#,
        )
        .expect("structured pipe should inject the lhs as the first callable argument");

    let errors = Engine::default()
        .check_source(
            r#"
            function add(value: int, amount: int) -> int { return value + amount; };
            function main() -> int {
                var value: int = "bad" | add(amount: 3);
                return value;
            };
            "#,
        )
        .expect_err("structured pipe must reject an incompatible lhs type");
    assert!(
        errors.iter().any(|error| {
            let message = error.to_string();
            message.contains("structured pipe") && message.contains("string")
        }),
        "{errors:?}"
    );
}

#[test]
fn table_is_a_builtin_generic_type_with_schema_aware_methods() {
    let source = r#"
        function inspect(rows: Table<Record>) -> int {
            var copied: List<Record> = rows.rows();
            var first: Table<Record> = rows.take(count: 1);
            var rest: Table<Record> = rows.skip(count: 1);
            var columns: List<string> = rows.columns();
            var schema: Schema = rows.schema();
            if rows.isEmpty() || schema != schema { return 0; }
            return first.length() + rest.length() + copied.length() + columns.length();
        };
        function main() -> int { return 0; };
    "#;

    Engine::default()
        .check_source(source)
        .expect("Table<Record> and its materialized methods should typecheck");
}

#[test]
fn table_requires_exactly_one_type_argument() {
    let errors = Engine::default()
        .check_source("var rows: Table; function main() -> int { return 0; };")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("Table")
                && error.to_string().contains("1 type argument")),
        "{errors:?}"
    );
}

#[test]
fn stream_type_requires_exactly_one_type_argument() {
    let ok = Engine::default().check_source(
        r#"
            function identity(stream: Stream<int>) -> Stream<int> { return stream; };
            "#,
    );
    assert!(ok.is_ok(), "Stream<int> should resolve: {ok:?}");

    let errors = Engine::default()
        .check_source("function invalid(stream: Stream) -> void { return; };")
        .expect_err("bare Stream must require an element type");
    assert!(
        errors.iter().any(|error| error
            .to_string()
            .contains("type 'Stream' expects 1 type argument")),
        "{errors:?}"
    );
}

#[test]
fn mixed_structured_pipelines_are_rejected_in_byte_only_shell_surfaces() {
    let substitution = Engine::default()
        .check_source(
            r#"
            function main() -> int {
                var value: string = $(printf x | from lines | to lines | cat);
                return 0;
            };
            "#,
        )
        .expect_err("mixed command substitution is not supported in v1");
    assert!(
        substitution
            .iter()
            .any(|error| error.to_string().contains("command substitution")
                && error.to_string().contains("structured mixed pipelines")),
        "{substitution:?}"
    );

    let exec_shell = Engine::default()
        .check_source(
            r#"
            function main() -> int {
                exec __shell { printf x | from lines | to lines | cat; };
                return 0;
            };
            "#,
        )
        .expect_err("exec __shell must not erase structured stages");
    assert!(
        exec_shell
            .iter()
            .any(|error| error.to_string().contains("exec")
                && error.to_string().contains("structured mixed pipelines")),
        "{exec_shell:?}"
    );
}

#[test]
fn shell_diagnostics_talk_about_shell_result_and_the_tilde_marker() {
    let substitution = Engine::default()
        .check_source(
            r#"
            function main() -> ShellResult<int, string> {
                var v: string = $(echo "[1]" | from json | to json);
                return 0;
            };
            "#,
        )
        .expect_err("mixed command substitution is not supported");
    let text = format!("{substitution:?}");
    assert!(!text.contains("__shell"), "{text}");
    assert!(text.contains("ShellResult"), "{text}");

    let exec_shell = Engine::default()
        .check_source(
            r#"
            function main() -> int {
                exec __shell { printf x | from lines | to lines | cat; };
                return 0;
            };
            "#,
        )
        .expect_err("exec must not erase structured stages");
    let text = format!("{exec_shell:?}");
    assert!(!text.contains("normal `__shell"), "{text}");
    assert!(text.contains("ShellResult"), "{text}");
}
