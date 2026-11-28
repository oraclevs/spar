# Core Language V1 decision ledger

Status: implementation in progress, 2026-10-31. The owner supplied the RFC and eight audit reports in `/home/occ/Downloads/SPAR_ARTIFACTS_BUNDLE.zip`; the newer manifest addendum and latest owner message take precedence where they differ. Exact earlier repository revisions, branches, and tracked/untracked paths are in [CORE_LANGUAGE_BASELINE.json](CORE_LANGUAGE_BASELINE.json).

## Baseline evidence

- Host toolchain: rustc 1.98.1 and cargo 1.98.1.
- `spar: cargo test --offline --lib`: exit 0, 1,392 passed, 12 ignored.
- `spar: cargo test --offline --quiet`: exit 101. Library and 13 integration binaries passed before `typed_json_and_http_share_recursive_named_struct_decoding` failed with OS error 1, `Operation not permitted`, while binding loopback. This is a sandbox limit, not evidence of a language failure. Full log: `/tmp/spar-core-baseline.log`.
- `spar-ls: cargo test --offline`: exit 0, 303 passed.
- `spar-wasm: cargo test --offline`: exit 0, 4 passed.
- `spar-native-sys: cargo test --offline`: exit 0, 4 passed.
- `spar-process: cargo test --offline`: exit 0, 64 passed.
- `editors/tree-sitter-spar: tree-sitter test`: exit 0, 45 parses.
- These commands ran before source edits. Full `spar` integration coverage and cross-platform results remain unverified.

## Accepted source and architecture contracts

1. `use pkg` and `use mod` are the only source import forms. The scope word is separate from the path. No `mod` declaration is required. Imported package code resolves its own direct dependency aliases, retaining lockfile version isolation.
2. Unqualified local modules resolve from the directory containing the manifest entry source, or the standalone entry file's directory. `app::` resolves from the project root, `self::` from the importing file's directory, and `super::` climbs from there without leaving the project. The final path segment names a `.spar` file. No intermediate module declaration, `index.spar`, or directory fallback is required. An unqualified ungrouped path that could name either a module file or a symbol in a parent module is diagnosed as ambiguous when both files exist. Canonical targets must remain within the project root; standalone sources stay within their entry root.
3. `SparManifest.spar` and `SparLock.spar` are exact, case-sensitive project filenames. The manifest uses one `var sparConfig: Record` binding. Reserved package keys are validated; other declarative root fields are preserved, except near-miss spellings of reserved keys. Lock identity uses only static metadata and dependency requests. `getEnvOr` is permitted only in the late `env` record and resolves through an explicit lookup, with the fallback determining the scalar type. `spar check` never resolves environment values.
4. `string` is the sole source spelling of the existing UTF-8 string type. `str` becomes a migration error. Internal Rust enum names may stay `Str` when they are not source syntax.
5. `int` remains signed 64-bit and `float` remains 64-bit IEEE floating point. New fixed-width types require checked range and arithmetic semantics across both execution tiers; type-name recognition alone is insufficient.
6. The existing configuration evaluator and runtime `Value` are separate. Runtime closures will not be encoded as `ConfigValue`. The C ABI layout remains unchanged in this phase.
7. Task dependency arguments must be compile-time/planning constants. A graph node is identified by task declaration plus normalized bound arguments. Graph construction has a finite budget and reports expansion paths; persistent build caching is outside scope.
8. Editor completion reads compiler attribute and trait metadata. Parsing, completion, and diagnostics do not run custom attribute, decorator, or native plugin code.

## Evidence and conservative semantic choices

- `sparOutput: Record` is the explicit configuration output root. `spar emit` serializes only its fields; exported or private declarations outside that record stay out of output. `from_str`/`from_eval` read the same record when present. The old marker is a source migration error.
- `#![LoadEnv]` loads `.env` beside the source; `path:"name"` selects another file within that directory. Dotenv values override inherited variables, and explicit task `env` entries override both. Missing files are allowed. `#![no_env]` starts ordinary programs and task processes without inherited variables but allows explicit task entries and runtime environment writes. The two directives conflict. An embedding API that supplies its own runtime context retains control of that context.
- Existing `MapKey` permits non-string values. Float keys now fold signed zero to one key and all NaN payloads to one key. The latter is a map-key equivalence rule only; ordinary floating-point `==` still treats NaN as unequal. `Map<Any, V>` is rejected because `Any` does not promise stable key equality or hashing. Payload enum keys are accepted only when their fields have stable equality under the current runtime (`string`, `int`, `bool`, or another accepted enum); float and dynamic payloads are rejected. Trait-backed key validation is still open.
- Native ABI v1 descriptor strings retain `str` at the descriptor boundary. They are parsed as the existing string type without admitting `str` in Spar source. Changing the descriptor vocabulary would break already-built native modules for no source-language benefit.
- Namespace imports are validated through the full import graph at compile time. Local imports resolve `name` to `name.spar` even when a same-named extensionless file exists. Cycles report the canonical path chain; an imported package keeps its own scoped dependency aliases.
- Static trait dispatch uses the existing concrete method compilation path. The compiler now records trait signatures, validates concrete implementations, and identifies imported trait aliases by origin path plus original declaration name. Local module imports retain package ownership; package imports are foreign for the orphan check. Method-name overlap currently produces a compile error. Generic bounds, trait-qualified calls, default trait bodies and parameters, and fully precise ownership through every namespace-import path remain release blockers. Dynamic trait objects, associated types, and executable user procedural derives are deferred until a versioned, deterministic and trusted extension contract exists.
- Importing a struct with a private trait implementation now carries that trait declaration as an internal loader dependency. Its methods remain callable, while the private trait itself remains unavailable for a direct import.
- Task dependencies now bind through the existing runner argument binder. Task parameter defaults accept only scalar literals. Dependency arguments accept literals, current-task parameter references, and checked integer addition for `int` arguments; calls, global reads, and other dynamic forms are rejected before planning. Identity uses the task name plus fully bound values, and the planner caps a graph at 512 nodes. Expanding integer recursion reaches that budget with a path diagnostic. Broader pure expression support, cross-module visibility, and editor argument assistance remain open.
- `OsTypes::Unix` is an OS family predicate for selected Unix target triples; exact target configuration takes precedence over the editor host. Target selection must be passed through the compiler rather than read from the host implicitly.
- SPAR-010 remains a release decision. `PromiseHandle` is a copyable integer ID, while `TaskTable.states` retains each completed `Value` or fault. Plain `await`, `race`, and `timeout` all read cloned results, so deleting a result on first read would change observable repeated-await and combinator behavior. Safe reclamation needs either explicit single-consumer promise semantics with rejection tests, or handle ownership tracking across every runtime value, list, record and module global. The current code preserves repeatable reads and retains results until the scheduler is dropped; no bounded-memory claim is made.

## Compatibility and open release blockers

- Replacing `import`, `str`, `#[emit]`, and `@LoadEnv` breaks source and requires repository-wide migration. Manifest and lockfile parsing must be checked separately before any token rewrite.
- No implicit emission fallback is provided for files without `sparOutput`; they fail with a declaration hint. This avoids exposing unrelated globals during migration.
- Typed attribute declaration/export representation and decorator recursion binding require implementation-backed decisions and tests.
- The package install path checks cached integrity and propagates lockfile write errors. `fs::move` now refuses an existing destination (SPAR-001), unwaited background jobs receive bounded cleanup (SPAR-006), and rejected native libraries are released before registration (SPAR-009). Other-platform verification and the wider package/native security audit remain open.
- The naming-standard redesign and broad standard-library expansion are separate follow-on projects.
