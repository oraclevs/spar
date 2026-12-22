# Changelog

## 0.6.4-beta.1 (unreleased candidate)

This section describes the local beta source. No GitHub release or package publication has happened.

### Language

- Spar now supports executable programs with `fn main()`, checked control flow, asynchronous functions, nominal structs, payload enums, generics, and a checked trait subset.
- Imports use `use mod` and `use pkg`. Free functions and methods are private by default; cross-module APIs need `export`.
- Fixed-width numeric types, const functions, constructors, metadata attributes, task dependencies, package manifests, and compiler lints have focused tests.
- Configuration output is selected through `sparOutput: Record`.

### Migration

- Replace old `str` spelling with `string` and old `import` forms with `use mod` or `use pkg`.
- Add `export` to functions and methods called from other modules.
- Remove `#[emit]` and the old `spar emit` command. Use explicit output records.
- See [Core language migration](CORE_LANGUAGE_MIGRATION.md) and [compatibility ledger](CORE_V1_COMPATIBILITY.md) for details.

### Known limits

- Some trait, lint, metadata, and editor paths cover only documented subsets.
- Native and process behavior needs host testing beyond the local Linux checks.
- Qualified imported constants cannot name `FixedList` lengths; import the constant directly.
