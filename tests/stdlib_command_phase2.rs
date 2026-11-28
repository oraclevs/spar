use spar::{CompileOptions, Engine};

#[cfg(unix)]
fn run(source: &str) {
    let outcome = Engine::new(CompileOptions::default())
        .execute_source(source)
        .unwrap_or_else(|errors| panic!("SPA Phase 2 program failed: {errors:?}"));
    assert_eq!(outcome.exit_status, 0);
}

#[cfg(unix)]
#[test]
fn parsed_chains_short_circuit_and_capture() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError };
        fn main() -> int {
            var good: ShellResult<CommandOutput, CommandError> = command::runLine(line: "printf first && printf second");
            if good.isErr() || good.unwrap().stdout != "firstsecond" { return 1; }
            var failedAnd: ShellResult<CommandOutput, CommandError> = command::runLine(line: "false && printf skipped", check: false);
            if failedAnd.isErr() || failedAnd.unwrap().success { return 2; }
            if failedAnd.unwrap().stdout != "" { return 3; }
            var recovered: ShellResult<CommandOutput, CommandError> = command::runLine(line: "false || printf recovered");
            if recovered.isErr() || recovered.unwrap().stdout != "recovered" { return 4; }
            var sequence: ShellResult<CommandOutput, CommandError> = command::runLine(line: "printf a; printf b");
            if sequence.isErr() || sequence.unwrap().stdout != "ab" { return 5; }
            var quoted: ShellResult<CommandOutput, CommandError> = command::runLine(line: "printf '%s' 'a && b'");
            if quoted.isErr() || quoted.unwrap().stdout != "a && b" { return 6; }
            var malformed: ShellResult<CommandOutput, CommandError> = command::runLine(line: "printf x |");
            if malformed.isOk() || malformed.unwrapErr().kind != "ParseFailure" { return 7; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn typed_pipeline_preserves_argv_and_stage_statuses() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError };
        use pkg std::command::{ CommandSpec };
        fn main() -> int {
            var first: CommandSpec = CommandSpec(program: "/usr/bin/printf", args: ["%s", "a && b"]);
            var second: CommandSpec = CommandSpec(program: "/bin/cat");
            var output: ShellResult<CommandOutput, CommandError> = command::pipeline(steps: [first, second]);
            if output.isErr() || output.unwrap().stdout != "a && b" { return 1; }
            if len(value: output.unwrap().stages) != 2 { return 2; }
            var bad: ShellResult<CommandOutput, CommandError> = command::pipeline(steps: [
                CommandSpec(program: "/bin/false"),
                CommandSpec(program: "/bin/cat"),
            ]);
            if bad.isOk() || bad.unwrapErr().kind != "NonZeroExit" { return 3; }
            var missing: ShellResult<CommandOutput, CommandError> = command::pipeline(steps: [
                CommandSpec(program: "/no/such/executable"),
                CommandSpec(program: "/bin/cat"),
            ]);
            if missing.isOk() || missing.unwrapErr().kind != "ExecutableNotFound" { return 4; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn spawned_handle_streams_polls_writes_and_waits() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandOutput, CommandError };
        fn main() -> int {
            var started = command::spawn(program: "/bin/cat", writableStdin: true);
            if started.isErr() { return 1; }
            var handle: ProcessStream = started.unwrap();
            if !handle.isRunning() { return 2; }
            handle.write(text: "hello");
            handle.closeStdin();
            var output = handle.next();
            if output.isNone() || output.unwrap().source != "stdout" { return 3; }
            var status = handle.wait();
            if !status.success { return 4; }
            if !handle.wait().success || handle.isRunning() { return 5; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn chains_obey_existing_left_to_right_logic_and_local_cd() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().to_string_lossy();
    let source = format!(
        r#"
        use pkg std::command as command;
        use pkg std::command::{{ CommandOutput, CommandError }};
        fn main() -> int {{
            var mixed: ShellResult<CommandOutput, CommandError> = command::runLine(
                line: "false && printf no || printf yes; printf done");
            if mixed.isErr() || mixed.unwrap().stdout != "yesdone" {{ return 1; }}
            var local: ShellResult<CommandOutput, CommandError> = command::runLine(
                line: "cd {cwd}; pwd");
            if local.isErr() || local.unwrap().stdout != "{cwd}\n" {{ return 2; }}
            var separate: ShellResult<CommandOutput, CommandError> = command::runLine(line: "pwd");
            if separate.isErr() || separate.unwrap().stdout == "{cwd}\n" {{ return 3; }}
            return 0;
        }};
    "#
    );
    run(&source);
    assert_ne!(std::env::current_dir().unwrap(), directory.path());
}

#[cfg(unix)]
#[test]
fn pipeline_timeout_output_limit_and_pipefail_are_reported() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandSpec, CommandOutput, CommandError };
        fn main() -> int {
            var timed: ShellResult<CommandOutput, CommandError> = command::runLine(
                line: "sleep 2 | cat", timeoutMs: 20);
            if timed.isOk() || timed.unwrapErr().kind != "Timeout" { return 1; }
            var limited: ShellResult<CommandOutput, CommandError> = command::runLine(
                line: "printf 123456", maxOutputBytes: 3);
            if limited.isOk() || limited.unwrapErr().kind != "OutputLimitExceeded" { return 2; }
            var pipefail: ShellResult<CommandOutput, CommandError> = command::runLine(
                line: "false | cat", check: false);
            if pipefail.isErr() || pipefail.unwrap().success { return 3; }
            if len(value: pipefail.unwrap().stages) != 2 { return 4; }
            var long: ShellResult<CommandOutput, CommandError> = command::pipeline(
                steps: [CommandSpec(program: "/usr/bin/seq", args: ["1", "10000"]),
                    CommandSpec(program: "/bin/cat"), CommandSpec(program: "/bin/cat")]);
            if long.isErr() || len(value: long.unwrap().stages) != 3 { return 5; }
            if !long.unwrap().stdout.startsWith(prefix: "1\n2\n3\n") { return 6; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn spawned_handle_exposes_nonblocking_poll_and_cancellation() {
    run(r#"
        use pkg std::command as command;
        fn main() -> int {
            var started = command::spawn(program: "/bin/sh", args: ["-c", "printf ready; sleep 30"]);
            if started.isErr() { return 1; }
            var handle: ProcessStream = started.unwrap();
            var first: ProcessChunk = handle.next().unwrap();
            if first.source != "stdout" || first.bytes.length() != 5 { return 2; }
            if handle.poll().state != "pending" { return 3; }
            if !handle.tryWait().isNone() { return 4; }
            handle.kill();
            var status: PipelineStatus = handle.wait();
            if status.success || handle.isRunning() { return 5; }
            if handle.wait().code != status.code { return 6; }
            return 0;
        };
    "#);
}

#[cfg(unix)]
#[test]
fn typed_pipeline_accepts_stdin_and_output_modes() {
    run(r#"
        use pkg std::command as command;
        use pkg std::command::{ CommandSpec, CommandOutput, CommandError };
        fn main() -> int {
            var output: ShellResult<CommandOutput, CommandError> = command::pipeline(
                steps: [CommandSpec(program: "/bin/cat"), CommandSpec(program: "/bin/cat")],
                input: "fed\n");
            if output.isErr() || output.unwrap().stdout != "fed\n" { return 1; }
            var quiet: ShellResult<CommandOutput, CommandError> = command::pipeline(
                steps: [CommandSpec(program: "/usr/bin/printf", args: ["hello"]),
                    CommandSpec(program: "/bin/cat")], stdout: "discard");
            if quiet.isErr() || quiet.unwrap().stdout != "" { return 2; }
            var invalid: ShellResult<CommandOutput, CommandError> = command::pipeline(
                steps: [CommandSpec(program: "/bin/true"), CommandSpec(program: "/bin/cat")],
                stdout: "not-a-mode");
            if invalid.isOk() || invalid.unwrapErr().kind != "InvalidConfiguration" { return 3; }
            return 0;
        };
    "#);
}
