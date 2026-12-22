use std::fmt;
use std::process::ExitStatus;

use super::ScalarKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerError {
    DuplicateTaskName {
        name: String,
    },
    CliNameCollision {
        first: String,
        second: String,
        cli_name: String,
    },
    MissingDefaultTask,
    MultipleDefaultTasks {
        names: Vec<String>,
    },
    UnknownTask {
        name: String,
    },
    MissingDependency {
        task: String,
        dependency: String,
    },
    DependencyCycle {
        path: Vec<String>,
    },
    DependencyGraphLimit {
        limit: usize,
        path: Vec<String>,
    },
    InvalidPlanningArgument {
        task: String,
        argument: String,
        reason: String,
    },
    ArgumentCount {
        task: String,
        minimum: usize,
        maximum: Option<usize>,
        actual: usize,
    },
    InvalidArgument {
        task: String,
        parameter: String,
        value: String,
        kind: ScalarKind,
    },
    UnknownNamedArgument {
        task: String,
        name: String,
    },
    DuplicateNamedArgument {
        task: String,
        name: String,
    },
    MissingRequiredArgument {
        task: String,
        name: String,
    },
    MixedArgumentStyle {
        task: String,
        argument: String,
    },
    InvalidShebang {
        task: String,
        message: String,
    },
    TaskExprFailed {
        task: String,
        message: String,
    },
    Aborted {
        task: String,
    },
    CommandExecution {
        task: String,
        command: String,
        message: String,
    },
    CommandFailed {
        task: String,
        command: String,
        status: ExitStatus,
    },
    QuietCommandFailed {
        task: String,
        source_line: Option<u32>,
        status: ExitStatus,
    },
    NativeBlockFailed {
        task: String,
        source_line: Option<u32>,
        code: i32,
    },
}

impl fmt::Display for RunnerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTaskName { name } => write!(formatter, "duplicate task name: {name}"),
            Self::CliNameCollision {
                first,
                second,
                cli_name,
            } => write!(
                formatter,
                "tasks {first} and {second} collide at CLI name {cli_name}"
            ),
            Self::MissingDefaultTask => formatter.write_str("no default task is configured"),
            Self::MultipleDefaultTasks { names } => {
                write!(
                    formatter,
                    "multiple default tasks are configured: {}",
                    names.join(", ")
                )
            }
            Self::UnknownTask { name } => write!(formatter, "unknown task: {name}"),
            Self::MissingDependency { task, dependency } => {
                write!(
                    formatter,
                    "task {task} depends on unknown task {dependency}"
                )
            }
            Self::DependencyCycle { path } => {
                write!(formatter, "task dependency cycle: {}", path.join(" -> "))
            }
            Self::DependencyGraphLimit { limit, path } => write!(
                formatter,
                "task dependency graph exceeds {limit} nodes: {}",
                path.join(" -> ")
            ),
            Self::InvalidPlanningArgument {
                task,
                argument,
                reason,
            } => write!(
                formatter,
                "task {task} cannot bind dependency argument '{argument}': {reason}"
            ),
            Self::ArgumentCount {
                task,
                minimum,
                maximum,
                actual,
            } => match maximum {
                Some(maximum) if minimum == maximum => write!(
                    formatter,
                    "task {task} expects {minimum} arguments but received {actual}"
                ),
                Some(maximum) => write!(
                    formatter,
                    "task {task} expects {minimum} to {maximum} arguments but received {actual}"
                ),
                None => write!(
                    formatter,
                    "task {task} expects at least {minimum} arguments but received {actual}"
                ),
            },
            Self::InvalidArgument {
                task,
                parameter,
                value,
                kind,
            } => write!(
                formatter,
                "task {task} argument {parameter} must be a {kind:?}, but received {value}"
            ),
            Self::UnknownNamedArgument { task, name } => {
                write!(formatter, "task {task} has no parameter named `{name}`")
            }
            Self::DuplicateNamedArgument { task, name } => write!(
                formatter,
                "task {task} argument `{name}` was given more than once"
            ),
            Self::MissingRequiredArgument { task, name } => write!(
                formatter,
                "task {task} is missing required argument `{name}`"
            ),
            Self::MixedArgumentStyle { task, argument } => write!(
                formatter,
                "task {task} mixes named and positional arguments — once you use \
                 `name=value`, all arguments must use that form (got `{argument}`)"
            ),
            Self::InvalidShebang { task, message } => {
                write!(formatter, "task {task} has an invalid shebang: {message}")
            }
            Self::TaskExprFailed { task, message } => {
                write!(
                    formatter,
                    "task {task} failed to evaluate a `${{...}}` expression: {message}"
                )
            }
            Self::Aborted { task } => write!(formatter, "task {task} aborted"),
            Self::CommandExecution {
                task,
                command,
                message,
            } => write!(
                formatter,
                "failed to execute task {task} command {command:?}: {message}"
            ),
            Self::CommandFailed {
                task,
                command,
                status,
            } => write!(
                formatter,
                "task {task} command {command:?} failed with status {status}"
            ),
            Self::QuietCommandFailed {
                task,
                source_line,
                status,
            } => match source_line {
                Some(line) => write!(formatter, "task {task} at line {line} failed: {status}"),
                None => write!(formatter, "task {task} failed: {status}"),
            },
            Self::NativeBlockFailed {
                task,
                source_line,
                code,
            } => match source_line {
                Some(line) => write!(
                    formatter,
                    "task {task} at line {line} failed: native run block exited with status {code}"
                ),
                None => write!(
                    formatter,
                    "task {task} failed: native run block exited with status {code}"
                ),
            },
        }
    }
}

impl std::error::Error for RunnerError {}
