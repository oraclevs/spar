//! A minimal persistent evaluation session — the foundation `spar repl`
//! (Task 11) is built on, and usable directly by an embedder that wants
//! to evaluate Spar fragments one at a time while keeping prior state.
//!
//! Implementation note: each `eval()` re-compiles and re-evaluates the
//! *entire* accumulated source (all previously committed fragments plus
//! the new one), not just the new fragment. That's what makes rollback
//! trivial and correct — a failing fragment simply never gets appended,
//! so the session's committed source (and the globals last read off of
//! it) are untouched. Executed shell expressions are memoized by their
//! stable source spans so their process effects are not repeated during
//! replay. Other observable effects, such as host calls, still replay.
//! Phase 0 doesn't attempt true incremental (parse-once, extend-in-place)
//! evaluation — that's a materially bigger project than a session
//! foundation needs to be to unblock `spar repl`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::compiler::{CompileOptions, Compiler};
use crate::error::SparError;
use crate::evaluator::ConfigValue;

#[derive(Clone, Default, Debug)]
pub struct EffectLedger(Arc<Mutex<HashMap<(usize, usize), ConfigValue>>>);

impl EffectLedger {
    fn fork(&self) -> Result<Self, String> {
        let values = self
            .0
            .lock()
            .map_err(|_| "session effect ledger is unavailable")?
            .clone();
        Ok(Self(Arc::new(Mutex::new(values))))
    }

    pub(crate) fn get_or_try_run<E>(
        &self,
        span: (usize, usize),
        run: impl FnOnce() -> Result<ConfigValue, E>,
    ) -> Result<ConfigValue, E> {
        let mut guard = self.0.lock().unwrap();
        if let Some(value) = guard.get(&span) {
            return Ok(value.clone());
        }
        let value = run()?;
        guard.insert(span, value.clone());
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputCompleteness {
    Complete,
    Incomplete,
}

/// Classifies an interactive Spar fragment for line-editor continuation.
///
/// Complete-but-invalid syntax intentionally returns `Complete`: Reedline
/// should submit it so the normal Spar parser can render the real diagnostic.
/// Only structural end-of-input conditions (open delimiters, unfinished
/// declarations, unterminated strings/blocks, and similar cases) return
/// `Incomplete`. A missing statement terminator is treated as complete for
/// interactive use when appending a synthetic terminator makes the fragment
/// parse successfully.
pub fn input_completeness(source: &str) -> InputCompleteness {
    if source.trim().is_empty() {
        return InputCompleteness::Complete;
    }

    match parse_fragment(source) {
        Ok(()) => InputCompleteness::Complete,
        Err(SparError::LexError { message, .. }) if message.starts_with("unterminated") => {
            InputCompleteness::Incomplete
        }
        Err(SparError::ParseError { span, .. }) if span.start >= source.len() => {
            // Source files require explicit statement terminators, but one-line
            // interactive input does not. Put the synthetic terminator on a new
            // line so a trailing `//` comment cannot swallow it.
            let terminated = format!("{source}\n;");
            if parse_fragment(&terminated).is_ok() {
                InputCompleteness::Complete
            } else {
                InputCompleteness::Incomplete
            }
        }
        Err(_) => InputCompleteness::Complete,
    }
}

fn parse_fragment(source: &str) -> Result<(), SparError> {
    let tokens = crate::lexer::Lexer::new(source).tokenize()?;
    crate::parser::Parser::new(tokens)
        .interactive()
        .parse()
        .map(|_| ())
}

fn normalize_interactive_fragment(source: &str) -> String {
    let trimmed = source.trim_end();
    let last_line = trimmed.rsplit('\n').next().unwrap_or(trimmed);
    if source.trim().is_empty()
        || (trimmed.ends_with(';') && !last_line.contains("//") && !last_line.contains('#'))
        || parse_fragment(source).is_ok()
    {
        return source.to_string();
    }

    // Put the synthetic terminator on a new line so a trailing `//` comment
    // cannot swallow it. Only keep it when it genuinely fixes the syntax;
    // malformed finished input is left untouched for the normal diagnostic.
    let terminated = format!("{source}\n;");
    if parse_fragment(&terminated).is_ok() {
        terminated
    } else {
        source.to_string()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum InteractiveEvalResult {
    Empty,
    Value(ConfigValue),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InteractivePresentation {
    #[default]
    Value,
    Schema,
    Inspect,
    /// Result of a mixed `cmd | from FMT | ...` pipeline that named no `to`.
    Pipeline,
    /// Result of a mixed pipeline ending in `| to FORMAT` with nothing
    /// consuming the bytes, so the terminal renders the value in that format.
    Encoded(&'static str),
}

/// Materialized interactive value returned by the compiled runtime path.
/// Live Stream resources never escape the runtime: Spar materializes only a
/// bounded preview and marks whether additional rows were available.
#[derive(Clone, Debug, PartialEq)]
pub struct InteractiveRuntimeValue {
    pub value: crate::runtime::Value,
    pub stream_preview: bool,
    pub truncated: bool,
    pub presentation: InteractivePresentation,
}

#[derive(Clone, Debug)]
pub enum InteractivePreviewResult {
    Empty,
    Value(ConfigValue),
    RuntimeValue(InteractiveRuntimeValue),
    Process(crate::evaluator::ShellPlanOutcome),
}

pub struct Session {
    options: CompileOptions,
    committed_source: String,
    globals: HashMap<String, ConfigValue>,
    structs: HashMap<Vec<String>, indexmap::IndexMap<String, ConfigValue>>,
    identifiers: BTreeSet<String>,
    functions: BTreeSet<String>,
    function_params: BTreeMap<String, Vec<String>>,
    function_return_types: BTreeMap<String, crate::ast::SparType>,
    function_async: BTreeSet<String>,
    structured_terminal: bool,
    /// Parameter names of the prelude's `std/data` functions, so interactive
    /// clients can label arguments before anything has been compiled.
    prelude_params: BTreeMap<&'static str, Vec<String>>,
    runtime_snapshot: Option<SessionRuntimeSnapshot>,
}

#[derive(Clone)]
struct SessionRuntimeSnapshot {
    program: Arc<crate::CompiledProgram>,
    state: crate::runtime::SessionRuntimeState,
    helper: String,
}

const SESSION_CACHE_MAGIC: &[u8] = b"SPARSESS4\0";
const MAX_SESSION_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct SessionCachePayload {
    format: u32,
    compiler_version: String,
    committed_source: String,
    globals: HashMap<String, ConfigValue>,
    #[serde(with = "crate::compiled::map_as_pairs")]
    structs: HashMap<Vec<String>, indexmap::IndexMap<String, ConfigValue>>,
    identifiers: BTreeSet<String>,
    functions: BTreeSet<String>,
    function_params: BTreeMap<String, Vec<String>>,
    function_return_types: BTreeMap<String, crate::ast::SparType>,
    function_async: BTreeSet<String>,
    data_prelude: bool,
}

struct EvaluatedCandidate {
    /// The normalized fragment that was evaluated, before it is reduced to
    /// the declarations the session replays.
    fragment: String,
    globals: HashMap<String, ConfigValue>,
    structs: HashMap<Vec<String>, indexmap::IndexMap<String, ConfigValue>>,
    identifiers: BTreeSet<String>,
    functions: BTreeSet<String>,
    function_params: BTreeMap<String, Vec<String>>,
    function_return_types: BTreeMap<String, crate::ast::SparType>,
    function_async: BTreeSet<String>,
    interactive: InteractiveEvalResult,
    runtime_snapshot: Option<SessionRuntimeSnapshot>,
}

impl Session {
    /// Copy live declarations for a scratch REPL without replaying their source.
    /// shortcut: native handles can share external state; add resource snapshots if scratch sessions must isolate them.
    pub fn fork_for_scratch(&self) -> Result<Self, String> {
        let mut options = self.options.clone();
        options.effect_ledger = self
            .options
            .effect_ledger
            .as_ref()
            .map(EffectLedger::fork)
            .transpose()?;
        Ok(Self {
            options,
            committed_source: self.committed_source.clone(),
            globals: self.globals.clone(),
            structs: self.structs.clone(),
            identifiers: self.identifiers.clone(),
            functions: self.functions.clone(),
            function_params: self.function_params.clone(),
            function_return_types: self.function_return_types.clone(),
            function_async: self.function_async.clone(),
            structured_terminal: self.structured_terminal,
            prelude_params: self.prelude_params.clone(),
            runtime_snapshot: self.runtime_snapshot.clone(),
        })
    }

    pub(crate) fn new(mut options: CompileOptions) -> Self {
        options.effect_ledger = Some(EffectLedger::default());
        // Each cell is checked before future cells exist. An import or binding
        // that appears unused now may be consumed by the next cell.
        options.lint_enabled = false;
        Self {
            options,
            committed_source: String::new(),
            globals: HashMap::new(),
            structs: HashMap::new(),
            identifiers: BTreeSet::new(),
            functions: BTreeSet::new(),
            function_params: BTreeMap::new(),
            function_async: BTreeSet::new(),
            function_return_types: BTreeMap::new(),
            structured_terminal: false,
            prelude_params: BTreeMap::new(),
            runtime_snapshot: None,
        }
    }

    fn runtime_seed(&self) -> Option<crate::runtime::SessionRuntimeSeed> {
        let (program, _) = parse_with_ranges(&self.committed_source)?;
        let mut previous_names: std::collections::HashSet<_> = program
            .items
            .iter()
            .filter_map(|item| match item {
                crate::ast::TopLevelItem::Var(declaration) => Some(declaration.name.clone()),
                crate::ast::TopLevelItem::Statement(crate::ast::Statement::LocalVar(
                    declaration,
                )) => Some(declaration.name.clone()),
                _ => None,
            })
            .collect();
        if let Some(snapshot) = &self.runtime_snapshot {
            previous_names.extend(snapshot.state.entry_globals.keys().cloned());
        }
        Some(crate::runtime::SessionRuntimeSeed {
            previous_names,
            previous_source_len: self.committed_source.len(),
            globals: self.globals.clone(),
            runtime_globals: self
                .runtime_snapshot
                .as_ref()
                .map_or_else(HashMap::new, |snapshot| {
                    snapshot.state.entry_globals.clone()
                }),
            imported_results: self
                .runtime_snapshot
                .as_ref()
                .map_or_else(HashMap::new, |snapshot| {
                    snapshot.state.imported_results.clone()
                }),
            imported_runtime_globals: self
                .runtime_snapshot
                .as_ref()
                .map_or_else(HashMap::new, |snapshot| {
                    snapshot.state.imported_runtime_globals.clone()
                }),
            previous_program: self
                .runtime_snapshot
                .as_ref()
                .map(|snapshot| Arc::clone(&snapshot.program)),
            previous_helper: self
                .runtime_snapshot
                .as_ref()
                .map(|snapshot| snapshot.helper.clone()),
        })
    }

    fn compile_runtime(
        &self,
        compilation: crate::compiler::Compilation,
        options: CompileOptions,
    ) -> Result<Arc<crate::CompiledProgram>, Vec<SparError>> {
        let mut program = crate::CompiledProgram::from_compilation(compilation, options)?;
        if let Some(snapshot) = &self.runtime_snapshot {
            program.in_memory_nominal_module = snapshot.program.in_memory_nominal_module.clone();
        }
        Ok(Arc::new(program))
    }

    /// Persist committed declarations and evaluated configuration for a fresh
    /// process. Unsupported live values make this session cache-ineligible.
    pub fn to_cache_bytes(&self) -> Result<Vec<u8>, String> {
        if self.runtime_snapshot.as_ref().is_some_and(|snapshot| {
            !snapshot.state.entry_globals.is_empty()
                || !snapshot.state.imported_results.is_empty()
                || !snapshot.state.imported_runtime_globals.is_empty()
        }) {
            return Err("session contains live runtime module state".into());
        }
        let payload = SessionCachePayload {
            format: 4,
            compiler_version: env!("CARGO_PKG_VERSION").into(),
            committed_source: self.committed_source.clone(),
            globals: self.globals.clone(),
            structs: self.structs.clone(),
            identifiers: self.identifiers.clone(),
            functions: self.functions.clone(),
            function_params: self.function_params.clone(),
            function_return_types: self.function_return_types.clone(),
            function_async: self.function_async.clone(),
            data_prelude: self.options.data_prelude,
        };
        let mut bytes = SESSION_CACHE_MAGIC.to_vec();
        bytes.extend(
            bitcode::serialize(&payload)
                .map_err(|error| format!("cannot serialize session: {error}"))?,
        );
        Ok(bytes)
    }

    /// Restore a previously validated session without parsing, resolving, or
    /// evaluating committed source. Invalid bytes leave the session unchanged.
    pub fn restore_cache_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > MAX_SESSION_CACHE_BYTES || !bytes.starts_with(SESSION_CACHE_MAGIC) {
            return Err("invalid session cache header or size".into());
        }
        let payload: SessionCachePayload =
            bitcode::deserialize(&bytes[SESSION_CACHE_MAGIC.len()..])
                .map_err(|error| format!("invalid session cache: {error}"))?;
        if payload.format != 4 || payload.compiler_version != env!("CARGO_PKG_VERSION") {
            return Err("session cache format or compiler version changed".into());
        }
        self.committed_source = payload.committed_source;
        self.globals = payload.globals;
        self.structs = payload.structs;
        self.identifiers = payload.identifiers;
        self.functions = payload.functions;
        self.function_params = payload.function_params;
        self.function_return_types = payload.function_return_types;
        self.function_async = payload.function_async;
        self.runtime_snapshot = None;
        if payload.data_prelude {
            self.enable_data_prelude();
        }
        Ok(())
    }

    /// Evaluates `fragment` as if appended to everything previously
    /// committed. On success, commits it — later `eval` calls and
    /// `value` lookups see its declarations and any mutations it made.
    /// On failure, the session is left exactly as it was before this
    /// call; nothing partially commits.
    pub fn eval(&mut self, fragment: &str) -> Result<(), Vec<SparError>> {
        self.eval_interactive(fragment).map(|_| ())
    }

    /// Check an interactive fragment against committed declarations without
    /// evaluating it or changing the session. Error locations are relative to
    /// the fragment, as they are for interactive evaluation.
    pub fn check_interactive_fragment(
        &self,
        fragment: &str,
        previous_value: Option<&crate::runtime::Value>,
    ) -> Result<(), Vec<SparError>> {
        let normalized = normalize_interactive_fragment(fragment);
        let candidate_source = join_committed_source(&self.committed_source, &normalized);
        let (origin, origin_line) = fragment_origin(&self.committed_source);
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        Compiler::new(options)
            .with_interactive_expressions()
            .with_interactive_previous_type(
                previous_value.and_then(|value| self.previous_value_type(value)),
            )
            .compile(&candidate_source)
            .into_result()
            .map(|_| ())
            .map_err(|errors| relocate_errors(errors, origin, origin_line, 0, fragment.len()))
    }

    /// Evaluates one interactive fragment and returns the value of the final
    /// direct module-level expression, if the fragment ends in one. The
    /// session is committed only after successful parse, typecheck, and
    /// evaluation, preserving the same transactional behavior as `eval`.
    pub fn eval_interactive(
        &mut self,
        fragment: &str,
    ) -> Result<InteractiveEvalResult, Vec<SparError>> {
        if self.config_callable_expression(fragment) {
            let cwd = self.options.base_dir.clone();
            let environment = std::env::vars_os().collect::<Vec<_>>();
            let preview =
                self.eval_interactive_preview_with_context(fragment, &cwd, &environment, None, 1)?;
            return config_preview_result(preview);
        }
        let evaluated = self.evaluate_candidate(fragment, None)?;
        self.commit_evaluated(evaluated)
    }

    /// Evaluates an interactive fragment using caller-owned cwd/environment
    /// without mutating process-global state. This is the embedding surface
    /// Sparsh uses so `$NAME`, shell-returning functions, and command
    /// substitution see the same session state as external commands.
    pub fn eval_interactive_with_context(
        &mut self,
        fragment: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<InteractiveEvalResult, Vec<SparError>> {
        if self.config_callable_expression(fragment) {
            let preview =
                self.eval_interactive_preview_with_context(fragment, cwd, environment, None, 1)?;
            return config_preview_result(preview);
        }
        let context = runtime_context(cwd, environment);
        let evaluated = self.evaluate_candidate(fragment, Some(context))?;
        self.commit_evaluated(evaluated)
    }

    /// A direct call to a callable global cannot be evaluated by the
    /// tree evaluator: the callable lives in runtime-only global storage.
    /// Route only results representable by the legacy ConfigValue API; shell
    /// and other live results keep their established preview behavior.
    fn config_callable_expression(&self, fragment: &str) -> bool {
        let normalized = normalize_interactive_fragment(fragment);
        let Some((parsed, _)) = parse_with_ranges(&normalized) else {
            return false;
        };
        let Some(crate::ast::TopLevelItem::Statement(crate::ast::Statement::Expression(
            expression,
            _,
        ))) = parsed.items.last()
        else {
            return false;
        };
        let name = match expression {
            crate::ast::Expr::FnCall(call) => &call.name,
            crate::ast::Expr::Call { name, .. } => name,
            _ => return false,
        };
        let candidate = join_committed_source(&self.committed_source, &normalized);
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        let Ok(compilation) = Compiler::new(options)
            .with_interactive_expressions()
            .compile(&candidate)
            .into_result()
        else {
            return false;
        };
        let Some(symbols) = compilation.symbols.as_ref() else {
            return false;
        };
        matches!(
            symbols.globals.get(name),
            Some(crate::resolver::GlobalEntry::Var {
                ty: crate::ast::SparType::Function { return_type, .. },
                ..
            }) if config_result_type(return_type)
        ) || symbols
            .functions
            .get(name)
            .is_some_and(|entry| config_result_type(&entry.ret))
            || symbols
                .imported_functions
                .get(name)
                .is_some_and(|entry| config_result_type(&entry.ret))
    }

    /// Sparsh-facing interactive evaluation path for runtime-only values.
    ///
    /// Ordinary declaration-only fragments keep the established evaluator
    /// path. When a fragment ends in a direct expression, that expression is
    /// moved into a temporary zero-argument function and executed by the
    /// compiled runtime. This lets `Table<T>`, ordinary `|` expressions,
    /// methods, and lazy `Stream<T>` values reach the interactive shell without
    /// forcing them through `ConfigValue` serialization.
    /// The type `_` has for `value`. A nominal or record-shaped `std/http`
    /// `HttpResponse` is typed as one (when that type is in scope) so its
    /// methods, such as `_.json()`, resolve.
    fn previous_value_type(&self, value: &crate::runtime::Value) -> Option<crate::ast::SparType> {
        let fields = match value {
            crate::runtime::Value::Object(fields) => Some(fields),
            crate::runtime::Value::Nominal(nominal)
                if nominal.identity.name == "HttpResponse"
                    && nominal.kind == crate::evaluator::NominalKind::Struct =>
            {
                match &nominal.value {
                    crate::runtime::Value::Object(fields) => Some(fields),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(fields) = fields {
            let http_shaped = fields.len() == 4
                && matches!(fields.get("status"), Some(crate::runtime::Value::Int(_)))
                && matches!(fields.get("body"), Some(crate::runtime::Value::String(_)))
                && matches!(fields.get("headers"), Some(crate::runtime::Value::Map(_)))
                && matches!(
                    fields.get("contentType"),
                    Some(crate::runtime::Value::Option(_))
                );
            // `HttpResponse` itself is rarely a *requested* import name (only
            // `get`/`post`/... usually are) — it travels in as a transitive
            // signature dependency and, per `loader::expand_imports_inner`'s
            // `implicit_types` pass, keeps its `loader_scope::isolate`-mangled
            // spelling (`SparModule<hash>HttpResponse`) internally even though
            // the *user's own* `HttpResponse` references get silently aliased
            // to it. There is nothing the user wrote here for that aliasing
            // to rewrite — this type name is synthesized by the interactive
            // shell itself — so look for whichever spelling (clean or
            // mangled) this session's compiled symbols actually declared,
            // rather than assuming the clean one exists.
            if http_shaped {
                if let Some(actual_name) = self
                    .identifiers
                    .iter()
                    .find(|name| name.ends_with("HttpResponse") && *name != "HttpResponse")
                    .or_else(|| self.identifiers.get("HttpResponse"))
                {
                    return Some(crate::ast::SparType::Named(actual_name.clone()));
                }
            }
        }
        interactive_value_type(value)
    }

    /// Makes every `std/data` function (`where`, `map`, `take`, ...) usable
    /// without an `import`, as an interactive prompt expects. Anything the
    /// session declares or imports itself, before or after this call, takes
    /// precedence over the prelude.
    pub fn enable_data_prelude(&mut self) {
        self.options.data_prelude = true;
        self.prelude_params = crate::stdlib::DATA_FUNCTIONS
            .iter()
            .filter_map(|name| {
                let signature = self.options.natives.signature("nativeData", name)?;
                let params = signature.params.iter().map(|(param, _)| param.clone());
                Some((*name, params.collect()))
            })
            .collect();
    }

    /// The prelude functions this session actually provides: none unless the
    /// prelude is on, and never a name the session declares or imports itself.
    fn prelude_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        let enabled = self.options.data_prelude;
        crate::stdlib::DATA_FUNCTIONS
            .iter()
            .copied()
            .filter(move |name| enabled && !self.identifiers.contains(*name))
    }

    /// Tells the session that results are shown on an interactive terminal that
    /// renders structured values itself. A mixed pipeline with no downstream
    /// consumer then returns its value instead of writing serialized bytes.
    pub fn set_structured_terminal(&mut self, enabled: bool) {
        self.structured_terminal = enabled;
    }

    /// Execute one raw interactive shell body without first wrapping it as a
    /// module-level `shell { ... }` expression. The body is compiled inside a
    /// temporary declaration-safe function so command-first mixed pipelines can
    /// use the normal shell parser while still returning structured terminal
    /// captures to Sparsh. The temporary function is never committed.
    pub fn eval_interactive_shell_preview_with_context(
        &mut self,
        body: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
        previous_value: Option<crate::runtime::Value>,
        preview_limit: usize,
    ) -> Result<InteractivePreviewResult, Vec<SparError>> {
        let trimmed = body.trim().trim_end_matches(';').trim();
        let previous_type = previous_value
            .as_ref()
            .and_then(|value| self.previous_value_type(value));

        let mut function_name = "sparshInteractiveShellPreview".to_string();
        let mut suffix = 0_u64;
        while self.identifiers.contains(&function_name)
            || self
                .committed_source
                .contains(&format!("fn {function_name}"))
            || self
                .committed_source
                .contains(&format!("function {function_name}"))
        {
            suffix += 1;
            function_name = format!("sparshInteractiveShellPreview{suffix}");
        }

        let function_source =
            format!("fn {function_name}() -> __shell {{ return __shell {{\n{trimmed};\n}}; }};");
        let runtime_source = join_committed_source(&self.committed_source, &function_source);
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        let (origin, origin_line) = fragment_origin(&self.committed_source);
        let prefix = format!("fn {function_name}() -> __shell {{ return __shell {{\n");
        let relocate_body = |errors: Vec<SparError>| {
            relocate_errors(
                errors,
                origin + prefix.len(),
                origin_line + 1,
                0,
                trimmed.len(),
            )
        };
        let compilation = Compiler::new(options.clone())
            .with_interactive_expressions()
            .with_interactive_previous_type(previous_type)
            .compile(&runtime_source)
            .into_result()
            .map_err(&relocate_body)?;
        let program = self
            .compile_runtime(compilation, options)
            .map_err(&relocate_body)?;

        let mut context = runtime_context(cwd, environment);
        context.set_previous_value(previous_value);
        context.set_structured_terminal(self.structured_terminal);
        let (execution, _, _) = crate::runtime::execute_interactive_preview_with_seed(
            &program,
            &function_name,
            context,
            preview_limit,
            false,
            self.runtime_seed(),
        )
        .map_err(&relocate_body)?;

        Ok(match execution {
            crate::runtime::InteractiveRuntimeExecution::Value(value) => {
                InteractivePreviewResult::RuntimeValue(value)
            }
            // Only calls that opt into `set_capture_mixed` produce a capture.
            crate::runtime::InteractiveRuntimeExecution::Captured { capture, .. } => {
                InteractivePreviewResult::RuntimeValue(capture)
            }
            crate::runtime::InteractiveRuntimeExecution::Process(outcome) => {
                InteractivePreviewResult::Process(outcome)
            }
        })
    }

    pub fn eval_interactive_preview_with_context(
        &mut self,
        fragment: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
        previous_value: Option<crate::runtime::Value>,
        preview_limit: usize,
    ) -> Result<InteractivePreviewResult, Vec<SparError>> {
        let normalized = normalize_interactive_fragment(fragment);
        if let Some((name, expression, mutable, span)) = awaited_http_declaration(&normalized) {
            // Check the binding before its network effect is executed.
            self.check_interactive_fragment(
                &format!(
                    "var {}{name}: HttpResponse = HttpResponse();",
                    if mutable { "mut " } else { "" }
                ),
                previous_value.as_ref(),
            )?;
            let preview = self.eval_interactive_preview_with_context(
                &expression,
                cwd,
                environment,
                previous_value,
                preview_limit,
            )?;
            let value = match preview {
                InteractivePreviewResult::RuntimeValue(value) => value.value,
                InteractivePreviewResult::Value(value) => crate::runtime::Value::from_config(value),
                _ => {
                    return Err(vec![SparError::EvalError {
                        message: "awaited HTTP declaration did not produce an HttpResponse".into(),
                        span,
                    }]);
                }
            };
            let Some(source) = captured_http_source(&name, mutable, &value) else {
                return Err(vec![SparError::EvalError {
                    message: "the HTTP response cannot be stored as a prompt variable".into(),
                    span,
                }]);
            };
            self.eval_interactive_with_context(&source, cwd, environment)
                .map_err(|_| {
                    vec![SparError::EvalError {
                        message: "the HTTP response could not be stored as a prompt variable"
                            .into(),
                        span,
                    }]
                })?;
            return Ok(InteractivePreviewResult::Empty);
        }
        let Some((prefix, expression)) = split_final_expression(&normalized)? else {
            return self
                .eval_interactive_with_context(fragment, cwd, environment)
                .map(|result| match result {
                    InteractiveEvalResult::Empty => InteractivePreviewResult::Empty,
                    InteractiveEvalResult::Value(value) => InteractivePreviewResult::Value(value),
                });
        };

        let committed = join_committed_source(&self.committed_source, &prefix);
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        let previous_type = previous_value
            .as_ref()
            .and_then(|value| self.previous_value_type(value));

        // Type-check the submitted expression without evaluating it first.
        // Spar functions require an explicit return type, so the temporary
        // runtime wrapper uses the type already inferred for the expression
        // instead of inventing an "any" type that Spar does not have.
        let candidate_source = join_committed_source(&self.committed_source, &normalized);
        let (origin, origin_line) = fragment_origin(&self.committed_source);
        let candidate = Compiler::new(options.clone())
            .with_interactive_expressions()
            .with_interactive_previous_type(previous_type.clone())
            .compile(&candidate_source)
            .into_result()
            .map_err(|errors| relocate_errors(errors, origin, origin_line, 0, normalized.len()))?;
        let candidate_program = candidate
            .program
            .as_ref()
            .expect("successful compilation always provides a program");
        let candidate_symbols = candidate
            .symbols
            .as_ref()
            .expect("successful compilation always provides symbols");
        let expression_ast = candidate_program
            .items
            .iter()
            .rev()
            .find_map(|item| match item {
                crate::ast::TopLevelItem::Statement(crate::ast::Statement::Expression(expr, _)) => {
                    Some(expr)
                }
                _ => None,
            })
            .ok_or_else(|| {
                vec![SparError::EvalError {
                    message: "interactive expression disappeared during compilation".into(),
                    span: crate::Span::dummy(),
                }]
            })?;
        let presentation = interactive_presentation(expression_ast);
        let expression_type = crate::typechecker::infer_expression_with_locals(
            expression_ast,
            candidate_symbols,
            &HashMap::new(),
        )
        .ok_or_else(|| {
            relocate_errors(
                vec![SparError::TypeError {
                    message: "could not determine the type of this expression".into(),
                    hint: Some(
                        "check that every function and variable it uses is defined or imported"
                            .into(),
                    ),
                    span: expression_ast
                        .span()
                        .cloned()
                        .unwrap_or_else(crate::Span::dummy),
                }],
                origin,
                origin_line,
                0,
                normalized.len(),
            )
        })?;
        // A generic method/function call with nothing to unify its type
        // parameter against (e.g. `_.json()` with no argument or expected
        // type to pin `T`) infers to a bare, unresolved `SparType::TypeParameter`
        // — not a real declared type, so building a synthetic wrapper function
        // with it as the declared return type fails to resolve ("undefined
        // type: `T` is not declared"). A REPL preview has no caller-supplied
        // expected type to fall back on the way compiled code would, so it
        // defaults any leftover type parameter to `Record`, the same dynamic
        // bridge type `parse<T>`/`json<T>` callers reach for explicitly when
        // they don't need (or don't yet know) a more specific shape.
        // A direct generic JSON method at the prompt has no expected type
        // from a containing declaration. Reify the same Record default in
        // the temporary runtime wrapper so its body and return type agree.
        let mut runtime_expression = expression.clone();
        if matches!(expression_type, crate::ast::SparType::TypeParameter(_)) {
            if let crate::ast::Expr::MethodCall {
                method,
                method_span,
                type_arguments,
                ..
            } = expression_ast
            {
                if method == "json" && type_arguments.is_empty() {
                    if let Some(start) = candidate_source.rfind(&expression) {
                        if let Some(index) = method_span.end.checked_sub(start) {
                            if index <= runtime_expression.len()
                                && runtime_expression.is_char_boundary(index)
                            {
                                runtime_expression.insert_str(index, "<Record>");
                            }
                        }
                    }
                }
            }
        }
        let expression_type = default_unresolved_type_parameters(&expression_type);
        // This text is compiled back as source, where the shell type is only
        // spellable internally.
        let return_type = type_source_text(&expression_type);

        let mut function_name = "sparshInteractivePreview".to_string();
        let mut suffix = 0_u64;
        while self.identifiers.contains(&function_name)
            || committed.contains(&format!("fn {function_name}"))
            || committed.contains(&format!("function {function_name}"))
        {
            suffix += 1;
            function_name = format!("sparshInteractivePreview{suffix}");
        }
        // A final expression that awaits runs inside an async wrapper, and the
        // runtime waits for that wrapper's promise before the value is shown.
        let uses_await = expression_uses_await(&expression);
        let async_keyword = if uses_await { "async " } else { "" };
        let function_source = if expression_type == crate::ast::SparType::Void {
            format!(
                "{async_keyword}fn {function_name}() -> void {{ {runtime_expression}; return; }};"
            )
        } else {
            format!(
                "{async_keyword}fn {function_name}() -> {return_type} {{ return {runtime_expression}; }};"
            )
        };
        let runtime_source = if committed.trim().is_empty() {
            function_source
        } else {
            format!("{committed}\n{function_source}")
        };

        // Errors from here on point into the wrapper function around the final
        // expression; put them back at that expression's place in the fragment.
        let (committed_origin, committed_line) = fragment_origin(&committed);
        let wrapper_prefix = if expression_type == crate::ast::SparType::Void {
            format!("{async_keyword}fn {function_name}() -> void {{ ")
        } else {
            format!("{async_keyword}fn {function_name}() -> {return_type} {{ return ")
        };
        let expression_offset = normalized.rfind(expression.as_str());
        let to_fragment = |errors: Vec<SparError>| {
            let errors = relocate_errors(
                errors,
                committed_origin + wrapper_prefix.len(),
                committed_line,
                0,
                expression.len(),
            );
            shift_into_fragment(errors, &normalized, expression_offset)
        };

        let compilation = Compiler::new(options.clone())
            .with_interactive_expressions()
            .with_interactive_previous_type(previous_type)
            .compile(&runtime_source)
            .into_result()
            .map_err(to_fragment)?;
        let symbols = compilation
            .symbols
            .as_ref()
            .expect("successful compilation always provides symbols");
        let mut identifiers = BTreeSet::new();
        identifiers.extend(symbols.globals.keys().cloned());
        identifiers.extend(symbols.functions.keys().cloned());
        identifiers.extend(symbols.imported_functions.keys().cloned());
        identifiers.extend(symbols.types.keys().cloned());
        identifiers.extend(
            symbols
                .structs
                .keys()
                .filter(|path| path.len() == 1)
                .map(|path| path[0].clone()),
        );
        identifiers.extend(symbols.enums.keys().cloned());
        identifiers.extend(symbols.function_groups.keys().cloned());
        identifiers.extend(symbols.imports.keys().cloned());
        identifiers.extend(symbols.tasks.keys().cloned());
        identifiers.remove(&function_name);
        identifiers.remove("_");
        let mut function_params = BTreeMap::new();
        let mut function_return_types = BTreeMap::new();
        let mut function_async = BTreeSet::new();
        for (name, entry) in &symbols.imported_functions {
            function_return_types.insert(name.clone(), entry.ret.clone());
            if entry.is_async {
                function_async.insert(name.clone());
            }
            function_params.insert(
                name.clone(),
                entry.params.iter().map(|(name, _)| name.clone()).collect(),
            );
        }
        for (name, entry) in &symbols.functions {
            if name == &function_name {
                continue;
            }
            function_return_types.insert(name.clone(), entry.ret.clone());
            if entry.is_async {
                function_async.insert(name.clone());
            }
            function_params.insert(
                name.clone(),
                entry.params.iter().map(|(name, _)| name.clone()).collect(),
            );
        }
        let functions = function_params.keys().cloned().collect();
        let program = self
            .compile_runtime(compilation, options)
            .map_err(to_fragment)?;
        let mut context = runtime_context(cwd, environment);
        context.set_previous_value(previous_value);
        context.set_structured_terminal(self.structured_terminal);
        let (execution, result, state) = crate::runtime::execute_interactive_preview_with_seed(
            &program,
            &function_name,
            context,
            preview_limit,
            uses_await,
            self.runtime_seed(),
        )
        .map_err(to_fragment)?;

        self.committed_source = commit_source(
            &self.committed_source,
            &prefix,
            &self.globals,
            &result.globals,
        );
        self.globals = result.globals;
        self.structs = result.structs;
        self.identifiers = identifiers;
        self.functions = functions;
        self.function_params = function_params;
        self.function_async = function_async;
        self.function_return_types = function_return_types;
        self.runtime_snapshot = Some(SessionRuntimeSnapshot {
            program,
            state,
            helper: function_name,
        });

        match execution {
            crate::runtime::InteractiveRuntimeExecution::Process(outcome) => {
                Ok(InteractivePreviewResult::Process(outcome))
            }
            crate::runtime::InteractiveRuntimeExecution::Captured { capture, .. } => {
                Ok(InteractivePreviewResult::RuntimeValue(capture))
            }
            crate::runtime::InteractiveRuntimeExecution::Value(mut preview) => {
                if matches!(
                    preview.presentation,
                    InteractivePresentation::Pipeline | InteractivePresentation::Encoded(_)
                ) {
                    return Ok(InteractivePreviewResult::RuntimeValue(preview));
                }
                preview.presentation = presentation;
                // Configuration values have no null (it would become `0`), so a
                // result with nulls inside stays a runtime value.
                if presentation == InteractivePresentation::Value
                    && !preview.stream_preview
                    && !contains_nested_null(&preview.value)
                {
                    if let Ok(config) = preview.value.clone().try_into_config(&crate::Span::dummy())
                    {
                        return Ok(InteractivePreviewResult::Value(config));
                    }
                }
                Ok(InteractivePreviewResult::RuntimeValue(preview))
            }
        }
    }

    fn commit_evaluated(
        &mut self,
        evaluated: EvaluatedCandidate,
    ) -> Result<InteractiveEvalResult, Vec<SparError>> {
        self.committed_source = commit_source(
            &self.committed_source,
            &evaluated.fragment,
            &self.globals,
            &evaluated.globals,
        );
        self.globals = evaluated.globals;
        self.structs = evaluated.structs;
        self.identifiers = evaluated.identifiers;
        self.functions = evaluated.functions;
        self.function_params = evaluated.function_params;
        self.function_async = evaluated.function_async;
        self.function_return_types = evaluated.function_return_types;
        if let Some(snapshot) = evaluated.runtime_snapshot {
            self.runtime_snapshot = Some(snapshot);
        }
        Ok(evaluated.interactive)
    }

    /// Evaluates a fragment against the current persistent session without
    /// committing it. This is used by embedders such as Sparsh for startup
    /// hooks and command-line shell plans that need access to current Spar
    /// variables/functions but must not become permanent session source.
    pub fn eval_transient(&self, fragment: &str) -> Result<InteractiveEvalResult, Vec<SparError>> {
        self.evaluate_candidate(fragment, None)
            .map(|evaluated| evaluated.interactive)
    }

    pub fn eval_transient_with_context(
        &self,
        fragment: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<InteractiveEvalResult, Vec<SparError>> {
        self.evaluate_candidate(fragment, Some(runtime_context(cwd, environment)))
            .map(|evaluated| evaluated.interactive)
    }

    /// Calls a `ShellResult` function through the compiled runtime without
    /// committing anything. The tree evaluator cannot run structured mixed
    /// pipelines (`cmd | from fmt`); the runtime can, and keeps the `err`
    /// exit code that a `ConfigValue` conversion would drop.
    pub fn eval_call_runtime_with_context(
        &self,
        call: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<(crate::runtime::Value, Option<InteractiveRuntimeValue>), Vec<SparError>> {
        let call = call.trim().trim_end_matches(';').trim_end();
        // `await f(...)` on an async function: run it in an async wrapper.
        let (awaited, call) = match call.strip_prefix("await ") {
            Some(rest) => (true, rest.trim_start()),
            None => (false, call),
        };
        let name = call.split_once('(').map_or(call, |(name, _)| name).trim();
        let return_type = self
            .function_return_types
            .get(name)
            .map(type_source_text)
            .ok_or_else(|| {
                vec![SparError::EvalError {
                    message: format!("unknown function '{name}'"),
                    span: crate::Span::dummy(),
                }]
            })?;
        let mut function_name = "sparshInteractiveCall".to_string();
        let mut suffix = 0_u64;
        while self.identifiers.contains(&function_name) {
            suffix += 1;
            function_name = format!("sparshInteractiveCall{suffix}");
        }
        let function_source = if awaited {
            format!("async fn {function_name}() -> {return_type} {{ return await {call}; }};")
        } else {
            format!("fn {function_name}() -> {return_type} {{ return {call}; }};")
        };
        let runtime_source = join_committed_source(&self.committed_source, &function_source);
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        let compilation = Compiler::new(options.clone())
            .with_interactive_expressions()
            .compile(&runtime_source)
            .into_result()?;
        let program = self.compile_runtime(compilation, options)?;
        let mut context = runtime_context(cwd, environment);
        context.set_structured_terminal(self.structured_terminal);
        // On a structured terminal, a pipeline ending the body (`cmd | from fmt`)
        // renders as a table instead of serialized rows.
        context.set_capture_mixed(self.structured_terminal);
        let (execution, _, _) = crate::runtime::execute_interactive_preview_with_seed(
            &program,
            &function_name,
            context,
            usize::MAX,
            awaited,
            self.runtime_seed(),
        )?;
        match execution {
            crate::runtime::InteractiveRuntimeExecution::Value(preview) => {
                Ok((preview.value, None))
            }
            crate::runtime::InteractiveRuntimeExecution::Captured { returned, capture } => {
                Ok((returned, Some(capture)))
            }
            crate::runtime::InteractiveRuntimeExecution::Process(_) => {
                Err(vec![SparError::EvalError {
                    message: format!("'{name}' did not return a value"),
                    span: crate::Span::dummy(),
                }])
            }
        }
    }

    /// Like `eval_call_runtime_with_context`, but runs a zero-argument call (`name()`) straight from an
    /// already compiled program instead of recompiling the whole committed source. The caller must pass
    /// a program compiled from this session's current committed source; any call this cannot run
    /// directly falls back to the compiling path.
    pub fn eval_call_runtime_with_program(
        &self,
        program: &Arc<crate::CompiledProgram>,
        call: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<(crate::runtime::Value, Option<InteractiveRuntimeValue>), Vec<SparError>> {
        let trimmed = call.trim().trim_end_matches(';').trim_end();
        if let Some(name) = trimmed.strip_suffix("()") {
            let name = name.trim();
            let present = program
                .modules
                .get(program.entry.0 as usize)
                .is_some_and(|module| {
                    module
                        .functions
                        .iter()
                        .any(|f| f.key.group.is_none() && f.name == name)
                });
            if present
                && !name.is_empty()
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !self.function_async.contains(name)
                && self
                    .function_params
                    .get(name)
                    .is_some_and(|params| params.is_empty())
            {
                let mut context = runtime_context(cwd, environment);
                context.set_structured_terminal(self.structured_terminal);
                context.set_capture_mixed(self.structured_terminal);
                let (execution, _, _) = crate::runtime::execute_interactive_preview_with_seed(
                    program,
                    name,
                    context,
                    usize::MAX,
                    false,
                    self.runtime_seed(),
                )?;
                match execution {
                    crate::runtime::InteractiveRuntimeExecution::Value(preview) => {
                        return Ok((preview.value, None))
                    }
                    crate::runtime::InteractiveRuntimeExecution::Captured { returned, capture } => {
                        return Ok((returned, Some(capture)));
                    }
                    crate::runtime::InteractiveRuntimeExecution::Process(_) => {
                        return Err(vec![SparError::EvalError {
                            message: format!("'{name}' did not return a value"),
                            span: crate::Span::dummy(),
                        }]);
                    }
                }
            }
        }
        self.eval_call_runtime_with_context(call, cwd, environment)
    }

    /// Evaluates a transient fragment while capturing its direct stdout writes.
    /// The caller owns the returned bytes and can route them into a shell pipeline.
    pub fn eval_transient_capture_stdout_with_context(
        &self,
        fragment: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
    ) -> Result<(InteractiveEvalResult, Vec<u8>), Vec<SparError>> {
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let mut context = runtime_context(cwd, environment);
        context.set_stdout(crate::runtime::RuntimeOutput::Buffer(stdout.clone()));
        let evaluated = self.evaluate_candidate(fragment, Some(context))?;
        let bytes = stdout.lock().expect("stdout buffer lock poisoned").clone();
        Ok((evaluated.interactive, bytes))
    }

    /// Parses and evaluates one native shell command/plan against the current
    /// Spar session without committing it. `${expr}` therefore sees persistent
    /// Spar variables and named function arguments while the resulting plan
    /// remains deferred data for the caller to execute.
    pub fn eval_shell_plan(&self, source: &str) -> Result<spar_command::ShellPlan, Vec<SparError>> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let environment = std::env::vars_os().collect::<Vec<_>>();
        self.eval_shell_plan_with_context(source, &cwd, &environment, None)
    }

    pub fn eval_shell_plan_with_context(
        &self,
        source: &str,
        cwd: &Path,
        environment: &[(OsString, OsString)],
        last_exit_code: Option<i32>,
    ) -> Result<spar_command::ShellPlan, Vec<SparError>> {
        let trimmed = source.trim();
        let terminated = if trimmed.ends_with(';') {
            trimmed.to_string()
        } else {
            format!("{trimmed};")
        };
        // The ordinary Spar parser accepts module declarations at the top
        // level, not a bare `shell { ... }` expression.  Evaluate the native
        // shell expression as a temporary typed declaration instead.  This
        // preserves access to the persistent Spar session (including
        // `${expr}` and functions), caller-owned cwd/environment, and command
        // substitution without committing the interactive command itself.
        let mut name = "sparshInteractiveShellPlan".to_string();
        let mut suffix = 0_u64;
        while self.identifiers.contains(&name) {
            suffix += 1;
            name = format!("sparshInteractiveShellPlan{suffix}");
        }
        let wrapper_prefix = format!("var {name}: __shell = __shell {{\n");
        let fragment = format!("{wrapper_prefix}{terminated}\n}};");
        let inserted = 0usize;
        let mut shell_context = runtime_context(cwd, environment);
        if let Some(code) = last_exit_code {
            shell_context.set_last_exit_code(code);
        }
        let mut evaluated = self
            .evaluate_candidate(&fragment, Some(shell_context))
            .map_err(|errors| {
                relocate_errors(
                    errors,
                    wrapper_prefix.len() + inserted,
                    1,
                    inserted as u32,
                    terminated.len() - inserted,
                )
            })?;
        match evaluated.globals.remove(&name) {
            Some(ConfigValue::Shell(plan)) => Ok(plan),
            _ => Err(vec![SparError::EvalError {
                message: "interactive command did not evaluate to a shell plan".into(),
                span: crate::Span::dummy(),
            }]),
        }
    }

    /// Compiles and evaluates `fragment` against the session. Errors carry
    /// spans in the fragment's own coordinates, not in the hidden session
    /// source it was joined onto.
    fn evaluate_candidate(
        &self,
        fragment: &str,
        runtime_context: Option<crate::runtime::RuntimeContext>,
    ) -> Result<EvaluatedCandidate, Vec<SparError>> {
        let (origin, origin_line) = fragment_origin(&self.committed_source);
        self.evaluate_candidate_in_session(fragment, runtime_context)
            .map_err(|errors| relocate_errors(errors, origin, origin_line, 0, fragment.len()))
    }

    fn evaluate_candidate_in_session(
        &self,
        fragment: &str,
        runtime_context: Option<crate::runtime::RuntimeContext>,
    ) -> Result<EvaluatedCandidate, Vec<SparError>> {
        // Source files retain explicit statement terminators, but interactive
        // input may omit the final `;`. Normalize any fragment for which a
        // single synthetic terminator turns otherwise-incomplete syntax into
        // valid syntax. This applies uniformly to variable declarations,
        // function calls, declarations, and other interactive statements.
        let normalized = normalize_interactive_fragment(fragment);
        let candidate = if self.committed_source.is_empty() {
            normalized.clone()
        } else {
            format!("{}\n{}", self.committed_source, normalized)
        };

        let mut options = self.options.clone();
        // Check before evaluating. Some global initializers require the
        // compiled runtime, and an eager tree evaluation would execute earlier
        // effects before failing on their method call.
        options.evaluate = false;
        let compilation = Compiler::new(options.clone())
            .with_interactive_expressions()
            .compile(&candidate)
            .into_result()?;
        let symbols = compilation
            .symbols
            .as_ref()
            .expect("successful compilation always provides symbols");
        let mut identifiers = BTreeSet::new();
        identifiers.extend(symbols.globals.keys().cloned());
        identifiers.extend(symbols.functions.keys().cloned());
        identifiers.extend(symbols.imported_functions.keys().cloned());
        identifiers.extend(symbols.types.keys().cloned());
        identifiers.extend(
            symbols
                .structs
                .keys()
                .filter(|path| path.len() == 1)
                .map(|path| path[0].clone()),
        );
        identifiers.extend(symbols.enums.keys().cloned());
        identifiers.extend(symbols.function_groups.keys().cloned());
        identifiers.extend(symbols.imports.keys().cloned());
        identifiers.extend(symbols.tasks.keys().cloned());
        let mut function_params = BTreeMap::new();
        let mut function_return_types = BTreeMap::new();
        let mut function_async = BTreeSet::new();
        for (name, entry) in &symbols.imported_functions {
            function_return_types.insert(name.clone(), entry.ret.clone());
            if entry.is_async {
                function_async.insert(name.clone());
            }
            function_params.insert(
                name.clone(),
                entry.params.iter().map(|(name, _)| name.clone()).collect(),
            );
        }
        for (name, entry) in &symbols.functions {
            function_return_types.insert(name.clone(), entry.ret.clone());
            if entry.is_async {
                function_async.insert(name.clone());
            }
            function_params.insert(
                name.clone(),
                entry.params.iter().map(|(name, _)| name.clone()).collect(),
            );
        }
        let functions = function_params.keys().cloned().collect();

        let program = compilation
            .program
            .as_ref()
            .expect("successful compilation always provides a program");
        let compiled_initializers =
            !crate::evaluator::runtime_initializer_order(program, symbols).is_empty();
        let imported_modules =
            !compilation.imports.is_empty() || !symbols.imported_functions.is_empty();
        // Earlier unprintable values can leave a call-free assignment in the
        // committed source. It is replayed by the evaluator before runtime
        // initialization, but must not disqualify a new declaration fragment.
        let (declarations_only, explicit_import) =
            parse_with_ranges(&normalized).map_or((false, false), |(fragment, _)| {
                (
                    fragment
                        .items
                        .iter()
                        .all(|item| !matches!(item, crate::ast::TopLevelItem::Statement(_))),
                    fragment
                        .items
                        .iter()
                        .any(|item| matches!(item, crate::ast::TopLevelItem::Import(_))),
                )
            });
        let mut runtime_snapshot = None;
        let result = if (compiled_initializers
            || imported_modules
            || explicit_import
            || self.runtime_snapshot.is_some())
            && declarations_only
        {
            // The runtime executes deferred globals during module
            // initialization. A private no-op entry lets Session retrieve
            // their final values without running any user expression twice.
            let mut entry = "sparSessionInitialize".to_string();
            while identifiers.contains(&entry) {
                entry.push('_');
            }
            let runtime_source = format!("{candidate}\nfn {entry}() -> void {{ return; }};");
            let runtime_compilation = Compiler::new(options.clone())
                .with_interactive_expressions()
                .compile(&runtime_source)
                .into_result()?;
            let compiled = self.compile_runtime(runtime_compilation, options.clone())?;
            let context = match runtime_context {
                Some(context) => context,
                None => crate::evaluator::Evaluator::runtime_context_for_program(
                    program,
                    &options.base_dir,
                )?,
            };
            let (_, result, state) = crate::runtime::execute_interactive_preview_with_seed(
                &compiled,
                &entry,
                context,
                1,
                false,
                self.runtime_seed(),
            )?;
            runtime_snapshot = Some(SessionRuntimeSnapshot {
                program: compiled,
                state,
                helper: entry,
            });
            result
        } else {
            match runtime_context {
                Some(context) => {
                crate::evaluator::Evaluator::evaluate_with_imports_base_effects_natives_and_context(
                    program,
                    symbols,
                    &compilation.imports,
                    &options.base_dir,
                    options.hosts.clone(),
                    options.natives.clone(),
                    options.effect_ledger.clone(),
                    context,
                )?
                }
                None => crate::evaluator::Evaluator::evaluate_with_imports_base_effects_and_natives(
                    program,
                    symbols,
                    &compilation.imports,
                    &options.base_dir,
                    options.hosts.clone(),
                    options.natives.clone(),
                    options.effect_ledger.clone(),
                )?,
            }
        };
        let interactive = result
            .interactive_value
            .clone()
            .map_or(InteractiveEvalResult::Empty, InteractiveEvalResult::Value);

        Ok(EvaluatedCandidate {
            fragment: normalized,
            globals: result.globals,
            structs: result.structs,
            identifiers,
            functions,
            function_params,
            function_async,
            function_return_types,
            interactive,
            runtime_snapshot,
        })
    }

    /// The current value of a module-scope variable, as of the last
    /// successful `eval`.
    pub fn value(&self, name: &str) -> Option<&ConfigValue> {
        self.globals.get(name)
    }

    /// Explicitly construct a configuration declaration using its field defaults.
    /// A missing declaration selects no configuration; invalid defaults remain errors.
    pub fn construct_default(&self, name: &str) -> Result<Option<ConfigValue>, Vec<SparError>> {
        if !self.identifiers.contains(name) {
            return Ok(None);
        }
        let mut options = self.options.clone();
        options.evaluate = false;
        let compilation = Compiler::new(options)
            .compile(&self.committed_source)
            .into_result()?;
        if !compilation
            .symbols
            .as_ref()
            .is_some_and(|symbols| symbols.structs.contains_key(&vec![name.to_string()]))
        {
            return Ok(None);
        }
        match self.eval_transient(&format!("{name}()"))? {
            InteractiveEvalResult::Value(value) => Ok(Some(value)),
            InteractiveEvalResult::Empty => Ok(None),
        }
    }

    /// Compatibility adapter for callers that accept missing or invalid defaults.
    /// Use `construct_default` when constructor diagnostics must be preserved.
    pub fn struct_value(&self, name: &str) -> Option<ConfigValue> {
        self.construct_default(name).ok().flatten()
    }

    /// Names currently visible to an interactive client for completion.
    pub fn identifiers<'a>(&'a self) -> impl Iterator<Item = &'a str> + 'a {
        self.identifiers
            .iter()
            .map(String::as_str)
            .chain(self.prelude_names().map(|name| -> &'a str { name }))
    }

    /// Names the user declared in this session (variables and functions)
    /// plus the implicit `_`.
    pub fn scope_names(&self) -> std::collections::HashSet<String> {
        // Only names the user declared: prelude functions (`sleep`, `env`,
        // `read`, ...) would otherwise shadow real commands of the same name.
        self.identifiers
            .iter()
            .chain(self.functions.iter())
            .cloned()
            .chain(std::iter::once("_".to_string()))
            .collect()
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.functions.contains(name) || self.prelude_names().any(|prelude| prelude == name)
    }

    /// Function names visible to interactive embedders such as Sparsh.
    pub fn function_names<'a>(&'a self) -> impl Iterator<Item = &'a str> + 'a {
        self.functions
            .iter()
            .map(String::as_str)
            .chain(self.prelude_names().map(|name| -> &'a str { name }))
    }

    /// Declared return type of a callable visible to the interactive session.
    pub fn function_return_type(&self, name: &str) -> Option<&crate::ast::SparType> {
        self.function_return_types.get(name)
    }

    /// Whether `name` is an `async` function (call it with `await`).
    pub fn function_is_async(&self, name: &str) -> bool {
        self.function_async.contains(name)
    }

    /// Named parameter labels for an interactive function call.
    pub fn function_parameters(&self, name: &str) -> Option<&[String]> {
        self.function_params
            .get(name)
            .or_else(|| {
                self.prelude_names()
                    .any(|prelude| prelude == name)
                    .then(|| self.prelude_params.get(name))
                    .flatten()
            })
            .map(Vec::as_slice)
    }
    /// Restore a compiled graph using this session's host, native and package
    /// options, without recompiling its committed source.
    pub fn compiled_program_from_cache_bytes(
        &self,
        bytes: &[u8],
    ) -> Result<Arc<crate::CompiledProgram>, String> {
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        crate::CompiledProgram::from_cache_bytes(bytes, options)
    }

    /// Compile the current committed source once for repeated native calls.
    /// The snapshot does not change after later `eval` calls; refresh it when
    /// the session configuration changes.
    pub fn compile_committed(&self) -> Result<Arc<crate::CompiledProgram>, Vec<SparError>> {
        let options = CompileOptions {
            evaluate: false,
            ..self.options.clone()
        };
        let compilation = Compiler::new(options.clone())
            .with_interactive_expressions()
            .compile(&self.committed_source);
        self.compile_runtime(compilation, options)
    }

    /// Every fragment committed so far, concatenated — mainly useful for
    /// diagnostics/debugging a session, not for driving further logic.
    pub fn committed_source(&self) -> &str {
        &self.committed_source
    }
}

/// Replaces any unresolved `SparType::TypeParameter` left over from a
/// generic call the REPL had nothing to unify against (see the call site in
/// `eval_interactive_preview_with_context`) with `Record`, recursing through
/// the type's structure so a nested occurrence (`List<T>`, `Option<T>`, ...)
/// is caught too.
fn default_unresolved_type_parameters(ty: &crate::ast::SparType) -> crate::ast::SparType {
    use crate::ast::SparType;
    match ty {
        SparType::TypeParameter(_) => SparType::Named("Record".into()),
        SparType::List(inner) => {
            SparType::List(Box::new(default_unresolved_type_parameters(inner)))
        }
        SparType::Union(items) => SparType::Union(
            items
                .iter()
                .map(default_unresolved_type_parameters)
                .collect(),
        ),
        SparType::Applied { name, arguments } => SparType::Applied {
            name: name.clone(),
            arguments: arguments
                .iter()
                .map(default_unresolved_type_parameters)
                .collect(),
        },
        SparType::Function {
            params,
            return_type,
        } => SparType::Function {
            params: params
                .iter()
                .map(|param| crate::ast::CallableParamType {
                    name: param.name.clone(),
                    ty: default_unresolved_type_parameters(&param.ty),
                })
                .collect(),
            return_type: Box::new(default_unresolved_type_parameters(return_type)),
        },
        other => other.clone(),
    }
}

/// Spells a type so it can be compiled back as source: the shell type is
/// only writable as `__shell`, including nested occurrences.
fn type_source_text(ty: &crate::ast::SparType) -> String {
    fn internalize(ty: &crate::ast::SparType) -> crate::ast::SparType {
        match ty {
            crate::ast::SparType::Shell => crate::ast::SparType::Named("__shell".into()),
            crate::ast::SparType::List(inner) => {
                crate::ast::SparType::List(Box::new(internalize(inner)))
            }
            crate::ast::SparType::Union(items) => {
                crate::ast::SparType::Union(items.iter().map(internalize).collect())
            }
            crate::ast::SparType::Tuple(items) => {
                crate::ast::SparType::Tuple(items.iter().map(internalize).collect())
            }
            crate::ast::SparType::Applied { name, arguments } => crate::ast::SparType::Applied {
                name: name.clone(),
                arguments: arguments.iter().map(internalize).collect(),
            },
            crate::ast::SparType::Function {
                params,
                return_type,
            } => crate::ast::SparType::Function {
                params: params
                    .iter()
                    .map(|param| crate::ast::CallableParamType {
                        name: param.name.clone(),
                        ty: internalize(&param.ty),
                    })
                    .collect(),
                return_type: Box::new(internalize(return_type)),
            },
            other => other.clone(),
        }
    }
    crate::typechecker::display_type(&internalize(ty))
}

fn interactive_value_type(value: &crate::runtime::Value) -> Option<crate::ast::SparType> {
    use crate::ast::SparType;
    use crate::runtime::Value;

    fn merged(values: impl Iterator<Item = Option<SparType>>) -> Option<SparType> {
        let mut values = values;
        let first = values.next()??;
        values.try_fold(first, |current, next| {
            let next = next?;
            (current == next).then_some(current)
        })
    }

    match value {
        Value::Void => Some(SparType::Void),
        Value::Int(_) => Some(SparType::Int),
        Value::UInt(_) => Some(SparType::UInt),
        Value::Fixed(value) => Some(SparType::Fixed(value.kind())),
        Value::Float(_) => Some(SparType::Float),
        Value::Bool(_) => Some(SparType::Bool),
        Value::String(_) => Some(SparType::Str),
        Value::Bytes(_) => Some(SparType::Named("Bytes".into())),
        Value::Args(_) => Some(SparType::Named("Args".into())),
        Value::List(values) => Some(SparType::List(Box::new(merged(
            values.iter().map(interactive_value_type),
        )?))),
        Value::Object(_) => Some(SparType::Named("Record".into())),
        Value::Nominal(value) => Some(SparType::Named(value.identity.name.clone())),
        Value::Map(entries) => Some(SparType::Applied {
            name: "Map".into(),
            arguments: vec![
                merged(entries.iter().map(|(key, _)| interactive_value_type(&key)))?,
                merged(
                    entries
                        .iter()
                        .map(|(_, value)| interactive_value_type(value)),
                )?,
            ],
        }),
        Value::Option(Some(value)) => Some(SparType::Applied {
            name: "Option".into(),
            arguments: vec![interactive_value_type(value)?],
        }),
        Value::Result(Ok(_)) | Value::Result(Err(_)) => None,
        Value::Table(_) => Some(SparType::Applied {
            name: "Table".into(),
            arguments: vec![SparType::Named("Record".into())],
        }),
        Value::Schema(_) => Some(SparType::Named("Schema".into())),
        Value::Error(_) => Some(SparType::Error),
        Value::Shell(_) | Value::MixedShell(_) | Value::ShellProgram(_) => Some(SparType::Shell),
        Value::Option(None)
        | Value::Promise(_)
        | Value::Resource(_)
        | Value::Closure(_)
        | Value::Function(_) => None,
    }
}

fn interactive_presentation(expr: &crate::ast::Expr) -> InteractivePresentation {
    use crate::ast::Expr;

    match expr {
        Expr::Call { name, .. } | Expr::FnCall(crate::ast::FnCall { name, .. }) => {
            match name.rsplit("::").next().unwrap_or(name.as_str()) {
                "schema" => InteractivePresentation::Schema,
                "inspect" => InteractivePresentation::Inspect,
                _ => InteractivePresentation::Value,
            }
        }
        Expr::MethodCall { method, .. } => match method.as_str() {
            "schema" => InteractivePresentation::Schema,
            "inspect" => InteractivePresentation::Inspect,
            _ => InteractivePresentation::Value,
        },
        Expr::StructuredPipe { stage, .. } | Expr::Grouped(stage, _) => {
            interactive_presentation(stage)
        }
        _ => InteractivePresentation::Value,
    }
}

fn split_final_expression(source: &str) -> Result<Option<(String, String)>, Vec<SparError>> {
    let tokens = crate::lexer::Lexer::new(source)
        .tokenize()
        .map_err(|error| vec![error])?;
    let program = crate::parser::Parser::new(tokens)
        .interactive()
        .parse()
        .map_err(|error| vec![error])?;
    let Some(crate::ast::TopLevelItem::Statement(crate::ast::Statement::Expression(_, span))) =
        program.items.last()
    else {
        return Ok(None);
    };
    // An expression statement's span is only its first token, and this is the
    // last item, so the expression runs from there to the end of the source.
    let Some(raw) = source.get(span.start..) else {
        return Err(vec![SparError::EvalError {
            message: "interactive expression span is outside the submitted source".into(),
            span: span.clone(),
        }]);
    };
    let expression = raw.trim().trim_end_matches(';').trim().to_string();
    let prefix = source
        .get(..span.start)
        .unwrap_or_default()
        .trim_end()
        .to_string();
    Ok(Some((prefix, expression)))
}

/// Whether a record or list has a `null` (void) anywhere inside it.
fn contains_nested_null(value: &crate::runtime::Value) -> bool {
    use crate::runtime::Value;
    let is_null = |value: &Value| matches!(value, Value::Void | Value::Option(None));
    match value {
        Value::Object(fields) => fields
            .values()
            .any(|field| is_null(field) || contains_nested_null(field)),
        Value::List(items) => items
            .iter()
            .any(|item| is_null(item) || contains_nested_null(item)),
        _ => false,
    }
}

/// Whether the expression contains an `await` (string contents don't count).
fn expression_uses_await(expression: &str) -> bool {
    crate::lexer::Lexer::new(expression)
        .tokenize()
        .map(|tokens| {
            tokens
                .iter()
                .any(|token| token.token == crate::token::Token::KwAwait)
        })
        .unwrap_or(false)
}

/// Where a fragment starts inside `join_committed_source(committed, fragment)`:
/// its byte offset and how many lines come before it.
fn fragment_origin(committed: &str) -> (usize, u32) {
    if committed.trim().is_empty() {
        (0, 0)
    } else {
        (
            committed.len() + 1,
            committed.matches('\n').count() as u32 + 1,
        )
    }
}

/// Errors from compiling session source plus a fragment point into that whole
/// text. Re-express them in the fragment's own coordinates (byte offset, line,
/// column) so a prompt can underline what was typed instead of a line number
/// deep inside the hidden session source. `origin` is the byte offset where
/// the user's text starts, `origin_line` the number of lines before it, and
/// `col_shift` the width of synthetic text on the user's first line, and `len`
/// the byte length of the user's text. An error
/// outside the user's text has no place in it and is pinned to its start.
fn relocate_errors(
    mut errors: Vec<SparError>,
    origin: usize,
    origin_line: u32,
    col_shift: u32,
    len: usize,
) -> Vec<SparError> {
    // `pin` is where a span outside the user's text ends up: the start of the
    // input for the error itself, nowhere (a blank location) for trace frames.
    let relocate = |span: &mut crate::Span, pin: fn() -> crate::Span| {
        // A span from a real file on disk is already in that file's own
        // coordinates. One from a bundled module (std) has no file to show,
        // so it is pinned like any foreign span.
        if span.file != 0 {
            let on_disk = crate::source_map::lookup(span.file).is_some_and(|file| {
                let path = std::path::Path::new(&file.path);
                !crate::stdlib::is_bundled_std_path(path) && path.exists()
            });
            if !on_disk {
                *span = pin();
            }
            return;
        }
        // `len` is the length of the user's text: a span past it belongs to
        // some other source (a bundled module, say) and is not in the input.
        if span.start >= origin && span.end <= origin + len && span.line > origin_line {
            span.start -= origin;
            span.end = span.end.saturating_sub(origin).max(span.start);
            span.line -= origin_line;
            if span.line == 1 {
                span.col = span.col.saturating_sub(col_shift).max(1);
            }
        } else {
            *span = pin();
        }
    };
    let start_of_input = || crate::Span::new(0, 0, 1, 1);
    for error in &mut errors {
        relocate(error.span_mut(), start_of_input);
        if let SparError::Traced(traced) = error {
            for frame in &mut traced.trace.frames {
                relocate(&mut frame.location, crate::Span::dummy);
            }
            if let Some(pending) = &mut traced.trace.pending_call {
                relocate(pending, crate::Span::dummy);
            }
            // The session wraps the user's expression in a synthetic
            // function; show its call site as "top level" instead.
            if traced
                .trace
                .frames
                .last()
                .is_some_and(|frame| frame.function.starts_with("sparshInteractivePreview"))
            {
                if let Some(wrapper) = traced.trace.frames.pop() {
                    // With nothing else on the stack the error happened in the
                    // typed input itself: there is no trace to show. Otherwise
                    // keep the line and point at the start of the input (the
                    // column inside the wrapper means nothing to the user).
                    traced.trace.pending_call = if traced.trace.frames.is_empty() {
                        None
                    } else {
                        let mut at = wrapper.location;
                        at.col = 1;
                        Some(at)
                    };
                }
            }
        }
    }
    errors
}

/// Moves errors whose spans are relative to an expression into the fragment
/// that contains it, given the expression's byte offset there. Without a known
/// offset the errors are pinned to the start of the fragment.
fn shift_into_fragment(
    mut errors: Vec<SparError>,
    fragment: &str,
    expression_offset: Option<usize>,
) -> Vec<SparError> {
    let Some(offset) = expression_offset else {
        return relocate_errors(errors, usize::MAX, u32::MAX, 0, 0);
    };
    let before = &fragment[..offset];
    let extra_lines = before.matches('\n').count() as u32;
    let extra_cols = (offset - before.rfind('\n').map_or(0, |newline| newline + 1)) as u32;
    let shift = |span: &mut crate::Span| {
        if span.file != 0 || span.line == 0 {
            return;
        }
        if span.line == 1 {
            span.col += extra_cols;
        }
        span.start += offset;
        span.end += offset;
        span.line += extra_lines;
    };
    for error in &mut errors {
        shift(error.span_mut());
        if let SparError::Traced(traced) = error {
            for frame in &mut traced.trace.frames {
                shift(&mut frame.location);
            }
            if let Some(pending) = &mut traced.trace.pending_call {
                shift(pending);
            }
        }
    }
    errors
}

/// The source the session keeps after `fragment` succeeded. Every later
/// evaluation replays this text, so it holds declarations only: control flow
/// and expression statements already ran, and replaying them would repeat
/// their side effects. What those statements changed survives because each
/// plain-valued `var` is re-committed with its current value as initializer.
fn commit_source(
    committed: &str,
    fragment: &str,
    previous_globals: &HashMap<String, ConfigValue>,
    globals: &HashMap<String, ConfigValue>,
) -> String {
    let kept = declarations_only(fragment).unwrap_or_else(|| fragment.to_string());
    if kept.is_empty() && globals == previous_globals {
        return committed.to_string();
    }
    let joined = join_committed_source(committed, &kept);
    refresh_initializers(&joined, globals).unwrap_or(joined)
}

fn config_result_type(ty: &crate::ast::SparType) -> bool {
    use crate::ast::SparType;
    match ty {
        SparType::Int
        | SparType::UInt
        | SparType::Fixed(_)
        | SparType::Float
        | SparType::Bool
        | SparType::Str => true,
        SparType::List(element) | SparType::FixedList { element, .. } => {
            config_result_type(element)
        }
        SparType::Tuple(items) | SparType::Union(items) => items.iter().all(config_result_type),
        SparType::Applied { name, arguments } if name == "Option" && arguments.len() == 1 => {
            config_result_type(&arguments[0])
        }
        SparType::Applied { name, arguments }
            if (name == "Result" || name == "Map") && arguments.len() == 2 =>
        {
            arguments.iter().all(config_result_type)
        }
        _ => false,
    }
}

fn config_preview_result(
    preview: InteractivePreviewResult,
) -> Result<InteractiveEvalResult, Vec<SparError>> {
    match preview {
        InteractivePreviewResult::Value(value) => Ok(InteractiveEvalResult::Value(value)),
        InteractivePreviewResult::Empty => Ok(InteractiveEvalResult::Empty),
        InteractivePreviewResult::RuntimeValue(value) => value
            .value
            .try_into_config(&crate::Span::dummy())
            .map(InteractiveEvalResult::Value)
            .map_err(|error| vec![error]),
        InteractivePreviewResult::Process(_) => Err(vec![SparError::EvalError {
            message: "configuration callable unexpectedly produced a process".into(),
            span: crate::Span::dummy(),
        }]),
    }
}

fn parse_with_ranges(source: &str) -> Option<(crate::ast::Program, Vec<(usize, usize)>)> {
    let tokens = crate::lexer::Lexer::new(source).tokenize().ok()?;
    let (program, ranges) = crate::parser::Parser::new(tokens)
        .interactive()
        .parse_with_item_ranges()
        .ok()?;
    (program.items.len() == ranges.len()).then_some((program, ranges))
}

/// The top-level declarations of `source`, as source text, plus simple
/// assignments (kept so values that cannot be printed back as source still
/// replay their mutations). `None` when it does not parse.
fn declarations_only(source: &str) -> Option<String> {
    let (program, ranges) = parse_with_ranges(source)?;
    let mut kept = Vec::new();
    for (item, (start, end)) in program.items.iter().zip(ranges) {
        let text = source.get(start..end)?;
        let is_declaration = match item {
            crate::ast::TopLevelItem::Statement(statement) => match statement {
                crate::ast::Statement::LocalVar(_) | crate::ast::Statement::TupleBinding { .. } => {
                    true
                }
                crate::ast::Statement::Assignment { .. }
                | crate::ast::Statement::FieldAssignment { .. } => is_call_free_assignment(text),
                _ => false,
            },
            _ => true,
        };
        if is_declaration {
            kept.push(text);
        }
    }
    Some(kept.join("\n"))
}

/// An assignment whose right-hand side runs no code of its own: replaying it
/// cannot repeat a side effect.
fn is_call_free_assignment(text: &str) -> bool {
    let Some(equals) = text.find('=') else {
        return false;
    };
    let rhs = &text[equals + 1..];
    !rhs.is_empty()
        && !rhs.starts_with('=')
        && !rhs
            .chars()
            .any(|ch| matches!(ch, '(' | '{' | '~' | '$' | '|' | '`'))
        && !rhs.contains("await")
        && !rhs.contains("exec")
}

struct TypeContext<'a> {
    structs: HashMap<&'a str, &'a crate::ast::StructDecl>,
    enums: HashMap<&'a str, &'a crate::ast::EnumDecl>,
}

/// Replaces the initializer of each top-level `var`/`const` with the literal
/// for its current value, so replaying the session neither re-runs the
/// initializer's side effects nor loses later mutations. Assignments to a
/// variable committed this way are already baked in and are removed. A value
/// that cannot be printed keeps its initializer (and its replayed assignments).
fn refresh_initializers(source: &str, globals: &HashMap<String, ConfigValue>) -> Option<String> {
    let (program, ranges) = parse_with_ranges(source)?;
    let mut context = TypeContext {
        structs: HashMap::new(),
        enums: HashMap::new(),
    };
    for item in &program.items {
        match item {
            crate::ast::TopLevelItem::Struct(declaration) => {
                context.structs.insert(&declaration.name, declaration);
            }
            crate::ast::TopLevelItem::Enum(declaration) => {
                context.enums.insert(&declaration.name, declaration);
            }
            _ => {}
        }
    }
    // First decide which variables can be printed.
    let mut printed: HashMap<&str, String> = HashMap::new();
    for item in &program.items {
        let crate::ast::TopLevelItem::Var(declaration) = item else {
            continue;
        };
        if declaration.value.is_none() {
            continue;
        }
        let literal = globals
            .get(&declaration.name)
            .and_then(|value| match &declaration.ty {
                Some(ty) => literal_source(ty, value, &context),
                None => inferred_literal(value, &context),
            });
        match literal {
            Some(literal) => {
                printed.insert(&declaration.name, literal);
            }
            None => {
                printed.remove(declaration.name.as_str());
            }
        }
    }
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for (item, (start, end)) in program.items.iter().zip(ranges) {
        let Some(text) = source.get(start..end) else {
            continue;
        };
        match item {
            crate::ast::TopLevelItem::Var(declaration) => {
                let Some(literal) = printed.get(declaration.name.as_str()) else {
                    continue;
                };
                let Some(equals) = text.find('=') else {
                    continue;
                };
                let body_end = if text.ends_with(';') {
                    text.len() - 1
                } else {
                    text.len()
                };
                if body_end <= equals {
                    continue;
                }
                out.push_str(&source[cursor..start + equals + 1]);
                out.push(' ');
                out.push_str(literal);
                cursor = start + body_end;
            }
            crate::ast::TopLevelItem::Statement(
                crate::ast::Statement::Assignment { name, .. }
                | crate::ast::Statement::FieldAssignment { base: name, .. },
            ) if printed.contains_key(name.as_str()) => {
                out.push_str(&source[cursor..start]);
                cursor = end;
            }
            _ => {}
        }
    }
    out.push_str(&source[cursor..]);
    Some(out)
}

fn quote_string(text: &str) -> Option<String> {
    let mut quoted = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '$' if chars.peek() == Some(&'{') => quoted.push_str("$\" + \""),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    Some(format!("({quoted})"))
}

/// Source text that evaluates to `value` when declared as `ty`. `None` for
/// anything that cannot be written as a literal (shell plans, handles,
/// results, errors, imported or generic types).
fn literal_source(
    ty: &crate::ast::SparType,
    value: &ConfigValue,
    context: &TypeContext,
) -> Option<String> {
    use crate::ast::SparType;
    match (ty, value) {
        (SparType::Named(name), ConfigValue::Nominal(nominal))
            if nominal.identity.name == *name =>
        {
            literal_source(ty, &nominal.value, context)
        }
        (SparType::Int, ConfigValue::Int(number)) => Some(number.to_string()),
        (SparType::Float, ConfigValue::Float(number)) if number.is_finite() => {
            let text = format!("{number:?}");
            (!text.contains('e') && !text.contains('E')).then_some(text)
        }
        (SparType::Bool, ConfigValue::Bool(flag)) => Some(flag.to_string()),
        (SparType::Str, ConfigValue::Str(text)) => quote_string(text),
        (SparType::List(element), ConfigValue::List(items)) => {
            let items = items
                .iter()
                .map(|item| literal_source(element, item, context))
                .collect::<Option<Vec<_>>>()?;
            Some(format!("[{}]", items.join(", ")))
        }
        (SparType::Tuple(types), ConfigValue::List(items)) if types.len() == items.len() => {
            let items = types
                .iter()
                .zip(items)
                .map(|(ty, item)| literal_source(ty, item, context))
                .collect::<Option<Vec<_>>>()?;
            Some(format!("({})", items.join(", ")))
        }
        (SparType::InlineRecord, ConfigValue::Object(fields)) => {
            let mut out = String::from("{");
            for (name, field) in fields {
                let field = inferred_literal(field, context)?;
                out.push_str(&format!(" {}: {field};", quote_key(name)?));
            }
            out.push_str(if fields.is_empty() { "}" } else { " }" });
            Some(out)
        }
        (SparType::Applied { name, arguments }, value) => {
            match (name.as_str(), arguments.as_slice()) {
                ("Option", [inner]) => match value {
                    ConfigValue::Option(Some(value)) => Some(format!(
                        "some(value: {})",
                        literal_source(inner, value, context)?
                    )),
                    // `none()` cannot be typed from here once it is nested in a
                    // constructor, so an empty option keeps the initializer.
                    ConfigValue::Option(None) => None,
                    _ => None,
                },
                ("Map", [SparType::Str, element]) => {
                    let pairs: Vec<(String, &ConfigValue)> = match value {
                        ConfigValue::Object(fields) => fields
                            .iter()
                            .map(|(key, value)| (key.clone(), value))
                            .collect(),
                        ConfigValue::Map(pairs) => pairs
                            .iter()
                            .map(|(key, value)| match key {
                                ConfigValue::Str(key) => Some((key.clone(), value)),
                                _ => None,
                            })
                            .collect::<Option<Vec<_>>>()?,
                        _ => return None,
                    };
                    let mut out = String::from("{");
                    for (key, value) in pairs {
                        out.push_str(&format!(
                            " {}: {};",
                            quote_key(&key)?,
                            literal_source(element, value, context)?
                        ));
                    }
                    out.push_str(if out.len() == 1 { "}" } else { " }" });
                    Some(out)
                }
                _ => None,
            }
        }
        (SparType::Named(name), ConfigValue::Str(variant)) => {
            let declaration = context.enums.get(name.as_str())?;
            declaration
                .variants
                .iter()
                .any(|candidate| candidate.name == *variant)
                .then(|| format!("{name}::{variant}"))
        }
        (SparType::Named(name), ConfigValue::Object(fields)) => {
            let declaration = context.structs.get(name.as_str())?;
            if !declaration.type_parameters.is_empty() || declaration.type_binding.is_some() {
                return None;
            }
            let mut arguments = Vec::new();
            for item in &declaration.items {
                let crate::ast::ObjectItem::Field(field) = item else {
                    return None;
                };
                let field_type = field.ty.as_ref()?;
                let field_value = fields.get(&field.name)?;
                arguments.push(format!(
                    "{}: {}",
                    field.name,
                    literal_source(field_type, field_value, context)?
                ));
            }
            Some(format!("{name}({})", arguments.join(", ")))
        }
        _ => None,
    }
}

fn quote_key(name: &str) -> Option<String> {
    if name.contains("${") || name.contains(['"', '\\', '\n']) {
        return None;
    }
    Some(format!("\"{name}\""))
}

/// Literal for a value inside an untyped record, where the type is read off
/// the value itself.
fn inferred_literal(value: &ConfigValue, context: &TypeContext) -> Option<String> {
    use crate::ast::SparType;
    match value {
        ConfigValue::Int(_) => literal_source(&SparType::Int, value, context),
        ConfigValue::Float(_) => literal_source(&SparType::Float, value, context),
        ConfigValue::Bool(_) => literal_source(&SparType::Bool, value, context),
        ConfigValue::Str(_) => literal_source(&SparType::Str, value, context),
        ConfigValue::Object(_) => literal_source(&SparType::InlineRecord, value, context),
        ConfigValue::Nominal(nominal) => literal_source(
            &SparType::Named(nominal.identity.name.clone()),
            value,
            context,
        ),
        ConfigValue::List(items) => {
            let items = items
                .iter()
                .map(|item| inferred_literal(item, context))
                .collect::<Option<Vec<_>>>()?;
            Some(format!("[{}]", items.join(", ")))
        }
        _ => None,
    }
}

fn join_committed_source(committed: &str, fragment: &str) -> String {
    match (committed.trim().is_empty(), fragment.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => committed.to_string(),
        (true, false) => fragment.to_string(),
        (false, false) => format!("{committed}\n{fragment}"),
    }
}

fn runtime_context(
    cwd: &Path,
    environment: &[(OsString, OsString)],
) -> crate::runtime::RuntimeContext {
    let mut context = crate::runtime::RuntimeContext::new(cwd.to_path_buf());
    context.replace_environment(
        environment.iter().filter_map(|(key, value)| {
            Some((key.to_str()?.to_string(), value.to_str()?.to_string()))
        }),
    );
    context
}

/// Detect the data-valued HTTP binding that a prompt must execute once.
fn awaited_http_declaration(fragment: &str) -> Option<(String, String, bool, crate::Span)> {
    use crate::ast::{Expr, SparType, TopLevelItem};
    let tokens = crate::lexer::Lexer::new(fragment).tokenize().ok()?;
    let program = crate::parser::Parser::new(tokens)
        .interactive()
        .parse()
        .ok()?;
    let [TopLevelItem::Var(declaration)] = program.items.as_slice() else {
        return None;
    };
    if declaration.is_const
        || !matches!(&declaration.ty, Some(SparType::Named(name)) if name == "HttpResponse")
    {
        return None;
    }
    let Some(Expr::Await { span, .. }) = &declaration.value else {
        return None;
    };
    let expression = fragment
        .get(span.start..)?
        .trim()
        .trim_end_matches(';')
        .trim()
        .to_owned();
    Some((
        declaration.name.clone(),
        expression,
        declaration.mutable,
        declaration.span.clone(),
    ))
}

fn captured_http_string(value: &str) -> Option<String> {
    fn quoted(part: &str) -> Option<String> {
        let mut output = String::from("\"");
        for character in part.chars() {
            match character {
                '"' => output.push_str("\\\""),
                '\\' => output.push_str("\\\\"),
                '\n' => output.push_str("\\n"),
                '\r' => output.push_str("\\r"),
                '\t' => output.push_str("\\t"),
                control if control.is_control() => return None,
                other => output.push(other),
            }
        }
        output.push('"');
        Some(output)
    }
    // Spar interpolates ${...} in strings. Keep untrusted response text
    // literal by never placing '$' and '{' in the same quoted segment.
    let mut parts = value.split("${");
    let mut expression = quoted(parts.next().unwrap_or_default())?;
    for part in parts {
        expression.push_str(" + \"$\" + ");
        expression.push_str(&quoted(&format!("{{{part}"))?);
    }
    Some(expression)
}

fn captured_http_source(
    name: &str,
    mutable: bool,
    value: &crate::runtime::Value,
) -> Option<String> {
    use crate::runtime::Value;
    let fields = match value {
        Value::Object(fields) => fields,
        Value::Nominal(nominal)
            if nominal.identity.name == "HttpResponse"
                && nominal.kind == crate::evaluator::NominalKind::Struct =>
        {
            let Value::Object(fields) = &nominal.value else {
                return None;
            };
            fields
        }
        _ => return None,
    };
    let Some(Value::Int(status)) = fields.get("status") else {
        return None;
    };
    let Some(Value::String(body)) = fields.get("body") else {
        return None;
    };
    let Some(Value::Map(headers)) = fields.get("headers") else {
        return None;
    };
    let content_type = match fields.get("contentType") {
        Some(Value::Option(None)) => "none<str>()".to_owned(),
        Some(Value::Option(Some(value))) => {
            let Value::String(value) = value.as_ref() else {
                return None;
            };
            format!("some(value: {})", captured_http_string(value)?)
        }
        _ => return None,
    };
    let mut header_source = String::from("{ ");
    for (key, value) in headers.iter() {
        let (Value::String(key), Value::String(value)) = (key, value) else {
            return None;
        };
        if key.contains("${") {
            return None;
        }
        header_source.push_str(&format!(
            "({}): {}; ",
            captured_http_string(&key)?,
            captured_http_string(value)?
        ));
    }
    header_source.push('}');
    let headers_argument = if headers.is_empty() {
        String::new()
    } else {
        format!("headers: {header_source}, ")
    };
    Some(format!(
        "var {}{name}: HttpResponse = HttpResponse(status: {status}, body: {}, {headers_argument}contentType: {content_type});",
        if mutable { "mut " } else { "" },
        captured_http_string(body)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::host::{HostFunction, HostRegistry};
    use crate::runtime::value::Shared;
    use crate::runtime::Value;

    fn nominal_fields(value: &ConfigValue) -> &indexmap::IndexMap<String, ConfigValue> {
        let ConfigValue::Nominal(nominal) = value else {
            panic!("expected a nominal struct value: {value:?}");
        };
        assert_eq!(nominal.kind, crate::evaluator::NominalKind::Struct);
        let ConfigValue::Object(fields) = &nominal.value else {
            panic!("expected struct fields");
        };
        fields
    }

    #[test]
    fn captured_http_source_uses_default_map_for_empty_headers() {
        let value = Value::Object(
            indexmap::IndexMap::from([
                ("status".into(), Value::Int(200)),
                ("body".into(), Value::String("ok".into())),
                ("headers".into(), Value::Map(Default::default())),
                ("contentType".into(), Value::Option(None)),
            ])
            .into(),
        );
        let source = captured_http_source("response", false, &value).unwrap();
        assert!(!source.contains("headers:"), "{source}");
    }

    #[test]
    fn scope_names_include_variables_functions_and_underscore() {
        let mut session = Engine::default().session();
        session.eval("var a: int = 1;").unwrap();
        session.eval("function f() -> int { return 1; };").unwrap();
        let names = session.scope_names();
        assert!(names.contains("a") && names.contains("f") && names.contains("_"));
    }

    #[test]
    fn interactive_import_can_be_used_in_a_later_cell() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("helper.spar"),
            "export fn answer() -> int { return 7; };",
        )
        .unwrap();
        let mut session = Engine::default().with_base_dir(root.path()).session();
        session.eval("use mod helper::{answer};").unwrap();
        session.eval("var result: int = answer();").unwrap();
        assert_eq!(session.value("result"), Some(&ConfigValue::Int(7)));
    }

    #[test]
    fn default_unresolved_type_parameters_replaces_every_nested_occurrence() {
        use crate::ast::SparType;
        assert_eq!(
            default_unresolved_type_parameters(&SparType::TypeParameter("T".into())),
            SparType::Named("Record".into())
        );
        assert_eq!(
            default_unresolved_type_parameters(&SparType::List(Box::new(SparType::TypeParameter(
                "T".into()
            )))),
            SparType::List(Box::new(SparType::Named("Record".into())))
        );
        assert_eq!(
            default_unresolved_type_parameters(&SparType::Applied {
                name: "Option".into(),
                arguments: vec![SparType::TypeParameter("T".into())],
            }),
            SparType::Applied {
                name: "Option".into(),
                arguments: vec![SparType::Named("Record".into())],
            }
        );
        // A resolved type is left untouched.
        assert_eq!(
            default_unresolved_type_parameters(&SparType::Int),
            SparType::Int
        );
    }

    #[test]
    fn section_includes_nested_sections_as_values() {
        let mut session = crate::Engine::default().session();
        session
            .eval(
                r#"struct Config {
    name: string = "top";
    prompt: Record = {
        depth: 1;
        inner: { flag: true; };
    };
};"#,
            )
            .unwrap();

        let config_value = session.struct_value("Config").expect("Config");
        let config = nominal_fields(&config_value);
        assert_eq!(config.get("name"), Some(&ConfigValue::Str("top".into())));
        let Some(ConfigValue::Object(prompt)) = config.get("prompt") else {
            panic!("nested `prompt` object missing: {config:?}");
        };
        assert_eq!(prompt.get("depth"), Some(&ConfigValue::Int(1)));
        let Some(ConfigValue::Object(inner)) = prompt.get("inner") else {
            panic!("doubly nested object missing: {prompt:?}");
        };
        assert_eq!(inner.get("flag"), Some(&ConfigValue::Bool(true)));
        assert!(session.struct_value("Missing").is_none());
    }

    #[test]
    fn named_nested_struct_values_stay_inside_their_typed_field() {
        let mut session = crate::Engine::default().session();
        session
            .eval(
                r#"struct Deep { z: int = 3; };
struct Sub { x: int = 2; deep: Deep = Deep(); };
struct Prompt { a: int = 1; sub: Sub = Sub(); };
struct Config { prompt: Prompt = Prompt(); };"#,
            )
            .unwrap();

        let config_value = session.struct_value("Config").expect("Config");
        let config = nominal_fields(&config_value);
        let prompt = nominal_fields(config.get("prompt").expect("prompt"));
        assert_eq!(prompt.get("a"), Some(&ConfigValue::Int(1)));
        let sub = nominal_fields(prompt.get("sub").expect("sub"));
        assert_eq!(sub.get("x"), Some(&ConfigValue::Int(2)));
        let deep = nominal_fields(sub.get("deep").expect("deep"));
        assert_eq!(deep.get("z"), Some(&ConfigValue::Int(3)));
        assert!(
            session.struct_value("sub").is_none() && session.struct_value("deep").is_none(),
            "nested object literals must not leak out as root structs"
        );
    }

    #[test]
    fn interactive_eval_accepts_missing_final_statement_terminators() {
        let mut session = crate::Engine::default().session();

        session
            .eval_interactive(r#"var name: string = "OCC""#)
            .unwrap();
        assert_eq!(session.value("name"), Some(&ConfigValue::Str("OCC".into())));

        session
            .eval_interactive("function greet(name: string) -> string { return name; }")
            .unwrap();
        assert!(session.has_function("greet"));
        assert_eq!(
            session
                .eval_interactive(r#"greet(name: "Sparsh")"#)
                .unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Str("Sparsh".into()))
        );
    }

    #[test]
    fn session_exposes_function_names_and_parameter_names_for_interactive_clients() {
        let mut session = crate::Engine::default().session();
        session
            .eval_interactive(
                "function create(name: string, path: string) -> string { return name; }",
            )
            .unwrap();

        assert!(session.function_names().any(|name| name == "create"));
        assert_eq!(
            session.function_parameters("create"),
            Some(&["name".to_string(), "path".to_string()][..])
        );
    }

    #[test]
    fn input_completeness_distinguishes_finished_input_from_structural_eof() {
        assert_eq!(input_completeness("build()"), InputCompleteness::Complete);
        assert_eq!(
            input_completeness("var name: string = \"OCC\""),
            InputCompleteness::Complete
        );
        assert_eq!(
            input_completeness("function build() -> int { return 1; }"),
            InputCompleteness::Complete
        );

        assert_eq!(input_completeness("build("), InputCompleteness::Incomplete);
        assert_eq!(
            input_completeness("function build() -> int {"),
            InputCompleteness::Incomplete
        );
        assert_eq!(
            input_completeness("var files: [string] = ["),
            InputCompleteness::Incomplete
        );
        assert_eq!(
            input_completeness("var name: string = \"OCC"),
            InputCompleteness::Incomplete
        );
    }

    #[test]
    fn input_completeness_submits_finished_syntax_errors_for_normal_diagnostics() {
        assert_eq!(
            input_completeness("var broken: = 1;"),
            InputCompleteness::Complete
        );
    }

    #[test]
    fn interactive_normalization_keeps_terminators_inside_comments_out_of_code() {
        assert_eq!(
            normalize_interactive_fragment("var value: int = 1 // ;"),
            "var value: int = 1 // ;\n;"
        );
        assert_eq!(
            normalize_interactive_fragment("var value: int = 1 // ;\n"),
            "var value: int = 1 // ;\n\n;"
        );
    }

    #[test]
    fn session_keeps_mutation_and_rejects_failed_fragment_atomically() {
        let mut session = Engine::default().session();
        session.eval("var mut count: int = 1;").unwrap();
        session.eval("count = count + 1;").unwrap();
        assert!(session.eval("count = \"bad\";").is_err());
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(2)));
    }

    #[test]
    fn session_sees_declarations_from_earlier_fragments() {
        let mut session = Engine::default().session();
        session
            .eval("function double(x: int) -> int { return x * 2; };")
            .unwrap();
        session.eval("var y: int = double(x: 21);").unwrap();
        assert_eq!(session.value("y"), Some(&ConfigValue::Int(42)));
    }

    #[test]
    fn session_carries_registered_hosts_across_fragments() {
        let mut hosts = HostRegistry::new();
        hosts
            .register(HostFunction::new(
                "math",
                "square",
                vec![("n", crate::ast::SparType::Int)],
                crate::ast::SparType::Int,
                |args| match &args[0] {
                    ConfigValue::Int(n) => Ok(ConfigValue::Int(n * n)),
                    _ => Err("expected int".to_string()),
                },
            ))
            .unwrap();
        let mut session = Engine::default().with_hosts(hosts).session();
        session.eval("var x: int = math::square(n: 6);").unwrap();
        assert_eq!(session.value("x"), Some(&ConfigValue::Int(36)));
    }

    #[test]
    fn interactive_eval_returns_direct_expression_value() {
        let mut session = Engine::default().session();
        session
            .eval("function answer() -> int { return 42; };")
            .unwrap();
        assert_eq!(
            session.eval_interactive("answer();").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Int(42))
        );
    }

    #[test]
    fn repeated_expressions_preserve_committed_source_and_mutable_values() {
        let mut session = Engine::default().session();
        session.eval("var mut count: int = 1;").unwrap();
        let source = session.committed_source().to_owned();
        for _ in 0..8 {
            assert_eq!(
                session.eval_interactive("count + 1;").unwrap(),
                InteractiveEvalResult::Value(ConfigValue::Int(2))
            );
            assert_eq!(session.committed_source(), source);
        }
        session.eval("count = count + 1;").unwrap();
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(2)));
        assert_ne!(session.committed_source(), source);
    }

    #[test]
    fn interactive_assignment_returns_empty_and_persists_value() {
        let mut session = Engine::default().session();
        assert_eq!(
            session.eval_interactive("var value: int = 7;").unwrap(),
            InteractiveEvalResult::Empty
        );
        assert_eq!(session.value("value"), Some(&ConfigValue::Int(7)));
    }

    #[test]
    fn type_source_text_spells_nested_shell_types_internally() {
        let ty = crate::ast::SparType::List(Box::new(crate::ast::SparType::Applied {
            name: "ShellResult".into(),
            arguments: vec![crate::ast::SparType::Shell, crate::ast::SparType::Str],
        }));
        let text = type_source_text(&ty);
        assert_eq!(text, "List<ShellResult<__shell, string>>");
        let source = format!("var x: {text};");
        let tokens = crate::lexer::Lexer::new(&source).tokenize().unwrap();
        crate::parser::Parser::new(tokens).parse().unwrap();
        assert_eq!(type_source_text(&crate::ast::SparType::Shell), "__shell");
    }

    #[test]
    fn interactive_union_type_walkers_preserve_nested_substitutions() {
        use crate::ast::SparType;
        let ty = SparType::Union(vec![
            SparType::TypeParameter("T".into()),
            SparType::List(Box::new(SparType::Shell)),
        ]);
        assert_eq!(
            default_unresolved_type_parameters(&ty),
            SparType::Union(vec![
                SparType::Named("Record".into()),
                SparType::List(Box::new(SparType::Shell)),
            ])
        );
        assert_eq!(type_source_text(&ty), "T | List<__shell>");
    }

    #[test]
    fn exec_shell_only_runs_once_across_session_replays() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("effect.txt");
        let mut session = Engine::default().session();
        let src = format!(
            r#"function bump() -> int {{
                var r = exec __shell {{ printf x >> {:?}; }};
                return 0;
            }};
            var mut triggered: int = bump();"#,
            path.to_string_lossy()
        );

        session.eval(&src).unwrap();
        session.eval("var mut count: int = 1;").unwrap();
        session.eval("count = count + 1;").unwrap();

        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "x",
            "exec __shell must only actually run once, not once per replay"
        );
    }

    #[test]
    fn committed_control_flow_does_not_run_again_on_later_evaluations() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("effect.txt");
        let path = path.to_string_lossy();
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();

        session
            .eval_interactive_with_context(
                &format!("if true {{ ~ printf i >> {path:?}; }}"),
                &cwd,
                &environment,
            )
            .unwrap();
        session
            .eval_interactive_with_context(
                &format!("for k in [1, 2] {{ ~ printf f >> {path:?}; }}"),
                &cwd,
                &environment,
            )
            .unwrap();
        session
            .eval_interactive_with_context("var mut i: int = 0", &cwd, &environment)
            .unwrap();
        session
            .eval_interactive_with_context(
                &format!("while i < 1 {{ ~ printf w >> {path:?}; i = i + 1; }}"),
                &cwd,
                &environment,
            )
            .unwrap();
        session
            .eval_shell_plan_with_context("echo hi", &cwd, &environment, None)
            .unwrap();
        session
            .eval_transient_with_context("1 + 1", &cwd, &environment)
            .unwrap();
        session
            .eval_interactive_preview_with_context("i + 1", &cwd, &environment, None, 10)
            .unwrap();
        session.eval("var later: int = 1;").unwrap();

        assert_eq!(std::fs::read_to_string(&*path).unwrap(), "iffw");
        assert_eq!(session.value("i"), Some(&ConfigValue::Int(1)));
    }

    #[test]
    fn committed_mutations_survive_without_replaying_their_statements() {
        let mut session = Engine::default().session();
        session.eval("var mut total: int = 0;").unwrap();
        session
            .eval("for k in [1, 2, 3] { total = total + k; }")
            .unwrap();
        session.eval("total = total * 10;").unwrap();
        session.eval("var other: int = total + 1;").unwrap();

        assert_eq!(session.value("total"), Some(&ConfigValue::Int(60)));
        assert_eq!(session.value("other"), Some(&ConfigValue::Int(61)));
    }

    #[test]
    fn a_committed_declaration_initializer_is_not_run_again() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("effect.txt");
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        session
            .eval_interactive_with_context(
                &format!(
                    "fn f() -> int {{ ~ printf d >> {:?}; return 1; }};\nvar r: int = f()",
                    path.to_string_lossy()
                ),
                &cwd,
                &environment,
            )
            .unwrap();
        session
            .eval_interactive_with_context("var y: int = 2", &cwd, &environment)
            .unwrap();
        session
            .eval_interactive_with_context("f()", &cwd, &environment)
            .unwrap();

        assert_eq!(std::fs::read_to_string(path).unwrap(), "dd");
    }

    #[test]
    fn collection_method_initializers_use_compiled_runtime_and_persist() {
        let temp = tempfile::tempdir().unwrap();
        let effect = temp.path().join("effect.txt");
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        let mut session = Engine::default().session();

        session
            .eval_interactive_with_context(
                &format!(
                    "fn seed() -> List<int> {{ ~ printf s >> {:?}; return [1, 2, 3]; }};\nvar values: List<int> = seed();",
                    effect.to_string_lossy()
                ),
                &cwd,
                &environment,
            )
            .unwrap();
        assert!(matches!(
            session
                .eval_interactive_preview_with_context(
                    "var mapped: List<int> = values.map(transform: |value: int| value * 2);",
                    &cwd,
                    &environment,
                    None,
                    10,
                )
                .unwrap(),
            InteractivePreviewResult::Empty
        ));
        assert_eq!(
            session.value("mapped"),
            Some(&ConfigValue::List(vec![
                ConfigValue::Int(2),
                ConfigValue::Int(4),
                ConfigValue::Int(6),
            ]))
        );
        session.eval("var count: int = mapped.len();").unwrap();
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(3)));
        assert_eq!(std::fs::read_to_string(effect).unwrap(), "s");
    }

    #[test]
    fn function_called_by_global_initializer_defers_its_method_call() {
        let temp = tempfile::tempdir().unwrap();
        let effect = temp.path().join("effect.txt");
        let mut session = Engine::default().session();
        session
            .eval(&format!(
                "fn make() -> List<int> {{ ~ printf s >> {:?}; return [1, 2].map(transform: |value: int| value + 1); }};",
                effect.to_string_lossy()
            ))
            .unwrap();
        session.eval("var values: List<int> = make();").unwrap();
        assert_eq!(
            session.value("values"),
            Some(&ConfigValue::List(vec![
                ConfigValue::Int(2),
                ConfigValue::Int(3),
            ]))
        );
        session.eval("var count: int = values.len();").unwrap();
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(2)));
        assert_eq!(std::fs::read_to_string(effect).unwrap(), "s");
    }

    #[test]
    fn struct_default_method_call_defers_constructed_global() {
        let mut session = Engine::default().session();
        session
            .eval(
                "struct S { values: List<int> = [1, 2].map(transform: |value: int| value + 1); };",
            )
            .unwrap();
        session.eval("var s: S = S();").unwrap();
        session.eval("var count: int = s.values.len();").unwrap();
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(2)));
    }

    #[test]
    fn retained_assignment_does_not_block_new_compiled_initializer() {
        let mut session = Engine::default().session();
        session
            .eval("var mut a: Result<int, string> = ok(value: 1);")
            .unwrap();
        session
            .eval("var b: Result<int, string> = ok(value: 2);")
            .unwrap();
        session.eval("a = b;").unwrap();
        session
            .eval("var values: List<int> = [1, 2].map(transform: |value: int| value + 1);")
            .unwrap();
        assert_eq!(session.value("a"), session.value("b"));
        assert_eq!(
            session.value("values"),
            Some(&ConfigValue::List(vec![
                ConfigValue::Int(2),
                ConfigValue::Int(3),
            ]))
        );
    }

    #[test]
    fn direct_config_callable_global_uses_compiled_runtime() {
        let mut session = Engine::default().session();
        session
            .eval("var f: fn(value: int) -> int = |value: int| value + 1;")
            .unwrap();
        assert_eq!(
            session.eval_interactive("f(value: 2);").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Int(3))
        );
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        assert_eq!(
            session
                .eval_interactive_with_context("f(value: 4);", &cwd, &environment)
                .unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Int(5))
        );
        session
            .eval("var listMaker: fn(value: int) -> List<int> = |value: int| [value, value + 1];")
            .unwrap();
        assert_eq!(
            session.eval_interactive("listMaker(value: 6);").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::List(vec![
                ConfigValue::Int(6),
                ConfigValue::Int(7),
            ]))
        );
        session
            .eval("var optional: fn(value: int) -> Option<int> = |value: int| some(value: value);")
            .unwrap();
        assert_eq!(
            session.eval_interactive("optional(value: 8);").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Option(Some(Box::new(ConfigValue::Int(8)))))
        );
        session
            .eval("var outcome: fn(value: int) -> Result<int, string> = |value: int| ok<int, string>(value: value);")
            .unwrap();
        assert_eq!(
            session.eval_interactive("outcome(value: 9);").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Result(Ok(Box::new(ConfigValue::Int(9)))))
        );
        assert!(matches!(
            session.eval_interactive("~ echo hi;").unwrap(),
            InteractiveEvalResult::Value(ConfigValue::Shell(_))
        ));
        assert!(session.value("f").is_none());
    }

    #[test]
    fn mutations_of_every_value_kind_survive_later_submissions() {
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        for source in [
            "struct Q { n: int = 5; };",
            "struct P { x: int = 1; y: int = 2; q: Q = Q(); tag: string = \"t\"; };",
            "enum K { One, Two };",
            "var mut p: P = P();",
            "p.x = 9;",
            "for k in [1, 2] { p.x = p.x + k; }",
            "p.q.n = 7;",
            "var mut m: Map<string, int> = { a: 1; };",
            "m.insert(key: \"b\", value: 2);",
            "var mut s: string = \"say \\\"hi\\\" $\" + \"{1}\";",
            "s = s + \"!\";",
            "var mut o: Option<int> = none();",
            "o = some(value: 4);",
            "var mut r: Record = { a: 1; b: \"x\"; };",
            "var mut k: K = K::One;",
            "k = K::Two;",
            "var mut t: (int, string) = (1, \"a\");",
            "var mut nested: List<List<int>> = [[1], [2, 3]];",
            "nested = [[4]];",
            "var later: int = 1;",
        ] {
            session
                .eval_interactive_preview_with_context(source, &cwd, &environment, None, 10)
                .unwrap_or_else(|e| panic!("{source}: {e:?}"));
        }
        session.eval("var after: int = p.x + p.q.n;").unwrap();
        assert_eq!(session.value("after"), Some(&ConfigValue::Int(19)));
        let ConfigValue::Object(m) = session.value("m").unwrap() else {
            panic!("m is not a map");
        };
        assert_eq!(m.len(), 2);
        assert_eq!(
            session.value("s"),
            Some(&ConfigValue::Str("say \"hi\" ${1}!".into()))
        );
        assert_eq!(
            session.value("o"),
            Some(&ConfigValue::Option(Some(Box::new(ConfigValue::Int(4)))))
        );
        let kind = session.value("k").expect("k");
        let ConfigValue::Nominal(kind) = kind else {
            panic!("k is not an enum value");
        };
        assert_eq!(kind.kind, crate::evaluator::NominalKind::Enum("Two".into()));
        assert_eq!(
            session.value("nested"),
            Some(&ConfigValue::List(vec![ConfigValue::List(vec![
                ConfigValue::Int(4)
            ])]))
        );
    }

    #[test]
    fn a_struct_with_an_empty_option_field_does_not_poison_later_submissions() {
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        for source in [
            "struct S { o: Option<int> = none<int>(); c: int = 1; };",
            "var mut s: S = S();",
            "var a: int = 1;",
            "s.c = 5;",
        ] {
            session
                .eval_interactive_preview_with_context(source, &cwd, &environment, None, 10)
                .unwrap_or_else(|e| panic!("{source}: {e:?}"));
        }
        let fields = nominal_fields(session.value("s").expect("s"));
        assert_eq!(fields.get("c"), Some(&ConfigValue::Int(5)));
    }

    #[test]
    fn unprintable_values_keep_replaying_simple_assignments() {
        let mut session = Engine::default().session();
        session
            .eval("var mut a: Result<int, string> = ok(value: 1);")
            .unwrap();
        session
            .eval("var b: Result<int, string> = ok(value: 2);")
            .unwrap();
        session.eval("a = b;").unwrap();
        session.eval("var z: int = 1;").unwrap();
        session.eval("var y: int = 1;").unwrap();
        assert_eq!(
            session.value("a"),
            Some(&ConfigValue::Result(Ok(Box::new(ConfigValue::Int(2)))))
        );
    }

    #[test]
    fn interactive_external_command_is_evaluated_without_module_parse_error() {
        let session = Engine::default().session();

        let plan = session.eval_shell_plan("ls").unwrap();

        let spar_command::Step::Command(command) = &plan.steps[0].1 else {
            panic!("expected command")
        };
        assert_eq!(command.program, "ls");
        assert!(command.args.is_empty());
    }

    #[test]
    fn transient_shell_plan_uses_legal_collision_safe_internal_name() {
        let mut session = Engine::default().session();
        session
            .eval("var sparshInteractiveShellPlan: int = 7;")
            .unwrap();

        let plan = session.eval_shell_plan("ls").unwrap();

        let spar_command::Step::Command(command) = &plan.steps[0].1 else {
            panic!("expected command")
        };
        assert_eq!(command.program, "ls");
        assert_eq!(
            session.value("sparshInteractiveShellPlan"),
            Some(&ConfigValue::Int(7))
        );
    }

    #[test]
    fn transient_shell_plan_sees_persistent_spar_values_without_committing_command_source() {
        let mut session = Engine::default().session();
        session.eval("var name: string = \"OCC\";").unwrap();
        let before = session.committed_source().to_string();

        let plan = session.eval_shell_plan("echo ${name}").unwrap();

        let spar_command::Step::Command(command) = &plan.steps[0].1 else {
            panic!("expected command")
        };
        assert_eq!(command.args, ["OCC"]);
        assert_eq!(session.committed_source(), before);
    }

    #[test]
    fn contextual_shell_plan_uses_caller_environment_and_cwd() {
        let session = Engine::default().session();
        let temp = tempfile::tempdir().unwrap();
        let mut environment = std::env::vars_os().collect::<Vec<_>>();
        environment.retain(|(key, _)| key != "SPARSH_TEST_NAME");
        environment.push((
            OsString::from("SPARSH_TEST_NAME"),
            OsString::from("session-value"),
        ));

        let plan = session
            .eval_shell_plan_with_context(
                "echo $SPARSH_TEST_NAME $(pwd)",
                temp.path(),
                &environment,
                None,
            )
            .unwrap();

        let spar_command::Step::Command(command) = &plan.steps[0].1 else {
            panic!("expected command")
        };
        assert_eq!(command.args[0], "session-value");
        assert_eq!(command.args[1], temp.path().to_string_lossy().as_ref());
    }

    #[test]
    fn session_can_import_from_embedding_registered_package() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sparsh");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.spar"),
            "export function answer() -> int { return 42; };\n",
        )
        .unwrap();

        let engine = Engine::default()
            .with_bundled_package_root("sparsh", root)
            .unwrap();
        let mut session = engine.session();
        session
            .eval(r#"use pkg sparsh::config::{ answer }; var result: int = answer();"#)
            .unwrap();

        assert_eq!(session.value("result"), Some(&ConfigValue::Int(42)));
    }

    #[test]
    fn interactive_runtime_preview_returns_tables_without_forcing_config_serialization() {
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        let result = session
            .eval_interactive_preview_with_context(
                r#"
                use pkg std::data::{ collectTable };
                struct User { name: string = ""; age: int = 0; };
                var users: [User] = [User(name: "Obi", age: 24), User(name: "Ada", age: 31)];
                users | collectTable()
                "#,
                &cwd,
                &environment,
                None,
                20,
            )
            .expect("table preview should execute through the compiled runtime");

        let InteractivePreviewResult::RuntimeValue(preview) = result else {
            panic!("expected runtime preview value");
        };
        let Value::Table(table) = preview.value else {
            panic!("expected Table value");
        };
        assert_eq!(table.len(), 2);
        assert!(!preview.stream_preview);
        assert!(!preview.truncated);
    }

    fn mixed_preview(
        session: &mut Session,
        source: &str,
    ) -> Result<InteractivePreviewResult, Vec<SparError>> {
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        session.eval_interactive_preview_with_context(source, &cwd, &environment, None, 20)
    }

    #[test]
    fn interactive_shell_preview_accepts_raw_mixed_pipeline_without_to() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        session.eval(r#"use pkg std::data::{ where };"#).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();

        let result = session
            .eval_interactive_shell_preview_with_context(
                "printf 'name,age,team\\nObi,24,core\\nAda,31,ops\\n' | from csv | where(predicate: |value| value.age > 20)",
                &cwd,
                &environment,
                None,
                20,
            )
            .expect("raw mixed pipeline should execute");

        let InteractivePreviewResult::RuntimeValue(preview) = result else {
            panic!("expected structured runtime value, got {result:?}");
        };
        assert_eq!(preview.presentation, InteractivePresentation::Pipeline);
        let Value::Table(table) = preview.value else {
            panic!("expected table");
        };
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn interactive_shell_preview_preserves_terminal_encoder_presentation() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();

        let result = session
            .eval_interactive_shell_preview_with_context(
                "printf 'name,age\\nObi,24\\nAda,31\\n' | from csv | to json",
                &cwd,
                &environment,
                None,
                20,
            )
            .unwrap();

        let InteractivePreviewResult::RuntimeValue(preview) = result else {
            panic!("expected encoded structured result, got {result:?}");
        };
        assert_eq!(
            preview.presentation,
            InteractivePresentation::Encoded("json")
        );
        assert!(matches!(preview.value, Value::Table(_)));
    }

    #[test]
    fn interactive_shell_preview_keeps_downstream_and_redirected_encoders_as_processes() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();

        for body in [
            "printf 'n\\n1\\n' | from csv | to json | cat > /dev/null",
            "printf 'n\\n1\\n' | from csv | to json > /dev/null",
        ] {
            let result = session
                .eval_interactive_shell_preview_with_context(body, &cwd, &environment, None, 20)
                .unwrap();
            assert!(
                matches!(result, InteractivePreviewResult::Process(_)),
                "{body}: {result:?}"
            );
        }
    }

    #[test]
    fn interactive_shell_error_reports_the_inner_failure() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        session.eval(r#"use pkg std::data::{ where };"#).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();

        let errors = session
            .eval_interactive_shell_preview_with_context(
                "printf 'age\\n24\\n' | from csv | where(predicate: |row| row.age > )",
                &cwd,
                &environment,
                None,
                20,
            )
            .unwrap_err();
        let rendered = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!rendered.contains("start a declaration"), "{rendered}");
    }

    const WHERE_IMPORT: &str = "use pkg std::data::{ where };";
    const CSV_SOURCE: &str = "printf 'name,age\\nObi,24\\nAda,31\\nZed,12\\n'";

    #[test]
    fn terminal_mixed_pipeline_without_to_returns_the_whole_table() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        session.eval(WHERE_IMPORT).unwrap();
        let result = mixed_preview(
            &mut session,
            &format!(
                "__shell {{ {CSV_SOURCE} | from csv | where(predicate: |value| value.age > 20); }}"
            ),
        )
        .expect("mixed pipeline without `to` should run");

        let InteractivePreviewResult::RuntimeValue(preview) = result else {
            panic!("expected a structured value, got {result:?}");
        };
        assert_eq!(preview.presentation, InteractivePresentation::Pipeline);
        assert!(!preview.truncated);
        let Value::Table(table) = preview.value else {
            panic!("expected a Table");
        };
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn terminal_mixed_pipeline_with_to_keeps_the_format_and_the_full_value() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        let result = mixed_preview(
            &mut session,
            &format!("__shell {{ {CSV_SOURCE} | from csv | to json; }}"),
        )
        .unwrap();

        let InteractivePreviewResult::RuntimeValue(preview) = result else {
            panic!("expected a structured value, got {result:?}");
        };
        assert_eq!(
            preview.presentation,
            InteractivePresentation::Encoded("json")
        );
        let Value::Table(table) = preview.value else {
            panic!("expected a Table");
        };
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn mixed_pipeline_still_writes_bytes_when_something_consumes_them_or_no_terminal() {
        let mut terminal = Engine::default().session();
        terminal.set_structured_terminal(true);
        for source in [
            format!("__shell {{ {CSV_SOURCE} | from csv | to json | cat > /dev/null; }}"),
            format!("__shell {{ {CSV_SOURCE} | from csv | to json > /dev/null; }}"),
        ] {
            let result = mixed_preview(&mut terminal, &source).unwrap();
            assert!(
                matches!(result, InteractivePreviewResult::Process(_)),
                "{source}: {result:?}"
            );
        }

        let mut plain = Engine::default().session();
        plain.eval(WHERE_IMPORT).unwrap();
        let result = mixed_preview(
            &mut plain,
            &format!(
                "__shell {{ {CSV_SOURCE} | from csv | where(predicate: |value| value.age > 20); }}"
            ),
        );
        // No terminal and no `to`: falls back to JSON Lines bytes.
        assert!(
            matches!(result, Ok(InteractivePreviewResult::Process(_))),
            "{result:?}"
        );
    }

    #[test]
    fn mixed_pipeline_rejects_a_unix_pipe_without_to() {
        let mut session = Engine::default().session();
        session.eval(WHERE_IMPORT).unwrap();
        let result = mixed_preview(
            &mut session,
            &format!("__shell {{ {CSV_SOURCE} | from csv | where(predicate: |value| value.age > 20) | cat; }}"),
        );
        assert!(result.is_err(), "{result:?}");
    }

    #[test]
    fn data_prelude_makes_bare_where_work_without_an_import() {
        let mut session = Engine::default().session();
        session.set_structured_terminal(true);
        session.enable_data_prelude();
        let result = mixed_preview(
            &mut session,
            &format!(
                "__shell {{ {CSV_SOURCE} | from csv | where(predicate: |value| value.age > 20); }}"
            ),
        )
        .expect("`where` should resolve through the prelude");
        assert!(
            matches!(result, InteractivePreviewResult::RuntimeValue(_)),
            "{result:?}"
        );
    }

    #[test]
    fn data_prelude_skips_names_the_session_already_defines() {
        let mut session = Engine::default().session();
        session
            .eval("function count() -> int { return 7; };")
            .unwrap();
        session.enable_data_prelude();
        // The user's own `count` survives; the rest are imported.
        session.eval("var n: int = count();").unwrap();
        assert_eq!(session.value("n"), Some(&ConfigValue::Int(7)));
        session
            .eval(r#"use pkg std::data::{ take };"#)
            .expect("an explicit import after the prelude must not collide");
        // Running it twice is harmless.
        session.enable_data_prelude();
    }

    #[test]
    fn user_declaration_may_reuse_a_prelude_name() {
        let mut session = Engine::default().session();
        session.enable_data_prelude();
        session
            .eval("var mut count: int = 0;")
            .expect("declaring `count` after the prelude must still work");
        session.eval("count = count + 1;").unwrap();
        assert_eq!(session.value("count"), Some(&ConfigValue::Int(1)));
        session
            .eval("function first() -> int { return 9; };")
            .expect("so must defining `first`");
    }

    /// The text an error's span covers in `source`.
    fn covered<'a>(error: &SparError, source: &'a str) -> &'a str {
        let span = error.span();
        &source[span.start..span.end]
    }

    fn session_with_history() -> Session {
        let mut session = Engine::default().session();
        session
            .eval("var first: int = 1;\nvar second: int = 2;\nvar third: int = 3;")
            .unwrap();
        session
    }

    #[test]
    fn declaration_errors_point_into_the_typed_fragment_not_the_session() {
        let mut session = session_with_history();
        let fragment = "var ok: int = 1;\nvar bad: int = nowhere;";
        let errors = session.eval_interactive(fragment).unwrap_err();
        assert_eq!(covered(&errors[0], fragment), "nowhere", "{errors:?}");
        assert_eq!((errors[0].span().line, errors[0].span().col), (2, 16));
    }

    #[test]
    fn expression_errors_point_at_the_typed_expression() {
        let mut session = session_with_history();
        let cwd = std::env::current_dir().unwrap();
        let fragment = "var ok: int = 1;\n  nowhere(x: 1)";
        let errors = session
            .eval_interactive_preview_with_context(fragment, &cwd, &[], None, 20)
            .unwrap_err();
        assert_eq!(covered(&errors[0], fragment), "nowhere", "{errors:?}");
        assert_eq!((errors[0].span().line, errors[0].span().col), (2, 3));
    }

    #[test]
    fn mixed_pipeline_errors_point_at_the_typed_stage() {
        let mut session = session_with_history();
        let cwd = std::env::current_dir().unwrap();
        let body = "  printf x | from csv | where(predicate: |value| value.age > 20)";
        let errors = session
            .eval_interactive_shell_preview_with_context(body, &cwd, &[], None, 20)
            .unwrap_err();
        // Spans are relative to the trimmed body.
        assert_eq!(covered(&errors[0], body.trim()), "where", "{errors:?}");
        assert_eq!(errors[0].span().line, 1);
    }

    #[test]
    fn command_line_errors_point_at_the_typed_command() {
        let session = session_with_history();
        let cwd = std::env::current_dir().unwrap();
        let line = "echo ${nowhere}";
        let errors = session
            .eval_shell_plan_with_context(line, &cwd, &[], None)
            .unwrap_err();
        assert_eq!(covered(&errors[0], line), "nowhere", "{errors:?}");
        assert_eq!(errors[0].span().line, 1);
    }

    #[test]
    fn prelude_functions_are_reported_to_interactive_clients_until_shadowed() {
        let mut session = Engine::default().session();
        assert!(!session.has_function("where"));

        session.enable_data_prelude();
        assert!(session.has_function("where"));
        assert!(session.function_names().any(|name| name == "where"));
        assert!(session.identifiers().any(|name| name == "where"));
        assert_eq!(
            session.function_parameters("where"),
            Some(&["source".to_string(), "predicate".to_string()][..])
        );

        // Once the user declares the name themselves, the prelude steps aside.
        session.eval("var mut count: int = 0;").unwrap();
        assert!(!session.has_function("count"));
        assert!(session.has_function("take"));
    }

    fn async_session() -> Session {
        let mut session = Engine::default().session();
        session
            .eval(
                "async function double(value: int) -> int { return value * 2; };\n\
                 async function boom() -> int { return 1 / 0; };",
            )
            .unwrap();
        session
    }

    fn preview_value(session: &mut Session, source: &str) -> Result<ConfigValue, Vec<SparError>> {
        let cwd = std::env::current_dir().unwrap();
        match session.eval_interactive_preview_with_context(source, &cwd, &[], None, 20)? {
            InteractivePreviewResult::Value(value) => Ok(value),
            InteractivePreviewResult::RuntimeValue(preview) => Ok(preview
                .value
                .try_into_config(&crate::Span::dummy())
                .unwrap()),
            other => panic!("unexpected result {other:?}"),
        }
    }

    #[test]
    fn an_async_call_without_await_still_shows_a_promise() {
        let mut session = async_session();
        let value = preview_value(&mut session, "double(value: 21)").unwrap();
        assert!(matches!(value, ConfigValue::Promise(_)), "{value:?}");
    }

    #[test]
    fn await_at_the_prompt_waits_for_the_promise() {
        let mut session = async_session();
        assert_eq!(
            preview_value(&mut session, "await double(value: 21)").unwrap(),
            ConfigValue::Int(42)
        );
        assert_eq!(
            preview_value(&mut session, "(await double(value: 20)) + 2").unwrap(),
            ConfigValue::Int(42)
        );
        assert_eq!(
            preview_value(
                &mut session,
                "await double(value: 1) + await double(value: 2)"
            )
            .unwrap(),
            ConfigValue::Int(6)
        );
        // Declarations before the awaited expression still commit.
        assert_eq!(
            preview_value(
                &mut session,
                "var base: int = 5;\nawait double(value: base)"
            )
            .unwrap(),
            ConfigValue::Int(10)
        );
        assert_eq!(session.value("base"), Some(&ConfigValue::Int(5)));
    }

    #[test]
    fn await_reports_failures_and_non_promises_at_the_awaited_text() {
        let mut session = async_session();

        let source = "await boom()";
        let errors = preview_value(&mut session, source).unwrap_err();
        assert!(errors[0].to_string().contains("division"), "{errors:?}");

        let source = "await 5";
        let errors = preview_value(&mut session, source).unwrap_err();
        assert!(
            errors[0].to_string().contains("cannot await `int`"),
            "{errors:?}"
        );
        assert_eq!(covered(&errors[0], source), "await");
    }

    #[test]
    fn an_undeclared_name_in_a_command_is_undefined_not_cyclic() {
        let session = session_with_history();
        let cwd = std::env::current_dir().unwrap();
        let errors = session
            .eval_shell_plan_with_context("echo ${nowhere}", &cwd, &[], None)
            .unwrap_err();
        let message = errors[0].to_string();
        assert!(
            message.contains("undefined reference: `nowhere`"),
            "{message}"
        );
        assert!(!message.contains("cyclic"), "{message}");
    }

    #[test]
    fn a_real_cycle_is_still_reported_as_cyclic() {
        let mut session = Engine::default().session();
        let errors = session
            .eval("var a: int = b;\nvar b: int = a;")
            .unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| error.to_string().contains("cyclic")),
            "{errors:?}"
        );
    }

    #[test]
    fn piping_a_record_into_a_sequence_stage_explains_what_is_needed() {
        let mut session = Engine::default().session();
        session.enable_data_prelude();
        let cwd = std::env::current_dir().unwrap();
        let record = crate::runtime::Value::Object(
            [("id".to_string(), crate::runtime::Value::Int(1))]
                .into_iter()
                .collect(),
        );
        let source = "_ | take(count: 1)";
        let errors = session
            .eval_interactive_preview_with_context(source, &cwd, &[], Some(record), 20)
            .unwrap_err();
        let message = errors[0].to_string();
        assert!(
            message.contains("`take` needs a list, table or stream, but got a record"),
            "{message}"
        );
        assert!(!message.contains("internal runtime error"), "{message}");
        // The error comes from inside the std module, so it is pinned to the
        // start of the typed line instead of pointing into that module.
        assert_eq!(errors[0].span().line, 1);
        assert!(errors[0].span().end <= source.len(), "{errors:?}");
    }

    #[test]
    fn missing_data_import_error_says_what_to_import() {
        let mut session = Engine::default().session();
        let error = mixed_preview(
            &mut session,
            &format!(
                "__shell {{ {CSV_SOURCE} | from csv | where(predicate: |value| value.age > 20); }}"
            ),
        )
        .unwrap_err();
        let SparError::TypeError { hint, .. } = &error[0] else {
            panic!("expected a type error, got {:?}", error[0]);
        };
        assert_eq!(
            hint.as_deref(),
            Some("import it first: use pkg std::data::where;")
        );
    }

    #[test]
    fn interactive_runtime_preview_can_pipe_the_previous_value_through_underscore() {
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        let first = session
            .eval_interactive_preview_with_context(
                r#"use pkg std::data::{ take }; var numbers: [int] = [1, 2, 3]; numbers | take(count: 3)"#,
                &cwd,
                &environment,
                None,
                20,
            )
            .unwrap();
        let previous = match first {
            InteractivePreviewResult::Value(value) => Value::from_config(value),
            InteractivePreviewResult::RuntimeValue(value) => value.value,
            other => panic!("expected a value, found {other:?}"),
        };
        let second = session
            .eval_interactive_preview_with_context(
                "_ | take(count: 2)",
                &cwd,
                &environment,
                Some(previous),
                20,
            )
            .unwrap();
        match second {
            InteractivePreviewResult::Value(ConfigValue::List(values)) => {
                assert_eq!(values, vec![ConfigValue::Int(1), ConfigValue::Int(2)]);
            }
            InteractivePreviewResult::RuntimeValue(value) => {
                assert_eq!(
                    value.value,
                    Value::List(Shared::from(vec![Value::Int(1), Value::Int(2)]))
                );
            }
            other => panic!("expected piped previous value, found {other:?}"),
        }
    }

    #[test]
    fn interactive_schema_and_inspect_requests_preserve_presentation_intent() {
        let mut session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let environment = std::env::vars_os().collect::<Vec<_>>();
        let prefix = r#"
            use pkg std::data::{ schema, inspect, collectTable };
            struct User { name: string = ""; age: int = 0; };
            var users: [User] = [User(name: "Obi", age: 24), User(name: "Ada", age: 31)];
        "#;
        session.eval(prefix).unwrap();

        let schema = session
            .eval_interactive_preview_with_context(
                "users | collectTable() | schema()",
                &cwd,
                &environment,
                None,
                20,
            )
            .unwrap();
        let InteractivePreviewResult::RuntimeValue(schema) = schema else {
            panic!("schema should stay a runtime value for dedicated presentation");
        };
        assert_eq!(schema.presentation, InteractivePresentation::Schema);
        assert!(matches!(schema.value, Value::Schema(_)));

        let inspect = session
            .eval_interactive_preview_with_context(
                "users | inspect()",
                &cwd,
                &environment,
                None,
                20,
            )
            .unwrap();
        let InteractivePreviewResult::RuntimeValue(inspect) = inspect else {
            panic!("inspect should stay a runtime value for dedicated presentation");
        };
        assert_eq!(inspect.presentation, InteractivePresentation::Inspect);
        assert_eq!(inspect.value.type_name(), "list");
    }

    #[test]
    fn structured_pipe_completeness_remains_parser_driven() {
        assert_eq!(input_completeness("users |"), InputCompleteness::Incomplete);
        assert_eq!(
            input_completeness("users | take(count: 2)"),
            InputCompleteness::Complete
        );
    }

    #[test]
    fn identifier_snapshot_tracks_functions_and_globals() {
        let mut session = Engine::default().session();
        session
            .eval("var project: string = \"spar\"; function build(name: string) -> string { return name; };")
            .unwrap();

        let names = session.identifiers().collect::<Vec<_>>();
        assert!(names.contains(&"project"));
        assert!(names.contains(&"build"));
        assert!(session.has_function("build"));
    }

    #[test]
    fn eval_shell_plan_with_context_resolves_last_exit_code_into_dollar_question() {
        let session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let plan = session
            .eval_shell_plan_with_context("echo $?", &cwd, &[], Some(3))
            .expect("plan should build");
        let (_, step) = &plan.steps[0];
        let spar_command::Step::Command(command) = step else {
            panic!("expected a single command step, got {step:?}");
        };
        assert_eq!(command.args, vec!["3".to_string()]);
    }

    #[test]
    fn eval_shell_plan_with_context_defaults_dollar_question_to_zero_when_no_prior_status() {
        let session = Engine::default().session();
        let cwd = std::env::current_dir().unwrap();
        let plan = session
            .eval_shell_plan_with_context("echo $?", &cwd, &[], None)
            .expect("plan should build");
        let (_, step) = &plan.steps[0];
        let spar_command::Step::Command(command) = step else {
            panic!("expected a single command step, got {step:?}");
        };
        assert_eq!(command.args, vec!["0".to_string()]);
    }
}

#[cfg(test)]
mod cache_roundtrip_tests {
    use super::*;

    #[test]
    fn scratch_fork_keeps_live_declarations_and_separates_effect_history() {
        let mut original = crate::Engine::default().session();
        original
            .eval("var answer: int = 7; fn getAnswer() -> int { return answer; };")
            .unwrap();
        let original_ledger = original.options.effect_ledger.as_ref().unwrap();
        original_ledger
            .get_or_try_run((1, 2), || Ok::<_, ()>(ConfigValue::Int(7)))
            .unwrap();

        let mut scratch = original.fork_for_scratch().unwrap();
        assert_eq!(scratch.value("answer"), Some(&ConfigValue::Int(7)));
        assert!(scratch.has_function("getAnswer"));
        let scratch_ledger = scratch.options.effect_ledger.as_ref().unwrap();
        assert!(!Arc::ptr_eq(&original_ledger.0, &scratch_ledger.0));
        assert_eq!(
            scratch_ledger
                .get_or_try_run((1, 2), || Ok::<_, ()>(ConfigValue::Int(99)))
                .unwrap(),
            ConfigValue::Int(7)
        );
        scratch_ledger
            .get_or_try_run((3, 4), || Ok::<_, ()>(ConfigValue::Int(9)))
            .unwrap();
        assert!(!original_ledger.0.lock().unwrap().contains_key(&(3, 4)));

        scratch.eval("var secret: int = 9;").unwrap();
        assert_eq!(original.value("answer"), Some(&ConfigValue::Int(7)));
        assert_eq!(original.value("secret"), None);
    }

    #[test]
    fn committed_session_restores_without_replaying_source() {
        let mut original = crate::Engine::default().session();
        original
            .eval("var count: int = 3; fn answer() -> int { return count; };")
            .unwrap();
        let bytes = original.to_cache_bytes().unwrap();
        let mut restored = crate::Engine::default().session();
        restored.restore_cache_bytes(&bytes).unwrap();
        assert_eq!(restored.value("count"), Some(&ConfigValue::Int(3)));
        assert!(restored.has_function("answer"));
        assert_eq!(restored.committed_source(), original.committed_source());
        assert!(restored.restore_cache_bytes(b"broken").is_err());
        assert!(restored.restore_cache_bytes(b"{}").is_err());
        let mut corrupt = bytes.clone();
        corrupt[0] ^= 0xff;
        assert!(restored.restore_cache_bytes(&corrupt).is_err());
        let mut old_header = bytes.clone();
        old_header[..SESSION_CACHE_MAGIC.len()].copy_from_slice(b"SPARSESS3\0");
        assert!(restored.restore_cache_bytes(&old_header).is_err());
        let mut old_format: SessionCachePayload =
            bitcode::deserialize(&bytes[SESSION_CACHE_MAGIC.len()..]).unwrap();
        old_format.format = 3;
        let mut old_format_bytes = SESSION_CACHE_MAGIC.to_vec();
        old_format_bytes.extend(bitcode::serialize(&old_format).unwrap());
        assert!(restored.restore_cache_bytes(&old_format_bytes).is_err());
        assert!(restored
            .restore_cache_bytes(&bytes[..SESSION_CACHE_MAGIC.len() + 1])
            .is_err());
        let oversized = vec![0; MAX_SESSION_CACHE_BYTES + 1];
        assert!(restored.restore_cache_bytes(&oversized).is_err());
        assert_eq!(restored.value("count"), Some(&ConfigValue::Int(3)));
    }
}
