# Attributes and decorators

Status: partial implementation. The compiler checks `cfg` and typed custom metadata attributes, plus the file directives `#![no_env]` and `#![LoadEnv]`. The language server reads compiler metadata for these attributes and analyzes documents without evaluation. `#[emit]` is rejected; `sparOutput: Record` selects configuration output. Derives and runtime decorators remain open.

## Compiler registry

`src/attributes.rs` now records built-in identities and phases, and custom attribute identity, origin, visibility, declaration span, target, option types/defaults and `///` documentation. It validates target, missing, duplicate, unknown and wrong-typed named options, unit enum variants and compile-time defaults. The language server uses this registry for completion, hover and signature help; existing symbol navigation reaches custom declarations. Qualified names, option-level documentation, full references/rename and additional declaration targets remain open.

Item applications use `#[Name(option:value)]` and file directives use `#![Name]`. `#[attribute(target:AttributeTarget::Function)] struct Route { path: string; };` declares checked metadata without executing routing code. Selectively imported declarations retain their schema and documentation. Editor analysis never evaluates source or loads native implementations for metadata completion.

## Derives

Built-in `derive` should register checked implementations of `Debug`, `Clone`, and `PartialEq`. Derivation is rejected when any field lacks the requested trait, when the target is invalid, or when an implementation conflicts with an explicit one. `Eq` and `Hash` wait for the map key contract. Custom procedural derives need a versioned deterministic input/output boundary and a trust policy; no executable custom derive generation is promised in V1.

## Runtime decorators

`#[decorator]` declares a typed transformer. `#[decorator(trace)]` and `#[decorator(trace(maxdepth:4))]` apply one. The `next` callable is supplied by the compiler and is hidden from option completion. Options are statically checked constants with defaults. A wrapper is built once when its function is initialized; later calls invoke the stored wrapper. Bottommost applications wrap first. Closure captures must live as runtime values, outside `ConfigValue` and configuration output. Method, generic signature-changing, and asynchronous decorators need explicit diagnostics if deferred. No editor operation may run a decorator.
