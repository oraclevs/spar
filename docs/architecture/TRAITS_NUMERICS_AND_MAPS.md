# Traits, numeric values, and maps

Status: design contract, with implementation gaps called out below.

## Numeric representation

`int` and `float` keep their i64 and f64 meanings. The compiler now keeps `i8`, `i16`, `i32`, `u8`, `u16`, `u32` and `f32` in width-specific payloads, with a separate full-range `u64` payload. Suffixes select exact widths; unsuffixed integers infer `int` while in range, then `u64`, and an expected narrow type can accept a fitting unsuffixed literal. Decimal literals infer `float`. Mixed-width operations require explicit conversion. Narrowing checks ranges, integer arithmetic checks overflow and division by zero, and each f32 operation rounds as binary32. Constants use the same checked operations. The native ABI's opaque value layout is unchanged, with tag 4 added for full-range `u64`; narrow scalars are checked at the declared function boundary. The measured generic `Value` size is 32 bytes on x86-64, so this work does not claim memory savings.

No generic `Value` size or memory reduction follows from adding narrow types. Packed collections and unboxed slots require separate measurements.

## Trait coherence and dispatch

The compiler stores trait declarations in `SymbolTable.traits` and validates `impl Trait for Type` signatures before static dispatch. Checks cover required methods, receiver mutability, parameter labels/types/order, returns, duplicate impls, and unknown traits. `Self` binds to the implementation target. Imported aliases retain source identity for duplicate-impl checks, and two foreign declarations fail the orphan check. Generic `T: Trait` bounds are checked at instantiation; receiver calls, bounded static calls such as `T::default()`, and `Trait::method(self: value)` lower to the same concrete method runtime path. A method name shared by two implementations on one type is rejected at registration, so full overlap resolution remains open. A default trait body is supplied to an impl that omits it and checked for that concrete impl; an unused body is also checked at declaration. Generic trait declarations/methods and default method parameters are rejected. The LSP reads compiler trait metadata. Dynamic trait objects and associated types are deferred. Built-in `derive` generates checked `Debug`, `Clone`, `PartialEq`, `Eq`, `Hash`, and `Default` implementations; `Eq` and `Hash` require a stable key contract.

## Map key equivalence

`Map<K,V>` uses `IndexMap<MapKey, Value>` with copy-on-write backing. Runtime keys include strings, integer widths, booleans, floating values, eligible enums, and derived struct keys. Signed zero is normalized to one float key, and all NaN payloads normalize to one map key; ordinary `NaN == NaN` remains false. Struct keys currently share a collision bucket and compare structurally, so lookup may be linear for large struct-key maps. Public `Map<Any,V>` is rejected because arbitrary values cannot promise stable key equality. `Map<string,Any>` keeps heterogeneous values.

Struct keys require checked `Eq` and `Hash` implementations; a generic `Map<K,V>` declaration requires both bounds on `K`. The bundled `groupBy` declaration carries `K: Eq + Hash`. Concrete lists and unqualified structs remain invalid keys. Payload enums are accepted only when every field has stable equality; float and dynamic payloads are rejected because nested value equality does not normalize NaN as a top-level key does. JSON encoding rejects non-string map keys. JSON objects and configuration records remain string keyed.

The map tests cover signed zero, NaN normalization, duplicate keys, copy-on-write cloning, integer, boolean, eligible enum and derived struct keys, rejection of unstable payloads and missing generic bounds, heterogeneous `Any` values, and the non-string JSON error. An integrated test checks derived keys and generic trait dispatch across the VM, bytecode, and tree backends.
