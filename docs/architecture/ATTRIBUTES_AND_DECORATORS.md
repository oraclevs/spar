# Attributes and decorators

Status: Core V1 behavior passes local checks. The compiler checks `cfg`, typed custom metadata attributes, built-in derives, normal function decorators, and the file directives `#![no_env]` and `#![LoadEnv]`. The language server reads compiler metadata without evaluating source. `#[emit]` is rejected; `sparOutput: Record` selects configuration output. Cross-file attribute and decorator references, grouped import alias rename, and incomplete local and imported attribute completion have regression tests. Arbitrary malformed editor buffers remain unverified.

## Compiler registry

`src/attributes.rs` records built-in identities and phases, and custom attribute identity, origin, visibility, declaration span, target, option types/defaults and `///` documentation. It validates target, missing, duplicate, unknown and wrong-typed named options, unit enum variants and compile-time defaults. The language server uses this registry for completion, hover and signature help. Local, selective and namespace imported custom attributes resolve to their declarations; the shared reference path finds declaration, import and application. A grouped import alias is renamed in its importing file without changing the provider. Qualified names and `Function`, `Struct`, `Var`, `Enum`, `Variant`, `Field` and `Method` targets pass tests. Option-level documentation remains open.

Item applications use `#[Name(option:value)]` or `#[alias::Name(option:value)]`; file directives use `#![Name]`. `#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };` declares checked metadata without executing routing code. Imported declarations retain their schema and documentation. Editor analysis never evaluates source or loads native implementations for metadata completion.

## Derives

Built-in `derive` generates ordinary checked implementations of `Debug`, `Clone`, `PartialEq`, `Eq`, `Hash`, and `Default` before resolution. `Eq` requires `PartialEq`; `Hash` requires `Eq`, and floating fields cannot derive either. Nested and bounded generic fields can call their own `Default` implementation. Nested generic fields check their required trait bounds, and handwritten implementations satisfy field derives. Derivation rejects invalid targets and conflicting implementations; field and trait contracts still need exhaustive coverage. Custom procedural derives need a versioned deterministic input/output boundary and a trust policy; executable custom derive generation is deferred.

## Runtime decorators

`#[decorator]` declares a typed transformer. `#[decorator(trace)]` and `#[decorator(trace(maxdepth:4))]` apply one. The `next` callable is supplied by the compiler and is hidden from option completion. Options are statically checked constants with defaults. A wrapper is built once when its function is initialized; later calls invoke the stored wrapper. Bottommost applications wrap first. Closure captures live in the runtime module store, outside `ConfigValue` and configuration output. Async and generic decorators receive diagnostics in Core V1. No editor operation runs a decorator.
