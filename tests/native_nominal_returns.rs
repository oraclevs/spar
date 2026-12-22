use spar::ast::SparType;
use spar::{CompileOptions, Engine, NativeFunction, NativeMethod, NativeRegistry, Value};

fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(fields.into_iter().collect())
}

#[test]
fn native_struct_returns_keep_nominal_identity_in_bytecode_and_tree_paths() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "make",
            vec![],
            SparType::Named("Outer".into()),
            false,
            |_context, _args| Ok(object([("inner", object([("value", Value::Int(7))]))])),
        ))
        .unwrap();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "maybe",
            vec![],
            SparType::Applied {
                name: "Option".into(),
                arguments: vec![SparType::Named("Outer".into())],
            },
            false,
            |_context, _args| {
                Ok(Value::Option(Some(Box::new(object([(
                    "inner",
                    object([("value", Value::Int(7))]),
                )])))))
            },
        ))
        .unwrap();
    natives
        .register_method(NativeMethod::sync(
            "Inner",
            "makeOuter",
            SparType::Named("Inner".into()),
            vec![],
            SparType::Named("Outer".into()),
            false,
            |_context, _args| Ok(object([("inner", object([("value", Value::Int(7))]))])),
        ))
        .unwrap();
    let outcome = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    })
    .execute_source(
        r#"
        struct Inner { value: int; };
        struct Outer { inner: Inner; };
        struct Impostor { inner: Inner; };
        fn main() -> int {
            var fast: Dynamic = nativeTest::make();
            var slow: Dynamic = scope { nativeTest::make() };
            if !fast.is<Outer>() || !slow.is<Outer>() { return 1; }
            if fast.is<Impostor>() || slow.is<Impostor>() { return 2; }
            var first: Outer = fast.tryAs<Outer>().unwrap();
            var second: Outer = slow.tryAs<Outer>().unwrap();
            var nested: Dynamic = first.inner;
            if !nested.is<Inner>() || second.inner.value != 7 { return 3; }
            var optional: Dynamic = nativeTest::maybe().unwrap();
            if !optional.is<Outer>() { return 4; }
            var receiver: Inner = Inner(value: 1);
            var methodOutput: Dynamic = receiver.makeOuter();
            if !methodOutput.is<Outer>() { return 5; }
            var methodTree: Dynamic = scope { receiver.makeOuter() };
            if !methodTree.is<Outer>() { return 6; }
            return 0;
        };
        "#,
    )
    .expect("native return values should keep declared struct identity");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn native_union_return_selects_unique_struct_member_in_bytecode_and_tree() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "makeUnion",
            vec![],
            SparType::Union(vec![SparType::Named("Outer".into()), SparType::Int]),
            false,
            |_context, _args| Ok(object([("value", Value::Int(7))])),
        ))
        .unwrap();
    let outcome = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    })
    .execute_source(
        r#"
        struct Outer { value: int; };
        fn main() -> int {
            var fast: Dynamic = nativeTest::makeUnion();
            var slow: Dynamic = scope { nativeTest::makeUnion() };
            if !fast.is<Outer>() || !slow.is<Outer>() { return 1; }
            if fast.is<int>() || slow.is<int>() { return 2; }
            return 0;
        };
        "#,
    )
    .expect("unique union member should determine native struct identity");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn invalid_native_struct_returns_raise_typed_errors_in_bytecode_and_tree() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "invalid",
            vec![],
            SparType::Named("Outer".into()),
            false,
            |_context, _args| Ok(object([("other", Value::String("bad".into()))])),
        ))
        .unwrap();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "wrongType",
            vec![],
            SparType::Named("Outer".into()),
            false,
            |_context, _args| Ok(object([("value", Value::String("bad".into()))])),
        ))
        .unwrap();
    let engine = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    });
    for call in ["nativeTest::invalid()", "scope { nativeTest::invalid() }"] {
        let source =
            format!("struct Outer {{ value: int; }}; fn main() -> int {{ {call}; return 0; }};");
        let errors = engine
            .execute_source(&source)
            .expect_err("invalid native output must fail before it is given struct identity");
        assert!(
            errors.iter().any(|error| {
                let text = error.to_string();
                text.contains("native return type mismatch")
                    && text.contains("missing field 'value'")
            }),
            "unexpected errors for {call}: {errors:?}"
        );
    }
    let errors = engine
        .execute_source(
            "struct Outer { value: int; }; fn main() -> int { nativeTest::wrongType(); return 0; };",
        )
        .expect_err("native struct fields must match their declared types");
    assert!(errors.iter().any(|error| {
        let text = error.to_string();
        text.contains("native return type mismatch")
            && text.contains("Outer.value")
            && text.contains("expected int")
    }));
}

#[test]
fn ambiguous_native_union_return_is_rejected() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "ambiguous",
            vec![],
            SparType::Union(vec![
                SparType::Named("Outer".into()),
                SparType::Named("Impostor".into()),
            ]),
            false,
            |_context, _args| Ok(object([("value", Value::Int(7))])),
        ))
        .unwrap();
    let errors = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    })
    .execute_source(
        r#"
        struct Outer { value: int; };
        struct Impostor { value: int; };
        fn main() -> int {
            nativeTest::ambiguous();
            return 0;
        };
        "#,
    )
    .expect_err("raw object matching two nominal union members has no unique identity");
    assert!(errors
        .iter()
        .any(|error| error.to_string().contains("ambiguous")));
}

#[test]
fn malformed_native_option_return_is_rejected_in_bytecode_and_tree() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "badOption",
            vec![],
            SparType::Applied {
                name: "Option".into(),
                arguments: vec![SparType::Named("Outer".into())],
            },
            false,
            |_context, _args| Ok(object([("value", Value::Int(7))])),
        ))
        .unwrap();
    let engine = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    });
    for call in [
        "nativeTest::badOption()",
        "scope { nativeTest::badOption() }",
    ] {
        let source =
            format!("struct Outer {{ value: int; }}; fn main() -> int {{ {call}; return 0; }};");
        let errors = engine
            .execute_source(&source)
            .expect_err("a plain object cannot satisfy Option<Outer>");
        assert!(
            errors.iter().any(|error| {
                let text = error.to_string();
                text.contains("native return type mismatch") && text.contains("Option<Outer>")
            }),
            "unexpected errors for {call}: {errors:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn bundled_process_resource_stays_opaque_and_usable() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::process::{spawn, pid, wait};
            fn main() -> int {
                var child: Process = spawn(program: "/bin/true", args: []);
                if pid(process: child) <= 0 { return 1; }
                var status: ProcessStatus = wait(process: child);
                if !status.success { return 2; }
                return 0;
            };
            "#,
        )
        .expect("bundled Process keeps its native resource representation");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn user_declared_process_does_not_inherit_bundled_resource_exception() {
    let mut natives = NativeRegistry::new();
    natives
        .register(NativeFunction::sync(
            "nativeTest",
            "fakeProcess",
            vec![],
            SparType::Named("Process".into()),
            false,
            |context, _args| Ok(Value::Resource(context.resources_mut().insert(()))),
        ))
        .unwrap();
    let errors = Engine::new(CompileOptions {
        natives,
        ..CompileOptions::default()
    })
    .execute_source("struct Process {}; fn main() -> int { nativeTest::fakeProcess(); return 0; };")
    .expect_err("local Process declaration is a data struct, not a resource handle");
    assert!(errors.iter().any(|error| {
        let text = error.to_string();
        text.contains("native return type mismatch") && text.contains("expected Process")
    }));
}

#[cfg(unix)]
#[test]
fn command_result_and_list_payloads_keep_imported_nominal_identity() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::command as command;
            use pkg std::command::{CommandOutput, CommandError, CommandSpec};
            fn main() -> int {
                var ok = command::run(program: "/bin/true");
                if ok.isErr() { return 1; }
                var typedOutput: CommandOutput = ok.unwrap();
                var output: Dynamic = typedOutput;
                if !output.is<CommandOutput>() || output.is<CommandError>() { return 2; }
                var bad = command::run(program: "/bin/false");
                if bad.isOk() { return 3; }
                var typedFailure: CommandError = bad.unwrapErr();
                var failure: Dynamic = typedFailure;
                if !failure.is<CommandError>() || failure.is<CommandOutput>() { return 4; }
                var batch = command::runAll(steps: [CommandSpec(program: "/bin/true")]);
                if batch.length() != 1 || batch[0].isErr() { return 5; }
                var batchOutput: Dynamic = batch[0].unwrap();
                if !batchOutput.is<CommandOutput>() { return 6; }
                return 0;
            };
            "#,
        )
        .expect("command native results should retain imported struct identity");
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn nominal_http_response_remains_usable_by_native_methods() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::http::{HttpResponse};
            fn main() -> int {
                var response: HttpResponse = HttpResponse(status: 200, body: "ok");
                if response.text() != "ok" || !response.isSuccess() { return 1; }
                var observed: Dynamic = response;
                if !observed.is<HttpResponse>() { return 2; }
                return 0;
            };
            "#,
        )
        .expect("native HTTP methods should accept nominal response receivers");
    assert_eq!(outcome.exit_status, 0);
}
