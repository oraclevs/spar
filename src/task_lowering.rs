//! Bridges `ast::TaskDecl` to the parser-independent `runner` IR. This is
//! the *sole* module allowed to translate `ast::TaskDecl` (and evaluated
//! Spar values) into `runner` types — everything under `src/runner/` stays
//! free of `crate::ast`/`Parser`/`Resolver`/`Evaluator`, so the runner
//! itself is testable without parsing a `.spar` file at all.
//!
//! Ordinary Spar expressions in task metadata (`description`, `default`,
//! `quiet`, `cwd`, `env` values) are pre-evaluated here via
//! `Evaluator::eval_standalone`, using the same evaluation result already
//! computed for the rest of the program. `run` block interpolations
//! (`${...}`) are different: a bare reference to a task parameter is left
//! as a neutral `TemplatePart::Parameter` slot, and anything that doesn't
//! mention a task parameter at all is pre-evaluated the same way metadata
//! is — both have known values before the CLI ever binds arguments. An
//! expression that *does* mention a parameter but isn't a bare reference
//! (a function call taking a parameter, string concatenation, field
//! access, ...) can't be pre-evaluated, since the parameter's value isn't
//! known until the CLI binds it; it's instead lowered to
//! `TemplatePart::Expr` and evaluated at task-run time against the bound
//! parameter values, via `Evaluator::eval_standalone` again — see
//! `lower_run_block` and `Compilation::task_exprs`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::ast::{
    BinOp, Expr, FunctionBody, FunctionDecl, FunctionGroupDecl, Literal, Param, Program,
    ReturnValue, RunBlock, RunBody, ShellTemplatePart, SparType, Statement, StringPart, TaskDecl,
    TopLevelItem, UnOp,
};
use crate::error::{Span, SparError};
use crate::evaluator::{ConfigValue, EvalResult, Evaluator};
use crate::resolver::SymbolTable;
use crate::runner::{
    CommandTemplate, NativeCommand, PlanningComparison, PlanningExpr, ScalarKind, Task,
    TaskCommand, TaskDependency, TaskDependencyArg, TaskParameter, TaskSet, TemplatePart,
};

/// Reserved function-group name for the synthetic `-> shell` functions
/// `inject_task_functions` builds from native `run{}` blocks. Contains
/// `$`, a character the lexer never produces inside an identifier, so it
/// can never collide with a real `functionGroup` declared in source —
/// these functions are compiler-internal and never resolvable by name
/// from user code.
pub(crate) const TASK_FUNCTION_GROUP: &str = "$task";

/// A `${...}` interpolation lowered to `TemplatePart::Expr` because it
/// mentions a task parameter without being a bare reference to one.
/// Carried on `Compilation::task_exprs`, indexed by `TemplatePart::Expr`'s
/// `id`, so the `spar` binary can evaluate it at task-run time via
/// `Evaluator::eval_standalone` once parameters are bound — see the module
/// doc comment above.
#[derive(Debug, Clone)]
pub struct TaskExprEntry {
    pub expr: Expr,
    /// Declared scalar type of every task parameter this task exposes,
    /// so a caller evaluating `expr` can coerce each bound (string) CLI
    /// argument to the right `ConfigValue` before binding it as a local.
    pub param_kinds: HashMap<String, ScalarKind>,
}

/// Lowers every `task [...]  { ... }` declaration in `program` into a
/// `runner::TaskSet`. Returns `Ok(None)` when the program declares no
/// tasks at all — callers shouldn't attach an empty task catalog to
/// `Compilation`. `eval_result` must be the program's already-computed
/// evaluation result (global/section values), since task metadata and
/// non-parameter interpolations are pre-evaluated against it. Any
/// parameter-dependent `run` block expression that can't be pre-evaluated
/// is appended to `expr_table` instead; its index there becomes the `id`
/// on the corresponding `TemplatePart::Expr`.
pub fn lower_tasks(
    program: &Program,
    symbols: &SymbolTable,
    eval_result: &EvalResult,
    base_dir: &Path,
    expr_table: &mut Vec<TaskExprEntry>,
    native_task_names: &mut Vec<String>,
) -> Result<Option<TaskSet>, Vec<SparError>> {
    let decls: Vec<&TaskDecl> = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Task(t) => Some(t.as_ref()),
            _ => None,
        })
        .collect();

    if decls.is_empty() {
        return Ok(None);
    }

    let mut errors: Vec<SparError> = Vec::new();
    let mut tasks: Vec<Task> = Vec::new();

    for decl in &decls {
        match lower_one_task(
            decl,
            program,
            symbols,
            eval_result,
            base_dir,
            expr_table,
            native_task_names,
        ) {
            Ok(task) => tasks.push(task),
            Err(mut errs) => errors.append(&mut errs),
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let default_names: Vec<String> = tasks
        .iter()
        .filter(|t| t.default && !t.private)
        .map(|t| t.name.clone())
        .collect();
    if default_names.len() > 1 {
        return Err(vec![SparError::EvalError {
            message: format!(
                "multiple default tasks are configured: {} — only one task may set 'default: true;'",
                default_names.join(", ")
            ),
            span: Span::dummy(),
        }]);
    }

    match TaskSet::new(tasks) {
        Ok(set) => Ok(Some(set)),
        Err(e) => Err(vec![SparError::EvalError {
            message: e.to_string(),
            span: Span::dummy(),
        }]),
    }
}

/// Picks the run block for the current OS: an exact `run <os> {}` match,
/// or the OS-agnostic `run {}` fallback if there's no exact match.
fn select_run_block(decl: &TaskDecl) -> Option<&RunBlock> {
    let current_os = std::env::consts::OS;
    decl.run_blocks
        .iter()
        .find(|block| block.os.as_deref() == Some(current_os))
        .or_else(|| decl.run_blocks.iter().find(|block| block.os.is_none()))
}

/// Synthesizes one `-> shell` function per task whose selected `run{}`
/// block is native (Spar-language, not `run bash {}`), and appends them
/// to `program.items` as a single `$task` function group. Must run
/// after `Compiler::compile()` (so `RunBody::Native` bodies are already
/// resolved and typechecked) and before `CompiledProgram::from_compilation`
/// (so `ModuleGraphBuilder::lower_functions` picks the synthetic
/// functions up through its normal `program.items` scan).
///
/// Each synthetic function's body is `return shell { <original ShellExpr> };`
/// — the exact node the resolver/typechecker already validated, reused
/// as-is (same spans). `lower_function` (`lowerer.rs`) is self-contained
/// — it does its own name-based local resolution via `LocalAllocator`,
/// independent of resolver-time bookkeeping tied to a specific
/// pre-existing function's identity — so this needs no changes to
/// `resolver.rs`/`typechecker.rs`.
pub fn inject_task_functions(program: &mut Program) {
    let mut functions = Vec::new();
    for item in &program.items {
        let TopLevelItem::Task(decl) = item else {
            continue;
        };
        let Some(block) = select_run_block(decl) else {
            continue;
        };
        let RunBody::Native(shell) = &block.body else {
            continue;
        };
        let params: Vec<Param> = decl
            .params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                ty: p.ty.clone(),
                default: p.default.clone(),
                span: p.span.clone(),
            })
            .collect();
        functions.push(FunctionDecl {
            name: decl.name.clone(),
            name_span: decl.name_span.clone(),
            attributes: Vec::new(),
            type_parameters: Vec::new(),
            params,
            ret: SparType::Shell,
            ret_span: shell.span.clone(),
            body: FunctionBody {
                stmts: vec![Statement::Return(
                    ReturnValue::Expr(Expr::Shell(shell.clone())),
                    shell.span.clone(),
                )],
                span: shell.span.clone(),
            },
            is_async: false,
            is_const: false,
            is_private: true,
            decorator_factory: false,
            trusted_native: false,
            span: shell.span.clone(),
        });
    }
    if functions.is_empty() {
        return;
    }
    program
        .items
        .push(TopLevelItem::FunctionGroup(FunctionGroupDecl {
            is_private: true,
            name: TASK_FUNCTION_GROUP.to_string(),
            name_span: Span::dummy(),
            functions,
            span: Span::dummy(),
        }));
}

fn lower_one_task(
    decl: &TaskDecl,
    program: &Program,
    symbols: &SymbolTable,
    eval_result: &EvalResult,
    base_dir: &Path,
    expr_table: &mut Vec<TaskExprEntry>,
    native_task_names: &mut Vec<String>,
) -> Result<Task, Vec<SparError>> {
    let mut errors: Vec<SparError> = Vec::new();

    let description = decl
        .description
        .as_ref()
        .and_then(|e| eval_str(program, symbols, eval_result, e, &mut errors));
    let default = decl
        .default
        .as_ref()
        .and_then(|e| eval_bool(program, symbols, eval_result, e, &mut errors))
        .unwrap_or(false);
    let quiet = decl
        .quiet
        .as_ref()
        .and_then(|e| eval_bool(program, symbols, eval_result, e, &mut errors))
        .unwrap_or(true);
    let private = decl
        .private
        .as_ref()
        .and_then(|e| eval_bool(program, symbols, eval_result, e, &mut errors))
        .unwrap_or(false);
    let group = decl
        .group
        .as_ref()
        .and_then(|e| eval_str(program, symbols, eval_result, e, &mut errors));
    let confirm = decl
        .confirm
        .as_ref()
        .and_then(|e| eval_str(program, symbols, eval_result, e, &mut errors));
    let cwd = decl
        .cwd
        .as_ref()
        .and_then(|e| eval_str(program, symbols, eval_result, e, &mut errors))
        .map(PathBuf::from);

    // `#![LoadEnv]` values take precedence over the host environment a task
    // command inherits — a key the file declares wins; the host environment
    // only fills in keys the file doesn't mention.
    let mut environment = if let Some(path) = &program.load_env {
        match crate::dotenv::load_relative(base_dir, path) {
            Ok(values) => values.into_iter().collect(),
            Err(error) => {
                errors.push(error);
                BTreeMap::new()
            }
        }
    } else {
        BTreeMap::new()
    };
    for (key, value_expr) in &decl.env {
        if let Some(v) = eval_str(program, symbols, eval_result, value_expr, &mut errors) {
            environment.insert(key.clone(), v);
        }
    }

    let param_names: HashSet<String> = decl.params.iter().map(|p| p.name.clone()).collect();
    let param_kinds: HashMap<String, ScalarKind> = decl
        .params
        .iter()
        .map(|p| (p.name.clone(), scalar_kind(&p.ty)))
        .collect();
    let parameters: Vec<TaskParameter> = decl
        .params
        .iter()
        .map(|p| TaskParameter {
            name: p.name.clone(),
            kind: scalar_kind(&p.ty),
            default: p
                .default
                .as_ref()
                .and_then(|expr| match planning_literal(expr) {
                    Some(value) => Some(value),
                    None => {
                        errors.push(SparError::EvalError {
                            message: "task parameter defaults must be side-effect-free literals"
                                .into(),
                            span: p.span.clone(),
                        });
                        None
                    }
                }),
            variadic: p.variadic,
        })
        .collect();
    let dependencies = decl
        .depends_on
        .iter()
        .map(|dependency| {
            let arguments = dependency
                .args
                .iter()
                .filter_map(|argument| match planning_expr(
                    &argument.value,
                    &param_kinds,
                    symbols.tasks.get(&dependency.name)
                        .and_then(|task| task.params.iter().find(|(name, _)| name == &argument.param_name))
                        .map(|(_, ty)| scalar_kind(ty))
                        .unwrap_or(ScalarKind::Str),
                ) {
                    Some(value) => Some(TaskDependencyArg { name: argument.param_name.clone(), value }),
                    None => {
                        errors.push(SparError::EvalError {
                            message: "task dependency arguments must be side-effect-free literals, task parameters, or checked scalar operations"
                                .into(),
                            span: argument.span.clone(),
                        });
                        None
                    }
                })
                .collect();
            TaskDependency { task: dependency.name.clone(), arguments }
        })
        .collect();

    let selected_block = select_run_block(decl);

    let mut commands: Vec<TaskCommand> = Vec::new();
    match selected_block {
        Some(block) => match &block.body {
            RunBody::Bash(shell_commands) => {
                for command in shell_commands {
                    let mut parts: Vec<TemplatePart> = Vec::new();
                    for part in &command.parts {
                        match part {
                            ShellTemplatePart::Literal(s) => {
                                parts.push(TemplatePart::Literal(s.replace("#{", "${")))
                            }
                            ShellTemplatePart::Expr(expr) => {
                                match bare_param_ref(expr, &param_names) {
                                    Some(name) => parts.push(TemplatePart::Parameter(name)),
                                    None if expr_mentions_any(expr, &param_names) => {
                                        let id = expr_table.len();
                                        let source = format_expr_source(expr);
                                        expr_table.push(TaskExprEntry {
                                            expr: expr.clone(),
                                            param_kinds: param_kinds.clone(),
                                        });
                                        parts.push(TemplatePart::Expr { id, source });
                                    }
                                    None => match eval_any(program, symbols, eval_result, expr) {
                                        Ok(v) => {
                                            parts.push(TemplatePart::Literal(v.coerce_to_str()))
                                        }
                                        Err(e) => errors.push(e),
                                    },
                                }
                            }
                        }
                    }
                    commands.push(if command.is_shebang {
                        TaskCommand::BashScript(CommandTemplate { parts })
                    } else {
                        TaskCommand::Bash(CommandTemplate { parts })
                    });
                }
            }
            RunBody::Native(shell) => {
                let id = native_task_names.len();
                native_task_names.push(decl.name.clone());
                let source = native_block_source(&Expr::Shell(shell.clone()));
                commands.push(TaskCommand::Native(NativeCommand { id, source }));
            }
        },
        None => {
            let labels: Vec<&str> = decl
                .run_blocks
                .iter()
                .filter_map(|block| block.os.as_deref())
                .collect();
            errors.push(SparError::EvalError {
                message: format!(
                    "task '{}' has no run block for `{}` (defined: {}) and no default 'run {{}}' block",
                    decl.name,
                    std::env::consts::OS,
                    labels.join(", ")
                ),
                span: decl.span.clone(),
            });
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(Task {
        name: decl.name.clone(),
        origin: decl.origin.clone(),
        source_line: Some(decl.span.line),
        description,
        default,
        quiet,
        private,
        group,
        confirm,
        dependencies,
        parameters,
        environment,
        no_env: program.no_env,
        cwd,
        commands,
    })
}

fn planning_literal(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Literal(Literal::Int(value)) => Some(value.to_string()),
        Expr::Literal(Literal::Float(value)) => Some(value.to_string()),
        Expr::Literal(Literal::Bool(value)) => Some(value.to_string()),
        Expr::String(value) => value
            .parts
            .iter()
            .map(|part| match part {
                StringPart::Literal(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.concat()),
        Expr::Grouped(inner, _) => planning_literal(inner),
        Expr::Unary {
            op: UnOp::Neg,
            operand,
            ..
        } => match operand.as_ref() {
            Expr::Literal(Literal::Int(value)) => {
                value.checked_neg().map(|value| value.to_string())
            }
            Expr::Literal(Literal::Float(value)) => Some((-value).to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn planning_kind(expr: &Expr, params: &HashMap<String, ScalarKind>) -> Option<ScalarKind> {
    match expr {
        Expr::Literal(Literal::Int(_)) => Some(ScalarKind::Int),
        Expr::Literal(Literal::Float(_)) => Some(ScalarKind::Float),
        Expr::Literal(Literal::Bool(_)) => Some(ScalarKind::Bool),
        Expr::String(_) => Some(ScalarKind::Str),
        Expr::NamespaceRef(reference) if reference.segments.len() == 1 => {
            params.get(&reference.segments[0]).copied()
        }
        Expr::Grouped(inner, _)
        | Expr::Unary {
            operand: inner,
            op: UnOp::Neg,
            ..
        } => planning_kind(inner, params),
        Expr::Unary { op: UnOp::Not, .. } => Some(ScalarKind::Bool),
        Expr::BinaryOp(binary) => match binary.op {
            BinOp::Eq
            | BinOp::NotEq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::LtEq
            | BinOp::GtEq
            | BinOp::And
            | BinOp::Or => Some(ScalarKind::Bool),
            _ => planning_kind(&binary.lhs, params),
        },
        _ => None,
    }
}

fn planning_expr(
    expr: &Expr,
    params: &HashMap<String, ScalarKind>,
    kind: ScalarKind,
) -> Option<PlanningExpr> {
    if let Some(value) = planning_literal(expr) {
        return Some(PlanningExpr::Literal(value));
    }
    match expr {
        Expr::String(value) if kind == ScalarKind::Str => {
            let mut parts = value.parts.iter().map(|part| match part {
                StringPart::Literal(text) => Some(PlanningExpr::Literal(text.clone())),
                StringPart::Expr(inner) => {
                    planning_expr(inner, params, planning_kind(inner, params)?)
                }
            });
            let first = match parts.next() {
                Some(Some(first)) => first,
                Some(None) => return None,
                None => PlanningExpr::Literal(String::new()),
            };
            parts.try_fold(first, |left, right| {
                Some(PlanningExpr::Concat(Box::new(left), Box::new(right?)))
            })
        }
        Expr::NamespaceRef(reference)
            if reference.segments.len() == 1 && params.contains_key(&reference.segments[0]) =>
        {
            Some(PlanningExpr::Parameter(reference.segments[0].clone()))
        }
        Expr::Grouped(inner, _) => planning_expr(inner, params, kind),
        Expr::Unary {
            op: UnOp::Neg,
            operand,
            ..
        } if kind == ScalarKind::Int => Some(PlanningExpr::Neg(Box::new(planning_expr(
            operand, params, kind,
        )?))),
        Expr::Unary {
            op: UnOp::Not,
            operand,
            ..
        } if kind == ScalarKind::Bool => Some(PlanningExpr::Not(Box::new(planning_expr(
            operand, params, kind,
        )?))),
        Expr::Unary {
            op: UnOp::Neg,
            operand,
            ..
        } if kind == ScalarKind::Float => Some(PlanningExpr::FloatNeg(Box::new(planning_expr(
            operand, params, kind,
        )?))),
        Expr::BinaryOp(binary) => {
            if kind == ScalarKind::Bool {
                let op = match binary.op {
                    BinOp::Eq => Some(PlanningComparison::Eq),
                    BinOp::NotEq => Some(PlanningComparison::NotEq),
                    BinOp::Lt => Some(PlanningComparison::Lt),
                    BinOp::Gt => Some(PlanningComparison::Gt),
                    BinOp::LtEq => Some(PlanningComparison::LtEq),
                    BinOp::GtEq => Some(PlanningComparison::GtEq),
                    _ => None,
                };
                if let Some(op) = op {
                    let operand_kind = planning_kind(&binary.lhs, params)?;
                    if planning_kind(&binary.rhs, params)? != operand_kind {
                        return None;
                    }
                    return Some(PlanningExpr::Compare {
                        kind: operand_kind,
                        op,
                        left: Box::new(planning_expr(&binary.lhs, params, operand_kind)?),
                        right: Box::new(planning_expr(&binary.rhs, params, operand_kind)?),
                    });
                }
            }
            let left = Box::new(planning_expr(&binary.lhs, params, kind)?);
            let right = Box::new(planning_expr(&binary.rhs, params, kind)?);
            match (kind, binary.op) {
                (ScalarKind::Str, BinOp::Add) => Some(PlanningExpr::Concat(left, right)),
                (ScalarKind::Bool, BinOp::And) => Some(PlanningExpr::And(left, right)),
                (ScalarKind::Bool, BinOp::Or) => Some(PlanningExpr::Or(left, right)),
                (ScalarKind::Float, BinOp::Add) => Some(PlanningExpr::FloatAdd(left, right)),
                (ScalarKind::Float, BinOp::Sub) => Some(PlanningExpr::FloatSub(left, right)),
                (ScalarKind::Float, BinOp::Mul) => Some(PlanningExpr::FloatMul(left, right)),
                (ScalarKind::Float, BinOp::Div) => Some(PlanningExpr::FloatDiv(left, right)),
                (ScalarKind::Int, op) => match op {
                    BinOp::Add => Some(PlanningExpr::Add(left, right)),
                    BinOp::Sub => Some(PlanningExpr::Sub(left, right)),
                    BinOp::Mul => Some(PlanningExpr::Mul(left, right)),
                    BinOp::Div => Some(PlanningExpr::Div(left, right)),
                    BinOp::Rem => Some(PlanningExpr::Rem(left, right)),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

fn scalar_kind(ty: &SparType) -> ScalarKind {
    match ty {
        SparType::Str => ScalarKind::Str,
        SparType::Int => ScalarKind::Int,
        SparType::Float => ScalarKind::Float,
        SparType::Bool => ScalarKind::Bool,
        // The typechecker rejects `list`/`section` task parameters before
        // lowering ever runs — this arm is unreachable in practice, but a
        // safe fallback beats a panic if that invariant ever slips.
        SparType::Any
        | SparType::List(_)
        | SparType::FixedList { .. }
        | SparType::UInt
        | SparType::Fixed(_)
        | SparType::Tuple(_)
        | SparType::Union(_)
        | SparType::InlineRecord
        | SparType::Named(_)
        | SparType::TypeParameter(_)
        | SparType::ConstLength(_)
        | SparType::Applied { .. }
        | SparType::Function { .. }
        | SparType::Void
        | SparType::Shell
        | SparType::Error => ScalarKind::Str,
    }
}

/// Renders `expr` back to Spar source text, for display inside an
/// unbound `${...}` template (`CommandTemplate::render_unbound`, used by
/// `spar show`/`spar dump` before parameters are ever bound).
/// Display text for a native run block (dry-run echo, `show`, `dump`): the
/// block's statements without the `shell { }` wrapper `format_expr` adds,
/// dedented one level. `${...}` interpolations are shown unevaluated.
fn native_block_source(expr: &Expr) -> String {
    let full = format_expr_source(expr);
    let inner = full
        .strip_prefix("__shell {")
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(&full);
    inner
        .lines()
        .map(|line| line.strip_prefix("    ").unwrap_or(line).trim_end())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .trim_end_matches(';')
        .to_owned()
}

fn format_expr_source(expr: &Expr) -> String {
    let mut out = String::new();
    crate::formatter::format_expr(
        expr,
        0,
        0,
        &crate::formatter::FormatConfig::default(),
        &mut out,
    );
    out
}

/// `expr` is exactly a bare reference to one of `param_names` — the only
/// shape `task_lowering` can turn into a neutral `TemplatePart::Parameter`
/// slot instead of pre-evaluating.
fn bare_param_ref(expr: &Expr, param_names: &HashSet<String>) -> Option<String> {
    match expr {
        Expr::NamespaceRef(nr)
            if nr.segments.len() == 1 && param_names.contains(&nr.segments[0]) =>
        {
            Some(nr.segments[0].clone())
        }
        _ => None,
    }
}

/// Does `expr` reference any of `param_names` anywhere within it? Used to
/// detect the deferred case of a task parameter combined with other
/// values inside one `${...}` (e.g. `${environment + "-x"}`, or a function
/// call taking a parameter as an argument) — lowered to `TemplatePart::Expr`
/// and evaluated at task-run time instead of here.
fn stmts_mention_any(stmts: &[crate::ast::FuncStmt], param_names: &HashSet<String>) -> bool {
    stmts.iter().any(|stmt| match stmt {
        crate::ast::Statement::LocalVar(local) => expr_mentions_any(&local.value, param_names),
        crate::ast::Statement::TupleBinding { value, .. } => expr_mentions_any(value, param_names),
        crate::ast::Statement::Assignment { value, .. }
        | crate::ast::Statement::FieldAssignment { value, .. }
        | crate::ast::Statement::Expression(value, _) => expr_mentions_any(value, param_names),
        crate::ast::Statement::Return(crate::ast::ReturnValue::Expr(value), _) => {
            expr_mentions_any(value, param_names)
        }
        crate::ast::Statement::If(statement) => {
            expr_mentions_any(&statement.condition, param_names)
                || stmts_mention_any(&statement.then_stmts, param_names)
                || stmts_mention_any(&statement.else_stmts, param_names)
        }
        crate::ast::Statement::For(statement) => {
            expr_mentions_any(&statement.iterable, param_names)
                || stmts_mention_any(&statement.body, param_names)
        }
        crate::ast::Statement::While(statement) => {
            statement
                .condition
                .as_ref()
                .is_some_and(|condition| expr_mentions_any(condition, param_names))
                || stmts_mention_any(&statement.body, param_names)
        }
        crate::ast::Statement::Try(statement) => {
            stmts_mention_any(&statement.body, param_names)
                || stmts_mention_any(&statement.handler, param_names)
        }
        crate::ast::Statement::Return(crate::ast::ReturnValue::Void, _)
        | crate::ast::Statement::Break(_)
        | crate::ast::Statement::Continue(_) => false,
    })
}

fn expr_mentions_any(expr: &Expr, param_names: &HashSet<String>) -> bool {
    match expr {
        Expr::Scope {
            statements, tail, ..
        } => {
            stmts_mention_any(statements, param_names)
                || tail
                    .as_ref()
                    .is_some_and(|tail| expr_mentions_any(tail, param_names))
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            expr_mentions_any(scrutinee, param_names)
                || arms
                    .iter()
                    .any(|arm| expr_mentions_any(&arm.body, param_names))
        }
        Expr::NamespaceRef(nr) => nr.segments.len() == 1 && param_names.contains(&nr.segments[0]),
        Expr::Literal(_) | Expr::Shell(_) | Expr::ExecShell(_) | Expr::CommandSubstitution(_) => {
            false
        }
        Expr::Closure { body, .. } => match body {
            crate::ast::ClosureBody::Expr(value) => expr_mentions_any(value, param_names),
            crate::ast::ClosureBody::Block(body) => stmts_mention_any(&body.stmts, param_names),
        },
        Expr::String(s) => s.parts.iter().any(|p| match p {
            StringPart::Literal(_) => false,
            StringPart::Expr(e) => expr_mentions_any(e, param_names),
        }),
        Expr::MethodCall { receiver, args, .. } => {
            expr_mentions_any(receiver, param_names)
                || args
                    .iter()
                    .any(|argument| expr_mentions_any(argument, param_names))
        }
        Expr::StructuredPipe { input, stage, .. } => {
            expr_mentions_any(input, param_names) || expr_mentions_any(stage, param_names)
        }
        Expr::FieldAccess { base, .. } => expr_mentions_any(base, param_names),
        Expr::FnCall(fc) => fc
            .args
            .iter()
            .any(|a| expr_mentions_any(&a.value, param_names)),
        Expr::BinaryOp(op) => {
            expr_mentions_any(&op.lhs, param_names) || expr_mentions_any(&op.rhs, param_names)
        }
        Expr::List(items, _) | Expr::Tuple(items, _) => {
            items.iter().any(|i| expr_mentions_any(i, param_names))
        }
        Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
            expr_mentions_any(inner, param_names)
        }
        Expr::Call { args, .. } => args
            .iter()
            .any(|a| expr_mentions_any(&a.value, param_names)),
        Expr::Unary { operand, .. } => expr_mentions_any(operand, param_names),
        Expr::Await { value, .. } | Expr::Cast { value, .. } => {
            expr_mentions_any(value, param_names)
        }
        Expr::Index { source, index, .. } => {
            expr_mentions_any(source, param_names) || expr_mentions_any(index, param_names)
        }
        Expr::Comprehension { source, body, .. } => {
            expr_mentions_any(source, param_names) || expr_mentions_any(body, param_names)
        }
        Expr::Object(items, _) => items.iter().any(|item| match item {
            crate::ast::ObjectItem::MapEntry { key, value, .. } => {
                expr_mentions_any(key, param_names) || expr_mentions_any(value, param_names)
            }
            crate::ast::ObjectItem::Field(f) => match &f.value {
                Some(crate::ast::FieldValue::Expr(e)) => expr_mentions_any(e, param_names),
                _ => false,
            },
            crate::ast::ObjectItem::Spread(s) => expr_mentions_any(&s.expr, param_names),
        }),
    }
}

fn eval_any(
    program: &Program,
    symbols: &SymbolTable,
    eval_result: &EvalResult,
    expr: &Expr,
) -> Result<ConfigValue, SparError> {
    Evaluator::eval_standalone(program, symbols, eval_result, expr, &HashMap::new())
}

fn eval_str(
    program: &Program,
    symbols: &SymbolTable,
    eval_result: &EvalResult,
    expr: &Expr,
    errors: &mut Vec<SparError>,
) -> Option<String> {
    match eval_any(program, symbols, eval_result, expr) {
        Ok(v) => Some(v.coerce_to_str()),
        Err(e) => {
            errors.push(e);
            None
        }
    }
}

fn eval_bool(
    program: &Program,
    symbols: &SymbolTable,
    eval_result: &EvalResult,
    expr: &Expr,
    errors: &mut Vec<SparError>,
) -> Option<bool> {
    match eval_any(program, symbols, eval_result, expr) {
        Ok(ConfigValue::Bool(b)) => Some(b),
        Ok(_) => None, // the typechecker already guarantees `bool` here
        Err(e) => {
            errors.push(e);
            None
        }
    }
}
