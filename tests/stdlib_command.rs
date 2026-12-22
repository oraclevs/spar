use spar::{CompileOptions, Engine};

#[cfg(unix)]
fn run(source: &str) {
    let outcome = Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("SPA command program failed: {errors:?}"));
    assert_eq!(outcome.exit_status, 0);
}

#[cfg(unix)]
#[test]
fn direct_command_returns_typed_output_and_error() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError };
        fn main() -> int {
            var good: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/sh", args: ["-c", "printf 'hello\\n'; printf 'warn\\n' >&2"]
            );
            if good.isErr() { return 1; }
            var output: CommandOutput = good.unwrap();
            if output.stdout != "hello\n" { return 2; }
            if output.stderr != "warn\n" { return 3; }
            if !output.success || output.exitCode.unwrap() != 0 { return 4; }
            if output.durationMs < 0 { return 5; }
            var bad: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/sh", args: ["-c", "printf out; printf err >&2; exit 7"]
            );
            if bad.isOk() { return 6; }
            var failure: CommandError = bad.unwrapErr();
            if failure.kind != "NonZeroExit" || failure.exitCode.unwrap() != 7 { return 7; }
            if failure.stdout != "out" || failure.stderr != "err" { return 8; }
            var unchecked: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/sh", args: ["-c", "exit 9"], check: false
            );
            if unchecked.isErr() || unchecked.unwrap().success { return 9; }
            var mut caught: bool = false;
            try { var ignored: CommandOutput = bad.unwrap(); if ignored.success { return 11; } } catch err { if err.message != "" { caught = true; } }
            if !caught { return 10; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn direct_command_handles_input_literal_args_and_text_conversion() {
    run(r#"
        use pkg std::command as command;
        fn main() -> int {
            var echoed = command::run(program: "/bin/cat", stdin: "text", input: "Hi\n");
            if echoed.isErr() || echoed.unwrap().stdout != "Hi\n" { return 1; }
            var literal = command::run(program: "/usr/bin/printf", args: ["%s", "hello && echo world"]);
            if literal.isErr() || literal.unwrap().stdout != "hello && echo world" { return 2; }
            var unicode = command::run(program: "/usr/bin/printf", args: ["%s", "café 😀"]);
            if unicode.isErr() || unicode.unwrap().stdout != "café 😀" { return 3; }
            var invalid = command::run(program: "/bin/sh", args: ["-c", "printf '\\377'"]);
            if invalid.isErr() || invalid.unwrap().stdout != "�" { return 4; }
            var discarded = command::run(program: "/usr/bin/printf", args: ["ignored"], stdout: "discard");
            if discarded.isErr() || discarded.unwrap().stdout != "" { return 5; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn direct_command_reports_typed_failures() {
    run(r#"
        use pkg std::command as command;
        fn main() -> int {
            var missing = command::run(program: "/this-program-does-not-exist");
            if missing.isOk() || missing.unwrapErr().kind != "ExecutableNotFound" { return 1; }
            var invalid = command::run(program: "/bin/true", stdout: "file");
            if invalid.isOk() || invalid.unwrapErr().kind != "InvalidConfiguration" { return 2; }
            var limited = command::run(program: "/usr/bin/printf", args: ["12345"], maxOutputBytes: 3);
            if limited.isOk() || limited.unwrapErr().kind != "OutputLimitExceeded" { return 3; }
            var timed = command::run(program: "/bin/sleep", args: ["2"], timeoutMs: 20);
            if timed.isOk() || timed.unwrapErr().kind != "Timeout" { return 4; }
            var signaled = command::run(program: "/bin/sh", args: ["-c", "kill -TERM $$"]);
            if signaled.isOk() || !signaled.unwrapErr().exitCode.isNone() { return 5; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn direct_command_cwd_environment_and_files_stay_child_only() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().to_string_lossy();
    let source = format!(
        r#"
        use pkg std::command as command;
        fn main() -> int {{
            var working = command::run(program: "/bin/pwd", cwd: "{base}");
            if working.isErr() || working.unwrap().stdout != "{base}\n" {{ return 1; }}
            var environment = command::run(
                program: "/bin/sh", args: ["-c", "printf %s \"$SPAR_COMMAND_CHILD_TEST\""],
                env: {{ SPAR_COMMAND_CHILD_TEST: "child"; }}, clearEnv: true
            );
            if environment.isErr() || environment.unwrap().stdout != "child" {{ return 2; }}
            var first = command::run(program: "/usr/bin/printf", args: ["first"],
                stdout: "file", stdoutFile: "output.txt", cwd: "{base}");
            var second = command::run(program: "/usr/bin/printf", args: ["second"],
                stdout: "file", stdoutFile: "output.txt", stdoutAppend: true, cwd: "{base}");
            if first.isErr() || second.isErr() {{ return 3; }}
            if first.unwrap().stdout != "" || second.unwrap().stdout != "" {{ return 4; }}
            return 0;
        }};
    "#
    );
    run(&source);
    assert_eq!(
        std::fs::read_to_string(directory.path().join("output.txt")).unwrap(),
        "firstsecond"
    );
    assert!(std::env::var_os("SPAR_COMMAND_CHILD_TEST").is_none());
    assert_ne!(std::env::current_dir().unwrap(), directory.path());
}

#[cfg(unix)]
#[test]
fn direct_command_exposes_stream_modes_and_permission_errors() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("input.txt"), "from file\n").unwrap();
    let denied = directory.path().join("not-executable");
    std::fs::write(&denied, "plain text").unwrap();
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o644)).unwrap();
    let base = directory.path().to_string_lossy();
    let source = format!(
        r#"
        use pkg std::command as command;
        use pkg std::command::{{ CommandOutput, CommandError }};
        use pkg std::env as environment;
        fn main() -> int {{
            var fileInput: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/cat", stdin: "file", stdinFile: "input.txt", cwd: "{base}"
            );
            if fileInput.isErr() || fileInput.unwrap().stdout != "from file\n" {{ return 1; }}
            var tee: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/usr/bin/printf", args: ["tee"], stdout: "tee"
            );
            if tee.isErr() || tee.unwrap().stdout != "tee" {{ return 2; }}
            var inherited: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/true", stdin: "inherit", stdout: "inherit", stderr: "inherit"
            );
            if inherited.isErr() || inherited.unwrap().stdout != "" {{ return 3; }}
            var badCwd: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/true", cwd: "{base}/missing"
            );
            if badCwd.isOk() || badCwd.unwrapErr().kind != "InvalidWorkingDirectory" {{ return 4; }}
            var denied: ShellResult<CommandOutput, CommandError> = command::run(program: "{base}/not-executable");
            if denied.isOk() || denied.unwrapErr().kind != "PermissionDenied" {{ return 5; }}
            environment::set(name: "SPAR_COMMAND_UNSET_TEST", value: "parent");
            var removed: ShellResult<CommandOutput, CommandError> = command::run(
                program: "/bin/sh", args: ["-c", "printf %s \"$SPAR_COMMAND_UNSET_TEST\""],
                unsetEnv: ["SPAR_COMMAND_UNSET_TEST"]
            );
            if removed.isErr() || removed.unwrap().stdout != "" {{ return 6; }}
            if environment::get(name: "SPAR_COMMAND_UNSET_TEST") != "parent" {{ return 7; }}
            return 0;
        }};
    "#
    );
    run(&source);
}

#[cfg(unix)]
#[test]
fn run_all_executes_steps_concurrently_and_keeps_input_order() {
    let started = std::time::Instant::now();
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError, CommandSpec };
        fn main() -> int {
            var results: [ShellResult<CommandOutput, CommandError>] = command::runAll(
                steps: [
                    CommandSpec(program: "/bin/sh", args: ["-c", "sleep 1; printf a"]),
                    CommandSpec(program: "/bin/sh", args: ["-c", "sleep 1; printf b"]),
                    CommandSpec(program: "/bin/sh", args: ["-c", "sleep 1; exit 3"]),
                    CommandSpec(program: "/no/such/program", args: []),
                ],
            );
            if results.length() != 4 { return 1; }
            if results[0].isErr() || results[0].unwrap().stdout != "a" { return 2; }
            if results[1].isErr() || results[1].unwrap().stdout != "b" { return 3; }
            if results[2].isOk() || results[2].unwrapErr().exitCode.unwrap() != 3 { return 4; }
            if results[3].isOk() { return 5; }
            return 0;
        };
    "#);
    // three 1s sleeps sequentially would take >= 3s
    assert!(
        started.elapsed() < std::time::Duration::from_millis(2500),
        "{:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn pipeline_accepts_named_command_spec_steps_without_erasing_them() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError, CommandSpec };
        fn main() -> int {
            var steps: [CommandSpec] = [
                CommandSpec(program: "/bin/sh", args: ["-c", "printf hello"]),
                CommandSpec(program: "/bin/cat"),
            ];
            var result: ShellResult<CommandOutput, CommandError> = command::pipeline(steps: steps);
            if result.isErr() || result.unwrap().stdout != "hello" { return 1; }
            var first: Dynamic = steps[0];
            if !first.is<CommandSpec>() { return 2; }
            return 0;
        };
    "#);
}
