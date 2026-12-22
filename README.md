# Spar

Spar is a statically typed programming language for scripts, configuration, and task automation. It began as a configuration language; current `.spar` programs also have functions, mutable state, control flow, asynchronous execution, modules, packages, and a `main` entry point.

The current release is **0.6.4-beta.1**. Language interfaces can change before a stable release. The compiler checks types and imports before execution. The same source can produce explicit configuration output for an embedding application.

## Try a program

Save this as `hello.spar`:

```spar
struct Greeting {
    name: string;
};

fn greet(person: Greeting) -> string {
    return "Hello, ${person.name}!";
};

fn main() -> int {
    var person = Greeting(name: "Spar");
    println(value: greet(person: person));
    return 0;
};
```

```sh
spar check hello.spar
spar exec hello.spar
# Hello, Spar!
```

This example passes `spar check` and `spar exec` with the beta compiler. `spar check` runs the compiler without executing `main`.

## Build from source

Install Rust and Cargo. Spar uses sibling repositories through Cargo path dependencies. Build from the matching public beta branches:

```sh
mkdir spar-beta
cd spar-beta
git clone --branch beta-2026-12 https://github.com/oraclevs/spar.git
git clone https://github.com/oraclevs/spar-command.git
git clone --branch beta-2026-12 https://github.com/oraclevs/spar-process.git
git clone https://github.com/oraclevs/scoc.git
git clone --branch beta-2026-12 https://github.com/oraclevs/spar-libraries.git
cp -R spar-libraries/sdk/spar-native-sys spar-native-sys
cp -R spar-libraries/sdk/spar-native-macros spar-native-macros
cp -R spar-libraries/sdk/spar-native spar-native
cd spar
cargo build --release --locked
cargo test --locked
./target/release/spar --version
export PATH="$PWD/target/release:$PATH"
```

The source installer in [Sparsh](https://github.com/oraclevs/sparsh) checks out matching public source and installs the compiler, language server, shell, and standard library together. All three native SDK crates are required when running Spar's native-module integration tests.

## Language and tools

Spar has nominal structs, enums with payloads, generics, traits with a checked subset, pattern matching, fixed-width numbers, collections, closures, and checked casts. Modules use explicit exports. `SparManifest.spar` and `SparLock.spar` describe packages and locked dependencies. The `spar` CLI provides `check`, `exec`, `repl`, formatting, linting, package commands, and task execution. Configuration consumers select an explicit `sparOutput: Record`; exporting another value does not add it to that output.

Compiler pipeline lexes and parses source, loads imports, resolves names, checks types, then evaluates or executes. [Architecture notes](docs/architecture/) and [Core V1 acceptance matrix](CORE_V1_ACCEPTANCE_MATRIX.md) record implementation details and verified coverage.

Related repositories: [standard library and packages](https://github.com/oraclevs/spar-libraries), [Sparsh shell](https://github.com/oraclevs/sparsh), [language server](https://github.com/oraclevs/spar-ls), [VS Code extension](https://github.com/oraclevs/vscode-spar), [Tree-sitter grammar](https://github.com/oraclevs/tree-sitter-spar), and [SCOC command output parsers](https://github.com/oraclevs/scoc). `spar-command` holds command plans; `spar-process` executes them. The Rust library also exposes `from_str` and `from_eval` for Serde consumers.

## Current documentation

Start with the [beta Wiki](https://github.com/oraclevs/spar/wiki) for installation, a quickstart, ecosystem links, and known limits. This README, the [migration guide](CORE_LANGUAGE_MIGRATION.md), and the implementation notes in this repository cover more detail. The official website still describes an older release and is not the reference for Spar 0.6.4-beta.1. [Documentation follow-up](BETA_DOCS_NEXT_PHASE.md) records work for a separate phase.

## Beta limits

- Source builds need matching sibling repositories; a standalone `git clone spar && cargo build` is insufficient.
- Native modules, process tasks, and host I/O require a supported host. Current cross-platform release artifacts have not been verified.
- Compiler lints have partial whole-program coverage. Some trait and metadata behavior remains a supported subset; see [implementation report](CORE_V1_FINAL_REPORT.md).
- Qualified imported constants cannot yet name `FixedList` lengths. Import constant directly instead; see [remaining gaps](CORE_REFINEMENT_REMAINING_GAPS.md).

## Contribute and releases

Run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` from this repository. Keep sibling repositories at compatible revisions. GitHub [releases](https://github.com/oraclevs/spar/releases) retain earlier versions. Report issues at [oraclevs/spar](https://github.com/oraclevs/spar/issues). License: [MIT](LICENSE).
