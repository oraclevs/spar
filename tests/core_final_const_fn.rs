use spar::Engine;
use std::fs;

#[test]
fn const_functions_run_at_compile_time_and_runtime() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            const fn square(value: int) -> int { return value * value; };
            const AREA: int = square(value: 8);
            fn main() -> int {
                var input: int = 12;
                if AREA != 64 { return 1; }
                return square(value: input);
            };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 144);
}

#[test]
fn nested_generic_const_calls_and_struct_construction_preserve_types() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            struct Point { x: int; y: int = 2; };
            const fn identity<T>(value: T) -> T { return value; };
            const fn makePoint(x: int) -> Point {
                return Point(x: identity<int>(value: x));
            };
            const ORIGIN: Point = makePoint(x: 5);
            fn main() -> int { return ORIGIN.x + ORIGIN.y; };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 7);
}

#[test]
fn constant_function_branching_and_local_values_are_evaluated() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            const fn clamp(value: int) -> int {
                const LIMIT: int = 10;
                if value > LIMIT { return LIMIT; }
                return value;
            };
            const VALUE: int = clamp(value: 17);
            fn main() -> int { return VALUE; };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 10);
}

#[test]
fn constant_evaluation_rejects_recursion_limit_and_runtime_environment() {
    let recursive = r#"
        const fn forever(value: int) -> int { return forever(value: value + 1); };
        const VALUE: int = forever(value: 0);
    "#;
    let errors = Engine::default().check_source(recursive).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("limit")),
        "{errors:#?}"
    );

    let environment = r#"
        use pkg std::env::getOr;
        const VALUE: string = getOr(name: "SPAR_CONST_TEST", fallback: "safe");
    "#;
    assert!(Engine::default().check_source(environment).is_err());
}

#[test]
fn imported_generic_const_function_keeps_its_type_and_runtime_behavior() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "export const fn identity<T>(value: T) -> T { return value; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod math::identity; const SIX: int = identity<int>(value: 6); fn main() -> int { return SIX + identity<int>(value: 4); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 10);
}

#[test]
fn const_methods_and_const_constructors_work_in_required_constant_contexts() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            struct Point { x: int; private doubled: int; };
            impl Point {
                #[constructor]
                export const fn initialize(mut self, x: int) -> void {
                    self.x = x;
                    self.doubled = x * 2;
                };
                const fn total(self) -> int { return self.x + self.doubled; };
            };
            const VALUE: int = Point(x: 4).total();
            fn main() -> int { return VALUE; };
            "#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 12);
}

#[test]
fn const_function_arithmetic_overflow_is_diagnostic() {
    let source = "const fn increment(value: int) -> int { return value + 1; }; const BAD: int = increment(value: 9223372036854775807);";
    let errors = Engine::default().check_source(source).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("overflow")),
        "{errors:#?}"
    );
}

#[test]
fn const_function_uses_global_const_declared_after_its_caller() {
    let outcome = Engine::default()
        .execute_source(
            "const RESULT: int = add(value: 4); const OFFSET: int = 3; const fn add(value: int) -> int { return value + OFFSET; }; fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 7);
}

#[test]
fn imported_const_constructor_uses_owner_defaults_and_private_fields() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("point.spar"),
        r#"
        const OFFSET: int = 3;
        export struct Point { x: int; private y: int = OFFSET; };
        impl Point {
            #[constructor]
            export const fn create(mut self, x: int) -> void { self.x = x; };
            export const fn sum(self) -> int { return self.x + self.y; };
        };
        "#,
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod point::{ Point }; const TOTAL: int = Point(x: 4).sum(); fn main() -> int { return TOTAL; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 7);
}

#[test]
fn const_function_loops_and_mutable_locals_are_bounded() {
    let outcome = Engine::default()
        .execute_source(
            "const fn sum(count: int) -> int { var mut i: int = 0; var mut total: int = 0; while i < count { total = total + i; i = i + 1; } return total; }; const RESULT: int = sum(count: 5); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 10);
}

#[test]
fn namespace_imported_const_function_evaluates() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "export const fn double(value: int) -> int { return value * 2; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod math as m; const RESULT: int = m::double(value: 5); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 10);
}

#[test]
fn namespace_imported_const_function_uses_provider_private_constant() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "const OFFSET: int = 3; export const fn add(value: int) -> int { return value + OFFSET; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod math as m; const RESULT: int = m::add(value: 5); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn namespace_imported_const_function_uses_provider_private_helper() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("math.spar"),
        "const fn offset(value: int) -> int { return value + 3; }; export const fn add(value: int) -> int { return offset(value: value); };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod math as m; const RESULT: int = m::add(value: 5); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn const_function_preserves_boolean_short_circuiting() {
    let outcome = Engine::default()
        .execute_source(
            "const fn safe() -> bool { return false && (1 / 0 == 0); }; const VALUE: bool = safe(); fn main() -> int { if VALUE { return 1; } return 0; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn const_function_selects_matching_overload() {
    let outcome = Engine::default()
        .execute_source(
            "const fn choose(value: int) -> int { return 11; }; const fn choose(value: string) -> int { return 22; }; const RESULT: int = choose(value: \"hi\"); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 22);
}

#[test]
fn namespace_imported_const_constructor_evaluates() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("point.spar"),
        "export struct Point { x: int; }; impl Point { #[constructor] export const fn initialize(mut self, x: int) -> void { self.x = x; }; export const fn get(self) -> int { return self.x; }; };",
    )
    .unwrap();
    let outcome = Engine::default()
        .with_base_dir(root.path())
        .execute_source(
            "use mod point as p; const ORIGIN: p::Point = p::Point(x: 3); const VALUE: int = ORIGIN.get(); fn main() -> int { return VALUE; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 3);
}

#[test]
fn const_function_default_uses_forward_constant() {
    let outcome = Engine::default()
        .execute_source(
            "const RESULT: int = withDefault(); const OFFSET: int = 3; const fn withDefault(value: int = OFFSET) -> int { return value; }; fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 3);
}

#[test]
fn const_function_supports_pure_list_indexing() {
    let outcome = Engine::default()
        .execute_source(
            "const fn first(values: List<int>) -> int { return values[0]; }; const FIRST: int = first(values: [4, 5]); fn main() -> int { return FIRST; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 4);
}

#[test]
fn const_function_can_supply_fixed_list_length() {
    let outcome = Engine::default()
        .execute_source(
            "const fn width() -> int { return 3; }; fn main() -> int { var values: FixedList<int, width()> = [1, 2, 3]; return values.length(); };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 3);
}

#[test]
fn const_interpolation_uses_pure_expression_values() {
    let outcome = Engine::default()
        .execute_source(
            r#"const fn describe(value: int) -> string { return "value=${value}"; }; const LABEL: string = describe(value: 7); fn main() -> int { if LABEL == "value=7" { return 1; } return 0; };"#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn const_interpolation_resolves_forward_constant_dependency() {
    let outcome = Engine::default()
        .execute_source(
            r#"const LABEL: string = "value=${LATER}"; const LATER: int = 7; fn main() -> int { if LABEL == "value=7" { return 1; } return 0; };"#,
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn const_comprehension_evaluates_pure_body() {
    let outcome = Engine::default()
        .execute_source(
            "const fn double(values: List<int>) -> List<int> { return for value in values { value * 2 }; }; const VALUES: List<int> = double(values: [2, 3]); fn main() -> int { return VALUES[1]; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 6);
}

#[test]
fn const_match_evaluates_patterns_and_guards() {
    let outcome = Engine::default()
        .execute_source(
            "const fn label(value: int) -> int { return match value { 1 => 4, 2 if value > 1 => 7, _ => 0 }; }; const RESULT: int = label(value: 2); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 7);
}

#[test]
fn const_cast_uses_runtime_checked_conversion_rules() {
    let outcome = Engine::default()
        .execute_source(
            "const fn narrow(value: int) -> i8 { return value as i8; }; const RESULT: i8 = narrow(value: 12); fn main() -> int { return RESULT as int; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 12);

    let errors = Engine::default()
        .check_source("const fn narrow(value: int) -> i8 { return value as i8; }; const BAD: i8 = narrow(value: 128);")
        .unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("cast")),
        "{errors:#?}"
    );
}

#[test]
fn const_scope_preserves_local_assignment_and_shadowing() {
    let outcome = Engine::default()
        .execute_source(
            "const fn calculate(value: int) -> int { return scope { var mut value: int = value + 1; value = value * 2; value }; }; const RESULT: int = calculate(value: 3); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn const_scope_updates_enclosing_mutable_local() {
    let outcome = Engine::default()
        .execute_source(
            "const fn calculate() -> int { var mut total: int = 1; var result: int = scope { total = 3; total + 1 }; return total + result; }; const RESULT: int = calculate(); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 7);
}

#[test]
fn nested_const_scope_effects_match_runtime_expression_order() {
    let source = r#"
        const fn twice(value: int) -> int { return value * 2; };
        const fn combine(first: int, second: int) -> int { return first * 10 + second; };
        const fn calculate() -> int {
            var mut total: int = 1;
            var first: int = scope { total = total + 1; total } + total;
            var second: int = twice(value: scope { total = total + 3; total });
            var third: int = combine(
                first: scope { total = total + 1; total },
                second: scope { total = total + 1; total },
            );
            return first + second + third + total;
        };
        fn runtimeCalculate() -> int {
            var mut total: int = 1;
            var first: int = scope { total = total + 1; total } + total;
            var second: int = twice(value: scope { total = total + 3; total });
            var third: int = combine(
                first: scope { total = total + 1; total },
                second: scope { total = total + 1; total },
            );
            return first + second + third + total;
        };
        const RESULT: int = calculate();
        fn main() -> int {
            if RESULT != runtimeCalculate() { return 1; }
            return RESULT;
        };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 88);
}

#[test]
fn const_constructor_and_method_arguments_preserve_scope_effects() {
    let source = r#"
        struct Box { value: int; };
        impl Box {
            #[constructor]
            const fn initialize(mut self, value: int) -> void { self.value = value; };
            const fn add(self, amount: int) -> int { return self.value + amount; };
        };
        const fn calculate() -> int {
            var mut total: int = 1;
            var item: Box = Box(value: scope { total = total + 1; total });
            var result: int = item.add(amount: scope { total = total + 2; total });
            return result + total;
        };
        fn runtimeCalculate() -> int {
            var mut total: int = 1;
            var item: Box = Box(value: scope { total = total + 1; total });
            var result: int = item.add(amount: scope { total = total + 2; total });
            return result + total;
        };
        const RESULT: int = calculate();
        fn main() -> int {
            if RESULT != runtimeCalculate() { return 1; }
            return RESULT;
        };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 10);
}

#[test]
fn const_auto_constructor_arguments_preserve_scope_effects_in_source_order() {
    let source = r#"
        struct Pair { first: int; second: int; };
        const fn calculate() -> int {
            var mut total: int = 1;
            var pair: Pair = Pair(
                first: scope { total = total + 1; total },
                second: scope { total = total + 2; total },
            );
            return pair.first * 10 + pair.second + total;
        };
        fn runtimeCalculate() -> int {
            var mut total: int = 1;
            var pair: Pair = Pair(
                first: scope { total = total + 1; total },
                second: scope { total = total + 2; total },
            );
            return pair.first * 10 + pair.second + total;
        };
        const RESULT: int = calculate();
        fn main() -> int {
            if RESULT != runtimeCalculate() { return 1; }
            return RESULT;
        };
    "#;
    let outcome = Engine::default().execute_source(source).unwrap();
    assert_eq!(outcome.exit_status, 28);
}

#[test]
fn const_map_literal_evaluates_keys_values_and_replacement() {
    let outcome = Engine::default()
        .execute_source(
            "const VALUES: Map<int, string> = { 9: \"first\", 9: \"last\" }; fn main() -> int { if VALUES.get(key: 9).unwrap() == \"last\" { return 1; } return 0; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 1);
}

#[test]
fn const_structured_pipe_injects_input_once() {
    let outcome = Engine::default()
        .execute_source(
            "const fn add(value: int, amount: int) -> int { return value + amount; }; const RESULT: int = 5 | add(amount: 3); fn main() -> int { return RESULT; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 8);
}

#[test]
fn const_fallback_short_circuits_using_runtime_rules() {
    let outcome = Engine::default()
        .execute_source(
            "const fn recover() -> int { return (1 / 0) ?? 7; }; const GOOD: int = recover(); const FIRST: int = 3 ?? (1 / 0); fn main() -> int { return GOOD + FIRST; };",
        )
        .unwrap();
    assert_eq!(outcome.exit_status, 10);
}
