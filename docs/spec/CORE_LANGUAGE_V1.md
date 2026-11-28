# Core language V1

Status: implementation in progress. This file records the approved source forms and the behavior the compiler must provide. A form described here is not considered implemented until the compiler, runtime, formatter, and editor paths pass the corresponding conformance tests. See `CORE_LANGUAGE_IMPLEMENTATION_REPORT.md` at the repository root for current results.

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

`Map<K,V>` retains the key's Spar value type. String, integer, boolean, and enum keys work through public syntax. `Map<string,Any>` admits heterogeneous values. `Map<Any,V>` is rejected. Float map keys currently fold signed zero and NaN payloads as described in the architecture note; trait-based eligibility for user-defined keys remains incomplete. JSON and configuration objects use string keys and are separate from general maps.

## Traits and attributes

```spar
trait Describe { function describe(self) -> string; };
impl Describe for User { function describe(self) -> string { return self.name; }; };
impl User { function isAdult(self) -> bool { return self.age >= 18; }; };
#[derive(Debug, Clone, PartialEq)]
struct Point { x: i32; y: i32; };
```

Trait declarations and `impl Trait for Type` use checked static method dispatch for concrete structs. Required methods, receiver mutability, parameter names/types/order, return types, duplicate implementations, and missing traits are checked. `Self` in trait method types binds to the implementing type. Selective imports from local modules and direct dependencies work; local modules retain package ownership, while an implementation of two dependency-owned declarations is rejected. `T: Trait` bounds on generic functions and structs reject concrete type arguments without a registered implementation. Calls on `T` through its bound, trait-qualified calls, method overlap resolution, default methods and parameters, and complete cross-package coherence still need work. Built-in derives and typed user attributes remain unimplemented. Dynamic trait objects, associated types, and executable custom derive generators are deferred.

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

The file directives are implemented: `no_env` removes inherited host variables from ordinary and task execution; `LoadEnv` loads a contained relative dotenv file and permits an absent file. The selected target and `OsTypes` behavior for `cfg` remain a V1 requirement, not an implemented compiler feature. `spar emit` serializes the explicit top-level `sparOutput: Record` and rejects a missing root. `#[emit]` is a migration error. No other global is included automatically.

```spar
#[decorator]
function trace(maxdepth: int = 2, next: fn(i32) -> i32) -> fn(i32) -> i32 {
    return fn(value: i32) => next(value: value);
};
#[decorator(trace(maxdepth:4))]
function calculate(value: i32) -> i32 { return value * 2; };
```

Decorator definitions are typed callable transformers. `next` is injected and cannot be supplied as an option. Applications wrap a function once at definition time. Stacked applications run bottom first, then top. Runtime decorators and callable module storage remain unimplemented.

## Tasks

```spar
task Default(name: string = "dev") { run { echo 'Am First'; }; };
task StartUp {
    dependsOn: [Default(name: "prod")];
    run { echo 'i have started'; };
};
```

Dependencies are task invocations with typed named arguments. A bare task name is a zero-argument invocation. Defaults are applied before graph identity is computed. A graph node is the task definition and its normalized argument tuple. Repeated identical dependencies run once in an invocation graph; distinct tuples are distinct nodes. The current implementation accepts scalar literals, current-task parameter references, and checked integer addition for `int` dependency arguments. Parameter defaults must be scalar literals. Names and types are checked before planning; planning evaluates only this small pure expression set. Repeated-node cycles and expanding integer recursion are detected, with a 512-node graph limit. Calls, global reads, and other dynamic expressions receive an error. Failure propagation and parameter visibility have CLI tests.
