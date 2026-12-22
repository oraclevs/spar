use std::collections::BTreeMap;
use std::path::PathBuf;

use super::RunnerError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub name: String,
    pub origin: Option<(PathBuf, String)>,
    pub source_line: Option<u32>,
    pub description: Option<String>,
    pub default: bool,
    pub quiet: bool,
    pub private: bool,
    pub group: Option<String>,
    pub confirm: Option<String>,
    pub dependencies: Vec<TaskDependency>,
    pub parameters: Vec<TaskParameter>,
    pub environment: BTreeMap<String, String>,
    pub no_env: bool,
    pub cwd: Option<PathBuf>,
    pub commands: Vec<TaskCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCommand {
    /// A `run bash { ... }` command, rendered to text and run with `bash -c`.
    Bash(CommandTemplate),
    /// A `run bash { #!... }` shebang script; the shebang picks the interpreter.
    BashScript(CommandTemplate),
    /// A native `run { ... }` block, evaluated and executed in-process via
    /// the `NativeEval` callback.
    Native(NativeCommand),
}

/// A native (Spar shell language) run block. `id` indexes the compiler's
/// expression table (`Compilation::task_exprs`); `source` is the formatted
/// block text used for dry-run/echo output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeCommand {
    pub id: usize,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTemplate {
    pub parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplatePart {
    Literal(String),
    Parameter(String),
    /// A `${...}` interpolation that mixes a task parameter with anything
    /// else (a function call, concatenation, field access, ...). Its value
    /// isn't known until parameters are bound, so it's evaluated at render
    /// time via the `ExprEval` callback; `id` indexes into the expression
    /// table the compiler carries alongside the `TaskSet` (`runner` itself
    /// stays free of `ast::Expr`). `source` is the original `${...}` text,
    /// used only for display before binding (`render_unbound`).
    Expr {
        id: usize,
        source: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum BoundValue {
    Scalar(String),
    Variadic(Vec<String>),
}

/// Evaluates a `TemplatePart::Expr` at render time: given its table `id`
/// and the task's bound parameter values, produces the interpolated text.
/// Supplied by the caller (the `spar` binary wires this to `Evaluator`)
/// since `runner` has no `Evaluator`/`ast` dependency of its own.
pub type ExprEval<'a> = dyn Fn(usize, &BTreeMap<String, BoundValue>) -> Result<String, String> + 'a;

/// Runs a native run block: given its table `id`, the task's bound
/// parameter values, its environment, and its resolved working directory,
/// executes the block and returns its exit code. Supplied by the caller
/// (the `spar` binary wires this to the compiled `Runtime` via
/// `Engine::call_function_with_context`) since `runner` has no
/// `Runtime`/`Evaluator`/`ast` dependency of its own.
pub type NativeEval<'a> = dyn Fn(
        usize,
        &BTreeMap<String, BoundValue>,
        &BTreeMap<String, String>,
        Option<&std::path::Path>,
    ) -> Result<i32, String>
    + 'a;

/// A `NativeEval` for callers that never run a native block (unit tests).
pub fn no_native_eval(
    _id: usize,
    _values: &BTreeMap<String, BoundValue>,
    _environment: &BTreeMap<String, String>,
    _cwd: Option<&std::path::Path>,
) -> Result<i32, String> {
    Err("this task has a native run block but no native evaluator was supplied".to_owned())
}

/// An `ExprEval` for callers that never render a `TemplatePart::Expr`
/// (unit tests, or any run block with no parameter-dependent expressions).
pub fn no_expr_eval(_id: usize, _values: &BTreeMap<String, BoundValue>) -> Result<String, String> {
    Err("this command interpolates an expression but no expression \
         evaluator was supplied to render it"
        .to_owned())
}

impl CommandTemplate {
    pub fn render(
        &self,
        values: &BTreeMap<String, BoundValue>,
        exprs: &ExprEval,
    ) -> Result<String, String> {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                TemplatePart::Literal(literal) => out.push_str(literal),
                TemplatePart::Parameter(name) => match values.get(name) {
                    Some(BoundValue::Scalar(value)) => out.push_str(value),
                    Some(BoundValue::Variadic(values)) => out.push_str(&values.join(" ")),
                    None => {}
                },
                TemplatePart::Expr { id, .. } => out.push_str(&exprs(*id, values)?),
            }
        }
        Ok(out)
    }

    pub fn render_unbound(&self) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                TemplatePart::Literal(literal) => literal.clone(),
                TemplatePart::Parameter(name) => format!("${{{name}}}"),
                TemplatePart::Expr { source, .. } => format!("${{{source}}}"),
            })
            .collect()
    }
}

impl TaskCommand {
    pub fn template(&self) -> Option<&CommandTemplate> {
        match self {
            Self::Bash(template) | Self::BashScript(template) => Some(template),
            Self::Native(_) => None,
        }
    }

    pub fn render(
        &self,
        values: &BTreeMap<String, BoundValue>,
        exprs: &ExprEval,
    ) -> Result<String, String> {
        match self {
            Self::Bash(template) | Self::BashScript(template) => template.render(values, exprs),
            Self::Native(native) => Ok(native.source.clone()),
        }
    }

    pub fn render_unbound(&self) -> String {
        match self {
            Self::Bash(template) | Self::BashScript(template) => template.render_unbound(),
            Self::Native(native) => native.source.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn template_mut(&mut self) -> &mut CommandTemplate {
        match self {
            Self::Bash(template) | Self::BashScript(template) => template,
            Self::Native(_) => panic!("native commands have no template"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarKind {
    Str,
    Int,
    Float,
    Bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskParameter {
    pub name: String,
    pub kind: ScalarKind,
    pub default: Option<String>,
    pub variadic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInvocation {
    pub task: String,
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDependency {
    pub task: String,
    pub arguments: Vec<TaskDependencyArg>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskDependencyArg {
    pub name: String,
    pub value: PlanningExpr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningExpr {
    Literal(String),
    Parameter(String),
    Add(Box<PlanningExpr>, Box<PlanningExpr>),
    Sub(Box<PlanningExpr>, Box<PlanningExpr>),
    Mul(Box<PlanningExpr>, Box<PlanningExpr>),
    Div(Box<PlanningExpr>, Box<PlanningExpr>),
    Rem(Box<PlanningExpr>, Box<PlanningExpr>),
    Neg(Box<PlanningExpr>),
    Concat(Box<PlanningExpr>, Box<PlanningExpr>),
    Not(Box<PlanningExpr>),
    And(Box<PlanningExpr>, Box<PlanningExpr>),
    Or(Box<PlanningExpr>, Box<PlanningExpr>),
    FloatAdd(Box<PlanningExpr>, Box<PlanningExpr>),
    FloatSub(Box<PlanningExpr>, Box<PlanningExpr>),
    FloatMul(Box<PlanningExpr>, Box<PlanningExpr>),
    FloatDiv(Box<PlanningExpr>, Box<PlanningExpr>),
    FloatNeg(Box<PlanningExpr>),
    Compare {
        kind: ScalarKind,
        op: PlanningComparison,
        left: Box<PlanningExpr>,
        right: Box<PlanningExpr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanningComparison {
    Eq,
    NotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
}

/// Top-level CLI keywords that always win over bare task-name dispatch
/// (`spar <name>` runs task `<name>` unless `<name>` is one of these).
/// Keep in sync with the keyword arms matched in `main.rs`'s `parse_args`.
pub const RESERVED_CLI_COMMANDS: &[&str] = &[
    "check", "emit", "fmt", "tasks", "run", "show", "dump", "exec", "repl", "help", "version",
    "init", "add", "remove", "install", "update", "tree",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSet {
    tasks: BTreeMap<String, Task>,
    cli_names: BTreeMap<String, String>,
}

impl TaskSet {
    pub fn new(tasks: Vec<Task>) -> Result<Self, RunnerError> {
        let mut catalog: BTreeMap<String, Task> = BTreeMap::new();
        let mut cli_names: BTreeMap<String, String> = BTreeMap::new();

        for task in tasks {
            let name = task.name.clone();
            if catalog.contains_key(&name) {
                return Err(RunnerError::DuplicateTaskName { name });
            }

            let cli_name = name.to_lowercase();
            if let Some(first) = cli_names.get(&cli_name) {
                return Err(RunnerError::CliNameCollision {
                    first: first.clone(),
                    second: name,
                    cli_name,
                });
            }
            cli_names.insert(cli_name, name.clone());
            catalog.insert(name, task);
        }

        Ok(Self {
            tasks: catalog,
            cli_names,
        })
    }

    pub fn default_task(&self) -> Result<&Task, RunnerError> {
        let defaults: Vec<&Task> = self
            .tasks
            .values()
            .filter(|task| task.default && !task.private)
            .collect();
        let Some(task) = defaults.first() else {
            return Err(RunnerError::MissingDefaultTask);
        };
        if defaults.len() > 1 {
            return Err(RunnerError::MultipleDefaultTasks {
                names: defaults.iter().map(|task| task.name.clone()).collect(),
            });
        }
        Ok(*task)
    }

    pub fn get(&self, name: &str) -> Result<&Task, RunnerError> {
        let cli_name = name.to_lowercase();
        let Some(source_name) = self.cli_names.get(&cli_name) else {
            return Err(RunnerError::UnknownTask {
                name: name.to_owned(),
            });
        };
        Ok(&self.tasks[source_name])
    }

    pub fn plan(&self, invocation: &TaskInvocation) -> Result<super::ExecutionPlan, RunnerError> {
        super::graph::plan(self, invocation)
    }

    pub fn bind(&self, invocation: &TaskInvocation) -> Result<super::BoundTask, RunnerError> {
        super::graph::bind(self, invocation)
    }

    pub(super) fn source_task(&self, name: &str) -> Option<&Task> {
        self.tasks.get(name)
    }

    /// Every declared task, ordered by its declared (PascalCase) name.
    pub fn iter(&self) -> impl Iterator<Item = &Task> {
        self.tasks.values()
    }

    /// One warning per task whose CLI name (lowercased) collides with a
    /// reserved top-level command — that task is unreachable via bare
    /// dispatch (`spar <name>`) and needs `spar run <name>` explicitly.
    pub fn reserved_name_warnings(&self) -> Vec<String> {
        self.cli_names
            .iter()
            .filter(|(cli_name, _)| RESERVED_CLI_COMMANDS.contains(&cli_name.as_str()))
            .map(|(cli_name, source_name)| {
                format!(
                    "task {source_name} is shadowed by the reserved `{cli_name}` command; \
                     run it with `spar run {cli_name}`"
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn task(name: &str) -> Task {
        Task {
            name: name.to_owned(),
            origin: None,
            source_line: None,
            description: None,
            default: false,
            quiet: false,
            private: false,
            group: None,
            confirm: None,
            dependencies: Vec::new(),
            parameters: Vec::new(),
            environment: BTreeMap::new(),
            no_env: false,
            cwd: None,
            commands: Vec::new(),
        }
    }

    #[test]
    fn duplicate_task_names_fail() {
        let error = TaskSet::new(vec![task("Build"), task("Build")]).unwrap_err();

        assert!(matches!(error, RunnerError::DuplicateTaskName { name } if name == "Build"));
    }

    #[test]
    fn no_default_task_fails() {
        let tasks = TaskSet::new(vec![task("Build")]).unwrap();

        assert!(matches!(
            tasks.default_task(),
            Err(RunnerError::MissingDefaultTask)
        ));
    }

    #[test]
    fn multiple_default_tasks_fail() {
        let mut build = task("Build");
        build.default = true;
        let mut deploy = task("Deploy");
        deploy.default = true;
        let mut test = task("Test");
        test.default = true;
        let tasks = TaskSet::new(vec![build, deploy, test]).unwrap();

        assert!(matches!(
            tasks.default_task(),
            Err(RunnerError::MultipleDefaultTasks { names })
                if names == ["Build", "Deploy", "Test"]
        ));
    }

    #[test]
    fn unknown_requested_task_fails() {
        let tasks = TaskSet::new(vec![task("Build")]).unwrap();

        assert!(matches!(
            tasks.get("missing"),
            Err(RunnerError::UnknownTask { name }) if name == "missing"
        ));
    }

    #[test]
    fn colliding_lowercase_cli_names_fail() {
        let error = TaskSet::new(vec![task("Build"), task("BUILD")]).unwrap_err();

        assert!(matches!(
            error,
            RunnerError::CliNameCollision {
                first,
                second,
                cli_name,
            } if first == "Build" && second == "BUILD" && cli_name == "build"
        ));
    }

    #[test]
    fn lookup_normalizes_cli_name_to_lowercase() {
        let tasks = TaskSet::new(vec![task("Build")]).unwrap();

        assert_eq!(tasks.get("BUILD").unwrap().name, "Build");
    }

    #[test]
    fn iter_yields_every_task_in_name_order() {
        let tasks = TaskSet::new(vec![task("Test"), task("Build"), task("Deploy")]).unwrap();

        let names: Vec<&str> = tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Build", "Deploy", "Test"]);
    }

    #[test]
    fn renders_scalar_and_variadic_values() {
        let template = CommandTemplate {
            parts: vec![
                TemplatePart::Literal("deploy ".into()),
                TemplatePart::Parameter("environment".into()),
                TemplatePart::Literal(" ".into()),
                TemplatePart::Parameter("extra".into()),
            ],
        };
        let values = BTreeMap::from([
            ("environment".into(), BoundValue::Scalar("staging".into())),
            (
                "extra".into(),
                BoundValue::Variadic(vec!["--force".into(), "blue".into()]),
            ),
        ]);

        assert_eq!(
            template.render(&values, &no_expr_eval).unwrap(),
            "deploy staging --force blue"
        );
        assert_eq!(template.render_unbound(), "deploy ${environment} ${extra}");
    }
}
