# Core language V1

Status: implemented in the local Linux tree on 2026-11-29. This file records the Core V1 source forms and behavior. See `CORE_V1_ACCEPTANCE_MATRIX.md` for test results and platform limits.

## Imports and source modules

```spar
use pkg std::fs::{readText, writeText};
use pkg std::path::join;
use pkg http::Client;
use pkg jet::*;
use mod models as md;
use mod utils::{sortFiles, groupFiles as gp};
use mod models::User;
```

`use` is followed by the scope word `pkg` or `mod`, then a `::`-separated path. Braces import named members and may alias individual members with `as`. A bare path imports a namespace; `::*` imports exported members. A namespace alias is usable in expressions and types, as in `md::User`. The path word after `use` is a scope selector, not a path segment. Source `import` is rejected with a migration error.

An unqualified `use mod name` resolves `name.spar` from the configured source root: the parent of the manifest's entry file, or the standalone entry file's directory. `app::` starts at the directory containing `SparManifest.spar`; `self::` starts at the importing file's directory; each leading `super::` climbs one directory. Nested paths need no intermediate declaration files or directory indexes. Paths and symlinks must stay inside the project root. `use pkg std::...` addresses the bundled standard library. Other package roots resolve through the importing package's direct dependency aliases and `SparLock.spar` scope. An imported dependency uses its own scoped edges. Missing modules, private members, collisions, and actual cycles are errors.

## Project manifest

The exact project filenames are `SparManifest.spar` and generated `SparLock.spar`. The manifest contains one `var sparConfig: Record` declaration. Reserved metadata fields are `name`, `version`, `kind`, `entry`, `dependencies`, `overrides`, `native`, `runtime`, and `env`. The first three are required; `entry` is a relative source file path. `dependencies` and `overrides` are static records; their values cannot read the environment or call code. Other root fields and nested records are retained as developer configuration. A near miss of a reserved field is diagnosed rather than silently accepted as custom metadata. Only the `env` record may use `getEnvOr(name:..., default:...)`, and that lookup is evaluated in a separate, explicit runtime configuration phase. Package resolution and `spar check` do not read ambient environment values.

## Types and values

`string` is the source spelling of UTF-8 text. Source `str` in a type position is rejected. `int` is signed 64-bit and `float` is binary64. The implemented V1 fixed-width names are `i8`, `i16`, `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `f32` and `f64`. `i64` and `f64` are exact aliases of `int` and `float`; the formatter prints the canonical aliases in type positions. Other widths keep distinct runtime payloads, with full-range `u64` stored separately from signed integers. Literal suffixes select a width, unsuffixed integers infer `int` while in range and then `u64`, and an expected narrow type can accept a fitting unsuffixed literal. Mixed-width operations require explicit checked conversion. Integer arithmetic and constant folding check overflow and division by zero; `f32` rounds at conversion and after every operation. `f16`, `f128`, `i128` and `u128` are outside V1.

`Map<K,V>` retains the key's Spar value type. String, integer, boolean, float, enum and derived struct keys work through public syntax. A generic key parameter requires `Eq + Hash`. `Map<string,Any>` admits heterogeneous values; `Map<Any,V>` is rejected. Float map keys fold signed zero and NaN payloads as described in the architecture note. JSON and configuration objects use string keys and are separate from general maps.

## Traits and attributes

```spar
trait Describe { function describe(self) -> string; };
impl Describe for User { function describe(self) -> string { return self.name; }; };
impl User { function isAdult(self) -> bool { return self.age >= 18; }; };
#[derive(Debug, Clone, PartialEq)]
struct Point { x: i32; y: i32; };
```

Trait declarations and `impl Trait for Type` use checked static method dispatch. Required methods, receiver mutability, parameter names/types/order, return types, duplicate implementations, and missing traits are checked. `Self` binds to the implementing type. Selective imports from local modules and direct dependencies work; two dependency-owned declarations fail the orphan check. `T: Trait` bounds reject concrete types without a registered implementation. Calls through bounded receivers, `T::method()`, and `Trait::method(self: value)` dispatch to that implementation. A trait method body supplies an omitted impl method and may be overridden; its body is checked at declaration and for each concrete implementation. Method-name overlap on one type is rejected; full coherence and default method parameters remain unsupported. Built-in derives generate checked `Debug`, `Clone`, `PartialEq`, `Eq`, `Hash`, and `Default` implementations. Typed user metadata attributes are checked without executing handlers. Dynamic trait objects, associated types, and executable custom derive generators are deferred.

Item attributes use `#[...]`; file attributes use `#![...]`. Options use `name:value`. Attribute definitions supply typed option names, defaults, documentation, targets, and visibility for both compiler checks and editor completion. The language server must read this compiler metadata without running attribute handlers.

## Configuration and decorators

```spar
#[cfg(os:OsTypes::Linux)]
function linuxOnly() -> bool { return true; };
```

The two file directives below are alternatives in different files; the compiler rejects them together.

```spar
#![no_env]
```

```spar
#![LoadEnv]
```

The file directives are implemented: `no_env` removes inherited host variables from ordinary and task execution; `LoadEnv` loads a contained relative dotenv file and permits an absent file. `cfg` evaluates `OsTypes` against `CompileOptions.target_triple`, using the host only when the caller does not select a target. The Rust serialization APIs read the explicit top-level `sparOutput: Record` and reject a missing root. `#[emit]` is a migration error. No other global is included automatically.

```spar
#[decorator]
function trace(maxdepth: int = 2, next: fn(i32) -> i32) -> fn(i32) -> i32 {
    return fn(value: i32) => next(value: value);
};
#[decorator(trace(maxdepth:4))]
function calculate(value: i32) -> i32 { return value * 2; };
```

Decorator definitions are typed callable transformers. `next` is injected and cannot be supplied as an option. Applications wrap a function once at definition time. Stacked applications run bottom first, then top. Normal function decorators execute through the runtime-only callable module store. The language server navigates and renames cross-module decorator applications. Async and generic decorators are rejected in Core V1.

## Tasks

```spar
task Default(name: string = "dev") { run { echo 'Am First'; }; };
task StartUp {
    dependsOn: [Default(name: "prod")];
    run { echo 'i have started'; };
};
```

Dependencies are task invocations with typed named arguments. A bare task name is a zero-argument invocation. Defaults are applied before graph identity is computed. A graph node is the source task definition and its normalized argument tuple, including when aliases import the same task. Exported tasks may be imported selectively or through a module namespace, and imported task dependencies may use private helpers. Repeated identical dependencies run once in an invocation graph; distinct tuples are distinct nodes. Planning accepts scalar literals, current-task parameters, checked integer arithmetic (`+`, `-`, `*`, `/`, `%`, unary `-`), float arithmetic (`+`, `-`, `*`, `/`, unary `-`), string concatenation and interpolation, boolean `!`, `&&` and `||`, and scalar comparisons. Parameter defaults must be scalar literals. Names and types are checked before planning; calls, global reads and I/O receive an error. Repeated-node cycles and expanding integer recursion are detected, with a 512-node graph limit. Failure propagation and parameter visibility have CLI tests.
