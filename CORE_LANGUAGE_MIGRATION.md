# Core language source migration

Status: in progress. This guide records source changes already enforced and changes that still need implementation. It does not imply Core Language V1 is complete.

## Imports

Replace `import "models.spar" as md;` with `use mod models as md;`. Replace `import { User } from "models.spar";` with `use mod models::User;` or `use mod models::{User};`. Replace `import pkg { readText } from "std/fs";` with `use pkg std::fs::readText;`. Group aliases use `use mod utils::{groupFiles as gp};`; wildcard imports use `use mod utils::*;`. The compiler rejects source `import` and gives a `use` migration hint. Unqualified local paths start at the directory containing the manifest's entry source (or the standalone entry file). `app::` starts at the project root, `self::` at the importing file's directory, and each `super::` climbs one directory within the project. Package names must be direct dependency aliases in that package's lockfile scope.

## Project files

Rename the project manifest to `SparManifest.spar` and the generated lockfile to `SparLock.spar`. Spar reports old names as conflicts and leaves those files untouched. Replace separate `struct Package`, `struct Dependencies`, `struct Overrides`, `struct Native`, and `struct Runtime` declarations with one `var sparConfig: Record = { ... };` binding. Put the former sections under `dependencies`, `overrides`, `native`, and `runtime` record fields. Project settings can use additional nested fields; near-miss spellings of reserved fields are diagnosed. Keep runtime `getEnvOr` calls under `env`; dependency fields require literal requests. `spar install` never evaluates runtime environment values.

Module path segments must be identifiers. Files imported through old quoted paths that contain punctuation need a source filename migration: the bundled Sparsh examples now use `sparsh_types.spar`, and the external `spar-args` package uses `arg_match.spar` in place of the keyword `match.spar`. Update imports to the corresponding `use mod self::...` or `use mod super::...` paths. A shell `source` operation that imports a sibling module must currently run with that directory as its Spar session root; arbitrary external source-file-relative imports remain a Sparsh integration limit.

## Text type

Change source type annotations from `str` to `string`, including generic arguments and bundled Spar declarations. The compiler rejects `str` in a type position. The existing `str()` conversion function is a separate public API and is not part of the later naming pass. Native ABI v1 descriptor metadata may still contain `str`; that vocabulary is parsed only at the ABI boundary to keep existing binaries usable.

`i64` and `f64` are exact aliases for `int` and `float`. The formatter writes the existing names. `i8`, `i16`, `i32`, `u8`, `u16`, `u32`, `u64` and `f32` now have checked width-specific execution. Add a suffix such as `255u8` or `0.25f32` when the literal must have that type. Unsuffixed integers can use a fitting expected narrow type; otherwise they infer `int` while in range, then `u64`. Mixed-width arithmetic needs an explicit conversion such as `u8(value: someU16)`, which checks the destination range. Integer overflow and division by zero are errors. `f32` rounds after each operation.

## Pending source changes

`trait Name { fn method(self) -> Type; };` and concrete `impl Trait for Type { ... };` compile through static dispatch. `T: Trait` bounds on generic functions and structs are checked for concrete type arguments. Replace each `#[emit]` selection with one explicit output record, for example `var sparOutput: Record = { Server: Server(); version: version; };`, if a library caller needs JSON conversion. The `spar emit` CLI command and the old item attribute are rejected. Replace `@LoadEnv` with `#![LoadEnv]` or `#![LoadEnv(path:".env.production")]`. `#![no_env]` starts ordinary programs and tasks without inherited host variables; explicit task `env` entries and runtime `std::env::set` remain available. The two file attributes conflict. A missing `.env` file is allowed; an absolute path, `..`, or a symlink escape is rejected. Consult the implementation report for feature-specific migration details.
