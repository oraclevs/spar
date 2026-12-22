use spar::{CompileOptions, Engine};

fn run(source: &str) -> i32 {
    Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("fixed-list program failed: {errors:#?}"))
        .exit_status
}

fn rejected(source: &str) {
    let errors = Engine::new(CompileOptions::default())
        .check_source(source)
        .expect_err("invalid fixed-list program should be rejected");
    assert!(!errors.is_empty());
}

#[test]
fn fixed_list_literal_has_compile_time_length_and_indexed_reads() {
    let source = r#"
        fn firstAndLast(values: FixedList<i32, 4>) -> i32 {
            return values[0] + values[3];
        };
        fn main() -> int {
            var values: FixedList<i32, 4> = [1, 2, 3, 4];
            if values.length() != 4 { return 1; }
            return int(value: firstAndLast(values: values)) - 5;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_length_accepts_compile_time_constant_expressions() {
    let source = r#"
        const WIDTH: int = 2 + 2;
        fn main() -> int {
            var named: FixedList<int, WIDTH> = [10, 20, 30, 40];
            var computed: FixedList<int, 2 + 2> = [1, 2, 3, 4];
            var empty: FixedList<int, 0> = [];
            return named[3] + computed[0] + empty.length() - 41;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_allows_element_replacement_without_changing_length() {
    let source = r#"
        fn main() -> int {
            var mut values: FixedList<i32, 4> = [1, 2, 3, 4];
            values.set(index: 1, value: 9);
            if values[1] != 9i32 || values.length() != 4 { return 1; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_mutation_preserves_value_semantics() {
    let source = r#"
        fn main() -> int {
            var original: FixedList<int, 2> = [1, 2];
            var mut copy: FixedList<int, 2> = original;
            copy.set(index: 0, value: 9);
            if original[0] != 1 || copy[0] != 9 { return 1; }
            if original.length() != 2 || copy.length() != 2 { return 2; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_iteration_matches_list_and_supports_comprehensions() {
    let source = r#"
        fn sum<const N: int>(values: FixedList<int, N>) -> int {
            var mut total = 0;
            for (index, value) in values { total = total + index + value; }
            return total;
        };
        fn main() -> int {
            var values: FixedList<int, 3> = [1, 2, 3];
            var mapped: List<int> = for value in values { value * 2 };
            var empty: FixedList<int, 0> = [];
            var emptyMapped: List<int> = for value in empty { value * 2 };
            if emptyMapped.len() != 0 { return 1; }
            return sum<3>(values: values) + mapped[0] + mapped[1] + mapped[2] - 21;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_rejects_literal_length_and_element_type_mismatches() {
    for source in [
        "var values: FixedList<int, 3> = [1, 2];",
        "var values: FixedList<int, 2> = [1, 2, 3];",
        "var values: FixedList<int, 2> = [1, \"two\"];",
    ] {
        rejected(source);
    }
}

#[test]
fn fixed_list_length_must_be_a_nonnegative_compile_time_integer() {
    for source in [
        "var values: FixedList<int, -1> = [];",
        "var values: FixedList<int, 1.5> = [1];",
        "var values: FixedList<int, \"two\"> = [1, 2];",
        "var count: int = 2; var values: FixedList<int, count> = [1, 2];",
        "var values: FixedList<int> = [1];",
    ] {
        rejected(source);
    }
}

#[test]
fn fixed_list_rejects_length_changing_methods() {
    for operation in [
        "values.append(value: 3);",
        "values.appendAll(values: [3, 4]);",
        "values.insert(index: 1, value: 3);",
        "values.remove(value: 1);",
        "values.removeAt(index: 0);",
        "values.pop();",
        "values.clear();",
    ] {
        let source = format!(
            "fn main() -> int {{ var mut values: FixedList<int, 2> = [1, 2]; {operation} return values.length(); }};"
        );
        rejected(&source);
    }
}

#[test]
fn fixed_list_set_requires_a_mutable_receiver() {
    rejected(
        "fn main() -> int { var values: FixedList<int, 2> = [1, 2]; values.set(index: 0, value: 9); return 0; };",
    );
}

#[test]
fn fixed_list_read_and_transform_methods_preserve_shape() {
    let source = r#"
        fn label(value: int) -> string { return value.toString(); };
        fn positive(value: int) -> bool { return value > 0; };
        fn labels<const N: int>(values: FixedList<int, N>) -> FixedList<string, N> {
            return values.map(transform: label);
        };
        fn main() -> int {
            var values: FixedList<int, 3> = [1, 2, 3];
            if values.len() != 3 || values.isEmpty() { return 1; }
            if values.get(index: 1).unwrap() != 2 { return 2; }
            if values.get(index: 99).isSome() { return 3; }
            if values.first().unwrap() != 1 || values.last().unwrap() != 3 { return 4; }
            if !values.contains(value: 2) { return 5; }
            var mapped: FixedList<string, 3> = labels<3>(values: values);
    var filtered: List<int> = values.filter(predicate: positive);
            var unsorted: FixedList<int, 3> = [3, 1, 2];
            var sorted: FixedList<int, 3> = unsorted.sorted();
            if mapped.len() != 3 || mapped[2] != "3" || filtered.len() != 3 { return 6; }
            if sorted[0] != 1 || sorted[2] != 3 { return 7; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn list_and_fixed_list_empty_reads_and_filter_shape() {
    let source = r#"
        fn never(value: int) -> bool { return false; };
        fn main() -> int {
            var empty: FixedList<int, 0> = [];
            var filtered: List<int> = empty.filter(predicate: never);
            if empty.len() != 0 || !empty.first().isNone() || !empty.last().isNone() { return 1; }
            if !empty.get(index: 0).isNone() || empty.contains(value: 1) { return 2; }
            if filtered.len() != 0 || empty.sorted().len() != 0 { return 3; }
            var values: List<int> = [3, 1, 2];
            var sorted: List<int> = values.sorted();
            if sorted[0] != 1 || sorted[2] != 3 || values[0] != 3 { return 4; }
            var mut mutable: List<int> = values;
            mutable.append(value: 4);
            mutable.set(index: 0, value: 9);
            if mutable.len() != 4 || mutable[0] != 9 || values[0] != 3 { return 5; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn fixed_list_get_and_set_reject_invalid_indices() {
    for index in [-1, 2] {
        let source = format!(
            "fn main() -> int {{ var mut values: FixedList<int, 2> = [1, 2]; values.set(index: {index}, value: 9); return 0; }};"
        );
        let errors = Engine::new(CompileOptions::default())
            .execute_source(&source)
            .expect_err("invalid set index must fail");
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("index")),
            "{errors:?}"
        );
    }
    let source = "fn main() -> int { var values: FixedList<int, 2> = [1, 2]; return values.get(index: -1).unwrap(); };";
    assert!(Engine::new(CompileOptions::default())
        .execute_source(source)
        .is_err());
}

#[test]
fn fixed_list_map_cannot_change_the_declared_length() {
    rejected(
        "fn label(value: int) -> string { return value.toString(); }; \
         fn main() -> int { var values: FixedList<int, 2> = [1, 2]; \
         var wrong: FixedList<string, 3> = values.map(transform: label); return 0; };",
    );
}

#[test]
fn sorted_rejects_values_without_an_ordering() {
    let source = "fn main() -> int { var nested: List<List<int>> = [[1], [2]]; var result = nested.sorted(); return result.len(); };";
    Engine::new(CompileOptions::default())
        .check_source(source)
        .expect("sort input should typecheck");
    let errors = Engine::new(CompileOptions::default())
        .execute_source(source)
        .expect_err("lists have no value ordering");
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("orderable")),
        "{errors:?}"
    );
}

#[test]
fn const_length_parameter_substitutes_in_generic_function() {
    let source = r#"
        fn count<const N: int>(values: FixedList<int, N>) -> int {
            return values.length();
        };
        fn main() -> int {
            var pair: FixedList<int, 2> = [1, 2];
            if count<2>(values: pair) != 2 { return 1; }
            return count(values: pair) - 2;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn const_length_parameter_substitutes_in_struct_field() {
    let source = r#"
        struct Bucket<const N: int> {
            values: FixedList<int, N>;
        };
        fn main() -> int {
            var pair: FixedList<int, 2> = [3, 4];
            var bucket: Bucket<2> = Bucket<2>(values: pair);
            return bucket.values[1] - 4;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn const_length_parameter_preserves_length_mismatch_checks() {
    for source in [
        "fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<3>(values: pair); };",
        "struct Bucket<const N: int> { values: FixedList<int, N>; }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; var bucket: Bucket<3> = Bucket<3>(values: pair); return 0; };",
    ] {
        rejected(source);
    }
}

#[test]
fn const_length_parameter_reifies_in_generic_return_and_dynamic_test() {
    let source = r#"
        fn identity<const N: int>(values: FixedList<int, N>) -> FixedList<int, N> {
            return values;
        };
        fn sameLength<const N: int>(value: Dynamic, witness: FixedList<int, N>) -> bool {
            return value.is<FixedList<int, N>>();
        };
        fn main() -> int {
            var pair: FixedList<int, 2> = [1, 2];
            var result: FixedList<int, 2> = identity<2>(values: pair);
            var dynValue: Dynamic = result;
            if !sameLength<2>(value: dynValue, witness: pair) { return 1; }
            return result[1] - 2;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn const_length_parameter_forwards_between_generic_functions() {
    let source = r#"
        fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); };
        fn forward<const M: int>(values: FixedList<int, M>) -> int {
            return count<M>(values: values);
        };
        fn main() -> int {
            var values: FixedList<int, 2 + 2> = [1, 2, 3, 4];
            return forward<2 + 2>(values: values) - 4;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn const_length_parameter_substitutes_in_type_alias() {
    let source = r#"
        typeDef Row<const N: int> = FixedList<int, N>;
        fn main() -> int {
            var row: Row<2> = [5, 6];
            return row[0] - 5;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn type_and_const_parameters_substitute_together() {
    let source = r#"
        fn first<T, const N: int>(values: FixedList<T, N>) -> T { return values[0]; };
        fn main() -> int {
            var values: FixedList<int, 2> = [7, 8];
            return first<int, 2>(values: values) - 7;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn declared_compile_time_constant_is_a_generic_length_argument() {
    let source = r#"
        const WIDTH: int = 1 + 1;
        struct Bucket<const N: int> { values: FixedList<int, N>; };
        fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); };
        fn main() -> int {
            var pair: FixedList<int, WIDTH> = [3, 4];
            var bucket: Bucket<WIDTH> = Bucket<WIDTH>(values: pair);
            return count<WIDTH>(values: bucket.values) - WIDTH;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn mutable_variable_and_negative_const_are_not_generic_lengths() {
    rejected("var WIDTH: int = 2; fn count<const N: int>(values: FixedList<int, N>) -> int { return 0; }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<WIDTH>(values: pair); };");
    rejected("const BAD: int = -1; fn count<const N: int>(values: FixedList<int, N>) -> int { return 0; }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<BAD>(values: pair); };");
}

#[test]
fn imported_const_length_function_and_struct_keep_parameter_identity() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lengths.spar"),
        "export struct Bucket<const N: int> { values: FixedList<int, N>; }; export fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); };",
    )
    .unwrap();
    let source = r#"
        use mod lengths::{Bucket, count};
        fn main() -> int {
            var pair: FixedList<int, 2> = [1, 2];
            var bucket: Bucket<2> = Bucket<2>(values: pair);
            return count<2>(values: bucket.values) - 2;
        };
    "#;
    let result = Engine::default()
        .with_base_dir(root.path())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("imported const generic failed: {errors:#?}"));
    assert_eq!(result.exit_status, 0);
}

#[test]
fn imported_const_is_an_explicit_generic_length_argument() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lengths.spar"),
        "export const WIDTH: int = 2;",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    let source = r#"
        use mod lengths::WIDTH;
        struct Bucket<const N: int> { values: FixedList<int, N>; };
        fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); };
        fn main() -> int {
            var pair: FixedList<int, WIDTH> = [1, 2];
            var bucket: Bucket<WIDTH> = Bucket<WIDTH>(values: pair);
            return count<WIDTH>(values: bucket.values) - 2;
        };
    "#;
    let result = engine
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("imported length argument failed: {errors:#?}"));
    assert_eq!(result.exit_status, 0);
}

#[test]
fn imported_const_expression_is_an_explicit_generic_length_argument() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("lengths.spar"),
        "export const WIDTH: int = 2;",
    )
    .unwrap();
    let engine = Engine::default().with_base_dir(root.path());
    for argument in ["(WIDTH)", "WIDTH + 1", "(WIDTH + 1)"] {
        let (length, values) = if argument == "(WIDTH)" {
            (2, "[1, 2]")
        } else {
            (3, "[1, 2, 3]")
        };
        let source = format!(
            "use mod lengths::WIDTH; fn count<const N: int>(values: FixedList<int, N>) -> int {{ return values.length(); }}; fn main() -> int {{ var values: FixedList<int, {length}> = {values}; return count<{argument}>(values: values) - {length}; }};"
        );
        let result = engine
            .execute_source(&source)
            .unwrap_or_else(|errors| panic!("{argument}: {errors:#?}"));
        assert_eq!(result.exit_status, 0);
    }
}

#[test]
fn parenthesized_constant_expression_is_an_explicit_generic_length() {
    let source = "fn count<const N: int>(values: FixedList<int, N>) -> int { return values.length(); }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<(1 + 1)>(values: pair) - 2; };";
    assert_eq!(run(source), 0);
}

#[test]
fn dynamic_is_normalizes_fixed_and_nominal_const_lengths() {
    let source = r#"
        struct Bucket<const N: int> { values: FixedList<int, N>; };
        fn main() -> int {
            var pair: FixedList<int, 2> = [1, 2];
            var dynPair: Dynamic = pair;
            if !dynPair.is<FixedList<int, 2>>() { return 1; }
            if dynPair.is<FixedList<int, 3>>() { return 2; }
            var bucket: Bucket<2> = Bucket<2>(values: pair);
            var dynBucket: Dynamic = bucket;
            if !dynBucket.is<Bucket<2>>() { return 3; }
            if dynBucket.is<Bucket<3>>() { return 4; }
            return 0;
        };
    "#;
    assert_eq!(run(source), 0);
}

#[test]
fn const_length_arguments_reject_non_integer_values_and_wrong_parameter_kinds() {
    for source in [
        "fn count<const N: int>(values: FixedList<int, N>) -> int { return 0; }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<-1>(values: pair); };",
        "fn count<const N: int>(values: FixedList<int, N>) -> int { return 0; }; fn main() -> int { var pair: FixedList<int, 2> = [1, 2]; return count<string>(values: pair); };",
        "fn count<T>(value: T) -> int { return 0; }; fn main() -> int { return count<2>(value: 2); };",
        "fn count<const N>(values: FixedList<int, N>) -> int { return 0; };",
        "fn count<const N: float>(values: FixedList<int, N>) -> int { return 0; };",
    ] {
        rejected(source);
    }
}

#[test]
fn const_length_syntax_formats_idempotently() {
    let source = "typeDef Row<const N:int> = FixedList<int,N>; fn count<const N:int>(values:Row<N>)->int {return values.length();};";
    let formatted = spar::formatter::format_source(source).expect("format const generic syntax");
    assert!(formatted.contains("<const N: int>"), "{formatted}");
    assert!(formatted.contains("FixedList<int, N>"), "{formatted}");
    assert_eq!(
        spar::formatter::format_source(&formatted).unwrap(),
        formatted
    );
}
