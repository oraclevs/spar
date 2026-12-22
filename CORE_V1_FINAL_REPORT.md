# Final Core V1 implementation report

Status: local Linux implementation and verification complete, 2026-12-02. This report records checks actually run and remaining platform limits. No repository was committed, published, or released.

## Repository state and components

The workspace root is not a Git repository. Baseline HEAD revisions at the start of this assignment were:

| Repository | HEAD |
| --- | --- |
| `spar` | `3f86d0e942b5f2d304622bb6ddebe0751a78649c` |
| `spar-ls` | `646e32cb9762a7d540c207df758f22f2d2abcd3b` |
| `sparsh` | `05cc81a795bd31e80e5198b5f5d2947aa63a241d` |
| `spar-command` | `735dfa129ad98f0d2189a774b31f65530376febe` |
| `spar-process` | `c38ca9fd41b98a93411e176ad7d756afa8c166f0` |
| `spar-libraries` | `c52ae4d628ea2e5158d996c719f3ac96751b902c` |
| `spar-native`, `spar-native-macros`, `spar-native-sys` | `f5e137bec96669784b6b38caf96cb2598a6`, `1391afc34b3959bda03dd8af4ff87f7482f39058`, `9b27b0802d4cbb0a7442ab9f09efaa1a5fef44ab` |
| `spar-wasm` | `6c8a47c97c562903c4a13f532a5a5ba3bfa1436b` |
| `site` | `eaef2eddf378d5ad5b24dbbbcf65ecb222dd99e8` |
| `editors/vscode-spar`, `editors/tree-sitter-spar` | `e451eab10f3edc9086f2acb2d1d0e8e648880302`, `3caf13aa22a821575fd2ce686fcfa841a7d21a84` |
| `spar-stdlib` | Unborn branch; no HEAD revision. |
| `spar-docs` | No Git repository at this path. |

These are the actual checked-out revisions, not commit identifiers for the implementation. Extensive uncommitted work existed in several repositories before this assignment and remains in place.

The main implementation changed compiler syntax and semantic stages in `src/{lexer,token,parser,ast,loader,resolver,typechecker,constants,compiled,lowerer,evaluator,runtime,formatter}.rs`; compiler linting in `src/{lints,lint_engine,compiler}.rs`; manifest and package commands in `src/package/`; CLI and diagnostics in `src/main.rs`; and focused tests under `tests/core_final_*.rs`. The integration migration reached bundled `stdlib/src`, `spar-stdlib/src`, `spar-libraries/packages`, the existing `sparsh` workspace, `spar-ls`, the VS Code extension, tree-sitter, site/docs, and the WASM wrapper. The exact working-tree paths can be listed independently with `git status --short` in each repository.

## Public language contract

- Uppercase `Self` binds the nominal receiver type in supported inherent and trait contexts. Empty structs accept `struct Marker;` and retain nominal identity; their empty field storage is shared.
- Struct fields may be `private`. Free functions and methods are private by default; public cross-module APIs require `export`. Compiler resolution, runtime access, schema projection, and language-server intelligence enforce visibility.
- `#[constructor]` marks one compiler-owned initializer for a struct. `StructName(...)` invokes that initializer when present, including in evaluated output and eligible constant expressions. Constructor signature checks and definite field initialization reject invalid or incomplete construction. Unannotated structs retain named-field construction.
- Eligible `const fn` functions and methods can run in constant and ordinary runtime contexts. Evaluation uses a 32-level depth limit and a 10,000-step work limit, diagnoses invalid operations, and rejects runtime-only effects when executed at compile time. Very deep pure expressions can hit those limits. Generic calls, imports, defaults, constructors, interpolation, collections, match, casts, scopes, and method calls have focused coverage. Runtime comparisons cover nested mutable-scope effects in custom/generated constructor and method arguments.
- Method chains use declared return types and the existing copy-on-write value model. Named arguments preserve source evaluation order in both compiled runtime paths.
- `SparManifest.spar` remains a Record-based Spar module with custom fields. Static bootstrap reads identity/dependencies without running helper code; dependency resolution precedes controlled evaluation. Imports, helpers, and expressions may populate the configuration. Package edits preserve executable source instead of rewriting it. The capability policy distinguishes metadata inspection, checking, configuration evaluation, and explicit task execution; it is a compiler policy, not an OS sandbox. Build-cache metadata records input names without secret values.
- The compiler owns 13 initial lint rules and their diagnostics. Levels are `allow`, `expect`, `warn`, `deny`, and `forbid`; manifest, local, and caller policies have defined precedence. Naming violations remain compiler errors. Safe fixes are restricted to semantics-preserving edits.
- The old `#[emit]` marker is rejected with migration guidance. The `spar emit` CLI command and help are removed; explicit `sparOutput: Record` conversion remains for runtime/library, Serde, and browser bindings.

## Lint catalog and defaults

| Default | Rules |
| --- | --- |
| Deny | `unusedVariable`, `unusedImport`, `unusedAssignment`, `unusedMustUse`, `unreachableCode` |
| Warn | `unusedFunction`, `unusedMethod`, `unusedStructField`, `unusedParameter`, `unusedMut`, `unreachablePattern`, `deprecatedApi`, `deadCode` |

The current semantic pass has partial coverage for every catalog rule; it does not claim exhaustive whole-program detection. `spar lint`, its `--explain` and `--fix` options, code spans, policy levels, and safe-fix behavior are covered in the focused lint suite. `forbid` cannot be downgraded, and unfulfilled `expect` reports a diagnostic.

## Safety and compatibility

Constructor tests cover duplicate/invalid annotations, required-field initialization, private-field construction, constant construction, and the evaluator's top-level output path. Cyclic defaults now produce a bounded diagnostic rather than a stack overflow. Private-field access is rejected through ordinary member use, module imports, schema projection, and table inference.

The visibility change is intentionally breaking. Public standard-library wrappers, standalone standard-library modules, package exports, and Sparsh fixture APIs were migrated. Existing executable manifests keep helper source through dependency edits. The older `spar-libraries/stdlib` 0.3.0 package uses native capabilities unavailable to ordinary source packages and remains outside this migration. Five Sparsh examples require a configured `sparsh` package lock/store; three examples and the config-package source checked successfully. WASM compilation uses explicit unsupported paths for host HTTP, native extension detection, and process tasks; browser runtime behavior for those host features is outside this gate. Non-Linux and installed-toolchain behavior have not been verified.

## Tests and performance evidence

| Check | Result |
| --- | --- |
| Spar full suite: `cargo test -q --no-fail-fast` | 2,727 passed across 121 targets, 12 ignored, 0 failed after the last const-evaluator edit. |
| Focused final features | `Self`/empty 7/7; visibility 8/8 plus schema regression; constructors 11/11; const functions 32/32; chains 6/6; manifests 11/11; lints 30/30. |
| Spar strict Clippy | `cargo clippy --all-targets -- -D warnings` passed after the last const-evaluator edit. |
| Language server and editor | Final `spar-ls` formatting, strict Clippy, 375/375 tests plus real protocol checks; VS Code 86/86; tree-sitter 54/54 after grammar regeneration. |
| Sparsh | `cargo test --workspace`, package `cargo fmt --check`, and `cargo clippy --workspace --all-targets -- -D warnings` passed. Core reported 537 passed/3 ignored, UI 255 passed, and shell CLI/integration and doc tests passed. |
| Other ecosystem | Standalone `spar-stdlib` fixtures 5/5; `tester` 43/43; `spar-log` 26/26; `spar-web` 61/61; `spar-args` 18 cases; `spar-process` 51 unit plus 15 integration. |
| Site and docs | Site build after the final WASM rebuild passed TypeScript and 69 static pages; `spar-docs` example, link, and audit checks passed, with 42 standalone snippets checked. |
| Browser crate | `spar-wasm` formatting, strict Clippy, and `cargo test -q` passed 7/7; `wasm-pack` optimized the vendored bundle; Node loaded it and called `check` and `format` successfully. |

With 20,000 iterations in a release benchmark, two immutable chained transformations measured 60.74 ms/945,698 allocations versus equivalent separate statements at 60.22 ms/945,716 allocations. This case shows no added chain allocation. Sharing empty field storage saved 40,000 allocations for 20,000 iterations that each create two markers; timing varied, so no speed claim is made. A 4,000-insert map regression fell from 2.156 seconds to about 0.15 seconds after restoring the native local-receiver path for safe arguments. The newly optimized browser WASM file is 4,365,564 bytes versus the prior vendored 421,337 bytes; gzip sizes are 1,565,326 versus 161,450 bytes. That is a material browser download increase and remains a size optimization follow-up. These are local Linux measurements, not cross-platform guarantees.

## Independent verification

From each repository directory, run its documented formatter, strict Clippy, and test commands. For the core compiler: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test --tests --no-fail-fast`. For Sparsh: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`. Run `tree-sitter generate && tree-sitter test` from `editors/tree-sitter-spar`. Rebuild the browser wrapper with the command in workspace `AGENTS.md`, then run `npm run build` in `site`. The focused `core_final_*` test targets and `CORE_V1_ACCEPTANCE_MATRIX.md` map each contract to evidence. One independent review was used per main feature; findings were fixed and retested.
