# Final Core V1 compatibility ledger

Status: active, 2026-12-02. Record concrete migration effects and verified behavior here as each feature lands.

## Approved language changes

- `fn` and methods become private by default. Cross-module public APIs require explicit `export`; native ABI exports remain a separate contract.
- `private` on struct fields restricts access and construction outside the defining module.
- `#[constructor]` changes `StructName(...)` from direct field construction to an initialization call for marked types; the constructor controls which arguments callers may supply.
- Strict default lints can reject previously accepted source. Manifest and scoped policy can change configurable lint levels; naming rules cannot be downgraded.

## Existing contracts to preserve

Keep named-field construction for structs without a constructor, field defaults, immutable-by-default variables, `var mut`, compile-time `const`, generics, traits, copy-on-write values, native ABI layout, `SparManifest.spar`, `SparLock.spar`, and `SparMake.spar`.

## Migration status

Preliminary source inventory found top-level function declarations in 104 first-party `.spar` files under the bundled standard library, `spar-stdlib/src`, `spar-libraries/packages`, and Sparsh's config package. The same source trees contain 531 `use pkg` or `use mod` declarations, including tests and examples. These counts identify migration scope, not intended exports.

The bundled `spar/stdlib/src` modules were inspected as public wrappers around native or core functions. Their 180 top-level function declarations now carry explicit `export`; seven user-facing HTTP methods do too. The internal `Duration.totalMillis` method and `Parse` trait signature remain bare. This preserves the previous standard-library module surface under the new private default.

The separate `spar-stdlib/src` public modules now declare 40 top-level functions and 46 user-facing time methods with `export`. Its `asParseResult` helper stays explicitly private, while `Parse` trait signatures and implementation methods stay bare because trait visibility follows the trait contract.

In `spar-libraries/packages`, 199 functions directly named by another first-party `use mod` declaration and seven additional functions named by `use pkg` declarations now carry explicit `export`. Public methods on exported types were migrated where package checks required them. With local path dependencies resolved offline, executable suites passed for `tester` (43/43), `spar-log` (26/26), and `spar-web` (61/61), and `spar-http-server/src/lib.spar` passed `spar check`. The standalone `spar-args` script passed all 18 reported cases and its source/example checks after its test imports aliased the package's `ParseError` away from the reserved prelude name. The old version 0.3.0 `spar-libraries/stdlib` package was left unchanged because its native capabilities are not available to ordinary packages in the current compiler. The existing Sparsh workspace has migrated its package fixtures and passes full workspace tests, package formatting, and strict Clippy; no new Sparsh crate was created. Three Sparsh examples and its config-package source pass `spar check`; five examples lack a configured `sparsh` package lock/store. Installed tooling and non-Linux behavior are not verified. The current working trees contain pre-existing edits and must be preserved.
