use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::ast::SparType;
use crate::runtime::value::{ErrBox, OkBox};
use crate::runtime::{NativeFunction, NativeRegistry, Value};

use super::support::{bool_arg, error, int_arg, object, string_arg, string_list_arg};

fn command_spec_fields(value: &Value) -> Option<&crate::runtime::Record> {
    match value {
        Value::Nominal(nominal)
            if matches!(nominal.kind, crate::evaluator::NominalKind::Struct)
                && nominal.identity.name == "CommandSpec"
                && crate::stdlib::resolve_bundled_import("std/command").is_some_and(|path| {
                    nominal.identity.module == path.canonicalize().unwrap_or(path)
                }) =>
        {
            match &nominal.value {
                Value::Object(fields) => Some(fields),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod command_spec_tests {
    use super::*;
    use crate::evaluator::{NominalId, NominalKind};
    use crate::runtime::value::{NominalValue, Shared};

    #[test]
    fn command_spec_projection_requires_its_declared_origin() {
        let mut fields = crate::runtime::Record::new();
        fields.insert("program", Value::String("/bin/true".into()));
        fields.insert("args", Value::List(vec![].into()));
        let record = Value::Object(Shared::from(fields));
        let module = crate::stdlib::resolve_bundled_import("std/command").unwrap();
        let expected = Value::Nominal(Shared::from(NominalValue {
            identity: NominalId {
                module: module.canonicalize().unwrap_or(module),
                name: "CommandSpec".into(),
            },
            kind: NominalKind::Struct,
            type_arguments: Vec::new(),
            private_fields: Vec::new(),
            private_owner_file: 0,
            initializing: false,
            value: record.clone(),
        }));
        assert!(command_spec_fields(&expected).is_some());
        assert!(command_spec_fields(&record).is_none());
        let Value::Nominal(nominal) = expected else {
            unreachable!()
        };
        let mut unrelated = (*nominal).clone();
        unrelated.identity.module = "other/command.spar".into();
        assert!(command_spec_fields(&Value::Nominal(Shared::from(unrelated))).is_none());
    }
}

fn string_map_arg(args: &[Value], index: usize) -> Result<Vec<(String, String)>, crate::SparError> {
    match args.get(index) {
        Some(Value::Map(entries)) => entries
            .iter()
            .map(|(key, value)| match (key, value) {
                (Value::String(key), Value::String(value)) => Ok((key.clone(), value.clone())),
                _ => Err(error("env must be Map<str, str>")),
            })
            .collect(),
        Some(Value::Object(entries)) => entries
            .iter()
            .map(|(key, value)| match value {
                Value::String(value) => Ok((key.to_string(), value.clone())),
                _ => Err(error("env must be Map<str, str>")),
            })
            .collect(),
        _ => Err(error("env must be Map<str, str>")),
    }
}

fn output_mode(mode: &str, path: &str, append: bool) -> Result<spar_process::DirectOutput, String> {
    Ok(match mode {
        "capture" => spar_process::DirectOutput::Capture,
        "inherit" => spar_process::DirectOutput::Inherit,
        "discard" => spar_process::DirectOutput::Discard,
        "tee" => spar_process::DirectOutput::Tee,
        "file" if !path.is_empty() => spar_process::DirectOutput::File {
            path: PathBuf::from(path),
            append,
        },
        "file" => return Err("file output requires a path".into()),
        _ => return Err(format!("invalid output mode '{mode}'")),
    })
}

fn exit_code_value(code: Option<i32>) -> Value {
    Value::Option(code.map(|code| Box::new(Value::Int(i64::from(code)))))
}

fn duration_ms(duration: Duration) -> Value {
    Value::Int(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
}

fn output_value(output: spar_process::DirectCommandOutput) -> Value {
    object([
        (
            "stdout",
            Value::String(String::from_utf8_lossy(&output.stdout).into_owned()),
        ),
        (
            "stderr",
            Value::String(String::from_utf8_lossy(&output.stderr).into_owned()),
        ),
        ("exitCode", exit_code_value(output.exit_code)),
        ("success", Value::Bool(output.success)),
        ("durationMs", duration_ms(output.duration)),
        ("stages", Value::List(vec![].into())),
    ])
}

fn error_value(failure: spar_process::DirectCommandError) -> Value {
    object([
        ("message", Value::String(failure.message)),
        ("kind", Value::String(format!("{:?}", failure.kind))),
        ("exitCode", exit_code_value(failure.output.exit_code)),
        (
            "stdout",
            Value::String(String::from_utf8_lossy(&failure.output.stdout).into_owned()),
        ),
        (
            "stderr",
            Value::String(String::from_utf8_lossy(&failure.output.stderr).into_owned()),
        ),
        ("durationMs", duration_ms(failure.output.duration)),
    ])
}

fn invalid_configuration(message: impl Into<String>) -> Value {
    error_value(spar_process::DirectCommandError {
        kind: spar_process::DirectErrorKind::InvalidConfiguration,
        message: message.into(),
        output: spar_process::DirectCommandOutput {
            stdout: vec![],
            stderr: vec![],
            exit_code: None,
            success: false,
            duration: Duration::ZERO,
        },
    })
}

fn build_options(
    context: &crate::runtime::RuntimeContext,
    args: &[Value],
) -> Result<spar_process::DirectCommandOptions, String> {
    let run = || -> Result<spar_process::DirectCommandOptions, String> {
        let get_string =
            |index, name| string_arg(args, index, name).map_err(|error| error.to_string());
        let get_bool = |index, name| bool_arg(args, index, name).map_err(|error| error.to_string());
        let get_int = |index, name| int_arg(args, index, name).map_err(|error| error.to_string());
        let program = get_string(0, "program")?;
        let mut options = spar_process::DirectCommandOptions::new(program);
        options.args = string_list_arg(args, 1, "args")
            .map_err(|error| error.to_string())?
            .into_iter()
            .map(OsString::from)
            .collect();
        let stdin = get_string(2, "stdin")?;
        let input = get_string(3, "input")?;
        let stdin_file = get_string(4, "stdinFile")?;
        if !input.is_empty() && stdin != "text" {
            return Err("input requires stdin: \"text\"".into());
        }
        if !stdin_file.is_empty() && stdin != "file" {
            return Err("stdinFile requires stdin: \"file\"".into());
        }
        options.stdin = match stdin {
            "null" => spar_process::DirectStdin::Null,
            "inherit" => spar_process::DirectStdin::Inherit,
            "text" => spar_process::DirectStdin::Text(input.as_bytes().to_vec()),
            "file" if !stdin_file.is_empty() => spar_process::DirectStdin::File(stdin_file.into()),
            "file" => return Err("file stdin requires stdinFile".into()),
            _ => return Err(format!("invalid stdin mode '{stdin}'")),
        };
        let stdout = get_string(5, "stdout")?;
        let stderr = get_string(6, "stderr")?;
        let stdout_file = get_string(7, "stdoutFile")?;
        let stderr_file = get_string(8, "stderrFile")?;
        let stdout_append = get_bool(9, "stdoutAppend")?;
        let stderr_append = get_bool(10, "stderrAppend")?;
        if stdout != "file" && (!stdout_file.is_empty() || stdout_append) {
            return Err("stdoutFile and stdoutAppend require stdout: \"file\"".into());
        }
        if stderr != "file" && (!stderr_file.is_empty() || stderr_append) {
            return Err("stderrFile and stderrAppend require stderr: \"file\"".into());
        }
        options.stdout = output_mode(stdout, stdout_file, stdout_append)?;
        options.stderr = output_mode(stderr, stderr_file, stderr_append)?;
        options.check = get_bool(11, "check")?;
        options.cancel = Some(Arc::new(AtomicBool::new(context.is_cancelled())));
        let cwd = get_string(12, "cwd")?;
        options.cwd = Some(if cwd.is_empty() {
            context.cwd().to_path_buf()
        } else {
            context.resolve_path(std::path::Path::new(cwd))
        });
        options.clear_env = true;
        if !get_bool(15, "clearEnv")? {
            options.env.extend(
                context
                    .environment_pairs()
                    .into_iter()
                    .map(|(key, value)| (key, Some(value))),
            );
        }
        options.env.extend(
            string_map_arg(args, 13)
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|(key, value)| (key.into(), Some(value.into()))),
        );
        options.env.extend(
            string_list_arg(args, 14, "unsetEnv")
                .map_err(|error| error.to_string())?
                .into_iter()
                .map(|key| (key.into(), None)),
        );
        let timeout = get_int(16, "timeoutMs")?;
        if timeout < 0 {
            return Err("timeoutMs must be nonnegative".into());
        }
        if timeout > 0 {
            options.timeout = Some(Duration::from_millis(timeout as u64));
        }
        let limit = get_int(17, "maxOutputBytes")?;
        options.max_output_bytes = usize::try_from(limit)
            .map_err(|_| "maxOutputBytes must be nonnegative and fit in usize".to_string())?;
        Ok(options)
    };
    run()
}

type DirectResult = Result<spar_process::DirectCommandOutput, spar_process::DirectCommandError>;

fn result_value(result: Result<DirectResult, String>) -> Value {
    let result = match result {
        Ok(result) => result.map(output_value).map_err(|failure| {
            let exit_code = failure
                .output
                .exit_code
                .filter(|code| (1..=255).contains(code))
                .unwrap_or(1);
            (error_value(failure), exit_code)
        }),
        Err(message) => Err((invalid_configuration(message), 1)),
    };
    match result {
        Ok(value) => Value::Result(Ok(OkBox::new(value))),
        Err((value, code)) => Value::Result(Err(ErrBox::with_exit_code(value, code))),
    }
}

fn execute(context: &crate::runtime::RuntimeContext, args: &[Value]) -> Value {
    result_value(build_options(context, args).map(|options| spar_process::run_direct(&options)))
}

/// Runs every `CommandSpec` at once on its own thread and returns the results in input order.
/// Blocks until all finish, so plain (non-async) functions can fan out without `await`.
fn execute_all(context: &crate::runtime::RuntimeContext, args: &[Value]) -> Value {
    let Some(Value::List(steps)) = args.first() else {
        return Value::List(vec![result_value(Err("steps must be [CommandSpec]".into()))].into());
    };
    let shared = |index: usize| args.get(index).cloned().unwrap_or(Value::Bool(false));
    let (check, cwd, env, clear_env, timeout, limit) = (
        shared(1),
        shared(2),
        shared(3),
        shared(4),
        shared(5),
        shared(6),
    );
    let built: Vec<Result<spar_process::DirectCommandOptions, String>> = steps
        .iter()
        .map(|step| {
            let Some(fields) = command_spec_fields(step) else {
                return Err("each step must be CommandSpec".to_string());
            };
            let (Some(program), Some(argv)) = (fields.get("program"), fields.get("args")) else {
                return Err("CommandSpec needs program and args".to_string());
            };
            let run_args = [
                program.clone(),
                argv.clone(),
                Value::String("null".into()),
                Value::String(String::new()),
                Value::String(String::new()),
                Value::String("capture".into()),
                Value::String("capture".into()),
                Value::String(String::new()),
                Value::String(String::new()),
                Value::Bool(false),
                Value::Bool(false),
                check.clone(),
                cwd.clone(),
                env.clone(),
                Value::List(vec![].into()),
                clear_env.clone(),
                timeout.clone(),
                limit.clone(),
            ];
            build_options(context, &run_args)
        })
        .collect();
    let results: Vec<Result<DirectResult, String>> = std::thread::scope(|scope| {
        let workers: Vec<_> = built
            .iter()
            .map(|options| {
                options
                    .as_ref()
                    .map(|options| scope.spawn(move || spar_process::run_direct(options)))
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| match worker {
                Ok(handle) => handle
                    .join()
                    .map_err(|_| "command worker thread panicked".to_string()),
                Err(message) => Err(message.clone()),
            })
            .collect()
    });
    Value::List(
        results
            .into_iter()
            .map(result_value)
            .collect::<Vec<_>>()
            .into(),
    )
}

pub(crate) fn register(registry: &mut NativeRegistry) {
    let str_list = SparType::List(Box::new(SparType::Str));
    let map = SparType::Applied {
        name: "Map".into(),
        arguments: vec![SparType::Str, SparType::Str],
    };
    let result = SparType::Applied {
        name: "Result".into(),
        arguments: vec![
            SparType::Named("CommandOutput".into()),
            SparType::Named("CommandError".into()),
        ],
    };
    registry
        .register(NativeFunction::sync(
            "nativeCommand",
            "run",
            vec![
                ("program", SparType::Str),
                ("args", str_list.clone()),
                ("stdin", SparType::Str),
                ("input", SparType::Str),
                ("stdinFile", SparType::Str),
                ("stdout", SparType::Str),
                ("stderr", SparType::Str),
                ("stdoutFile", SparType::Str),
                ("stderrFile", SparType::Str),
                ("stdoutAppend", SparType::Bool),
                ("stderrAppend", SparType::Bool),
                ("check", SparType::Bool),
                ("cwd", SparType::Str),
                ("env", map),
                ("unsetEnv", str_list),
                ("clearEnv", SparType::Bool),
                ("timeoutMs", SparType::Int),
                ("maxOutputBytes", SparType::Int),
            ],
            result,
            true,
            |context, args| Ok(execute(context, args)),
        ))
        .expect("nativeCommand::run registration must be unique");
    let map = SparType::Applied {
        name: "Map".into(),
        arguments: vec![SparType::Str, SparType::Str],
    };
    let result = SparType::Applied {
        name: "Result".into(),
        arguments: vec![
            SparType::Named("CommandOutput".into()),
            SparType::Named("CommandError".into()),
        ],
    };
    let common = |first_name, first_type| {
        vec![
            (first_name, first_type),
            ("check", SparType::Bool),
            ("cwd", SparType::Str),
            ("env", map.clone()),
            ("clearEnv", SparType::Bool),
            ("timeoutMs", SparType::Int),
            ("maxOutputBytes", SparType::Int),
        ]
    };
    registry
        .register(NativeFunction::sync(
            "nativeCommand",
            "runAll",
            vec![
                (
                    "steps",
                    SparType::List(Box::new(SparType::Named("CommandSpec".into()))),
                ),
                ("check", SparType::Bool),
                ("cwd", SparType::Str),
                ("env", map.clone()),
                ("clearEnv", SparType::Bool),
                ("timeoutMs", SparType::Int),
                ("maxOutputBytes", SparType::Int),
            ],
            SparType::List(Box::new(SparType::Applied {
                name: "ShellResult".into(),
                arguments: vec![
                    SparType::Named("CommandOutput".into()),
                    SparType::Named("CommandError".into()),
                ],
            })),
            true,
            |context, args| Ok(execute_all(context, args)),
        ))
        .expect("nativeCommand::runAll registration must be unique");
    registry
        .register(NativeFunction::sync(
            "nativeCommand",
            "runLine",
            common("line", SparType::Str),
            result.clone(),
            true,
            |context, args| Ok(execute_plan(context, args, false)),
        ))
        .expect("nativeCommand::runLine registration must be unique");
    registry
        .register(NativeFunction::sync(
            "nativeCommand",
            "pipeline",
            {
                let mut signature = common(
                    "steps",
                    SparType::List(Box::new(SparType::Named("CommandSpec".into()))),
                );
                signature.push(("input", SparType::Str));
                signature.push(("stdout", SparType::Str));
                signature.push(("stderr", SparType::Str));
                signature
            },
            result,
            true,
            |context, args| Ok(execute_plan(context, args, true)),
        ))
        .expect("nativeCommand::pipeline registration must be unique");
    registry
        .register(NativeFunction::sync(
            "nativeCommand",
            "spawn",
            vec![
                ("program", SparType::Str),
                ("args", SparType::List(Box::new(SparType::Str))),
                ("cwd", SparType::Str),
                ("env", map),
                ("clearEnv", SparType::Bool),
                ("writableStdin", SparType::Bool),
            ],
            SparType::Applied {
                name: "Result".into(),
                arguments: vec![
                    SparType::Named("ProcessStream".into()),
                    SparType::Named("CommandError".into()),
                ],
            },
            true,
            |context, args| Ok(execute_spawn(context, args)),
        ))
        .expect("nativeCommand::spawn registration must be unique");
}

fn initial_error(kind: &str, message: impl Into<String>) -> Value {
    object([
        ("message", Value::String(message.into())),
        ("kind", Value::String(kind.into())),
        ("exitCode", exit_code_value(None)),
        ("stdout", Value::String(String::new())),
        ("stderr", Value::String(String::new())),
        ("durationMs", Value::Int(0)),
    ])
}

fn command_result(value: Result<Value, (Value, i32)>) -> Value {
    match value {
        Ok(value) => Value::Result(Ok(OkBox::new(value))),
        Err((value, code)) => Value::Result(Err(ErrBox::with_exit_code(value, code))),
    }
}

fn plan_error(kind: &str, message: impl Into<String>, runner: &PlanRunner<'_>) -> Value {
    object([
        ("message", Value::String(message.into())),
        ("kind", Value::String(kind.into())),
        (
            "exitCode",
            exit_code_value(runner.status.as_ref().map(|status| status.code)),
        ),
        (
            "stdout",
            Value::String(String::from_utf8_lossy(&runner.stdout).into_owned()),
        ),
        (
            "stderr",
            Value::String(String::from_utf8_lossy(&runner.stderr).into_owned()),
        ),
        ("durationMs", duration_ms(runner.started.elapsed())),
    ])
}

fn plan_output(runner: &PlanRunner<'_>) -> Value {
    let status = runner.status.as_ref();
    object([
        (
            "stdout",
            Value::String(String::from_utf8_lossy(&runner.stdout).into_owned()),
        ),
        (
            "stderr",
            Value::String(String::from_utf8_lossy(&runner.stderr).into_owned()),
        ),
        (
            "exitCode",
            exit_code_value(status.map(|status| status.code)),
        ),
        (
            "success",
            Value::Bool(status.is_none_or(|status| status.success)),
        ),
        ("durationMs", duration_ms(runner.started.elapsed())),
        (
            "stages",
            Value::List(
                status
                    .into_iter()
                    .flat_map(|status| &status.processes)
                    .map(|status| {
                        object([
                            ("code", Value::Int(i64::from(status.code))),
                            ("success", Value::Bool(status.success)),
                            ("signal", exit_code_value(status.signal)),
                            ("pid", Value::Int(i64::from(status.pid))),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

fn io_kind(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "ExecutableNotFound",
        std::io::ErrorKind::PermissionDenied => "PermissionDenied",
        _ => "LaunchFailure",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanOutputMode {
    Capture,
    Discard,
    Inherit,
}

fn plan_output_mode(value: &str) -> Result<PlanOutputMode, String> {
    match value {
        "capture" => Ok(PlanOutputMode::Capture),
        "discard" => Ok(PlanOutputMode::Discard),
        "inherit" => Ok(PlanOutputMode::Inherit),
        _ => Err(format!("invalid output mode '{value}'")),
    }
}

struct PlanRunner<'a> {
    context: &'a crate::runtime::RuntimeContext,
    cwd: PathBuf,
    environment: Vec<(OsString, OsString)>,
    started: std::time::Instant,
    timeout: Option<Duration>,
    limit: usize,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    status: Option<spar_process::PipelineStatus>,
    input: Option<Vec<u8>>,
    stdout_mode: PlanOutputMode,
    stderr_mode: PlanOutputMode,
    stop: bool,
}

impl PlanRunner<'_> {
    fn run_step(
        &mut self,
        step: spar_command::Step,
    ) -> Result<spar_process::ExitStatus, (String, String)> {
        let options = spar_process::StreamingOptions {
            environment: Some(self.environment.clone()),
            ..spar_process::StreamingOptions::default()
        };
        let mut stream = match step {
            spar_command::Step::Command(mut command) => {
                command.cwd = Some(spar_command::WorkingDirectory::Path(
                    self.cwd.to_string_lossy().into_owned(),
                ));
                command.expand_globs(&self.cwd);
                spar_process::stream_command_with_stdin(&command, &options)
            }
            spar_command::Step::Pipeline(mut pipeline) => {
                for command in &mut pipeline.commands {
                    command.cwd = Some(spar_command::WorkingDirectory::Path(
                        self.cwd.to_string_lossy().into_owned(),
                    ));
                    command.expand_globs(&self.cwd);
                }
                spar_process::stream_pipeline_with_stdin(&pipeline, &options)
            }
        }
        .map_err(|error| (io_kind(&error).into(), error.to_string()))?;
        let writer = if let Some(input) = self.input.as_ref() {
            let mut stdin = stream.take_stdin().ok_or_else(|| {
                (
                    "StreamFailure".into(),
                    "pipeline stdin is unavailable".into(),
                )
            })?;
            let input = input.clone();
            Some(std::thread::spawn(move || {
                use std::io::Write;
                stdin.write_all(&input)
            }))
        } else {
            stream
                .close_stdin()
                .map_err(|error| ("StreamFailure".into(), error.to_string()))?;
            None
        };
        let result = (|| {
            loop {
                if self.context.is_cancelled() {
                    let _ = stream.cancel();
                    return Err(("Cancelled".into(), "command execution cancelled".into()));
                }
                if self
                    .timeout
                    .is_some_and(|timeout| self.started.elapsed() >= timeout)
                {
                    let _ = stream.cancel();
                    return Err(("Timeout".into(), "command execution timed out".into()));
                }
                match stream
                    .poll_chunk()
                    .map_err(|error| ("StreamFailure".into(), error.to_string()))?
                {
                    spar_process::ChunkPoll::Chunk(chunk) => {
                        let mode = if chunk.is_stdout() {
                            self.stdout_mode
                        } else {
                            self.stderr_mode
                        };
                        let captured = if mode == PlanOutputMode::Capture {
                            chunk.bytes().len()
                        } else {
                            0
                        };
                        if self
                            .stdout
                            .len()
                            .saturating_add(self.stderr.len())
                            .saturating_add(captured)
                            > self.limit
                        {
                            let _ = stream.cancel();
                            return Err((
                                "OutputLimitExceeded".into(),
                                "command output exceeded maxOutputBytes".into(),
                            ));
                        }
                        match (chunk, mode) {
                            (
                                spar_process::ProcessOutputChunk::Stdout(bytes),
                                PlanOutputMode::Capture,
                            ) => self.stdout.extend(bytes),
                            (
                                spar_process::ProcessOutputChunk::Stderr(bytes),
                                PlanOutputMode::Capture,
                            ) => self.stderr.extend(bytes),
                            (
                                spar_process::ProcessOutputChunk::Stdout(bytes),
                                PlanOutputMode::Inherit,
                            ) => self
                                .context
                                .write_stdout(&bytes)
                                .map_err(|error| ("StreamFailure".into(), error.to_string()))?,
                            (
                                spar_process::ProcessOutputChunk::Stderr(bytes),
                                PlanOutputMode::Inherit,
                            ) => self
                                .context
                                .write_stderr(&bytes)
                                .map_err(|error| ("StreamFailure".into(), error.to_string()))?,
                            (_, PlanOutputMode::Discard) => {}
                        }
                    }
                    spar_process::ChunkPoll::Pending => {
                        std::thread::sleep(Duration::from_millis(1))
                    }
                    spar_process::ChunkPoll::Eof => break,
                }
            }
            stream
                .wait()
                .map_err(|error| ("WaitFailure".into(), error.to_string()))
        })();
        drop(stream);
        if let Some(writer) = writer {
            match writer.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                Ok(Err(error)) if result.is_ok() => {
                    return Err(("StreamFailure".into(), error.to_string()))
                }
                Err(_) if result.is_ok() => {
                    return Err(("StreamFailure".into(), "stdin writer panicked".into()))
                }
                _ => {}
            }
        }
        let status = result?;
        let exit = spar_process::ExitStatus {
            success: status.success,
            code: Some(status.code),
        };
        self.status = Some(status);
        Ok(exit)
    }
}

impl spar_process::StepExecutor for PlanRunner<'_> {
    type Error = (String, String);

    fn run_command(
        &mut self,
        command: &spar_command::CommandPlan,
    ) -> Result<spar_process::ExitStatus, Self::Error> {
        match command.program.as_str() {
            "cd" => {
                let target = command
                    .args
                    .first()
                    .cloned()
                    .or_else(|| {
                        self.environment
                            .iter()
                            .find(|(key, _)| key == "HOME")
                            .map(|(_, value)| value.to_string_lossy().into_owned())
                    })
                    .ok_or_else(|| {
                        (
                            "InvalidWorkingDirectory".into(),
                            "cd requires a directory or HOME".into(),
                        )
                    })?;
                if command.args.len() > 1 {
                    return Err((
                        "InvalidConfiguration".into(),
                        "cd accepts one directory".into(),
                    ));
                }
                let path = PathBuf::from(target);
                let path = if path.is_absolute() {
                    path
                } else {
                    self.cwd.join(path)
                };
                let path = path
                    .canonicalize()
                    .map_err(|error| ("InvalidWorkingDirectory".into(), error.to_string()))?;
                if !path.is_dir() {
                    return Err((
                        "InvalidWorkingDirectory".into(),
                        "cd target is not a directory".into(),
                    ));
                }
                self.cwd = path;
                let status = spar_process::PipelineStatus {
                    code: 0,
                    success: true,
                    processes: vec![],
                };
                self.status = Some(status);
                Ok(spar_process::ExitStatus {
                    success: true,
                    code: Some(0),
                })
            }
            "exit" => {
                let code = command
                    .args
                    .first()
                    .map_or(Ok(0), |value| value.parse::<i32>())
                    .map_err(|_| {
                        (
                            "InvalidConfiguration".into(),
                            "exit code must be an integer".into(),
                        )
                    })?;
                self.stop = true;
                self.status = Some(spar_process::PipelineStatus {
                    code,
                    success: code == 0,
                    processes: vec![],
                });
                Ok(spar_process::ExitStatus {
                    success: code == 0,
                    code: Some(code),
                })
            }
            _ => self.run_step(spar_command::Step::Command(command.clone())),
        }
    }

    fn run_pipeline(
        &mut self,
        pipeline: &spar_command::PipelinePlan,
    ) -> Result<spar_process::ExitStatus, Self::Error> {
        self.run_step(spar_command::Step::Pipeline(pipeline.clone()))
    }

    fn should_stop(&self) -> bool {
        self.stop
    }
}

fn plan_options<'a>(
    context: &'a crate::runtime::RuntimeContext,
    args: &[Value],
    base: usize,
) -> Result<PlanRunner<'a>, String> {
    let cwd = string_arg(args, base + 1, "cwd").map_err(|e| e.to_string())?;
    let cwd = if cwd.is_empty() {
        context.cwd().to_path_buf()
    } else {
        context.resolve_path(std::path::Path::new(cwd))
    };
    if !cwd.is_dir() {
        return Err(format!("invalid working directory: {}", cwd.display()));
    }
    let mut environment = if bool_arg(args, base + 3, "clearEnv").map_err(|e| e.to_string())? {
        vec![]
    } else {
        context.environment_pairs()
    };
    for (key, value) in string_map_arg(args, base + 2).map_err(|e| e.to_string())? {
        environment.retain(|(existing, _)| existing.as_os_str() != std::ffi::OsStr::new(&key));
        environment.push((key.into(), value.into()));
    }
    let timeout = int_arg(args, base + 4, "timeoutMs").map_err(|e| e.to_string())?;
    if timeout < 0 {
        return Err("timeoutMs must be nonnegative".into());
    }
    let limit = int_arg(args, base + 5, "maxOutputBytes").map_err(|e| e.to_string())?;
    let limit = usize::try_from(limit)
        .map_err(|_| "maxOutputBytes must be nonnegative and fit in usize".to_string())?;
    Ok(PlanRunner {
        context,
        cwd,
        environment,
        started: std::time::Instant::now(),
        timeout: (timeout > 0).then(|| Duration::from_millis(timeout as u64)),
        limit,
        stdout: vec![],
        stderr: vec![],
        status: None,
        input: None,
        stdout_mode: PlanOutputMode::Capture,
        stderr_mode: PlanOutputMode::Capture,
        stop: false,
    })
}

fn execute_plan(
    context: &crate::runtime::RuntimeContext,
    args: &[Value],
    structured: bool,
) -> Value {
    let result = (|| -> Result<Value, (Value, i32)> {
        let base = 1;
        let mut runner = plan_options(context, args, base).map_err(|message| {
            let kind = if message.starts_with("invalid working directory:") {
                "InvalidWorkingDirectory"
            } else {
                "InvalidConfiguration"
            };
            (initial_error(kind, message), 1)
        })?;
        let plan = if structured {
            runner.stdout_mode = plan_output_mode(
                string_arg(args, 8, "stdout")
                    .map_err(|error| (invalid_configuration(error.to_string()), 1))?,
            )
            .map_err(|message| (invalid_configuration(message), 1))?;
            runner.stderr_mode = plan_output_mode(
                string_arg(args, 9, "stderr")
                    .map_err(|error| (invalid_configuration(error.to_string()), 1))?,
            )
            .map_err(|message| (invalid_configuration(message), 1))?;
            runner.input = Some(
                string_arg(args, 7, "input")
                    .map_err(|error| (invalid_configuration(error.to_string()), 1))?
                    .as_bytes()
                    .to_vec(),
            );
            let Some(Value::List(steps)) = args.first() else {
                return Err((invalid_configuration("steps must be a list"), 1));
            };
            if steps.len() < 2 {
                return Err((
                    invalid_configuration("pipeline requires at least two steps"),
                    1,
                ));
            }
            let mut commands = vec![];
            for step in steps {
                let Some(fields) = command_spec_fields(step) else {
                    return Err((invalid_configuration("each step must be CommandSpec"), 1));
                };
                let Some(Value::String(program)) = fields.get("program") else {
                    return Err((invalid_configuration("CommandSpec.program must be str"), 1));
                };
                let Some(Value::List(values)) = fields.get("args") else {
                    return Err((invalid_configuration("CommandSpec.args must be [str]"), 1));
                };
                let mut argv = vec![];
                for value in values.iter() {
                    let Value::String(value) = value else {
                        return Err((invalid_configuration("CommandSpec.args must be [str]"), 1));
                    };
                    argv.push(value.clone());
                }
                commands.push(spar_command::CommandPlan {
                    program: program.clone(),
                    args: argv,
                    env: vec![],
                    cwd: None,
                    stdin: None,
                    stdout: None,
                    stderr: None,
                    redirections: vec![],
                    background: false,
                    glob_args: vec![],
                });
            }
            spar_command::ShellPlan {
                steps: vec![(
                    spar_command::Join::Always,
                    spar_command::Step::Pipeline(spar_command::PipelinePlan { commands }),
                )],
            }
        } else {
            let line = string_arg(args, 0, "line")
                .map_err(|error| (invalid_configuration(error.to_string()), 1))?;
            crate::parse_shell_plan(line).map_err(|error| {
                (
                    object([
                        ("message", Value::String(error.to_string())),
                        ("kind", Value::String("ParseFailure".into())),
                        ("exitCode", exit_code_value(None)),
                        ("stdout", Value::String("".into())),
                        ("stderr", Value::String("".into())),
                        ("durationMs", duration_ms(runner.started.elapsed())),
                    ]),
                    1,
                )
            })?
        };
        let check = bool_arg(args, 1, "check")
            .map_err(|error| (invalid_configuration(error.to_string()), 1))?;
        match spar_process::run_plan(&plan, &mut runner) {
            Ok(outcome) => {
                if check && !outcome.success {
                    let code = if (1..=255).contains(&outcome.exit_code) {
                        outcome.exit_code
                    } else {
                        1
                    };
                    return Err((
                        plan_error(
                            "NonZeroExit",
                            format!("command exited with status {}", outcome.exit_code),
                            &runner,
                        ),
                        code,
                    ));
                }
                Ok(plan_output(&runner))
            }
            Err((kind, message)) => Err((plan_error(&kind, message, &runner), 1)),
        }
    })();
    command_result(result)
}

fn execute_spawn(context: &mut crate::runtime::RuntimeContext, args: &[Value]) -> Value {
    let result = (|| -> Result<Value, (Value, i32)> {
        let program = string_arg(args, 0, "program")
            .map_err(|e| (invalid_configuration(e.to_string()), 1))?;
        let argv = string_list_arg(args, 1, "args")
            .map_err(|e| (invalid_configuration(e.to_string()), 1))?;
        let cwd =
            string_arg(args, 2, "cwd").map_err(|e| (invalid_configuration(e.to_string()), 1))?;
        let cwd = if cwd.is_empty() {
            context.cwd().to_path_buf()
        } else {
            context.resolve_path(std::path::Path::new(cwd))
        };
        if !cwd.is_dir() {
            return Err((
                initial_error(
                    "InvalidWorkingDirectory",
                    format!("invalid working directory: {}", cwd.display()),
                ),
                1,
            ));
        }
        let mut environment = if bool_arg(args, 4, "clearEnv")
            .map_err(|e| (invalid_configuration(e.to_string()), 1))?
        {
            vec![]
        } else {
            context.environment_pairs()
        };
        for (key, value) in
            string_map_arg(args, 3).map_err(|e| (invalid_configuration(e.to_string()), 1))?
        {
            environment.retain(|(existing, _)| existing.as_os_str() != std::ffi::OsStr::new(&key));
            environment.push((key.into(), value.into()));
        }
        let plan = spar_command::CommandPlan {
            program: program.into(),
            args: argv,
            env: vec![],
            cwd: Some(spar_command::WorkingDirectory::Path(
                cwd.to_string_lossy().into_owned(),
            )),
            stdin: None,
            stdout: None,
            stderr: None,
            redirections: vec![],
            background: false,
            glob_args: vec![],
        };
        let options = spar_process::StreamingOptions {
            environment: Some(environment),
            ..Default::default()
        };
        let writable = bool_arg(args, 5, "writableStdin")
            .map_err(|e| (invalid_configuration(e.to_string()), 1))?;
        let stream = spar_process::stream_command_with_stdin(&plan, &options).map_err(|error| {
            (
                object([
                    ("message", Value::String(error.to_string())),
                    ("kind", Value::String(io_kind(&error).into())),
                    ("exitCode", exit_code_value(None)),
                    ("stdout", Value::String("".into())),
                    ("stderr", Value::String("".into())),
                    ("durationMs", Value::Int(0)),
                ]),
                1,
            )
        })?;
        let mut stream = stream;
        if !writable {
            stream
                .close_stdin()
                .map_err(|error| (invalid_configuration(error.to_string()), 1))?;
        }
        Ok(super::process::insert_stream(context, stream))
    })();
    command_result(result)
}
