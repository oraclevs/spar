use spar::{formatter::format_source, CompileOptions, Compiler, ConfigValue, Engine};

fn run(source: &str) -> i32 {
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("cast program failed: {errors:?}\n{source}"))
        .exit_status
}

fn error(source: &str) -> String {
    format!(
        "{:?}",
        Engine::default()
            .execute_source(source)
            .expect_err("should fail")
    )
}

#[test]
fn exact_numeric_casts_in_bytecode_and_tree_paths() {
    assert_eq!(
        run(r#"
        fn widen(x: i32) -> i64 { return x as i64; };
        fn main() -> int {
            var small: i32 = 12i32;
            var wide: i64 = widen(x: small);
            var direct: float = wide as float;
            var tree: float = scope { wide as float };
            if direct != 12.0 || tree != 12.0 { return 1; }
            if (direct as i8) != 12i8 { return 2; }
            if (12u64 as int) != 12 { return 3; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn rejects_overflow_fractional_and_precision_losing_casts() {
    for source in [
        "fn main() -> int { var x: i8 = 128 as i8; if x == x { return 0; } return 0; };",
        "fn main() -> int { var x: u8 = (-1) as u8; if x == x { return 0; } return 0; };",
        "fn main() -> int { var x: int = 1.5 as int; if x == x { return 0; } return 0; };",
        "fn main() -> int { var x: float = 9007199254740993 as float; if x == x { return 0; } return 0; };",
        "fn main() -> int { var x: f32 = 0.1 as f32; if x == x { return 0; } return 0; };",
    ] {
        let message = error(source);
        assert!(message.contains("checked cast"), "{message}: {source}");
    }
}

#[test]
fn fallible_cast_returns_option_for_invalid_values() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            if !(128 as? i8).isNone() { return 1; }
            if !(7 as? i8).isSome() { return 2; }
            if (7 as? i8).unwrap() != 7i8 { return 3; }
            return 0;
        };
    "#),
        0
    );
}

#[test]
fn dynamic_extraction_and_union_narrowing_are_checked() {
    assert_eq!(
        run(r#"
        fn main() -> int {
            var text: Dynamic = "00123";
            if (text as string) != "00123" { return 1; }
            if !(text as? int).isNone() { return 2; }
            var choice: string | int = 7;
            if (choice as int) != 7 { return 3; }
            if !(choice as? string).isNone() { return 4; }
            return 0;
        };
    "#),
        0
    );
    assert!(
        error("fn main() -> int { var x: Dynamic = \"hi\"; return x as int; };")
            .contains("checked cast")
    );
}

#[test]
fn rejects_unrelated_static_casts() {
    let message = error("fn main() -> int { var x: int = \"7\" as int; return x; };");
    assert!(message.contains("cannot cast string to int"), "{message}");
}

#[test]
fn formats_casts_idempotently() {
    let source = "fn main() -> int { var value: Dynamic = 7; return (value as? int).unwrap(); };";
    let formatted = format_source(source).expect("format casts");
    assert!(formatted.contains("value as? int"), "{formatted}");
    assert_eq!(format_source(&formatted).unwrap(), formatted);
}

#[test]
fn casts_in_configuration_values_and_alias_targets() {
    let source = r#"
        typeDef Small = i8;
        export var count: Small = 7 as Small;
        export var maybe: Option<Small> = 128 as? Small;
        fn main() -> int { return 0; };
    "#;
    Engine::default()
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("configuration casts failed: {errors:?}"));
}

#[test]
fn configuration_casts_resolve_imported_nominal_aliases_by_origin() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("first.spar"),
        "export enum Status { Ready, Waiting };",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("second.spar"),
        "export enum Status { Ready, Waiting };",
    )
    .unwrap();
    let source = r#"
        use mod first::{Status as FirstStatus};
        use mod second::{Status as SecondStatus};
        var raw: Dynamic = FirstStatus::Ready;
        export var matched: Option<FirstStatus> = raw as? FirstStatus;
        export var mismatched: Option<SecondStatus> = raw as? SecondStatus;
    "#;
    let compilation = Compiler::new(CompileOptions {
        base_dir: temp.path().to_path_buf(),
        ..CompileOptions::default()
    })
    .compile(source);
    assert!(compilation.errors.is_empty(), "{:?}", compilation.errors);
    let result = compilation.result.unwrap();
    let ConfigValue::Option(Some(value)) = &result.globals["matched"] else {
        panic!(
            "matching alias cast returned {:?}",
            result.globals["matched"]
        );
    };
    let ConfigValue::Nominal(nominal) = value.as_ref() else {
        panic!("matching alias cast lost nominal identity: {value:?}");
    };
    assert_eq!(nominal.identity.name, "Status");
    assert_eq!(
        nominal.kind,
        spar::evaluator::NominalKind::Enum("Ready".into())
    );
    assert_eq!(result.globals["mismatched"], ConfigValue::Option(None));
}
