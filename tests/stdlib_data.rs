use spar::Engine;

#[test]
fn data_pipeline_maps_filters_slices_and_collects_lists() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::data::{ map, filter, take, collect, count };

            function main() -> int {
                var values: [int] = [1, 2, 3, 4, 5, 6]
                    | filter(predicate: |value: int| value == 2 || value == 4 || value == 6)
                    | map(transform: |value: int| value * 10)
                    | take(count: 2)
                    | collect();
                return values[0] + values[1] + count(source: values);
            };
            "#,
        )
        .expect("std/data list pipeline should execute");

    assert_eq!(outcome.exit_status, 62);
}

#[test]
fn data_first_last_skip_sort_unique_flatten_and_get_are_composable() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::data::{ first, last, skip, sortBy, unique, flatten, get };

            function main() -> int {
                var values: [int] = [3, 1, 3, 2, 2]
                    | unique()
                    | sortBy(key: |value: int| value)
                    | skip(count: 1);
                var nested: [[int]] = [[4, 5], [6]];
                var flat: [int] = nested | flatten();
                return first(source: values) + last(source: values) + get(source: flat, key: 2);
            };
            "#,
        )
        .expect("std/data materialized list transforms should execute");

    assert_eq!(outcome.exit_status, 11);
}

#[test]
fn collect_table_filter_select_schema_and_methods_share_semantics() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::data::{ collectTable, filter, select, schema };

            struct User { name: string = ""; age: int = 0; active: bool = false; };
            fn identity(value: Schema) -> Schema { return value; };

            function main() -> int {
                var table: Table<User> = [
                    User(name: "Obi", age: 24, active: true),
                    User(name: "Ada", age: 31, active: false),
                    User(name: "Ngozi", age: 28, active: true)
                ] | collectTable();

                var active: Table<User> = table
                    | filter(predicate: |value: User| value.active);
                var names: Table<Record> = active | select(fields: ["name"]);
                var tableSchema: Schema = schema(source: names);
                identity(value: tableSchema);

                if active.count() != 2 { return 1; }
                if names.count() != 2 { return 2; }
                if names.take(count: 1).count() != 1 { return 3; }
                if names.skip(count: 1).count() != 1 { return 4; }
                return 20;
            };
            "#,
        )
        .expect("Table transforms and methods should execute through std/data");

    assert_eq!(outcome.exit_status, 20);
}

#[test]
fn group_by_returns_map_of_tables_and_get_is_strict_lookup() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::data::{ collectTable, groupBy, get };

            struct User { name: string = ""; team: string = ""; };

            function main() -> int {
                var users: Table<User> = [
                    User(name: "Obi", team: "red"),
                    User(name: "Ada", team: "blue"),
                    User(name: "Ngozi", team: "red")
                ] | collectTable();
                var groups: Map<string, Table<User>> = users
                    | groupBy(key: |value: User| value.team);
                var red: Table<User> = get(source: groups, key: "red");
                var blue: Table<User> = get(source: groups, key: "blue");
                return red.count() * 10 + blue.count();
            };
            "#,
        )
        .expect("groupBy should return Map<K, Table<T>>");

    assert_eq!(outcome.exit_status, 21);
}

#[test]
fn where_unique_by_and_inspect_preserve_table_shape() {
    let outcome = Engine::default()
        .execute_source(
            r#"
            use pkg std::data::{ collectTable, where, uniqueBy, inspect };

            struct User { name: string = ""; age: int = 0; };

            function main() -> int {
                var users: Table<User> = [
                    User(name: "Obi", age: 24),
                    User(name: "Obi", age: 25),
                    User(name: "Ada", age: 31)
                ] | collectTable();
                var result: Table<User> = users
                    | where(predicate: |value: User| value.age >= 24)
                    | uniqueBy(key: |value: User| value.name)
                    | inspect();
                return result.count();
            };
            "#,
        )
        .expect("where/uniqueBy/inspect should preserve Table<T>");

    assert_eq!(outcome.exit_status, 2);
}
