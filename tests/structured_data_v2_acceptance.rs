use spar::Shared;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use spar::ast::SparType;
use spar::{CompileOptions, Engine, SchemaType, StreamResource, TableValue, Value};

#[test]
fn v2_runtime_acceptance_covers_record_schema_table_and_lazy_stream() {
    let rows = vec![
        Value::Object(Shared::from(indexmap::IndexMap::from([
            ("name".into(), Value::String("Obi".into())),
            ("age".into(), Value::Int(24)),
        ]))),
        Value::Object(Shared::from(indexmap::IndexMap::from([
            ("name".into(), Value::String("Ada".into())),
            ("age".into(), Value::Int(31)),
        ]))),
    ];

    let table = TableValue::from_records(rows).expect("record rows should infer a table schema");
    assert_eq!(table.len(), 2);
    assert_eq!(table.schema().fields[0].name, "age");
    assert_eq!(table.schema().fields[0].ty, SchemaType::Int);
    assert_eq!(table.schema().fields[1].name, "name");
    assert_eq!(table.schema().fields[1].ty, SchemaType::Str);

    let pulls = Arc::new(AtomicUsize::new(0));
    let producer_pulls = Arc::clone(&pulls);
    let stream = StreamResource::new(SparType::Int, move || {
        producer_pulls.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Value::Int(1)))
    });
    let mut empty = stream.take_lazy(0);

    assert_eq!(empty.next().expect("take(0) should complete cleanly"), None);
    assert_eq!(pulls.load(Ordering::SeqCst), 0);
}

#[test]
fn v2_language_acceptance_composes_data_functions_and_value_methods() {
    let outcome = Engine::new(CompileOptions::default())
        .execute_source(
            r#"
            use pkg std::data::{ collectTable, filter, groupBy, get, select };

            struct User { name: string = ""; team: string = ""; active: bool = false; };

            function main() -> int {
                var users: Table<User> = [
                    User(name: "Obi", team: "red", active: true),
                    User(name: "Ada", team: "blue", active: false),
                    User(name: "Ngozi", team: "red", active: true)
                ] |> collectTable();

                var active: Table<User> = users
                    |> filter(predicate: |value: User| value.active);
                var projected: Table<Record> = active |> select(fields: ["name", "team"]);
                var groups: Map<string, Table<User>> = users
                    |> groupBy(key: |value: User| value.team);

                if projected.count() != 2 { return 1; }
                if active.take(count: 1).count() != 1 { return 2; }
                if get(source: groups, key: "red").count() != groups.get(key: "red").unwrap().count() { return 3; }
                if !"  spar  ".trim().upper().contains(needle: "SPAR") { return 4; }
                return 0;
            };
            "#,
        )
        .expect("Plan 2 language features should compose end-to-end");

    assert_eq!(outcome.exit_status, 0);
}

#[test]
fn v2_language_acceptance_covers_option_and_result_values() {
    let outcome = Engine::new(CompileOptions::default())
        .execute_source(
            r#"
            use pkg std::{ some, none, ok, err };

            function main() -> int {
                var someValue: Option<int> = some<int>(value: 7);
                var noneValue: Option<int> = none<int>();
                var okValue: Result<int, string> = ok<int, string>(value: 11);
                var errValue: Result<int, string> = err<int, string>(error: "boom");

                if someValue.unwrapOr(fallback: 0) != 7 { return 1; }
                if noneValue.unwrapOr(fallback: 9) != 9 { return 2; }
                if okValue.unwrapOr(fallback: 0) != 11 { return 3; }
                if errValue.unwrapOr(fallback: 13) != 13 { return 4; }
                if !errValue.isErr() || !okValue.isOk() { return 5; }
                return 0;
            };
            "#,
        )
        .expect("Option/Result values should execute as first-class Plan 2 values");

    assert_eq!(outcome.exit_status, 0);
}
