use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::depgraph::DeclId;
use crate::error::{Span, SparError};
use crate::resolver::SymbolTable;

use crate::recursion::MAX_CALL_DEPTH;

// ── Output types ──────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct PromiseHandle {
    id: u64,
    lifetime: std::sync::Arc<()>,
}

#[allow(dead_code)] // Constructed by compiled async runtime in Phase 5 Task 4.
impl PromiseHandle {
    pub(crate) fn new(id: u64) -> Self {
        Self {
            id,
            lifetime: std::sync::Arc::new(()),
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn lifetime(&self) -> std::sync::Weak<()> {
        std::sync::Arc::downgrade(&self.lifetime)
    }
}

impl PartialEq for PromiseHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for PromiseHandle {}

impl std::hash::Hash for PromiseHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl std::fmt::Debug for PromiseHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PromiseHandle(..)")
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ConfigValue {
    Str(String),
    Int(i64),
    UInt(u64),
    Fixed(crate::numeric::FixedValue),
    Float(f64),
    Bool(bool),
    List(Vec<ConfigValue>),
    Object(indexmap::IndexMap<String, ConfigValue>),
    Nominal(Box<ConfigNominal>),
    /// A first-class Spar `Map<K, V>` value crossing the evaluator/runtime
    /// module boundary. Unlike `Object`, keys retain their native Spar type.
    Map(Vec<(ConfigValue, ConfigValue)>),
    Option(Option<Box<ConfigValue>>),
    Result(Result<Box<ConfigValue>, Box<ConfigValue>>),
    #[serde(skip)]
    Shell(spar_command::ShellPlan),
    #[serde(skip)]
    ShellProgram(crate::runtime::ShellProgramValue),
    #[serde(skip)]
    Promise(PromiseHandle),
    Error {
        message: String,
        kind: String,
        code: i64,
        cause: Option<Box<ConfigValue>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NominalId {
    pub module: std::path::PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NominalKind {
    Struct,
    Enum(String),
}

#[derive(Clone, serde::Deserialize)]
pub struct ConfigNominal {
    pub identity: NominalId,
    pub kind: NominalKind,
    #[serde(default)]
    pub type_arguments: Vec<SparType>,
    #[serde(default)]
    pub private_fields: Vec<String>,
    #[serde(default)]
    pub private_owner_file: u32,
    pub value: ConfigValue,
}

impl PartialEq for ConfigNominal {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.kind == other.kind
            && self.type_arguments == other.type_arguments
            && self.value == other.value
    }
}

impl serde::Serialize for ConfigNominal {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::{Error as _, SerializeStruct as _};
        if !self.private_fields.is_empty() {
            return Err(S::Error::custom(
                "struct with private fields cannot be serialized",
            ));
        }
        let mut state = serializer.serialize_struct("ConfigNominal", 6)?;
        state.serialize_field("identity", &self.identity)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("type_arguments", &self.type_arguments)?;
        state.serialize_field("private_fields", &self.private_fields)?;
        state.serialize_field("private_owner_file", &self.private_owner_file)?;
        state.serialize_field("value", &self.value)?;
        state.end()
    }
}

impl std::fmt::Debug for ConfigNominal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut value = formatter.debug_struct("ConfigNominal");
        value
            .field("identity", &self.identity)
            .field("kind", &self.kind);
        if self.private_fields.is_empty() {
            value.field("value", &self.value);
        } else {
            value.field("value", &"<private fields redacted>");
        }
        value.finish()
    }
}

pub(crate) fn nominal_id(program: &Program, module: &std::path::Path, name: &str) -> NominalId {
    for item in &program.items {
        let origin = match item {
            TopLevelItem::Enum(decl) if decl.name == name => decl.origin.as_ref(),
            TopLevelItem::Struct(decl) if decl.name == name => decl.origin.as_ref(),
            _ => continue,
        };
        if let Some((path, original)) = origin {
            return NominalId {
                module: path.clone(),
                name: original.clone(),
            };
        }
        break;
    }
    NominalId {
        module: module.to_path_buf(),
        name: name.to_string(),
    }
}

pub(crate) fn private_fields_for(program: &Program, name: &str) -> Vec<String> {
    program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Struct(decl) if decl.name == name => Some(
                decl.items
                    .iter()
                    .filter_map(|item| match item {
                        ObjectItem::Field(field) if field.is_private => Some(field.name.clone()),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

pub(crate) fn private_owner_file_for(program: &Program, name: &str) -> u32 {
    program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Struct(decl) if decl.name == name => Some(decl.span.file),
            _ => None,
        })
        .unwrap_or(0)
}

pub(crate) fn private_nominal_access_allowed(
    identity: &NominalId,
    owner_file: u32,
    span: &Span,
) -> bool {
    if span.file == 0 {
        return owner_file == 0;
    }
    let Some(caller) = crate::source_map::lookup(span.file) else {
        return false;
    };
    let caller = std::path::PathBuf::from(caller.path);
    caller == identity.module
        || matches!(
            (caller.canonicalize(), identity.module.canonicalize()),
            (Ok(caller), Ok(owner)) if caller == owner
        )
}

impl ConfigValue {
    pub fn coerce_to_str(&self) -> String {
        match self {
            ConfigValue::Str(s) => s.clone(),
            ConfigValue::Int(n) => n.to_string(),
            ConfigValue::UInt(n) => n.to_string(),
            ConfigValue::Fixed(n) => n.display(),
            ConfigValue::Float(f) => f.to_string(),
            ConfigValue::Bool(b) => b.to_string(),
            ConfigValue::List(_) => unreachable!("lists cannot appear in string interpolation"),
            ConfigValue::Object(_) => {
                unreachable!("structs cannot appear in string interpolation")
            }
            ConfigValue::Nominal(nominal) => match &nominal.kind {
                NominalKind::Enum(variant) => variant.clone(),
                NominalKind::Struct => nominal.identity.name.clone(),
            },
            ConfigValue::Map(_) => {
                unreachable!("maps cannot appear in string interpolation")
            }
            ConfigValue::Option(Some(value)) => value.coerce_to_str(),
            ConfigValue::Option(None) => "None".into(),
            ConfigValue::Result(Ok(value)) => value.coerce_to_str(),
            ConfigValue::Result(Err(value)) => value.coerce_to_str(),
            ConfigValue::Shell(_) => {
                unreachable!("shell plans cannot appear in string interpolation")
            }
            ConfigValue::ShellProgram(_) => {
                unreachable!("shell programs cannot appear in string interpolation")
            }
            ConfigValue::Promise(_) => "<promise>".into(),
            ConfigValue::Error { message, .. } => message.clone(),
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            ConfigValue::Str(_) => "string",
            ConfigValue::Int(_) => "int",
            ConfigValue::UInt(_) => "u64",
            ConfigValue::Fixed(n) => n.kind().name(),
            ConfigValue::Float(_) => "float",
            ConfigValue::Bool(_) => "bool",
            ConfigValue::List(_) => "list",
            ConfigValue::Object(_) => "Record",
            ConfigValue::Nominal(_) => "nominal",
            ConfigValue::Map(_) => "Map",
            ConfigValue::Option(_) => "Option",
            ConfigValue::Result(_) => "Result",
            ConfigValue::Shell(_) => "shell",
            ConfigValue::ShellProgram(_) => "shell",
            ConfigValue::Promise(_) => "Promise",
            ConfigValue::Error { .. } => "error",
        }
    }
}

fn config_value_has_type(
    value: &ConfigValue,
    ty: &SparType,
    program: &Program,
    module: &std::path::Path,
) -> bool {
    match ty {
        SparType::Any => true,
        SparType::Str => matches!(value, ConfigValue::Str(_)),
        SparType::Int => matches!(value, ConfigValue::Int(_)),
        SparType::UInt => matches!(value, ConfigValue::UInt(_)),
        SparType::Fixed(kind) => {
            matches!(value, ConfigValue::Fixed(actual) if actual.kind() == *kind)
        }
        SparType::Float => matches!(value, ConfigValue::Float(_)),
        SparType::Bool => matches!(value, ConfigValue::Bool(_)),
        SparType::Named(name) if name == "Record" => matches!(value, ConfigValue::Object(_)),
        SparType::Named(name) => {
            matches!(value, ConfigValue::Nominal(nominal) if nominal.identity == nominal_id(program, module, name))
        }
        SparType::Union(members) => members
            .iter()
            .any(|member| config_value_has_type(value, member, program, module)),
        SparType::List(element) => match value {
            ConfigValue::List(items) => items
                .iter()
                .all(|item| config_value_has_type(item, element, program, module)),
            _ => false,
        },
        SparType::FixedList { element, length } => match (value, length.as_ref()) {
            (ConfigValue::List(items), FixedListLength::Resolved(expected)) => {
                items.len() == *expected
                    && items
                        .iter()
                        .all(|item| config_value_has_type(item, element, program, module))
            }
            _ => false,
        },
        SparType::Applied { name, arguments } if name == "Option" && arguments.len() == 1 => {
            match value {
                ConfigValue::Option(None) => true,
                ConfigValue::Option(Some(item)) => {
                    config_value_has_type(item, &arguments[0], program, module)
                }
                _ => false,
            }
        }
        SparType::Applied { name, arguments } if name == "Result" && arguments.len() == 2 => {
            match value {
                ConfigValue::Result(Ok(item)) => {
                    config_value_has_type(item, &arguments[0], program, module)
                }
                ConfigValue::Result(Err(item)) => {
                    config_value_has_type(item, &arguments[1], program, module)
                }
                _ => false,
            }
        }
        SparType::Applied { name, arguments } => matches!(value, ConfigValue::Nominal(nominal)
            if nominal.identity == nominal_id(program, module, name) && nominal.type_arguments == *arguments),
        _ => false,
    }
}

fn config_pattern_matches(
    value: &ConfigValue,
    pattern: &Pattern,
    bindings: &mut HashMap<String, ConfigValue>,
    program: &Program,
    module: &std::path::Path,
) -> bool {
    match pattern {
        Pattern::Wildcard(_) => true,
        Pattern::Literal(literal, _) => {
            let expected = match literal {
                PatternLiteral::Int(number) => ConfigValue::Int(*number),
                PatternLiteral::UInt(number) => ConfigValue::UInt(*number),
                PatternLiteral::FixedInt(kind, number) => {
                    let Some(number) =
                        crate::numeric::FixedValue::from_integer(*kind, i128::from(*number))
                    else {
                        return false;
                    };
                    ConfigValue::Fixed(number)
                }
                PatternLiteral::FixedFloat(number) => {
                    ConfigValue::Fixed(crate::numeric::FixedValue::F32(*number))
                }
                PatternLiteral::Float(number) => ConfigValue::Float(*number),
                PatternLiteral::Bool(boolean) => ConfigValue::Bool(*boolean),
                PatternLiteral::Str(text) => ConfigValue::Str(text.clone()),
            };
            value == &expected
        }
        Pattern::Variant {
            enum_name,
            variant,
            bindings: fields,
            ..
        } => {
            let ConfigValue::Nominal(nominal) = value else {
                return false;
            };
            if nominal.identity != nominal_id(program, module, enum_name)
                || nominal.kind != NominalKind::Enum(variant.clone())
            {
                return false;
            }
            fields.iter().all(|field| {
                let ConfigValue::Object(record) = &nominal.value else {
                    return false;
                };
                let Some(value) = record.get(&field.field) else {
                    return false;
                };
                bindings.insert(field.local.clone(), value.clone());
                true
            })
        }
        Pattern::OptionSome { binding, .. } => match value {
            ConfigValue::Option(Some(item)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**item).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::OptionNone(_) => matches!(value, ConfigValue::Option(None)),
        Pattern::ResultOk { binding, .. } => match value {
            ConfigValue::Result(Ok(item)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**item).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::ResultErr { binding, .. } => match value {
            ConfigValue::Result(Err(item)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**item).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::Type { ty, binding, .. } => {
            if !config_value_has_type(value, ty, program, module) {
                return false;
            }
            if let Some(name) = binding {
                bindings.insert(name.clone(), value.clone());
            }
            true
        }
        Pattern::Struct {
            type_name,
            bindings: fields,
            ..
        } => {
            let ConfigValue::Nominal(nominal) = value else {
                return false;
            };
            if nominal.identity != nominal_id(program, module, type_name)
                || nominal.kind != NominalKind::Struct
            {
                return false;
            }
            let ConfigValue::Object(record) = &nominal.value else {
                return false;
            };
            fields.iter().all(|field| {
                let Some(value) = record.get(&field.field) else {
                    return false;
                };
                bindings.insert(field.local.clone(), value.clone());
                true
            })
        }
    }
}

#[derive(Debug, Clone)]
pub struct EvalResult {
    pub globals: HashMap<String, ConfigValue>,
    pub structs: HashMap<Vec<String>, indexmap::IndexMap<String, ConfigValue>>,
    pub warnings: Vec<String>,
    pub(crate) interactive_value: Option<ConfigValue>,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingPromise {
    pub(crate) handle: PromiseHandle,
    pub(crate) import_alias: Option<String>,
    pub(crate) group: Option<String>,
    pub(crate) function: String,
    pub(crate) arguments: Vec<ConfigValue>,
}

// ── Internal error type ───────────────────────────────────────────────────────

#[derive(Debug)]
enum EvalErr {
    Return(ConfigValue),
    Break,
    Continue,
    Fatal {
        message: String,
        span: Span,
    },
    EnvVarMissing(String, Span),
    CyclicRef {
        name: String,
        span: Span,
    },
    DivisionByZero(Span),
    ImportRef {
        alias: String,
        symbol: String,
    },
    TypeMismatch {
        expected: &'static str,
        got: &'static str,
    },
    MaxCallDepth {
        name: String,
    },
    PathNotFound {
        path: String,
        span: Span,
    },
    Host {
        message: String,
    },
}

enum StatementFlow {
    Normal,
    Break,
    Continue,
    Return(ConfigValue),
}

impl StatementFlow {
    fn into_return(self) -> Option<ConfigValue> {
        match self {
            Self::Return(value) => Some(value),
            Self::Normal | Self::Break | Self::Continue => None,
        }
    }
}

impl EvalErr {
    /// Gives an error that has no source location the location of `span`.
    /// Errors that already point somewhere are left alone.
    fn located_at(self, span: &Span) -> EvalErr {
        let unlocated = match &self {
            EvalErr::Fatal { span, .. }
            | EvalErr::CyclicRef { span, .. }
            | EvalErr::DivisionByZero(span)
            | EvalErr::PathNotFound { span, .. } => span.line == 0,
            EvalErr::TypeMismatch { .. } | EvalErr::MaxCallDepth { .. } | EvalErr::Host { .. } => {
                true
            }
            EvalErr::Return(_) | EvalErr::Break | EvalErr::Continue => false,
            // Caught by the `??` fallback, and downgraded to a warning by
            // `push_eval_error`; both must keep seeing the original variant.
            EvalErr::ImportRef { .. } => false,
            EvalErr::EnvVarMissing(..) => false,
        };
        if !unlocated {
            return self;
        }
        match self {
            EvalErr::Fatal { message, .. } => EvalErr::Fatal {
                message,
                span: span.clone(),
            },
            EvalErr::CyclicRef { name, .. } => EvalErr::CyclicRef {
                name,
                span: span.clone(),
            },
            EvalErr::DivisionByZero(_) => EvalErr::DivisionByZero(span.clone()),
            EvalErr::PathNotFound { path, .. } => EvalErr::PathNotFound {
                path,
                span: span.clone(),
            },
            other => {
                let SparError::EvalError { message, .. } = other.into_kl_error() else {
                    unreachable!("into_kl_error always yields an EvalError");
                };
                EvalErr::Fatal {
                    message,
                    span: span.clone(),
                }
            }
        }
    }

    fn into_kl_error(self) -> SparError {
        match self {
            EvalErr::Return(_) => SparError::EvalError {
                message: "internal evaluator error: return escaped its function".into(),
                span: Span::dummy(),
            },
            EvalErr::Break | EvalErr::Continue => SparError::EvalError {
                message: "internal evaluator error: loop control escaped its loop".into(),
                span: Span::dummy(),
            },
            EvalErr::Fatal { message, span } => SparError::EvalError { message, span },
            EvalErr::CyclicRef { name, span } => SparError::EvalError {
                message: format!(
                    "cyclic reference: `{name}` depends on itself — \
                     check for circular var references"
                ),
                span,
            },
            EvalErr::DivisionByZero(span) => SparError::EvalError {
                message: "division by zero".into(),
                span,
            },
            EvalErr::EnvVarMissing(name, span) => SparError::EvalError {
                message: format!("env var `{name}` is not set and has no `??` fallback"),
                span,
            },
            EvalErr::ImportRef { alias, symbol } => SparError::EvalError {
                message: format!(
                    "cannot evaluate cross-file reference `{alias}::{symbol}` \
                     without loading the imported file — handled by the CLI"
                ),
                span: Span::dummy(),
            },
            EvalErr::PathNotFound { path, span } => SparError::EvalError {
                message: format!("undefined path: `{path}` does not refer to any known field"),
                span,
            },
            EvalErr::TypeMismatch { expected, got } => SparError::EvalError {
                message: format!("type mismatch: expected {expected}, got {got}"),
                span: Span::dummy(),
            },
            EvalErr::MaxCallDepth { name } => SparError::EvalError {
                message: format!(
                    "maximum call depth ({MAX_CALL_DEPTH}) exceeded in function '{name}'"
                ),
                span: Span::dummy(),
            },
            EvalErr::Host { message } => SparError::EvalError {
                message,
                span: Span::dummy(),
            },
        }
    }
}

type EvalResult_ = Result<ConfigValue, EvalErr>;

// ── Evaluator ─────────────────────────────────────────────────────────────────

/// Tracks the fields of the top-level struct currently being built, keyed
/// by full absolute path, as they're computed — so a reference to an
/// already-computed sibling (via its own name, or via `self::`) can be
/// resolved without re-entering `eval_struct_by_path` for a struct that's
/// already mid-evaluation (which would trip its cyclic-reference guard).
struct SelfFrame {
    top_name: String,
    fields: HashMap<Vec<String>, ConfigValue>,
}

#[derive(Clone)]
struct ImportedProgram {
    program: Program,
    symbols: SymbolTable,
    imports: HashMap<String, ImportedProgram>,
    base_dir: std::path::PathBuf,
    identity: std::path::PathBuf,
}

pub struct Evaluator {
    program: Program,
    module_identity: std::path::PathBuf,
    symbols: SymbolTable,
    call_depth: usize,
    shell_result_depth: usize,
    global_cache: HashMap<String, ConfigValue>,
    deferred_globals: HashSet<String>,
    struct_cache: HashMap<Vec<String>, indexmap::IndexMap<String, ConfigValue>>,
    evaluating: HashSet<String>,
    evaluating_structs: HashSet<Vec<String>>,
    /// Fields the current designated constructor may add to its partial `self`.
    constructor_fields: Option<HashSet<String>>,
    self_stack: Vec<SelfFrame>,
    errors: Vec<SparError>,
    warnings: Vec<String>,
    imported_programs: HashMap<String, ImportedProgram>,
    hosts: crate::host::HostRegistry,
    natives: crate::runtime::NativeRegistry,
    runtime_context: crate::runtime::RuntimeContext,
    effect_ledger: Option<crate::session::EffectLedger>,
    next_promise_id: u64,
    pending_promises: Vec<PendingPromise>,
}

fn pipe_stage_needs_runtime(stage: &Expr, symbols: &SymbolTable) -> bool {
    match stage {
        Expr::Grouped(_, _) | Expr::Closure { .. } => true,
        Expr::NamespaceRef(reference) if reference.segments.len() == 1 => {
            matches!(
                symbols.globals.get(&reference.segments[0]),
                Some(crate::resolver::GlobalEntry::Var {
                    ty: SparType::Function { .. },
                    ..
                })
            )
        }
        Expr::NamespaceRef(reference) => {
            let name = reference.segments.join("::");
            !symbols.imported_functions.contains_key(&name)
                && !symbols.overloads.contains_key(&name)
                && !matches!(reference.segments.as_slice(), [group, function]
                    if symbols.function_groups.get(group)
                        .is_some_and(|entry| entry.functions.contains_key(function)))
        }
        Expr::FnCall(call) => matches!(
            symbols.globals.get(&call.name),
            Some(crate::resolver::GlobalEntry::Var {
                ty: SparType::Function { .. },
                ..
            })
        ),
        Expr::Call { name, .. } => matches!(
            symbols.globals.get(name),
            Some(crate::resolver::GlobalEntry::Var {
                ty: SparType::Function { .. },
                ..
            })
        ),
        _ => true,
    }
}

fn called_function_has_runtime_pipe(
    name: &str,
    program: &Program,
    symbols: &SymbolTable,
    visiting: &mut HashSet<String>,
) -> bool {
    if !symbols.functions.contains_key(name) || !visiting.insert(name.to_string()) {
        return false;
    }
    let needs_runtime = program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Function(function) if function.name == name => Some(function),
            _ => None,
        })
        .is_some_and(|function| {
            function.params.iter().any(|param| {
                param
                    .default
                    .as_ref()
                    .is_some_and(|value| expr_has_runtime_pipe(value, program, symbols, visiting))
            }) || statements_have_runtime_pipe(&function.body.stmts, program, symbols, visiting)
        });
    visiting.remove(name);
    needs_runtime
}

fn struct_default_has_runtime_pipe(
    name: &str,
    program: &Program,
    symbols: &SymbolTable,
    visiting: &mut HashSet<String>,
) -> bool {
    let key = format!("struct:{name}");
    if !visiting.insert(key.clone()) {
        return false;
    }
    let needs_runtime = program
        .items
        .iter()
        .find_map(|item| match item {
            TopLevelItem::Struct(declaration) if declaration.name == name => Some(declaration),
            _ => None,
        })
        .is_some_and(|declaration| {
            object_has_runtime_pipe(&declaration.items, program, symbols, visiting)
        });
    visiting.remove(&key);
    needs_runtime
}

fn statements_have_runtime_pipe(
    statements: &[Statement],
    program: &Program,
    symbols: &SymbolTable,
    visiting: &mut HashSet<String>,
) -> bool {
    statements.iter().any(|statement| match statement {
        Statement::LocalVar(local) => {
            expr_has_runtime_pipe(&local.value, program, symbols, visiting)
        }
        Statement::TupleBinding { value, .. }
        | Statement::Assignment { value, .. }
        | Statement::FieldAssignment { value, .. }
        | Statement::Expression(value, _)
        | Statement::Return(ReturnValue::Expr(value), _) => {
            expr_has_runtime_pipe(value, program, symbols, visiting)
        }
        Statement::If(branch) => {
            expr_has_runtime_pipe(&branch.condition, program, symbols, visiting)
                || statements_have_runtime_pipe(&branch.then_stmts, program, symbols, visiting)
                || statements_have_runtime_pipe(&branch.else_stmts, program, symbols, visiting)
        }
        Statement::For(loop_) => {
            expr_has_runtime_pipe(&loop_.iterable, program, symbols, visiting)
                || statements_have_runtime_pipe(&loop_.body, program, symbols, visiting)
        }
        Statement::While(loop_) => {
            loop_.condition.as_ref().is_some_and(|condition| {
                expr_has_runtime_pipe(condition, program, symbols, visiting)
            }) || statements_have_runtime_pipe(&loop_.body, program, symbols, visiting)
        }
        Statement::Try(block) => {
            statements_have_runtime_pipe(&block.body, program, symbols, visiting)
                || statements_have_runtime_pipe(&block.handler, program, symbols, visiting)
        }
        Statement::Return(ReturnValue::Void, _) | Statement::Break(_) | Statement::Continue(_) => {
            false
        }
    })
}

fn object_has_runtime_pipe(
    items: &[ObjectItem],
    program: &Program,
    symbols: &SymbolTable,
    visiting: &mut HashSet<String>,
) -> bool {
    items.iter().any(|item| match item {
        ObjectItem::Field(field) => match &field.value {
            Some(FieldValue::Expr(value)) => {
                expr_has_runtime_pipe(value, program, symbols, visiting)
            }
            Some(FieldValue::Object(nested)) => {
                object_has_runtime_pipe(nested, program, symbols, visiting)
            }
            None => false,
        },
        ObjectItem::Spread(spread) => {
            expr_has_runtime_pipe(&spread.expr, program, symbols, visiting)
        }
        ObjectItem::MapEntry { key, value, .. } => {
            expr_has_runtime_pipe(key, program, symbols, visiting)
                || expr_has_runtime_pipe(value, program, symbols, visiting)
        }
    })
}

fn expr_has_runtime_pipe(
    expr: &Expr,
    program: &Program,
    symbols: &SymbolTable,
    visiting: &mut HashSet<String>,
) -> bool {
    match expr {
        Expr::StructuredPipe { input, stage, .. } => {
            pipe_stage_needs_runtime(stage, symbols)
                || expr_has_runtime_pipe(input, program, symbols, visiting)
                || expr_has_runtime_pipe(stage, program, symbols, visiting)
        }
        Expr::Grouped(inner, _)
        | Expr::TupleField { base: inner, .. }
        | Expr::Unary { operand: inner, .. }
        | Expr::Await { value: inner, .. }
        | Expr::Cast { value: inner, .. }
        | Expr::FieldAccess { base: inner, .. } => {
            expr_has_runtime_pipe(inner, program, symbols, visiting)
        }
        Expr::BinaryOp(operation) => {
            expr_has_runtime_pipe(&operation.lhs, program, symbols, visiting)
                || expr_has_runtime_pipe(&operation.rhs, program, symbols, visiting)
        }
        Expr::List(items, _) | Expr::Tuple(items, _) => items
            .iter()
            .any(|item| expr_has_runtime_pipe(item, program, symbols, visiting)),
        Expr::FnCall(call) => {
            called_function_has_runtime_pipe(&call.name, program, symbols, visiting)
                || struct_default_has_runtime_pipe(&call.name, program, symbols, visiting)
                || call.args.iter().any(|argument| {
                    expr_has_runtime_pipe(&argument.value, program, symbols, visiting)
                })
        }
        Expr::Call { name, args, .. } => {
            called_function_has_runtime_pipe(name, program, symbols, visiting)
                || struct_default_has_runtime_pipe(name, program, symbols, visiting)
                || args.iter().any(|argument| {
                    expr_has_runtime_pipe(&argument.value, program, symbols, visiting)
                })
        }
        Expr::MethodCall { .. } => {
            // Method dispatch is implemented by the compiled runtime. A
            // method in a global initializer must be deferred there too.
            true
        }
        Expr::Index { source, index, .. } => {
            expr_has_runtime_pipe(source, program, symbols, visiting)
                || expr_has_runtime_pipe(index, program, symbols, visiting)
        }
        Expr::Comprehension { source, body, .. } => {
            expr_has_runtime_pipe(source, program, symbols, visiting)
                || expr_has_runtime_pipe(body, program, symbols, visiting)
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            expr_has_runtime_pipe(scrutinee, program, symbols, visiting)
                || arms.iter().any(|arm| {
                    arm.guard.as_ref().is_some_and(|guard| {
                        expr_has_runtime_pipe(guard, program, symbols, visiting)
                    }) || expr_has_runtime_pipe(&arm.body, program, symbols, visiting)
                })
        }
        Expr::Object(items, _) => object_has_runtime_pipe(items, program, symbols, visiting),
        Expr::String(string) => string.parts.iter().any(|part| match part {
            StringPart::Expr(value) => expr_has_runtime_pipe(value, program, symbols, visiting),
            StringPart::Literal(_) => false,
        }),
        Expr::Scope {
            statements, tail, ..
        } => {
            statements_have_runtime_pipe(statements, program, symbols, visiting)
                || tail
                    .as_ref()
                    .is_some_and(|value| expr_has_runtime_pipe(value, program, symbols, visiting))
        }
        Expr::Literal(_)
        | Expr::NamespaceRef(_)
        | Expr::Closure { .. }
        | Expr::Shell(_)
        | Expr::ExecShell(_)
        | Expr::CommandSubstitution(_) => false,
    }
}

/// Globals requiring compiled values, followed by globals that read them.
/// Once runtime initialization starts, subsequent globals also run there so
/// their observable effects stay in declaration order.
pub(crate) fn runtime_initializer_order(program: &Program, symbols: &SymbolTable) -> Vec<String> {
    let evaluator = Evaluator::new(symbols.clone(), program.clone());
    let graph = evaluator.build_dep_graph();
    let mut deferred: HashSet<DeclId> = program
        .items
        .iter()
        .filter_map(|item| {
            let TopLevelItem::Var(declaration) = item else {
                return None;
            };
            let callable = matches!(
                symbols.globals.get(&declaration.name),
                Some(crate::resolver::GlobalEntry::Var {
                    ty: SparType::Function { .. },
                    ..
                })
            );
            (callable
                || declaration.value.as_ref().is_some_and(|value| {
                    expr_has_runtime_pipe(value, program, symbols, &mut HashSet::new())
                }))
            .then(|| DeclId::Global(declaration.name.clone()))
        })
        .collect();
    loop {
        let before = deferred.len();
        let first_runtime = program.items.iter().position(|item| {
            matches!(item, TopLevelItem::Var(declaration)
                if deferred.contains(&DeclId::Global(declaration.name.clone())))
        });
        if let Some(first_runtime) = first_runtime {
            for item in program.items.iter().skip(first_runtime) {
                if let TopLevelItem::Var(declaration) = item {
                    if declaration.is_const {
                        continue;
                    }
                    deferred.insert(DeclId::Global(declaration.name.clone()));
                }
            }
        }
        for (name, dependencies) in &graph {
            if dependencies
                .iter()
                .any(|dependency| deferred.contains(dependency))
            {
                deferred.insert(name.clone());
            }
        }
        if before == deferred.len() {
            break;
        }
    }
    let mut pending: Vec<String> = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Var(declaration)
                if deferred.contains(&DeclId::Global(declaration.name.clone())) =>
            {
                Some(declaration.name.clone())
            }
            _ => None,
        })
        .collect();
    let mut ordered = Vec::with_capacity(pending.len());
    let mut completed = HashSet::new();
    while !pending.is_empty() {
        let Some(index) = pending.iter().position(|name| {
            graph
                .get(&DeclId::Global(name.clone()))
                .is_none_or(|dependencies| {
                    dependencies.iter().all(|dependency| {
                        !matches!(dependency, DeclId::Global(_))
                            || !deferred.contains(dependency)
                            || completed.contains(dependency)
                    })
                })
        }) else {
            // Cycles are reported by the compiler's dependency check.
            break;
        };
        let name = pending.remove(index);
        completed.insert(DeclId::Global(name.clone()));
        ordered.push(name);
    }
    ordered
}

pub(crate) fn validate_runtime_initializer_forward_reads(
    program: &Program,
    symbols: &SymbolTable,
    order: &[String],
) -> Result<(), SparError> {
    let positions: HashMap<_, _> = program
        .items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| match item {
            TopLevelItem::Var(declaration) => Some((declaration.name.as_str(), index)),
            _ => None,
        })
        .collect();
    let graph = Evaluator::dependency_graph(program, symbols);
    for name in order {
        let Some(&position) = positions.get(name.as_str()) else {
            continue;
        };
        let Some(dependencies) = graph.get(&DeclId::Global(name.clone())) else {
            continue;
        };
        for dependency in dependencies {
            let DeclId::Global(target) = dependency else {
                continue;
            };
            if positions
                .get(target.as_str())
                .is_some_and(|&index| index > position)
                && matches!(
                    symbols.globals.get(target),
                    Some(crate::resolver::GlobalEntry::Var {
                        ty: SparType::Function { .. },
                        ..
                    })
                )
            {
                let span = program
                    .items
                    .iter()
                    .find_map(|item| match item {
                        TopLevelItem::Var(declaration) if declaration.name == *name => {
                            Some(declaration.span.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(Span::dummy);
                return Err(SparError::EvalError {
                    message: format!(
                        "global '{target}' is unavailable while initializing '{name}'; declare the callable first"
                    ),
                    span,
                });
            }
        }
    }
    Ok(())
}

fn build_imported_programs(
    loaded: &HashMap<String, crate::loader::LoadedImport>,
    _base_dir: &std::path::Path,
    hosts: &crate::host::HostRegistry,
    natives: &crate::runtime::NativeRegistry,
) -> Result<HashMap<String, ImportedProgram>, Vec<SparError>> {
    let mut visiting = Vec::new();
    let mut cache = HashMap::new();
    loaded
        .iter()
        .map(|(alias, import)| {
            // `resolved_path` is already the right file — a plain
            // filesystem join for an ordinary import, or a package
            // store/live path for an explicit package import — so
            // this never re-derives it from `base_dir`/`import.path`.
            load_imported_program(
                &import.resolved_path,
                import.locator.as_ref(),
                &import.module_root,
                &mut visiting,
                &mut cache,
                hosts,
                natives,
            )
            .map(|program| (alias.clone(), program))
        })
        .collect()
}

fn load_imported_program(
    path: &std::path::Path,
    locator: Option<&crate::package::ModuleLocator>,
    module_root: &std::path::Path,
    visiting: &mut Vec<std::path::PathBuf>,
    cache: &mut HashMap<std::path::PathBuf, ImportedProgram>,
    hosts: &crate::host::HostRegistry,
    natives: &crate::runtime::NativeRegistry,
) -> Result<ImportedProgram, Vec<SparError>> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(program) = cache.get(&canonical) {
        return Ok(program.clone());
    }
    if let Some(cycle) = crate::depgraph::find_cycle_in_stack(visiting, &canonical) {
        return Err(vec![SparError::ResolveError {
            message: format!(
                "import cycle detected during evaluation: {}",
                cycle
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ),
            hint: None,
            span: Span::dummy(),
        }]);
    }

    let source = crate::stdlib::read_module_source(path).map_err(|error| {
        vec![SparError::ResolveError {
            message: format!("cannot read import file '{}': {error}", path.display()),
            hint: None,
            span: Span::dummy(),
        }]
    })?;
    let file_id = crate::source_map::register(&path.display().to_string(), &source);
    let tokens = crate::lexer::Lexer::new(&source)
        .tokenize_file(file_id)
        .map_err(|error| {
            vec![SparError::ResolveError {
                message: format!("import file '{}' has a lex error: {error}", path.display()),
                hint: None,
                span: Span::dummy(),
            }]
        })?;
    let mut program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|error| {
            vec![SparError::ResolveError {
                message: format!(
                    "import file '{}' has a parse error: {error}",
                    path.display()
                ),
                hint: None,
                span: Span::dummy(),
            }]
        })?;
    if crate::stdlib::is_bundled_std_path(path) {
        crate::loader::mark_program_trusted_native(&mut program);
    }
    // Same builtin types the compiler gives every module (`Bytes`, ...), so
    // imported modules that mention them resolve on their own.
    crate::compiler::inject_exec_result_type(&mut program);
    let base_dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut expand_loader =
        crate::loader::ImportLoader::new(base_dir).with_module_root(module_root);
    let mut import_loader =
        crate::loader::ImportLoader::new(base_dir).with_module_root(module_root);
    if let Some(locator) = locator {
        expand_loader = expand_loader.with_locator(locator.clone());
        import_loader = import_loader.with_locator(locator.clone());
    }
    crate::loader::expand_imports(&mut program, &mut expand_loader)?;
    crate::compiler::expand_trait_defaults(&mut program);
    let loaded = crate::loader::collect_imports(&program, &mut import_loader)?;

    visiting.push(canonical.clone());
    let imports = loaded
        .iter()
        .map(|(alias, import)| {
            load_imported_program(
                &import.resolved_path,
                import.locator.as_ref(),
                &import.module_root,
                visiting,
                cache,
                hosts,
                natives,
            )
            .map(|program| (alias.clone(), program))
        })
        .collect::<Result<HashMap<_, _>, _>>();
    visiting.pop();
    let imports = imports?;
    let symbols = crate::resolver::Resolver::resolve_with_imports_hosts_and_natives(
        &program,
        &loaded,
        hosts.clone(),
        natives.clone(),
    )?;
    let imported = ImportedProgram {
        program,
        symbols,
        imports,
        base_dir: base_dir.to_path_buf(),
        identity: canonical.clone(),
    };
    cache.insert(canonical, imported.clone());
    Ok(imported)
}

impl Evaluator {
    fn named_value(&self, name: &str, kind: NominalKind, value: ConfigValue) -> ConfigValue {
        ConfigValue::Nominal(Box::new(ConfigNominal {
            identity: nominal_id(&self.program, &self.module_identity, name),
            kind,
            type_arguments: Vec::new(),
            private_fields: private_fields_for(&self.program, name),
            private_owner_file: private_owner_file_for(&self.program, name),
            value,
        }))
    }

    pub fn new(symbols: SymbolTable, program: Program) -> Self {
        Evaluator {
            program,
            module_identity: std::path::PathBuf::from("<source>"),
            symbols,
            call_depth: 0,
            shell_result_depth: 0,
            global_cache: HashMap::new(),
            deferred_globals: HashSet::new(),
            struct_cache: HashMap::new(),
            evaluating: HashSet::new(),
            evaluating_structs: HashSet::new(),
            constructor_fields: None,
            self_stack: Vec::new(),
            errors: Vec::new(),
            warnings: Vec::new(),
            imported_programs: HashMap::new(),
            hosts: crate::host::HostRegistry::default(),
            natives: crate::stdlib::native_registry(),
            runtime_context: crate::runtime::RuntimeContext::for_base_dir(std::path::Path::new(
                ".",
            )),
            effect_ledger: None,
            next_promise_id: 1,
            pending_promises: Vec::new(),
        }
    }

    pub(crate) fn with_module_identity(mut self, identity: std::path::PathBuf) -> Self {
        self.module_identity = identity;
        self
    }

    /// Registers native functions this evaluator's `ns::fn(...)` calls may
    /// dispatch to — chainable so existing `Evaluator::new(...)` callers
    /// are unaffected.
    pub fn with_hosts(mut self, hosts: crate::host::HostRegistry) -> Self {
        self.hosts = hosts;
        self
    }

    pub fn with_natives(mut self, natives: crate::runtime::NativeRegistry) -> Self {
        self.natives = natives;
        self
    }

    pub fn with_runtime_context(mut self, context: crate::runtime::RuntimeContext) -> Self {
        self.runtime_context = context;
        self
    }

    fn with_effect_ledger(mut self, effect_ledger: Option<crate::session::EffectLedger>) -> Self {
        self.effect_ledger = effect_ledger;
        self
    }

    fn with_deferred_globals(mut self, names: HashSet<String>) -> Self {
        self.deferred_globals = names;
        self
    }

    pub fn evaluate_with_imports(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
    ) -> Result<EvalResult, Vec<SparError>> {
        Self::evaluate_with_imports_and_base(
            program,
            symbols,
            loaded,
            std::path::Path::new("."),
            crate::host::HostRegistry::default(),
        )
    }

    pub fn evaluate_with_imports_and_base(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        hosts: crate::host::HostRegistry,
    ) -> Result<EvalResult, Vec<SparError>> {
        Self::evaluate_with_imports_base_and_effects(
            program, symbols, loaded, base_dir, hosts, None,
        )
    }

    pub(crate) fn evaluate_with_imports_base_and_effects(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        hosts: crate::host::HostRegistry,
        effect_ledger: Option<crate::session::EffectLedger>,
    ) -> Result<EvalResult, Vec<SparError>> {
        Self::evaluate_with_imports_base_effects_and_natives(
            program,
            symbols,
            loaded,
            base_dir,
            hosts,
            crate::stdlib::native_registry(),
            effect_ledger,
        )
    }

    pub(crate) fn evaluate_with_imports_base_effects_and_natives(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        hosts: crate::host::HostRegistry,
        natives: crate::runtime::NativeRegistry,
        effect_ledger: Option<crate::session::EffectLedger>,
    ) -> Result<EvalResult, Vec<SparError>> {
        Self::evaluate_with_imports_base_effects_natives_and_context(
            program,
            symbols,
            loaded,
            base_dir,
            hosts,
            natives,
            effect_ledger,
            Self::runtime_context_for_program(program, base_dir)?,
        )
    }

    /// Runtime context for the main program: starts from the host
    /// environment and overlays the file's `#![LoadEnv]` dotenv values. A
    /// variable the dotenv file declares wins over the host environment;
    /// the host environment only fills in keys the file doesn't mention.
    pub(crate) fn runtime_context_for_program(
        program: &Program,
        base_dir: &std::path::Path,
    ) -> Result<crate::runtime::RuntimeContext, Vec<SparError>> {
        let mut context = crate::runtime::RuntimeContext::for_base_dir(base_dir);
        if program.no_env {
            context.replace_environment(std::iter::empty());
        }
        if let Some(path) = &program.load_env {
            let values =
                crate::dotenv::load_relative(base_dir, path).map_err(|error| vec![error])?;
            for (key, value) in values {
                context.env_set(key, value);
            }
        }
        Ok(context)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate_with_imports_base_effects_natives_and_context(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        hosts: crate::host::HostRegistry,
        natives: crate::runtime::NativeRegistry,
        effect_ledger: Option<crate::session::EffectLedger>,
        runtime_context: crate::runtime::RuntimeContext,
    ) -> Result<EvalResult, Vec<SparError>> {
        let imported = build_imported_programs(loaded, base_dir, &hosts, &natives)?;
        let mut ev = Evaluator::new(symbols.clone(), program.clone())
            .with_hosts(hosts)
            .with_natives(natives)
            .with_runtime_context(runtime_context)
            .with_effect_ledger(effect_ledger);
        ev.imported_programs = imported;
        let result = ev.run();
        match result {
            Ok(r) => Ok(r),
            Err(first_err) => {
                let mut errs = vec![first_err];
                errs.extend(std::mem::take(&mut ev.errors));
                Err(errs)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate_for_runtime(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        module_identity: &std::path::Path,
        hosts: crate::host::HostRegistry,
        natives: crate::runtime::NativeRegistry,
        effect_ledger: Option<crate::session::EffectLedger>,
        initial_globals: Option<&HashMap<String, ConfigValue>>,
    ) -> Result<(EvalResult, Vec<PendingPromise>), Vec<SparError>> {
        let imported = build_imported_programs(loaded, base_dir, &hosts, &natives)?;
        let mut evaluator = Evaluator::new(symbols.clone(), program.clone())
            .with_module_identity(module_identity.to_path_buf())
            .with_hosts(hosts)
            .with_natives(natives)
            .with_runtime_context(Self::runtime_context_for_program(program, base_dir)?)
            .with_effect_ledger(effect_ledger)
            .with_deferred_globals(
                runtime_initializer_order(program, symbols)
                    .into_iter()
                    .collect(),
            );
        evaluator.imported_programs = imported;
        if let Some(initial_globals) = initial_globals {
            evaluator.global_cache.extend(initial_globals.clone());
        }
        match evaluator.run() {
            Ok(result) => Ok((result, evaluator.pending_promises)),
            Err(first_error) => {
                let mut errors = vec![first_error];
                errors.extend(std::mem::take(&mut evaluator.errors));
                Err(errors)
            }
        }
    }

    pub fn evaluate(
        program: &Program,
        symbols: &SymbolTable,
    ) -> Result<EvalResult, Vec<SparError>> {
        let mut ev = Evaluator::new(symbols.clone(), program.clone());
        let result = ev.run();
        match result {
            Ok(r) => Ok(r),
            Err(first_err) => {
                let mut errs = vec![first_err];
                errs.extend(std::mem::take(&mut ev.errors));
                Err(errs)
            }
        }
    }

    /// Evaluate a single expression against an already-computed evaluation
    /// result (globals + structs) — used by `task_lowering` to resolve
    /// ordinary Spar values referenced from task metadata and shell
    /// interpolation, and by the `spar` binary at task-run time to
    /// evaluate a `TemplatePart::Expr` (a `${...}` interpolation that
    /// mixes a task parameter with other values, e.g. a function call).
    /// Reuses `eval_expr` so scalar coercion, `env()`/`str()` calls, and
    /// field access behave identically to normal Spar value evaluation.
    /// `local_scope` lets a caller supply already-known local bindings —
    /// empty for plain `task_lowering` metadata, or the task's bound
    /// parameter values (coerced to `ConfigValue`) when rendering a
    /// `TemplatePart::Expr`.
    pub fn eval_standalone(
        program: &Program,
        symbols: &SymbolTable,
        result: &EvalResult,
        expr: &Expr,
        local_scope: &HashMap<String, ConfigValue>,
    ) -> Result<ConfigValue, SparError> {
        Self::eval_standalone_with_environment(
            program,
            symbols,
            result,
            expr,
            local_scope,
            &std::collections::BTreeMap::new(),
        )
    }

    /// Like `eval_standalone`, but overlays `environment` (a task's
    /// `#![LoadEnv]` values and `env:` entries) on the host environment the
    /// evaluator's runtime context starts with, so `std/env` functions and
    /// `$NAME` expansion see the same variables the task's commands do.
    pub fn eval_standalone_with_environment(
        program: &Program,
        symbols: &SymbolTable,
        result: &EvalResult,
        expr: &Expr,
        local_scope: &HashMap<String, ConfigValue>,
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Result<ConfigValue, SparError> {
        Self::eval_task_block(program, symbols, result, expr, local_scope, environment)
            .map(|(value, _)| value)
    }

    /// Evaluates a task's native `run { }` block to its shell plan, also
    /// returning the exit code the block requested through `exit(code: N)`,
    /// if it did.
    pub fn eval_task_block(
        program: &Program,
        symbols: &SymbolTable,
        result: &EvalResult,
        expr: &Expr,
        local_scope: &HashMap<String, ConfigValue>,
        environment: &std::collections::BTreeMap<String, String>,
    ) -> Result<(ConfigValue, Option<i32>), SparError> {
        let mut ev = Evaluator::new(symbols.clone(), program.clone());
        ev.global_cache = result.globals.clone();
        ev.struct_cache = result.structs.clone();
        if program.no_env {
            ev.runtime_context.replace_environment(std::iter::empty());
        }
        for (key, value) in environment {
            ev.runtime_context.env_set(key.clone(), value.clone());
        }
        let value = ev
            .eval_expr(expr, &mut local_scope.clone())
            .map_err(EvalErr::into_kl_error)?;
        Ok((value, ev.runtime_context.requested_exit()))
    }

    pub fn run(&mut self) -> Result<EvalResult, SparError> {
        let graph = self.build_dep_graph();
        let order = crate::depgraph::topological_sort(&graph).map_err(|cycle| {
            let names: Vec<_> = cycle
                .iter()
                .map(|d| match d {
                    DeclId::Global(n) | DeclId::Struct(n) => n.clone(),
                })
                .collect();
            SparError::EvalError {
                message: format!("cyclic dependency detected: {:?}", names),
                span: Span::dummy(),
            }
        })?;

        for decl_id in &order {
            match decl_id {
                DeclId::Global(name) => {
                    self.eval_global(name);
                }
                DeclId::Struct(_) => {}
            }
        }

        let statements: Vec<Statement> = self
            .program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Statement(statement) => Some(statement.clone()),
                _ => None,
            })
            .collect();
        let mut interactive_value = None;
        if !statements.is_empty() {
            let mut module_scope = HashMap::new();
            for statement in &statements {
                match statement {
                    Statement::Expression(expression, _) => {
                        match self.eval_expr(expression, &mut module_scope) {
                            Ok(value) => interactive_value = Some(value),
                            Err(error) => {
                                self.push_eval_error(error);
                                break;
                            }
                        }
                    }
                    other => {
                        interactive_value = None;
                        if let Err(error) =
                            self.eval_func_stmts(std::slice::from_ref(other), &mut module_scope)
                        {
                            self.push_eval_error(error);
                            break;
                        }
                    }
                }
            }
        }

        if self.errors.is_empty() {
            Ok(EvalResult {
                globals: self.global_cache.clone(),
                structs: self.struct_cache.clone(),
                warnings: self.warnings.clone(),
                interactive_value,
            })
        } else {
            Err(self.errors.remove(0))
        }
    }

    /// Calls a declared, zero-argument top-level function by name and
    /// returns its result. Used by Execute mode to invoke `main` after
    /// `run()` has already performed module initialization — never call
    /// this before `run()`, or `main` would see an uninitialized module.
    pub fn call_entry(&mut self, name: &str) -> Result<ConfigValue, SparError> {
        let func_decl = self
            .program
            .items
            .iter()
            .find_map(|item| match item {
                TopLevelItem::Function(f) if f.name == name => Some(f.clone()),
                _ => None,
            })
            .ok_or_else(|| SparError::EvalError {
                message: format!("no zero-argument function named '{name}' to execute"),
                span: Span::dummy(),
            })?;
        let mut local_scope = HashMap::new();
        self.eval_declared_function_body(&func_decl, &mut local_scope)
            .map(|flow| flow.into_return().unwrap_or(ConfigValue::Int(0)))
            .map_err(EvalErr::into_kl_error)
    }

    /// Runs module initialization exactly once, then calls `entry_name` (a
    /// declared zero-argument top-level function — Execute mode's `main`).
    /// Returns the module's `EvalResult` alongside the entry call's value.
    pub fn evaluate_and_call_entry_with_imports_and_base(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        entry_name: &str,
        hosts: crate::host::HostRegistry,
    ) -> Result<(EvalResult, ConfigValue), Vec<SparError>> {
        Self::evaluate_and_call_entry_with_imports_base_and_effects(
            program, symbols, loaded, base_dir, entry_name, hosts, None,
        )
    }

    pub(crate) fn evaluate_and_call_entry_with_imports_base_and_effects(
        program: &Program,
        symbols: &SymbolTable,
        loaded: &std::collections::HashMap<String, crate::loader::LoadedImport>,
        base_dir: &std::path::Path,
        entry_name: &str,
        hosts: crate::host::HostRegistry,
        effect_ledger: Option<crate::session::EffectLedger>,
    ) -> Result<(EvalResult, ConfigValue), Vec<SparError>> {
        let natives = crate::stdlib::native_registry();
        let imported = build_imported_programs(loaded, base_dir, &hosts, &natives)?;
        let mut ev = Evaluator::new(symbols.clone(), program.clone())
            .with_hosts(hosts)
            .with_natives(natives)
            .with_runtime_context(Self::runtime_context_for_program(program, base_dir)?)
            .with_effect_ledger(effect_ledger);
        ev.imported_programs = imported;
        match ev.run() {
            Ok(eval_result) => {
                let entry_result = ev.call_entry(entry_name).map_err(|e| vec![e])?;
                Ok((eval_result, entry_result))
            }
            Err(first_err) => {
                let mut errs = vec![first_err];
                errs.extend(std::mem::take(&mut ev.errors));
                Err(errs)
            }
        }
    }

    fn push_eval_error(&mut self, e: EvalErr) {
        match e {
            EvalErr::ImportRef { alias, symbol } => {
                self.warnings.push(format!(
                    "cross-file reference `{alias}::{symbol}` was not evaluated — \
                     run via `spar` CLI for full multi-file evaluation"
                ));
            }
            other => self.errors.push(other.into_kl_error()),
        }
    }

    fn absorb_diagnostics(&mut self, sub: &mut Evaluator) {
        self.errors.append(&mut sub.errors);
        self.warnings.append(&mut sub.warnings);
    }
}

// ── Dependency graph ──────────────────────────────────────────────────────────

impl Evaluator {
    pub(crate) fn dependency_graph(
        program: &Program,
        symbols: &SymbolTable,
    ) -> crate::depgraph::DepGraph {
        Self::new(symbols.clone(), program.clone()).build_dep_graph()
    }

    pub(crate) fn check_dependency_cycles(
        program: &Program,
        symbols: &SymbolTable,
    ) -> Result<(), SparError> {
        let graph = Self::dependency_graph(program, symbols);
        crate::depgraph::topological_sort(&graph)
            .map(|_| ())
            .map_err(|cycle| {
                let mut names: Vec<_> = cycle
                    .into_iter()
                    .map(|id| match id {
                        DeclId::Global(name) | DeclId::Struct(name) => name,
                    })
                    .collect();
                names.sort();
                let span = program
                    .items
                    .iter()
                    .find_map(|item| match item {
                        TopLevelItem::Var(declaration) if names.contains(&declaration.name) => {
                            Some(declaration.span.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(Span::dummy);
                SparError::EvalError {
                    message: format!("cyclic dependency detected: {}", names.join(", ")),
                    span,
                }
            })
    }

    fn build_dep_graph(&self) -> crate::depgraph::DepGraph {
        use crate::depgraph::DepGraph;
        let mut graph: DepGraph = HashMap::new();

        for item in &self.program.items {
            match item {
                TopLevelItem::Var(v) => {
                    let node = DeclId::Global(v.name.clone());
                    let mut deps = HashSet::new();
                    if let Some(expr) = &v.value {
                        self.collect_expr_deps(expr, &mut deps);
                    }
                    graph.insert(node, deps);
                }
                TopLevelItem::Struct(s) => {
                    let top_name = s.name.clone();
                    let node = DeclId::Struct(top_name.clone());
                    let mut deps = HashSet::new();
                    self.collect_items_deps(&s.items, &mut deps);
                    // A struct referencing its own name is not a real
                    // cross-decl dependency — intra-struct ordering is
                    // handled during evaluation itself (see Task 2/4),
                    // and topological_sort treats any self-loop as an
                    // unresolvable cycle.
                    deps.remove(&DeclId::Struct(top_name));
                    graph.entry(node).or_default().extend(deps);
                }
                TopLevelItem::Dynamic(d) => {
                    let node = DeclId::Global(d.name.clone());
                    graph.insert(node, HashSet::new());
                }
                _ => {}
            }
        }
        graph
    }

    /// Recurses into `FieldValue::Object` at any depth — a spread or expr
    /// reference nested inside a field's own `{ ... }` body (not just a
    /// struct's own top-level items) still needs a dependency edge, same
    /// as a top-level one.
    fn collect_items_deps(&self, items: &[ObjectItem], deps: &mut HashSet<DeclId>) {
        for item in items {
            match item {
                ObjectItem::Field(f) => match &f.value {
                    Some(FieldValue::Expr(e)) => self.collect_expr_deps(e, deps),
                    Some(FieldValue::Object(sub)) => self.collect_items_deps(sub, deps),
                    None => {}
                },
                ObjectItem::Spread(sp) => {
                    self.collect_expr_deps(&sp.expr, deps);
                }
                ObjectItem::MapEntry { key, value, .. } => {
                    self.collect_expr_deps(key, deps);
                    self.collect_expr_deps(value, deps);
                }
            }
        }
    }

    fn collect_expr_deps(&self, expr: &Expr, deps: &mut HashSet<DeclId>) {
        match expr {
            Expr::Scope {
                statements, tail, ..
            } => {
                for statement in statements {
                    match statement {
                        Statement::LocalVar(local) => self.collect_expr_deps(&local.value, deps),
                        Statement::TupleBinding { value, .. }
                        | Statement::Assignment { value, .. }
                        | Statement::FieldAssignment { value, .. }
                        | Statement::Expression(value, _)
                        | Statement::Return(ReturnValue::Expr(value), _) => {
                            self.collect_expr_deps(value, deps)
                        }
                        _ => {}
                    }
                }
                if let Some(tail) = tail {
                    self.collect_expr_deps(tail, deps);
                }
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.collect_expr_deps(scrutinee, deps);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.collect_expr_deps(guard, deps);
                    }
                    self.collect_expr_deps(&arm.body, deps);
                }
            }
            Expr::Object(items, _) => self.collect_items_deps(items, deps),
            // A closure body runs when invoked, not while the global is initialized.
            Expr::Closure { .. } => {}
            Expr::NamespaceRef(nr) => {
                if let Some(top) = nr.segments.first() {
                    if self.symbols.globals.contains_key(top.as_str()) {
                        deps.insert(DeclId::Global(top.clone()));
                    } else if self.symbols.structs.keys().any(|k| k.first() == Some(top)) {
                        deps.insert(DeclId::Struct(top.clone()));
                    }
                }
            }
            Expr::Call { name, args, .. } => {
                for arg in args {
                    self.collect_expr_deps(&arg.value, deps);
                }
                if let Some(fe) = self.symbols.functions.get(name) {
                    deps.extend(fe.closure_deps.clone());
                }
            }
            Expr::BinaryOp(b) => {
                self.collect_expr_deps(&b.lhs, deps);
                self.collect_expr_deps(&b.rhs, deps);
            }
            Expr::Unary { operand, .. } => self.collect_expr_deps(operand, deps),
            Expr::Await { value, .. } | Expr::Cast { value, .. } => {
                self.collect_expr_deps(value, deps)
            }
            Expr::Comprehension { source, body, .. } => {
                self.collect_expr_deps(source, deps);
                self.collect_expr_deps(body, deps);
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.collect_expr_deps(item, deps);
                }
            }
            Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
                self.collect_expr_deps(inner, deps)
            }
            Expr::FnCall(fc) => {
                for arg in &fc.args {
                    self.collect_expr_deps(&arg.value, deps);
                }
            }
            Expr::String(s) => {
                for part in &s.parts {
                    if let StringPart::Expr(e) = part {
                        self.collect_expr_deps(e, deps);
                    }
                }
            }
            Expr::Index { source, index, .. } => {
                self.collect_expr_deps(source, deps);
                self.collect_expr_deps(index, deps);
            }
            Expr::MethodCall { receiver, args, .. } => {
                self.collect_expr_deps(receiver, deps);
                for argument in args {
                    self.collect_expr_deps(&argument.value, deps);
                }
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.collect_expr_deps(input, deps);
                self.collect_expr_deps(stage, deps);
            }
            Expr::FieldAccess { base, .. } => self.collect_expr_deps(base, deps),
            Expr::Shell(_)
            | Expr::ExecShell(_)
            | Expr::CommandSubstitution(_)
            | Expr::Literal(_) => {}
        }
    }
}

// ── Global evaluation ─────────────────────────────────────────────────────────

impl Evaluator {
    /// Why `eval_global` gave nothing for `name`: a real cycle, a name that was
    /// never declared, or a declaration whose own evaluation already failed.
    fn unresolved_global(&self, name: &str, span: &Span) -> EvalErr {
        if self.evaluating.contains(name) {
            return EvalErr::CyclicRef {
                name: name.to_string(),
                span: span.clone(),
            };
        }
        let declared = self.symbols.globals.contains_key(name)
            || self.program.items.iter().any(|item| match item {
                TopLevelItem::Var(decl) => decl.name == name,
                TopLevelItem::Dynamic(decl) => decl.name == name,
                _ => false,
            });
        let message = if declared {
            format!("`{name}` could not be evaluated (see the error above)")
        } else {
            format!("undefined reference: `{name}` is not declared in the global scope")
        };
        EvalErr::Fatal {
            message,
            span: span.clone(),
        }
    }

    fn eval_global(&mut self, name: &str) -> Option<ConfigValue> {
        if self.deferred_globals.contains(name) {
            return None;
        }
        if let Some(cached) = self.global_cache.get(name) {
            return Some(cached.clone());
        }
        if self.evaluating.contains(name) {
            self.errors.push(SparError::EvalError {
                message: format!(
                    "cyclic reference: `{name}` depends on itself — \
                     check for circular var references"
                ),
                span: Span::dummy(),
            });
            return None;
        }

        let (expr, declared_type, is_const) =
            self.program.items.iter().find_map(|item| match item {
                TopLevelItem::Var(d) if d.name == name => d.value.clone().map(|expr| {
                    let ty = self
                        .symbols
                        .globals
                        .get(name)
                        .and_then(|entry| match entry {
                            crate::resolver::GlobalEntry::Var { ty, .. } => Some(ty.clone()),
                            crate::resolver::GlobalEntry::Dynamic { .. } => None,
                        });
                    (expr, ty, d.is_const)
                }),
                TopLevelItem::Dynamic(d) if d.name == name => {
                    d.value.clone().map(|expr| (expr, None, false))
                }
                _ => None,
            })?;

        // Callable globals are initialized by the compiled runtime. ConfigValue
        // cannot represent captures, functions, or other runtime-only values.
        if matches!(declared_type, Some(SparType::Function { .. })) {
            return None;
        }

        self.evaluating.insert(name.to_string());
        let result = if is_const {
            self.symbols
                .constants
                .get(name)
                .cloned()
                .ok_or_else(|| EvalErr::Fatal {
                    message: format!("compiled constant '{name}' is unavailable"),
                    span: expr.span().cloned().unwrap_or_else(Span::dummy),
                })
        } else {
            self.eval_expr(&expr, &mut HashMap::new())
        };
        self.evaluating.remove(name);

        match result {
            Ok(val) => {
                let val = match (declared_type, val) {
                    (Some(SparType::UInt), ConfigValue::Int(value)) if value >= 0 => {
                        ConfigValue::UInt(value as u64)
                    }
                    (Some(SparType::Fixed(kind)), ConfigValue::Int(value)) if kind.is_integer() => {
                        match crate::numeric::FixedValue::from_integer(kind, i128::from(value)) {
                            Some(value) => ConfigValue::Fixed(value),
                            None => {
                                self.errors.push(SparError::EvalError {
                                    message: format!(
                                        "integer literal is out of range for {}",
                                        kind.name()
                                    ),
                                    span: Span::dummy(),
                                });
                                return None;
                            }
                        }
                    }
                    (
                        Some(SparType::Fixed(crate::numeric::FixedKind::F32)),
                        ConfigValue::Float(value),
                    ) => ConfigValue::Fixed(crate::numeric::FixedValue::from_float(value)),
                    (_, val) => val,
                };
                self.global_cache.insert(name.to_string(), val.clone());
                Some(val)
            }
            Err(e) => {
                self.push_eval_error(e);
                None
            }
        }
    }
}

// ── Struct evaluation ─────────────────────────────────────────────────────────

impl Evaluator {
    fn eval_struct_by_path(
        &mut self,
        path: &[String],
    ) -> Option<indexmap::IndexMap<String, ConfigValue>> {
        let path_vec = path.to_vec();
        if let Some(cached) = self.struct_cache.get(&path_vec) {
            return Some(cached.clone());
        }
        if self.evaluating_structs.contains(&path_vec) {
            self.errors.push(SparError::EvalError {
                message: format!(
                    "cyclic struct reference: `{}` spreads into itself",
                    path_vec.join(".")
                ),
                span: Span::dummy(),
            });
            return None;
        }

        let decl = self.program.items.iter().find_map(|item| {
            if let TopLevelItem::Struct(d) = item {
                if path_vec.len() == 1 && d.name == path_vec[0] {
                    Some(d.clone())
                } else {
                    None
                }
            } else {
                None
            }
        });

        let decl = decl?;

        self.evaluating_structs.insert(path_vec.clone());
        self.self_stack.push(SelfFrame {
            top_name: path_vec[0].clone(),
            fields: HashMap::new(),
        });
        let fields = self.eval_struct_decl(&decl);
        self.self_stack.pop();
        self.evaluating_structs.remove(&path_vec);

        self.struct_cache.insert(path_vec, fields.clone());
        Some(fields)
    }

    fn eval_struct_decl(&mut self, decl: &StructDecl) -> indexmap::IndexMap<String, ConfigValue> {
        self.eval_struct_fields(
            &decl.items,
            std::slice::from_ref(&decl.name),
            &mut HashMap::new(),
        )
    }

    fn eval_struct_fields(
        &mut self,
        items: &[ObjectItem],
        parent_path: &[String],
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> indexmap::IndexMap<String, ConfigValue> {
        let mut result = indexmap::IndexMap::new();

        for item in items {
            match item {
                ObjectItem::Spread(spread) => {
                    if let Some(fields) = self.eval_spread(&spread.expr, local_scope) {
                        for (name, value) in fields {
                            result.entry(name).or_insert(value);
                        }
                    }
                }
                ObjectItem::Field(field) => {
                    let Some(value) = &field.value else {
                        continue;
                    };
                    let evaluated = match value {
                        FieldValue::Expr(expression) => self.eval_expr(expression, local_scope),
                        // The parser no longer produces this variant. Keep it only
                        // for compiler-synthesized values until FieldValue itself is
                        // collapsed to Expr in the AST cleanup.
                        FieldValue::Object(items) => Ok(ConfigValue::Object(
                            self.eval_object_items(items, local_scope),
                        )),
                    };
                    match evaluated {
                        Ok(value) => {
                            let field_path =
                                [parent_path, std::slice::from_ref(&field.name)].concat();
                            if let Some(frame) = self.self_stack.last_mut() {
                                frame.fields.insert(field_path, value.clone());
                            }
                            result.insert(field.name.clone(), value);
                        }
                        Err(error) => self.push_eval_error(error),
                    }
                }
                ObjectItem::MapEntry { .. } => {}
            }
        }

        result
    }

    fn eval_object_items(
        &mut self,
        items: &[ObjectItem],
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> indexmap::IndexMap<String, ConfigValue> {
        let mut result = indexmap::IndexMap::new();
        for item in items {
            match item {
                ObjectItem::Spread(spread) => {
                    if let Some(fields) = self.eval_spread(&spread.expr, local_scope) {
                        for (name, value) in fields {
                            result.entry(name).or_insert(value);
                        }
                    }
                }
                ObjectItem::Field(field) => {
                    let Some(value) = &field.value else {
                        continue;
                    };
                    let evaluated = match value {
                        FieldValue::Expr(expression) => self.eval_expr(expression, local_scope),
                        FieldValue::Object(items) => Ok(ConfigValue::Object(
                            self.eval_object_items(items, local_scope),
                        )),
                    };
                    match evaluated {
                        Ok(value) => {
                            result.insert(field.name.clone(), value);
                        }
                        Err(error) => self.push_eval_error(error),
                    }
                }
                ObjectItem::MapEntry { .. } => {}
            }
        }
        result
    }

    fn eval_spread(
        &mut self,
        expr: &Expr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Option<indexmap::IndexMap<String, ConfigValue>> {
        match self.eval_expr(expr, local_scope) {
            Ok(ConfigValue::Object(fields)) => Some(fields),
            Ok(ConfigValue::Nominal(nominal)) if matches!(nominal.kind, NominalKind::Struct) => {
                let spread_span = expr.span().cloned().unwrap_or_else(Span::dummy);
                if !nominal.private_fields.is_empty()
                    && !private_nominal_access_allowed(
                        &nominal.identity,
                        nominal.private_owner_file,
                        &spread_span,
                    )
                {
                    self.push_eval_error(EvalErr::Fatal {
                        message: "private struct fields cannot be spread outside their module"
                            .into(),
                        span: spread_span,
                    });
                    return None;
                }
                match nominal.value {
                    ConfigValue::Object(fields) => Some(fields),
                    _ => unreachable!("struct nominal value must contain fields"),
                }
            }
            Ok(value) => {
                self.push_eval_error(EvalErr::TypeMismatch {
                    expected: "Record/struct",
                    got: value.type_name(),
                });
                None
            }
            Err(error) => {
                self.push_eval_error(error);
                None
            }
        }
    }

    fn eval_index(
        &mut self,
        source: &Expr,
        index: &Expr,
        span: &Span,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        let source_val = self.eval_expr(source, local_scope)?;
        let index_val = self.eval_expr(index, local_scope)?;
        match (source_val, index_val) {
            (ConfigValue::List(items), ConfigValue::Int(i)) => {
                if i < 0 || i as usize >= items.len() {
                    Err(EvalErr::CyclicRef {
                        name: format!(
                            "index {} out of bounds for list of length {}",
                            i,
                            items.len()
                        ),
                        span: span.clone(),
                    })
                } else {
                    Ok(items[i as usize].clone())
                }
            }
            (ConfigValue::Object(mut fields), ConfigValue::Int(i)) => {
                let Some(ConfigValue::List(items)) = fields.shift_remove("values") else {
                    return Err(EvalErr::TypeMismatch {
                        expected: "list or Bytes",
                        got: "Record",
                    });
                };
                if i < 0 || i as usize >= items.len() {
                    Err(EvalErr::CyclicRef {
                        name: format!(
                            "index {} out of bounds for Bytes of length {}",
                            i,
                            items.len()
                        ),
                        span: span.clone(),
                    })
                } else {
                    Ok(items[i as usize].clone())
                }
            }
            (_, iv) => Err(EvalErr::TypeMismatch {
                expected: "list[int]",
                got: iv.type_name(),
            }),
        }
    }
}

// ── Expression evaluation ─────────────────────────────────────────────────────

impl Evaluator {
    fn eval_expr(
        &mut self,
        expr: &Expr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        // The innermost expression that fails claims errors that carry no
        // span of their own, so they surface on the right line.
        self.eval_expr_inner(expr, local_scope)
            .map_err(|error| match expr.span() {
                Some(span) => error.located_at(span),
                None => error,
            })
    }

    fn pipe_first_parameter(&self, name: &str, span: &Span) -> Result<String, EvalErr> {
        let segments: Vec<&str> = name.split("::").collect();
        let base = match segments.as_slice() {
            [function] => self
                .symbols
                .functions
                .get(*function)
                .or_else(|| self.symbols.imported_functions.get(name)),
            [group, function] => self
                .symbols
                .function_groups
                .get(*group)
                .and_then(|entry| entry.functions.get(*function))
                .or_else(|| self.symbols.imported_functions.get(name)),
            [_alias, _group, _function] => self.symbols.imported_functions.get(name),
            _ => None,
        };
        let selected = self.selected_overload(name, span);
        if self.symbols.overloads.contains_key(name) && selected.is_none() {
            return Err(EvalErr::Fatal {
                message: format!("missing checked overload selection for '{name}'"),
                span: span.clone(),
            });
        }
        let entry = match selected {
            Some(selected) => base
                .into_iter()
                .chain(self.symbols.overloads.get(name).into_iter().flatten())
                .find(|entry| entry.span == selected),
            None => base,
        };
        let first = entry
            .and_then(|entry| entry.params.first().map(|(parameter, _)| parameter.clone()))
            .or_else(|| match segments.as_slice() {
                [namespace, function] => self
                    .symbols
                    .hosts
                    .get(&((*namespace).to_string(), (*function).to_string()))
                    .and_then(|signature| signature.params.first())
                    .map(|(parameter, _)| parameter.clone())
                    .or_else(|| {
                        self.symbols
                            .natives
                            .get(&((*namespace).to_string(), (*function).to_string()))
                            .and_then(|signature| signature.params.first())
                            .map(|(parameter, _)| parameter.clone())
                    }),
                _ => None,
            });
        first.ok_or_else(|| EvalErr::Fatal {
            message: format!("pipeline stage '{name}' has no checked input parameter"),
            span: span.clone(),
        })
    }

    fn eval_structured_pipe(
        &mut self,
        input: &Expr,
        stage: &Expr,
        span: &Span,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        // The source runs before the stage's explicit arguments, exactly once.
        let input_value = self.eval_expr(input, local_scope)?;
        let mut stage = stage;
        while let Expr::Grouped(inner, _) = stage {
            stage = inner;
        }
        let (name, type_arguments, explicit, call_span) = match stage {
            Expr::FnCall(call) => (call.name.clone(), &[][..], call.args.as_slice(), &call.span),
            Expr::Call {
                name,
                type_arguments,
                args,
                name_span,
                ..
            } => (
                name.clone(),
                type_arguments.as_slice(),
                args.as_slice(),
                name_span,
            ),
            Expr::NamespaceRef(reference) => (
                reference.segments.join("::"),
                &[][..],
                &[][..],
                &reference.span,
            ),
            _ => {
                return Err(EvalErr::Fatal {
                    message: "pipeline stage requires the compiled runtime for callable values"
                        .into(),
                    span: span.clone(),
                });
            }
        };
        let first = self.pipe_first_parameter(&name, call_span)?;
        // This name cannot be written in Spar source. A temporary scope value
        // lets the ordinary call evaluator bind its named arguments in source
        // order without evaluating the input expression a second time.
        const INPUT_NAME: &str = "\0spar_pipe_input";
        let previous = local_scope.insert(INPUT_NAME.into(), input_value);
        let mut args = Vec::with_capacity(explicit.len() + 1);
        args.push(CallArg {
            param_name: first,
            param_name_span: span.clone(),
            value: Expr::NamespaceRef(NamespaceRef {
                segments: vec![INPUT_NAME.into()],
                span: span.clone(),
            }),
            span: span.clone(),
        });
        args.extend_from_slice(explicit);
        let result = if type_arguments.is_empty() && !name.contains("::") {
            self.eval_fn_call(
                &FnCall {
                    name,
                    args,
                    span: call_span.clone(),
                },
                local_scope,
            )
        } else {
            self.eval_call(&name, type_arguments, &args, call_span, local_scope)
        };
        if let Some(previous) = previous {
            local_scope.insert(INPUT_NAME.into(), previous);
        } else {
            local_scope.remove(INPUT_NAME);
        }
        result
    }

    fn eval_scope_expr(
        &mut self,
        statements: &[FuncStmt],
        tail: Option<&Expr>,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        let snapshot = local_scope.clone();
        let flow = self.eval_func_stmts(statements, local_scope);
        let result = match flow {
            Ok(StatementFlow::Normal) => match tail {
                Some(tail) => self.eval_expr(tail, local_scope),
                None => Ok(ConfigValue::Int(0)),
            },
            Ok(StatementFlow::Return(value)) => Err(EvalErr::Return(value)),
            Ok(StatementFlow::Break) => Err(EvalErr::Break),
            Ok(StatementFlow::Continue) => Err(EvalErr::Continue),
            Err(error) => Err(error),
        };
        restore_block_scope(local_scope, &snapshot, statements, None);
        result
    }

    fn eval_expr_inner(
        &mut self,
        expr: &Expr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        match expr {
            Expr::Scope {
                statements, tail, ..
            } => self.eval_scope_expr(statements, tail.as_deref(), local_scope),
            Expr::Match {
                scrutinee,
                arms,
                span,
            } => {
                let value = self.eval_expr(scrutinee, local_scope)?;
                for arm in arms {
                    let mut bindings = HashMap::new();
                    if !config_pattern_matches(
                        &value,
                        &arm.pattern,
                        &mut bindings,
                        &self.program,
                        &self.module_identity,
                    ) {
                        continue;
                    }
                    let previous = bindings
                        .iter()
                        .map(|(name, value)| {
                            (
                                name.clone(),
                                local_scope.insert(name.clone(), value.clone()),
                            )
                        })
                        .collect::<Vec<_>>();
                    let guard_result = match &arm.guard {
                        Some(guard) => self.eval_expr(guard, local_scope),
                        None => Ok(ConfigValue::Bool(true)),
                    };
                    let result = match guard_result {
                        Ok(ConfigValue::Bool(true)) => Some(self.eval_expr(&arm.body, local_scope)),
                        Ok(ConfigValue::Bool(false)) => None,
                        Ok(other) => Some(Err(EvalErr::TypeMismatch {
                            expected: "bool",
                            got: other.type_name(),
                        })),
                        Err(error) => Some(Err(error)),
                    };
                    for (name, value) in previous {
                        if let Some(value) = value {
                            local_scope.insert(name, value);
                        } else {
                            local_scope.remove(&name);
                        }
                    }
                    if let Some(result) = result {
                        return result;
                    }
                }
                Err(EvalErr::Fatal {
                    message: "non-exhaustive match reached at evaluation".into(),
                    span: span.clone(),
                })
            }
            Expr::Literal(Literal::Int(n)) => Ok(ConfigValue::Int(*n)),
            Expr::Literal(Literal::UInt(n)) => Ok(ConfigValue::UInt(*n)),
            Expr::Literal(Literal::FixedInt(kind, n)) => {
                crate::numeric::FixedValue::from_integer(*kind, i128::from(*n))
                    .map(ConfigValue::Fixed)
                    .ok_or_else(|| EvalErr::Fatal {
                        message: format!("integer literal is out of range for {}", kind.name()),
                        span: Span::dummy(),
                    })
            }
            Expr::Literal(Literal::FixedFloat(n)) => {
                Ok(ConfigValue::Fixed(crate::numeric::FixedValue::F32(*n)))
            }
            Expr::Literal(Literal::Float(f)) => Ok(ConfigValue::Float(*f)),
            Expr::Literal(Literal::Bool(b)) => Ok(ConfigValue::Bool(*b)),
            Expr::String(s) => self.eval_interp_string(s, local_scope),
            Expr::Object(items, _) => {
                if items
                    .iter()
                    .any(|item| matches!(item, ObjectItem::MapEntry { .. }))
                {
                    let mut entries = Vec::new();
                    for item in items {
                        match item {
                            ObjectItem::MapEntry { key, value, .. } => {
                                let key = self.eval_expr(key, local_scope)?;
                                let value = self.eval_expr(value, local_scope)?;
                                if let Some((_, existing)) = entries
                                    .iter_mut()
                                    .find(|(existing_key, _)| *existing_key == key)
                                {
                                    *existing = value;
                                } else {
                                    entries.push((key, value));
                                }
                            }
                            ObjectItem::Field(field) => {
                                if let Some(FieldValue::Expr(value)) = &field.value {
                                    let value = self.eval_expr(value, local_scope)?;
                                    let key = ConfigValue::Str(field.name.clone());
                                    if let Some((_, existing)) = entries
                                        .iter_mut()
                                        .find(|(existing_key, _)| *existing_key == key)
                                    {
                                        *existing = value;
                                    } else {
                                        entries.push((key, value));
                                    }
                                }
                            }
                            ObjectItem::Spread(spread) => {
                                if let ConfigValue::Map(values) =
                                    self.eval_expr(&spread.expr, local_scope)?
                                {
                                    for (key, value) in values {
                                        if let Some((_, existing)) = entries
                                            .iter_mut()
                                            .find(|(existing_key, _)| *existing_key == key)
                                        {
                                            *existing = value;
                                        } else {
                                            entries.push((key, value));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return Ok(ConfigValue::Map(entries));
                }
                // Anonymous object literals are dynamic data only. They never
                // receive struct identity or entries in the named-struct cache.
                Ok(ConfigValue::Object(
                    self.eval_object_items(items, local_scope),
                ))
            }
            Expr::Closure { .. } => Err(EvalErr::Fatal {
                message:
                    "closure runtime evaluation is not available until the closure-runtime phase"
                        .into(),
                span: expr.span().cloned().unwrap_or_else(Span::dummy),
            }),
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item, local_scope)?);
                }
                Ok(ConfigValue::List(vals))
            }
            Expr::Grouped(inner, _) => self.eval_expr(inner, local_scope),
            Expr::TupleField {
                base, index, span, ..
            } => match self.eval_expr(base, local_scope)? {
                ConfigValue::List(items) => {
                    items.get(*index).cloned().ok_or_else(|| EvalErr::Fatal {
                        message: format!("tuple index {index} out of bounds"),
                        span: span.clone(),
                    })
                }
                value => Err(EvalErr::TypeMismatch {
                    expected: "tuple",
                    got: value.type_name(),
                }),
            },
            Expr::NamespaceRef(nr) => self.eval_namespace_ref(nr, local_scope),
            Expr::MethodCall { span, .. } => Err(EvalErr::Fatal {
                message: "method calls require the compiled runtime".into(),
                span: span.clone(),
            }),
            Expr::StructuredPipe { input, stage, span } => {
                self.eval_structured_pipe(input, stage, span, local_scope)
            }
            Expr::FieldAccess {
                base, field, span, ..
            } => self.eval_field_access(base, field, span, local_scope),
            Expr::FnCall(fc) => {
                let fc = fc.clone();
                self.eval_fn_call(&fc, local_scope)
            }
            Expr::BinaryOp(op) => {
                let op = op.clone();
                self.eval_binop(&op, local_scope)
            }
            Expr::Call {
                name,
                type_arguments,
                args,
                span,
                ..
            } => {
                let name = name.clone();
                let type_arguments = type_arguments.clone();
                let args = args.clone();
                let span = span.clone();
                self.eval_call(&name, &type_arguments, &args, &span, local_scope)
            }
            Expr::Unary {
                op, operand, span, ..
            } => {
                let operand = operand.clone();
                let op = op.clone();
                let unary_span = span.clone();
                match (op, self.eval_expr(&operand, local_scope)?) {
                    (UnOp::Not, ConfigValue::Bool(b)) => Ok(ConfigValue::Bool(!b)),
                    (UnOp::Not, v) => Err(EvalErr::TypeMismatch {
                        expected: "bool",
                        got: v.type_name(),
                    }),
                    (UnOp::Neg, ConfigValue::Int(n)) => n
                        .checked_neg()
                        .map(ConfigValue::Int)
                        .ok_or_else(|| EvalErr::Fatal {
                            message: "integer overflow in negation".into(),
                            span: unary_span.clone(),
                        }),
                    (UnOp::Neg, ConfigValue::Float(f)) => Ok(ConfigValue::Float(-f)),
                    (UnOp::Neg, ConfigValue::UInt(value)) if value == (1u64 << 63) => {
                        Ok(ConfigValue::Int(i64::MIN))
                    }
                    (UnOp::Neg, ConfigValue::Fixed(value)) => value
                        .checked_neg()
                        .map(ConfigValue::Fixed)
                        .ok_or_else(|| EvalErr::Fatal {
                            message: "fixed-width integer overflow in negation".into(),
                            span: unary_span.clone(),
                        }),
                    (UnOp::Neg, v) => Err(EvalErr::TypeMismatch {
                        expected: "int or float",
                        got: v.type_name(),
                    }),
                }
            }
            Expr::Cast {
                value,
                target,
                fallible,
                span,
            } => {
                let value = self.eval_expr(value, local_scope)?;
                match crate::runtime::checked_cast(
                    crate::runtime::Value::from_config(value),
                    target,
                    span,
                    None,
                    Some((&self.program, &self.module_identity)),
                ) {
                    Ok(value) => {
                        let value =
                            value
                                .try_into_config(span)
                                .map_err(|error| EvalErr::Fatal {
                                    message: format!("{error:?}"),
                                    span: span.clone(),
                                })?;
                        if *fallible {
                            Ok(ConfigValue::Option(Some(Box::new(value))))
                        } else {
                            Ok(value)
                        }
                    }
                    Err(_) if *fallible => Ok(ConfigValue::Option(None)),
                    Err(error) => Err(EvalErr::Fatal {
                        message: format!("{error:?}"),
                        span: span.clone(),
                    }),
                }
            }
            Expr::Await { .. } => Err(EvalErr::Host {
                message: "`await` requires the compiled async runtime".into(),
            }),
            Expr::Index {
                source,
                index,
                span,
            } => {
                let source = source.clone();
                let index = index.clone();
                let span = span.clone();
                self.eval_index(&source, &index, &span, local_scope)
            }
            Expr::Comprehension {
                var_name,
                source,
                body,
                ..
            } => {
                let var_name = var_name.clone();
                let source = source.clone();
                let body = body.clone();
                let source_val = self.eval_expr(&source, local_scope)?;
                match source_val {
                    ConfigValue::List(items) => {
                        let mut results = Vec::new();
                        for item in items {
                            let mut inner_scope = local_scope.clone();
                            inner_scope.insert(var_name.clone(), item);
                            results.push(self.eval_expr(&body, &mut inner_scope)?);
                        }
                        Ok(ConfigValue::List(results))
                    }
                    v => Err(EvalErr::TypeMismatch {
                        expected: "list",
                        got: v.type_name(),
                    }),
                }
            }
            Expr::Shell(shell) => Ok(ConfigValue::Shell(
                self.eval_deferred_shell(shell, local_scope)?,
            )),
            Expr::ExecShell(shell) => {
                let plan = self.eval_deferred_shell(shell, local_scope)?;
                // The child sees the runtime's environment (`set()`, a loaded
                // `.env`, a task's `env:`), like `$( )` already does.
                let options = spar_process::ExecutionOptions {
                    environment: Some(self.runtime_context.environment_pairs()),
                    ..spar_process::ExecutionOptions::default()
                };
                let run = || {
                    let outcome =
                        execute_shell_plan_with_options(&plan, &options).map_err(|error| {
                            EvalErr::Host {
                                message: format!("could not execute shell plan: {error}"),
                            }
                        })?;
                    Ok(ConfigValue::Object(indexmap::IndexMap::from([
                        ("success".to_string(), ConfigValue::Bool(outcome.success)),
                        (
                            "exitCode".to_string(),
                            ConfigValue::Int(i64::from(outcome.exit_code)),
                        ),
                    ])))
                };
                let ledger = self.effect_ledger.clone();
                match ledger {
                    Some(ledger) => ledger.get_or_try_run((shell.span.start, shell.span.end), run),
                    None => run(),
                }
            }
            Expr::CommandSubstitution(shell) => Ok(ConfigValue::Str(
                self.eval_deferred_command_substitution(shell, local_scope)?,
            )),
        }
    }

    fn eval_deferred_shell(
        &mut self,
        shell: &ShellExpr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<spar_command::ShellPlan, EvalErr> {
        if !shell.statements.is_empty() {
            let mut mixed_scope = local_scope.clone();
            let (plan, _) =
                self.eval_deferred_shell_statements(&shell.statements, &mut mixed_scope)?;
            return Ok(plan);
        }

        let mut steps = Vec::with_capacity(shell.steps.len());
        for (join, step) in &shell.steps {
            let join = match join {
                ShellJoin::Always => spar_command::Join::Always,
                ShellJoin::OnSuccess => spar_command::Join::OnSuccess,
                ShellJoin::OnFailure => spar_command::Join::OnFailure,
            };
            let step = match step {
                ShellStep::Command(command) => spar_command::Step::Command(
                    self.eval_deferred_shell_command(command, local_scope)?,
                ),
                ShellStep::Pipeline(commands) => {
                    let mut lowered = Vec::with_capacity(commands.len());
                    for command in commands {
                        lowered.push(self.eval_deferred_shell_command(command, local_scope)?);
                    }
                    spar_command::Step::Pipeline(spar_command::PipelinePlan { commands: lowered })
                }
                ShellStep::MixedPipeline(pipeline) => {
                    return Err(EvalErr::Fatal {
                        message: "mixed structured pipelines require the compiled runtime".into(),
                        span: pipeline.span.clone(),
                    });
                }
            };
            steps.push((join, step));
        }
        Ok(spar_command::ShellPlan { steps })
    }

    fn eval_deferred_shell_statements(
        &mut self,
        statements: &[Statement],
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<(spar_command::ShellPlan, StatementFlow), EvalErr> {
        let mut steps = Vec::new();

        for statement in statements {
            // `exit(code: N)` ends the block: nothing after it contributes to
            // the plan (commands queued before it still run).
            if let Some(code) = self.runtime_context.requested_exit() {
                return Ok((
                    spar_command::ShellPlan { steps },
                    StatementFlow::Return(ConfigValue::Int(i64::from(code))),
                ));
            }
            match statement {
                Statement::TupleBinding {
                    names, value, span, ..
                } => {
                    let value = self.eval_expr(value, local_scope)?;
                    let ConfigValue::List(items) = value else {
                        return Err(EvalErr::Fatal {
                            message: "tuple binding requires a tuple".into(),
                            span: span.clone(),
                        });
                    };
                    if items.len() != names.len() {
                        return Err(EvalErr::Fatal {
                            message: "tuple binding length mismatch".into(),
                            span: span.clone(),
                        });
                    }
                    for ((name, _), item) in names.iter().zip(items) {
                        local_scope.insert(name.clone(), item);
                    }
                }
                Statement::LocalVar(declaration) => {
                    let value = self.eval_expr(&declaration.value, local_scope)?;
                    local_scope.insert(declaration.name.clone(), value);
                }
                Statement::Assignment { name, value, .. } => {
                    let value = self.eval_expr(value, local_scope)?;
                    if local_scope.contains_key(name) {
                        local_scope.insert(name.clone(), value);
                    } else {
                        self.global_cache.insert(name.clone(), value);
                    }
                }
                Statement::FieldAssignment {
                    base,
                    fields,
                    value,
                    span,
                } => {
                    let value = self.eval_expr(value, local_scope)?;
                    if let Some(target) = local_scope.get_mut(base) {
                        assign_config_field_path(target, fields, value, span, false)?;
                    } else if let Some(target) = self.global_cache.get_mut(base) {
                        assign_config_field_path(target, fields, value, span, false)?;
                    } else {
                        return Err(EvalErr::PathNotFound {
                            path: base.clone(),
                            span: span.clone(),
                        });
                    }
                }
                Statement::Expression(expression, _) => {
                    if let ConfigValue::Shell(plan) = self.eval_expr(expression, local_scope)? {
                        steps.extend(plan.steps);
                    }
                }
                Statement::Return(value, _) => {
                    let value = match value {
                        ReturnValue::Void => ConfigValue::Int(0),
                        ReturnValue::Expr(expression) => self.eval_expr(expression, local_scope)?,
                    };
                    return Ok((
                        spar_command::ShellPlan { steps },
                        StatementFlow::Return(value),
                    ));
                }
                Statement::Break(_) => {
                    return Ok((spar_command::ShellPlan { steps }, StatementFlow::Break));
                }
                Statement::Continue(_) => {
                    return Ok((spar_command::ShellPlan { steps }, StatementFlow::Continue));
                }
                Statement::If(if_statement) => {
                    let condition = self.eval_expr(&if_statement.condition, local_scope)?;
                    let branch = match condition {
                        ConfigValue::Bool(true) => &if_statement.then_stmts,
                        ConfigValue::Bool(false) => &if_statement.else_stmts,
                        _ => unreachable!("typechecker ensures bool condition"),
                    };
                    let snapshot = local_scope.clone();
                    let (branch_plan, flow) =
                        self.eval_deferred_shell_statements(branch, local_scope)?;
                    restore_block_scope(local_scope, &snapshot, branch, None);
                    steps.extend(branch_plan.steps);
                    if !matches!(flow, StatementFlow::Normal) {
                        return Ok((spar_command::ShellPlan { steps }, flow));
                    }
                }
                Statement::For(for_statement) => {
                    let items = match self.eval_expr(&for_statement.iterable, local_scope)? {
                        ConfigValue::List(items) => items,
                        other => {
                            return Err(EvalErr::Fatal {
                                message: format!(
                                    "a `for` loop iterates a list, found {}",
                                    other.type_name()
                                ),
                                span: for_statement.span.clone(),
                            })
                        }
                    };
                    for (index, item) in items.into_iter().enumerate() {
                        let snapshot = local_scope.clone();
                        match &for_statement.binding {
                            ForBinding::Value { name, .. } => {
                                local_scope.insert(name.clone(), item);
                            }
                            ForBinding::Indexed {
                                index_name,
                                value_name,
                                ..
                            } => {
                                local_scope
                                    .insert(index_name.clone(), ConfigValue::Int(index as i64));
                                local_scope.insert(value_name.clone(), item);
                            }
                        }
                        let (iteration_plan, flow) =
                            self.eval_deferred_shell_statements(&for_statement.body, local_scope)?;
                        restore_block_scope(
                            local_scope,
                            &snapshot,
                            &for_statement.body,
                            Some(&for_statement.binding),
                        );
                        steps.extend(iteration_plan.steps);
                        match flow {
                            StatementFlow::Normal | StatementFlow::Continue => {}
                            StatementFlow::Break => break,
                            flow @ StatementFlow::Return(_) => {
                                return Ok((spar_command::ShellPlan { steps }, flow));
                            }
                        }
                    }
                }
                Statement::While(while_statement) => loop {
                    if let Some(condition) = &while_statement.condition {
                        match self.eval_expr(condition, local_scope) {
                            Ok(ConfigValue::Bool(true)) => {}
                            Ok(ConfigValue::Bool(false)) | Err(EvalErr::Break) => break,
                            Err(EvalErr::Continue) => continue,
                            Err(error) => return Err(error),
                            Ok(_) => unreachable!("typechecker ensures bool loop condition"),
                        }
                    }
                    let snapshot = local_scope.clone();
                    let (iteration_plan, flow) =
                        self.eval_deferred_shell_statements(&while_statement.body, local_scope)?;
                    restore_block_scope(local_scope, &snapshot, &while_statement.body, None);
                    steps.extend(iteration_plan.steps);
                    match flow {
                        StatementFlow::Normal | StatementFlow::Continue => {}
                        StatementFlow::Break => break,
                        flow @ StatementFlow::Return(_) => {
                            return Ok((spar_command::ShellPlan { steps }, flow));
                        }
                    }
                },
                Statement::Try(try_statement) => {
                    let snapshot = local_scope.clone();
                    match self.eval_deferred_shell_statements(&try_statement.body, local_scope) {
                        Ok((body_plan, flow)) => {
                            restore_block_scope(local_scope, &snapshot, &try_statement.body, None);
                            steps.extend(body_plan.steps);
                            if !matches!(flow, StatementFlow::Normal) {
                                return Ok((spar_command::ShellPlan { steps }, flow));
                            }
                        }
                        Err(
                            error @ (EvalErr::Fatal { .. }
                            | EvalErr::Return(_)
                            | EvalErr::Break
                            | EvalErr::Continue),
                        ) => return Err(error),
                        Err(error) => {
                            restore_block_scope(local_scope, &snapshot, &try_statement.body, None);
                            let handler_snapshot = local_scope.clone();
                            if let Some(name) = &try_statement.catch_name {
                                local_scope.insert(
                                    name.clone(),
                                    ConfigValue::Error {
                                        message: error.into_kl_error().to_string(),
                                        kind: "runtime".into(),
                                        code: 1,
                                        cause: None,
                                    },
                                );
                            }
                            let (handler_plan, flow) = self.eval_deferred_shell_statements(
                                &try_statement.handler,
                                local_scope,
                            )?;
                            restore_block_scope(
                                local_scope,
                                &handler_snapshot,
                                &try_statement.handler,
                                None,
                            );
                            if let Some(name) = &try_statement.catch_name {
                                match handler_snapshot.get(name) {
                                    Some(value) => {
                                        local_scope.insert(name.clone(), value.clone());
                                    }
                                    None => {
                                        local_scope.remove(name);
                                    }
                                }
                            }
                            steps.extend(handler_plan.steps);
                            if !matches!(flow, StatementFlow::Normal) {
                                return Ok((spar_command::ShellPlan { steps }, flow));
                            }
                        }
                    }
                }
            }
        }

        Ok((spar_command::ShellPlan { steps }, StatementFlow::Normal))
    }

    fn eval_deferred_shell_command(
        &mut self,
        command: &ShellCommandExpr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<spar_command::CommandPlan, EvalErr> {
        let mut args = Vec::with_capacity(command.args.len());
        let mut glob_args = Vec::new();
        let is_echo = matches!(command.program.parts.as_slice(), [ShellWordPart::Literal(name)] if name == "echo");
        for argument in &command.args {
            let spread = match argument.parts.as_slice() {
                [ShellWordPart::Literal(prefix), ShellWordPart::Expr(expression)]
                    if prefix == "..." =>
                {
                    Some(expression)
                }
                _ => None,
            };
            if let Some(expression) = spread {
                let value = self.eval_expr(expression, local_scope)?;
                let values = match value {
                    ConfigValue::List(values) => values,
                    other => {
                        return Err(EvalErr::TypeMismatch {
                            expected: "list",
                            got: other.type_name(),
                        })
                    }
                };
                for value in values {
                    args.push(shell_scalar_to_string(value)?);
                }
            } else {
                if argument.glob {
                    glob_args.push(args.len());
                }
                args.push(self.eval_deferred_shell_word_display(argument, local_scope, is_echo)?);
            }
        }

        let mut env = Vec::with_capacity(command.environment.len());
        for entry in &command.environment {
            env.push(spar_command::EnvironmentOverride {
                key: entry.name.clone(),
                value: self.eval_deferred_shell_word(&entry.value, local_scope)?,
            });
        }
        Ok(spar_command::CommandPlan {
            program: self.eval_deferred_shell_word(&command.program, local_scope)?,
            args,
            glob_args,
            env,
            cwd: None,
            stdin: self.eval_deferred_shell_redirect(command.stdin.as_ref(), local_scope)?,
            stdout: self.eval_deferred_shell_redirect(command.stdout.as_ref(), local_scope)?,
            stderr: self.eval_deferred_shell_redirect(command.stderr.as_ref(), local_scope)?,
            redirections: command
                .redirections
                .iter()
                .map(|redirect| {
                    Ok(spar_command::OrderedRedirection {
                        fd: redirect.fd,
                        target: match &redirect.target {
                            ShellFdRedirectTarget::File(file) => spar_command::Redirection::File {
                                path: self.eval_deferred_shell_word(&file.target, local_scope)?,
                                mode: file.mode.clone(),
                            },
                            ShellFdRedirectTarget::Duplicate(fd) => {
                                spar_command::Redirection::DuplicateFd(*fd)
                            }
                        },
                    })
                })
                .collect::<Result<Vec<_>, EvalErr>>()?,
            background: command.background,
        })
    }

    fn eval_deferred_shell_redirect(
        &mut self,
        redirect: Option<&ShellRedirect>,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<Option<spar_command::Redirection>, EvalErr> {
        redirect
            .map(|redirect| {
                Ok(spar_command::Redirection::File {
                    path: self.eval_deferred_shell_word(&redirect.target, local_scope)?,
                    mode: redirect.mode.clone(),
                })
            })
            .transpose()
    }

    fn eval_deferred_shell_word(
        &mut self,
        word: &ShellWord,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<String, EvalErr> {
        self.eval_deferred_shell_word_display(word, local_scope, false)
    }

    /// `display`: a `${...}` holding a list, record or other non-primitive is
    /// written the way `print` shows it instead of being a type error (`echo`).
    fn eval_deferred_shell_word_display(
        &mut self,
        word: &ShellWord,
        local_scope: &mut HashMap<String, ConfigValue>,
        display: bool,
    ) -> Result<String, EvalErr> {
        let mut output = String::new();
        for part in &word.parts {
            match part {
                ShellWordPart::Literal(value) => output.push_str(value),
                ShellWordPart::Expr(expression) => {
                    let value = self.eval_expr(expression, local_scope)?;
                    if display
                        && !matches!(
                            value,
                            ConfigValue::Str(_)
                                | ConfigValue::Int(_)
                                | ConfigValue::Float(_)
                                | ConfigValue::Bool(_)
                        )
                    {
                        output
                            .push_str(&crate::runtime::Value::from_config(value).render_display());
                    } else {
                        output.push_str(&shell_scalar_to_string(value)?);
                    }
                }
                ShellWordPart::Environment(name) => {
                    if name == "?" {
                        let code = self.runtime_context.last_exit_code().unwrap_or(0);
                        output.push_str(&code.to_string());
                    } else if name == "!" {
                        return Err(EvalErr::Host {
                            message: format!("${name} requires an active shell execution context"),
                        });
                    } else {
                        output.push_str(self.runtime_context.env_get(name).unwrap_or_default());
                    }
                }
                ShellWordPart::CommandSubstitution(shell) => {
                    output.push_str(&self.eval_deferred_command_substitution(shell, local_scope)?);
                }
            }
        }
        Ok(output)
    }

    fn eval_deferred_command_substitution(
        &mut self,
        shell: &ShellExpr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<String, EvalErr> {
        let mut plan = self.eval_deferred_shell(shell, local_scope)?;
        if plan.steps.is_empty() {
            return Err(EvalErr::Host {
                message: "empty command substitution".into(),
            });
        }

        let cwd = spar_command::WorkingDirectory::Path(
            self.runtime_context.cwd().to_string_lossy().into_owned(),
        );
        let options = spar_process::ExecutionOptions {
            capture_stdout: true,
            capture_stderr: false,
            environment: Some(self.runtime_context.environment_pairs()),
        };
        let mut success = true;
        let mut exit_code = 0;
        let mut captured = Vec::new();
        let mut executed = false;

        for (join, step) in &mut plan.steps {
            let should_run = match join {
                spar_command::Join::Always => true,
                spar_command::Join::OnSuccess => success,
                spar_command::Join::OnFailure => !success,
            };
            if !should_run {
                continue;
            }

            match step {
                spar_command::Step::Command(command) => {
                    if command.background {
                        return Err(EvalErr::Host {
                            message:
                                "background commands are not allowed inside command substitution"
                                    .into(),
                        });
                    }
                    if command.program == "cd" {
                        return Err(EvalErr::Host {
                            message: "'cd' inside command substitution is not supported".into(),
                        });
                    }
                    if command.cwd.is_none() {
                        command.cwd = Some(cwd.clone());
                    }
                }
                spar_command::Step::Pipeline(pipeline) => {
                    if pipeline.commands.iter().any(|command| command.background) {
                        return Err(EvalErr::Host {
                            message:
                                "background commands are not allowed inside command substitution"
                                    .into(),
                        });
                    }
                    if pipeline
                        .commands
                        .iter()
                        .any(|command| command.program == "cd")
                    {
                        return Err(EvalErr::Host {
                            message: "'cd' inside command substitution is not supported".into(),
                        });
                    }
                    for command in &mut pipeline.commands {
                        if command.cwd.is_none() {
                            command.cwd = Some(cwd.clone());
                        }
                    }
                }
            }

            let output = match step {
                spar_command::Step::Command(command) => {
                    spar_process::run_command(command, &options)
                }
                spar_command::Step::Pipeline(pipeline) => {
                    spar_process::run_pipeline(pipeline, &options)
                }
            }
            .map_err(|error| EvalErr::Host {
                message: format!("command substitution failed to start: {error}"),
            })?;
            success = output.status.success;
            exit_code = output.status.code.unwrap_or(if success { 0 } else { 1 });
            captured.extend_from_slice(&output.stdout.unwrap_or_default());
            executed = true;
        }

        if !executed {
            return Err(EvalErr::Host {
                message: "empty command substitution".into(),
            });
        }
        if !success {
            return Err(EvalErr::Host {
                message: format!("command substitution exited with status {exit_code}"),
            });
        }
        let mut text = String::from_utf8(captured).map_err(|_| EvalErr::Host {
            message: "command substitution output is not valid UTF-8".into(),
        })?;
        while text.ends_with('\n') || text.ends_with('\r') {
            text.pop();
        }
        Ok(text)
    }

    fn eval_interp_string(
        &mut self,
        s: &InterpolString,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        let mut result = String::new();
        for part in &s.parts {
            match part {
                StringPart::Literal(text) => result.push_str(text),
                StringPart::Expr(expr) => {
                    let val = self.eval_expr(expr, local_scope)?;
                    result.push_str(&val.coerce_to_str());
                }
            }
        }
        Ok(ConfigValue::Str(result))
    }

    fn eval_struct_field_direct(
        &mut self,
        struct_path: &[String],
        field_name: &str,
        span: &Span,
    ) -> EvalResult_ {
        let Some(top_name) = struct_path.first() else {
            return Err(EvalErr::PathNotFound {
                path: field_name.to_string(),
                span: span.clone(),
            });
        };

        // While a top-level struct is being initialized, fields that have
        // already been computed live in the self frame. This preserves
        // sibling/self references without giving nested objects independent
        // declaration identity.
        if let Some(frame) = self.self_stack.last() {
            if &frame.top_name == top_name {
                let mut key = vec![top_name.clone()];
                if struct_path.len() == 1 {
                    key.push(field_name.to_string());
                    if let Some(value) = frame.fields.get(&key) {
                        return Ok(value.clone());
                    }
                } else {
                    key.push(struct_path[1].clone());
                    if let Some(mut value) = frame.fields.get(&key).cloned() {
                        for segment in &struct_path[2..] {
                            value = object_field(value, segment, span)?;
                        }
                        return object_field(value, field_name, span);
                    }
                }
            }
        }

        let fields = self
            .eval_struct_by_path(std::slice::from_ref(top_name))
            .ok_or_else(|| EvalErr::PathNotFound {
                path: top_name.clone(),
                span: span.clone(),
            })?;
        let mut value = ConfigValue::Object(fields);
        for segment in &struct_path[1..] {
            value = object_field(value, segment, span)?;
        }
        object_field(value, field_name, span)
    }

    #[allow(dead_code)]
    fn eval_self_ref(&mut self, nr: &NamespaceRef) -> EvalResult_ {
        let frame = self
            .self_stack
            .last()
            .ok_or_else(|| EvalErr::PathNotFound {
                path: "self".to_string(),
                span: nr.span.clone(),
            })?;
        let mut key = vec![frame.top_name.clone()];
        key.extend(nr.segments[1..].iter().cloned());
        frame
            .fields
            .get(&key)
            .cloned()
            .ok_or_else(|| EvalErr::PathNotFound {
                path: format!("self::{}", nr.segments[1..].join("::")),
                span: nr.span.clone(),
            })
    }

    fn eval_namespace_ref(
        &mut self,
        nr: &NamespaceRef,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        match nr.segments.as_slice() {
            [name] => {
                if name == "_" {
                    let value =
                        self.runtime_context
                            .previous_value()
                            .cloned()
                            .ok_or_else(|| EvalErr::PathNotFound {
                                path: "_".into(),
                                span: nr.span.clone(),
                            })?;
                    return value
                        .try_into_config(&nr.span)
                        .map_err(|error| EvalErr::Host {
                            message: error.to_string(),
                        });
                }
                // Check local scope first
                if let Some(val) = local_scope.get(name.as_str()) {
                    return Ok(val.clone());
                }
                self.eval_global(name)
                    .ok_or_else(|| self.unresolved_global(name, &nr.span))
            }

            // ── 2 segments — enum variant or import-alias item ONLY ────────
            [ns, name] => {
                if self.symbols.enums.contains_key(ns.as_str()) {
                    return Ok(self.named_value(
                        ns,
                        NominalKind::Enum(name.clone()),
                        ConfigValue::Str(name.clone()),
                    ));
                }
                if let Some(imported) = self.imported_programs.get(ns.as_str()).cloned() {
                    let mut sub = Evaluator::new(imported.symbols.clone(), imported.program)
                        .with_module_identity(imported.identity);
                    sub.imported_programs = imported.imports;
                    sub.hosts = self.hosts.clone();
                    sub.natives = self.natives.clone();
                    sub.runtime_context =
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir);
                    sub.effect_ledger = self.effect_ledger.clone();
                    let result = if imported
                        .symbols
                        .lookup_struct(std::slice::from_ref(name))
                        .is_some()
                    {
                        sub.eval_struct_by_path(std::slice::from_ref(name))
                            .map(|fields| {
                                sub.named_value(
                                    name,
                                    NominalKind::Struct,
                                    ConfigValue::Object(fields),
                                )
                            })
                            .ok_or_else(|| EvalErr::ImportRef {
                                alias: ns.to_string(),
                                symbol: name.to_string(),
                            })
                    } else {
                        sub.eval_global(name).ok_or_else(|| EvalErr::ImportRef {
                            alias: ns.to_string(),
                            symbol: name.to_string(),
                        })
                    };
                    self.absorb_diagnostics(&mut sub);
                    return result;
                }
                Err(EvalErr::CyclicRef {
                    name: format!("{ns}::{name}"),
                    span: nr.span.clone(),
                })
            }

            [] => Err(EvalErr::CyclicRef {
                name: String::new(),
                span: nr.span.clone(),
            }),
            // 3+ segments: either `alias::EnumName::Variant` (rest[0] names
            // an enum in the imported file — recurse, same deferred policy
            // as the resolver/typechecker) or `alias::var::field[::field…]`
            // (rest[0] names a plain var/struct — evaluate it whole in the
            // imported file's own evaluator, then walk the remaining
            // segments as ordinary field access on that value). These are
            // NOT the same shape: recursing with `rest` unconditionally (as
            // this used to) re-interprets rest[0] as if it were itself an
            // import alias, which it isn't — it has no entry in
            // `imported_programs`, so that path fell through to a bogus
            // "cyclic reference" error for every plain cross-file field
            // access past the first segment.
            [first, rest @ ..] => {
                if self.symbols.enums.contains_key(first.as_str()) {
                    let variant = rest.last().cloned().unwrap_or_default();
                    return Ok(self.named_value(
                        first,
                        NominalKind::Enum(variant.clone()),
                        ConfigValue::Str(variant),
                    ));
                }
                if let Some(imported) = self.imported_programs.get(first.as_str()).cloned() {
                    let mut sub = Evaluator::new(imported.symbols.clone(), imported.program)
                        .with_module_identity(imported.identity);
                    sub.imported_programs = imported.imports;
                    sub.hosts = self.hosts.clone();
                    sub.natives = self.natives.clone();
                    sub.runtime_context =
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir);
                    sub.effect_ledger = self.effect_ledger.clone();

                    if imported.symbols.enums.contains_key(rest[0].as_str()) {
                        let inner_nr = NamespaceRef {
                            segments: rest.to_vec(),
                            span: nr.span.clone(),
                        };
                        let result = sub.eval_namespace_ref(&inner_nr, &mut HashMap::new());
                        self.absorb_diagnostics(&mut sub);
                        return result;
                    }

                    let head = &rest[0];
                    let value = if imported
                        .symbols
                        .lookup_struct(std::slice::from_ref(head))
                        .is_some()
                    {
                        sub.eval_struct_by_path(std::slice::from_ref(head))
                            .map(|fields| {
                                sub.named_value(
                                    head,
                                    NominalKind::Struct,
                                    ConfigValue::Object(fields),
                                )
                            })
                    } else {
                        sub.eval_global(head)
                    };
                    self.absorb_diagnostics(&mut sub);
                    let mut value = value.ok_or_else(|| EvalErr::ImportRef {
                        alias: first.to_string(),
                        symbol: head.clone(),
                    })?;
                    for field in &rest[1..] {
                        value = object_field(value, field, &nr.span).map_err(|_| {
                            EvalErr::PathNotFound {
                                path: format!("{first}::{}", nr.segments[1..].join("::")),
                                span: nr.span.clone(),
                            }
                        })?;
                    }
                    return Ok(value);
                }
                Err(EvalErr::CyclicRef {
                    name: nr.segments.join("::"),
                    span: nr.span.clone(),
                })
            }
        }
    }

    fn eval_field_access(
        &mut self,
        base: &Expr,
        field: &str,
        span: &Span,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        if let Expr::NamespaceRef(nr) = base {
            if nr.segments.len() == 1 && self.imported_programs.contains_key(&nr.segments[0]) {
                let imported = NamespaceRef {
                    segments: vec![nr.segments[0].clone(), field.to_string()],
                    span: span.clone(),
                };
                return self.eval_namespace_ref(&imported, local_scope);
            }
        }
        // A chain rooted at `self`, `global`, or a known top-level struct
        // can be resolved from the named struct value and then traversed
        // through ordinary object fields. Nested objects do not have their
        // own declaration/cache identity.
        if let Some((is_self, rest)) = self.flatten_prefixed_path(base) {
            if is_self {
                let top_name = self
                    .self_stack
                    .last()
                    .map(|f| f.top_name.clone())
                    .ok_or_else(|| EvalErr::PathNotFound {
                        path: "self".to_string(),
                        span: span.clone(),
                    })?;
                let mut struct_path = vec![top_name];
                struct_path.extend(rest);
                return self.eval_struct_field_direct(&struct_path, field, span);
            }
            if rest.is_empty() {
                return self
                    .eval_global(field)
                    .ok_or_else(|| self.unresolved_global(field, span));
            }
            return self.eval_struct_field_direct(&rest, field, span);
        }
        if let Some(struct_path) = self.flatten_static_struct_path(base, local_scope) {
            return self.eval_struct_field_direct(&struct_path, field, span);
        }
        let base_val = self.eval_expr(base, local_scope)?;
        match base_val {
            ConfigValue::Object(map) => map.get(field).cloned().ok_or_else(|| EvalErr::CyclicRef {
                name: field.to_string(),
                span: span.clone(),
            }),
            ConfigValue::Nominal(nominal) if nominal.kind == NominalKind::Struct => {
                object_field(ConfigValue::Nominal(nominal), field, span)
            }
            ConfigValue::Error {
                message,
                kind,
                code,
                cause,
            } => match field {
                "message" => Ok(ConfigValue::Str(message)),
                "kind" => Ok(ConfigValue::Str(kind)),
                "code" => Ok(ConfigValue::Int(code)),
                "cause" => cause
                    .map(|value| *value)
                    .ok_or_else(|| EvalErr::PathNotFound {
                        path: "error.cause".into(),
                        span: span.clone(),
                    }),
                _ => Err(EvalErr::PathNotFound {
                    path: format!("error.{field}"),
                    span: span.clone(),
                }),
            },
            _ => Err(EvalErr::CyclicRef {
                name: field.to_string(),
                span: span.clone(),
            }),
        }
    }

    /// If `expr` is a chain of bare-identifier `FieldAccess`es rooted at
    /// `self` or `global`, returns `(true, path)` for `self` or `(false,
    /// path)` for `global`, where `path` is the segments between the root
    /// and the field being accessed (e.g. `self.a.b` called with base=`a`'s
    /// FieldAccess returns `(true, ["a"])`).
    fn flatten_prefixed_path(&self, expr: &Expr) -> Option<(bool, Vec<String>)> {
        match expr {
            Expr::NamespaceRef(nr) if nr.segments == ["self"] => Some((true, vec![])),
            Expr::NamespaceRef(nr) if nr.segments == ["global"] => Some((false, vec![])),
            Expr::FieldAccess { base, field, .. } => {
                let (is_self, mut path) = self.flatten_prefixed_path(base)?;
                path.push(field.clone());
                Some((is_self, path))
            }
            _ => None,
        }
    }

    /// If `expr` is a chain of bare-identifier `FieldAccess`es rooted at a
    /// known top-level struct name (not shadowed by a local), returns the
    /// full struct path (e.g. `Struct.nested.deeper` → `["Struct",
    /// "nested", "deeper"]`). Returns `None` for anything else (a call,
    /// index, self/global base, or a root that's a local/global var) —
    /// those fall through to normal per-hop expression evaluation.
    fn flatten_static_struct_path(
        &self,
        expr: &Expr,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Option<Vec<String>> {
        match expr {
            Expr::NamespaceRef(nr) if nr.segments.len() == 1 => {
                let name = &nr.segments[0];
                if !local_scope.contains_key(name.as_str())
                    && self
                        .symbols
                        .lookup_struct(std::slice::from_ref(name))
                        .is_some()
                {
                    Some(vec![name.clone()])
                } else {
                    None
                }
            }
            Expr::FieldAccess { base, field, .. } => {
                let mut path = self.flatten_static_struct_path(base, local_scope)?;
                path.push(field.clone());
                Some(path)
            }
            _ => None,
        }
    }

    fn eval_fn_call(
        &mut self,
        fc: &FnCall,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        // Positional calls are now also used for first-class callables. Preserve
        // Calls already carry canonical named arguments; bind by name through the
        // same evaluator path used by ordinary named calls.
        if self.program.items.iter().any(
            |item| matches!(item, TopLevelItem::Function(function) if function.name == fc.name),
        ) {
            return self.eval_call(&fc.name, &[], &fc.args, &fc.span, local_scope);
        }

        // Selective imports keep the imported function under its local name. The
        // compatibility evaluator does not carry the resolver's module identity,
        // so locate the unique imported module that actually exports that name.
        if self.symbols.imported_functions.contains_key(&fc.name) {
            let selected = self.selected_overload(&fc.name, &fc.span);
            let imported = self.imported_programs.values().find_map(|program| {
                let function = program.program.items.iter().find_map(|item| match item {
                    TopLevelItem::Function(function)
                        if function.name == fc.name
                            && !function.is_private
                            && selected
                                .as_ref()
                                .is_none_or(|span| function.name_span == *span) =>
                    {
                        Some(function.clone())
                    }
                    _ => None,
                })?;
                Some((program.clone(), function))
            });
            if let Some((imported, function)) = imported {
                if fc.args.len() > function.params.len() {
                    return Err(EvalErr::Fatal {
                        message: format!(
                            "function '{}' expects at most {} argument(s), got {}",
                            fc.name,
                            function.params.len(),
                            fc.args.len()
                        ),
                        span: fc.span.clone(),
                    });
                }
                let mut bound = HashMap::new();
                for argument in &fc.args {
                    bound.insert(
                        argument.param_name.clone(),
                        self.eval_expr(&argument.value, local_scope)?,
                    );
                }
                if function.is_async {
                    return self.allocate_opaque_promise(
                        None,
                        None,
                        fc.name.clone(),
                        &function,
                        &bound,
                    );
                }
                let mut sub = Evaluator::new(imported.symbols, imported.program)
                    .with_module_identity(imported.identity);
                sub.imported_programs = imported.imports;
                sub.hosts = self.hosts.clone();
                sub.natives = self.natives.clone();
                sub.effect_ledger = self.effect_ledger.clone();
                sub.call_depth = self.call_depth + 1;
                sub.eval_default_args(&function, &mut bound)?;
                let result = sub
                    .eval_declared_function_body(&function, &mut bound)?
                    .into_return()
                    .unwrap_or(ConfigValue::Int(0));
                self.absorb_diagnostics(&mut sub);
                return Ok(result);
            }
        }

        match fc.name.as_str() {
            "env" => {
                let key = match self.eval_expr(&fc.args[0], local_scope)? {
                    ConfigValue::Str(s) => s,
                    other => {
                        return Err(EvalErr::CyclicRef {
                            name: format!("env() arg must be str, got {}", other.type_name()),
                            span: Span::dummy(),
                        })
                    }
                };
                std::env::var(&key)
                    .map(ConfigValue::Str)
                    .map_err(|_| EvalErr::EnvVarMissing(key, fc.span.clone()))
            }
            "str" => {
                let val = self.eval_expr(&fc.args[0], local_scope)?;
                Ok(ConfigValue::Str(val.coerce_to_str()))
            }
            name if matches!(name, "int" | "float" | "u64")
                || crate::numeric::FixedKind::from_name(name).is_some() =>
            {
                let input = self.eval_expr(&fc.args[0], local_scope)?;
                let value = crate::runtime::convert_builtin(
                    name,
                    crate::Value::from_config(input),
                    &fc.span,
                )
                .map_err(|error| EvalErr::Fatal {
                    message: error.to_string(),
                    span: fc.span.clone(),
                })?;
                value
                    .try_into_config(&fc.span)
                    .map_err(|error| EvalErr::Fatal {
                        message: error.to_string(),
                        span: fc.span.clone(),
                    })
            }
            "bool" => {
                let val = self.eval_expr(&fc.args[0], local_scope)?;
                match val {
                    ConfigValue::Bool(b) => Ok(ConfigValue::Bool(b)),
                    ConfigValue::Str(s) => match s.trim() {
                        "true" => Ok(ConfigValue::Bool(true)),
                        "false" => Ok(ConfigValue::Bool(false)),
                        other => Err(EvalErr::CyclicRef {
                            name: format!(
                                "cannot convert {:?} to bool (expected \"true\" or \"false\")",
                                other
                            ),
                            span: fc.span.clone(),
                        }),
                    },
                    v => Err(EvalErr::TypeMismatch {
                        expected: "str or bool",
                        got: v.type_name(),
                    }),
                }
            }
            other => Err(EvalErr::CyclicRef {
                name: format!("unknown built-in `{other}`"),
                span: Span::dummy(),
            }),
        }
    }

    fn eval_binop(
        &mut self,
        op: &BinaryOp,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        if op.op == BinOp::Fallback {
            return match self.eval_expr(&op.lhs, local_scope) {
                Ok(val) => Ok(val),
                Err(EvalErr::EnvVarMissing(..)) | Err(EvalErr::ImportRef { .. }) => {
                    self.eval_expr(&op.rhs, local_scope)
                }
                Err(e) => Err(e),
            };
        }

        if matches!(
            op.op,
            BinOp::Eq
                | BinOp::NotEq
                | BinOp::Lt
                | BinOp::Gt
                | BinOp::LtEq
                | BinOp::GtEq
                | BinOp::And
                | BinOp::Or
        ) {
            return self.eval_comparison_or_logical(op, local_scope);
        }

        let lhs = self.eval_expr(&op.lhs, local_scope)?;
        let rhs = self.eval_expr(&op.rhs, local_scope)?;

        match (&op.op, &lhs, &rhs) {
            (operation, ConfigValue::Fixed(a), ConfigValue::Fixed(b)) => {
                match a.checked_binary(*operation, *b) {
                    Some(crate::numeric::FixedOutcome::Number(value)) => {
                        Ok(ConfigValue::Fixed(value))
                    }
                    Some(crate::numeric::FixedOutcome::Bool(value)) => Ok(ConfigValue::Bool(value)),
                    None if matches!(operation, BinOp::Div | BinOp::Rem)
                        && (b.integer() == Some(0)
                            || matches!(b, crate::numeric::FixedValue::F32(0.0))) =>
                    {
                        Err(EvalErr::DivisionByZero(op.span.clone()))
                    }
                    None => Err(EvalErr::Fatal {
                        message: "fixed-width arithmetic overflow".into(),
                        span: op.span.clone(),
                    }),
                }
            }
            (operation, ConfigValue::UInt(a), ConfigValue::UInt(b)) => {
                let (value, name) = match operation {
                    BinOp::Add => (a.checked_add(*b), "addition"),
                    BinOp::Sub => (a.checked_sub(*b), "subtraction"),
                    BinOp::Mul => (a.checked_mul(*b), "multiplication"),
                    BinOp::Div if *b == 0 => return Err(EvalErr::DivisionByZero(op.span.clone())),
                    BinOp::Div => (a.checked_div(*b), "division"),
                    BinOp::Rem if *b == 0 => return Err(EvalErr::DivisionByZero(op.span.clone())),
                    BinOp::Rem => (a.checked_rem(*b), "remainder"),
                    _ => unreachable!("typechecker ensures a u64 arithmetic operator"),
                };
                value.map(ConfigValue::UInt).ok_or_else(|| EvalErr::Fatal {
                    message: format!("integer overflow in {name}"),
                    span: op.span.clone(),
                })
            }
            (BinOp::Add, ConfigValue::Int(a), ConfigValue::Int(b)) => a
                .checked_add(*b)
                .map(ConfigValue::Int)
                .ok_or_else(|| EvalErr::Fatal {
                    message: "integer overflow in addition".into(),
                    span: op.span.clone(),
                }),
            (BinOp::Add, ConfigValue::Float(a), ConfigValue::Float(b)) => {
                Ok(ConfigValue::Float(a + b))
            }
            (BinOp::Add, ConfigValue::Str(a), ConfigValue::Str(b)) => {
                Ok(ConfigValue::Str(format!("{a}{b}")))
            }
            (BinOp::Add, ConfigValue::Shell(a), ConfigValue::Shell(b)) => {
                Ok(ConfigValue::Shell(a.clone().then(b.clone())))
            }
            (BinOp::Sub, ConfigValue::Int(a), ConfigValue::Int(b)) => a
                .checked_sub(*b)
                .map(ConfigValue::Int)
                .ok_or_else(|| EvalErr::Fatal {
                    message: "integer overflow in subtraction".into(),
                    span: op.span.clone(),
                }),
            (BinOp::Sub, ConfigValue::Float(a), ConfigValue::Float(b)) => {
                Ok(ConfigValue::Float(a - b))
            }
            (BinOp::Mul, ConfigValue::Int(a), ConfigValue::Int(b)) => a
                .checked_mul(*b)
                .map(ConfigValue::Int)
                .ok_or_else(|| EvalErr::Fatal {
                    message: "integer overflow in multiplication".into(),
                    span: op.span.clone(),
                }),
            (BinOp::Mul, ConfigValue::Float(a), ConfigValue::Float(b)) => {
                Ok(ConfigValue::Float(a * b))
            }
            (BinOp::Div, ConfigValue::Int(_), ConfigValue::Int(0)) => {
                Err(EvalErr::DivisionByZero(op.span.clone()))
            }
            (BinOp::Div, ConfigValue::Int(a), ConfigValue::Int(b)) => a
                .checked_div(*b)
                .map(ConfigValue::Int)
                .ok_or_else(|| EvalErr::Fatal {
                    message: "integer overflow in division".into(),
                    span: op.span.clone(),
                }),
            (BinOp::Div, ConfigValue::Float(a), ConfigValue::Float(b)) => {
                if *b == 0.0 {
                    Err(EvalErr::DivisionByZero(op.span.clone()))
                } else {
                    Ok(ConfigValue::Float(a / b))
                }
            }
            (BinOp::Rem, ConfigValue::Int(_), ConfigValue::Int(0)) => {
                Err(EvalErr::DivisionByZero(op.span.clone()))
            }
            (BinOp::Rem, ConfigValue::Int(a), ConfigValue::Int(b)) => a
                .checked_rem(*b)
                .map(ConfigValue::Int)
                .ok_or_else(|| EvalErr::Fatal {
                    message: "integer overflow in remainder".into(),
                    span: op.span.clone(),
                }),
            (BinOp::Rem, ConfigValue::Float(a), ConfigValue::Float(b)) => {
                if *b == 0.0 {
                    Err(EvalErr::DivisionByZero(op.span.clone()))
                } else {
                    Ok(ConfigValue::Float(a % b))
                }
            }
            (op_kind, l, r) => unreachable!(
                "evaluator reached invalid binop {:?} on {} and {} — \
                 type checker should have caught this",
                op_kind,
                l.type_name(),
                r.type_name()
            ),
        }
    }

    fn eval_comparison_or_logical(
        &mut self,
        b: &BinaryOp,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        match b.op {
            BinOp::And => {
                let lhs = self.eval_expr(&b.lhs, local_scope)?;
                if let ConfigValue::Bool(false) = &lhs {
                    return Ok(ConfigValue::Bool(false));
                }
                let rhs = self.eval_expr(&b.rhs, local_scope)?;
                match (lhs, rhs) {
                    (ConfigValue::Bool(l), ConfigValue::Bool(r)) => Ok(ConfigValue::Bool(l && r)),
                    _ => unreachable!("typechecker ensures bool operands"),
                }
            }
            BinOp::Or => {
                let lhs = self.eval_expr(&b.lhs, local_scope)?;
                if let ConfigValue::Bool(true) = &lhs {
                    return Ok(ConfigValue::Bool(true));
                }
                let rhs = self.eval_expr(&b.rhs, local_scope)?;
                match (lhs, rhs) {
                    (ConfigValue::Bool(l), ConfigValue::Bool(r)) => Ok(ConfigValue::Bool(l || r)),
                    _ => unreachable!(),
                }
            }
            BinOp::Eq => {
                let lhs = self.eval_expr(&b.lhs, local_scope)?;
                let rhs = self.eval_expr(&b.rhs, local_scope)?;
                Ok(ConfigValue::Bool(lhs == rhs))
            }
            BinOp::NotEq => {
                let lhs = self.eval_expr(&b.lhs, local_scope)?;
                let rhs = self.eval_expr(&b.rhs, local_scope)?;
                Ok(ConfigValue::Bool(lhs != rhs))
            }
            BinOp::Lt => {
                self.eval_numeric_cmp(b, local_scope, |a, b| a < b, |a, b| a < b, |a, b| a < b)
            }
            BinOp::Gt => {
                self.eval_numeric_cmp(b, local_scope, |a, b| a > b, |a, b| a > b, |a, b| a > b)
            }
            BinOp::LtEq => {
                self.eval_numeric_cmp(b, local_scope, |a, b| a <= b, |a, b| a <= b, |a, b| a <= b)
            }
            BinOp::GtEq => {
                self.eval_numeric_cmp(b, local_scope, |a, b| a >= b, |a, b| a >= b, |a, b| a >= b)
            }
            _ => unreachable!(),
        }
    }

    fn eval_numeric_cmp(
        &mut self,
        b: &BinaryOp,
        local_scope: &mut HashMap<String, ConfigValue>,
        int_cmp: impl Fn(i64, i64) -> bool,
        float_cmp: impl Fn(f64, f64) -> bool,
        uint_cmp: impl Fn(u64, u64) -> bool,
    ) -> EvalResult_ {
        let lhs = self.eval_expr(&b.lhs, local_scope)?;
        let rhs = self.eval_expr(&b.rhs, local_scope)?;
        match (lhs, rhs) {
            (ConfigValue::Int(l), ConfigValue::Int(r)) => Ok(ConfigValue::Bool(int_cmp(l, r))),
            (ConfigValue::UInt(l), ConfigValue::UInt(r)) => Ok(ConfigValue::Bool(uint_cmp(l, r))),
            (ConfigValue::Fixed(l), ConfigValue::Fixed(r)) => match l.checked_binary(b.op, r) {
                Some(crate::numeric::FixedOutcome::Bool(value)) => Ok(ConfigValue::Bool(value)),
                _ => unreachable!("typechecker ensures fixed-width comparison"),
            },
            (ConfigValue::Float(l), ConfigValue::Float(r)) => {
                Ok(ConfigValue::Bool(float_cmp(l, r)))
            }
            _ => unreachable!("typechecker ensures numeric operands"),
        }
    }
}

fn shell_scalar_to_string(value: ConfigValue) -> Result<String, EvalErr> {
    match value {
        ConfigValue::Str(value) => Ok(value),
        ConfigValue::Int(value) => Ok(value.to_string()),
        ConfigValue::UInt(value) => Ok(value.to_string()),
        ConfigValue::Fixed(value) => Ok(value.display()),
        ConfigValue::Float(value) => Ok(value.to_string()),
        ConfigValue::Bool(value) => Ok(value.to_string()),
        other => Err(EvalErr::TypeMismatch {
            expected: "primitive",
            got: other.type_name(),
        }),
    }
}

pub(crate) fn lower_shell_expr(expression: &ShellExpr) -> spar_command::ShellPlan {
    spar_command::ShellPlan {
        steps: expression
            .steps
            .iter()
            .map(|(join, step)| {
                let join = match join {
                    ShellJoin::Always => spar_command::Join::Always,
                    ShellJoin::OnSuccess => spar_command::Join::OnSuccess,
                    ShellJoin::OnFailure => spar_command::Join::OnFailure,
                };
                let step = match step {
                    ShellStep::Command(command) => {
                        spar_command::Step::Command(lower_shell_command(command))
                    }
                    ShellStep::Pipeline(commands) => {
                        spar_command::Step::Pipeline(spar_command::PipelinePlan {
                            commands: commands.iter().map(lower_shell_command).collect(),
                        })
                    }
                    ShellStep::MixedPipeline(_) => unreachable!(
                        "mixed structured pipelines must not enter the byte-only shell lowerer"
                    ),
                };
                (join, step)
            })
            .collect(),
    }
}

fn lower_shell_command(command: &ShellCommandExpr) -> spar_command::CommandPlan {
    spar_command::CommandPlan {
        program: command.program.text.clone(),
        args: command.args.iter().map(|word| word.text.clone()).collect(),
        env: command
            .environment
            .iter()
            .map(|entry| spar_command::EnvironmentOverride {
                key: entry.name.clone(),
                value: entry.value.text.clone(),
            })
            .collect(),
        cwd: None,
        stdin: command.stdin.as_ref().map(lower_shell_redirect),
        stdout: command.stdout.as_ref().map(lower_shell_redirect),
        stderr: command.stderr.as_ref().map(lower_shell_redirect),
        redirections: command
            .redirections
            .iter()
            .map(|redirect| spar_command::OrderedRedirection {
                fd: redirect.fd,
                target: match &redirect.target {
                    ShellFdRedirectTarget::File(file) => lower_shell_redirect(file),
                    ShellFdRedirectTarget::Duplicate(fd) => {
                        spar_command::Redirection::DuplicateFd(*fd)
                    }
                },
            })
            .collect(),
        background: command.background,
        glob_args: command
            .args
            .iter()
            .enumerate()
            .filter(|(_, word)| word.glob)
            .map(|(index, _)| index)
            .collect(),
    }
}

fn lower_shell_redirect(redirect: &ShellRedirect) -> spar_command::Redirection {
    spar_command::Redirection::File {
        path: redirect.target.text.clone(),
        mode: redirect.mode.clone(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPlanOutcome {
    pub success: bool,
    pub exit_code: i32,
    pub signal: Option<i32>,
    pub pid: u32,
    pub pipeline: Vec<spar_process::ProcessStatus>,
}

pub fn execute_shell_plan(plan: &spar_command::ShellPlan) -> std::io::Result<ShellPlanOutcome> {
    let options = spar_process::ExecutionOptions::default();
    execute_shell_plan_with_options(plan, &options)
}

/// Names that are always a shell builtin and never a real program on PATH,
/// on any common system -- unlike `echo`, `printf`, `kill`, `read`, `which`,
/// which usually have a genuine standalone binary and so are left to fail
/// with `spar-process`'s ordinary "not found" error instead of this one.
/// Deliberately conservative: a name left off this list just falls through
/// to the normal not-found error rather than risking a wrong claim.
pub(crate) fn is_shell_only_builtin(name: &str) -> bool {
    matches!(
        name,
        "alias"
            | "unalias"
            | "pushd"
            | "popd"
            | "dirs"
            | "hash"
            | "jobs"
            | "fg"
            | "bg"
            | "disown"
            | "source"
            | "."
            | "deactivate"
            | "reload"
            | "logout"
            | "help"
            | "repl"
            | "umask"
            | "ulimit"
    )
}

pub fn execute_shell_plan_with_options(
    plan: &spar_command::ShellPlan,
    options: &spar_process::ExecutionOptions,
) -> std::io::Result<ShellPlanOutcome> {
    struct NativeExecutor<'a> {
        options: &'a spar_process::ExecutionOptions,
        stop: bool,
        last_status: Option<spar_process::PipelineStatus>,
    }

    impl spar_process::StepExecutor for NativeExecutor<'_> {
        type Error = std::io::Error;

        fn run_command(
            &mut self,
            command: &spar_command::CommandPlan,
        ) -> Result<spar_process::ExitStatus, Self::Error> {
            if command.program == "exit" {
                let code = command
                    .args
                    .first()
                    .map(|value| value.parse::<i32>())
                    .transpose()
                    .map_err(|_| std::io::Error::other("exit status must be an integer"))?
                    .unwrap_or(0);
                self.stop = true;
                // The builtin decides the plan's final status, not whatever
                // command ran before it.
                self.last_status = Some(spar_process::PipelineStatus {
                    code,
                    success: code == 0,
                    processes: vec![],
                });
                return Ok(spar_process::ExitStatus {
                    success: code == 0,
                    code: Some(code),
                });
            }
            if command.program == "cd" {
                return self.run_cd(command);
            }
            match spar_process::run_command(command, self.options) {
                Ok(output) => {
                    self.last_status = output.pipeline_status;
                    Ok(output.status)
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::NotFound
                        && is_shell_only_builtin(&command.program) =>
                {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        format!(
                            "`{}` is a Spar shell builtin, not a program on PATH -- it only \
                             runs inside the Spar shell. Install sparsh to run this task.",
                            command.program
                        ),
                    ))
                }
                Err(error) => Err(error),
            }
        }

        fn run_pipeline(
            &mut self,
            pipeline: &spar_command::PipelinePlan,
        ) -> Result<spar_process::ExitStatus, Self::Error> {
            let output = spar_process::run_pipeline(pipeline, self.options)?;
            self.last_status = output.pipeline_status;
            Ok(output.status)
        }

        fn should_stop(&self) -> bool {
            self.stop
        }
    }

    impl NativeExecutor<'_> {
        /// `cd` is never a real program -- every shell implements it
        /// in-process. `spar-process` has no such concept, so a native run
        /// block resolves it here instead of handing it to `execvp` and
        /// getting a confusing `No such file or directory`.
        fn run_cd(
            &mut self,
            command: &spar_command::CommandPlan,
        ) -> std::io::Result<spar_process::ExitStatus> {
            let target = match command.args.first() {
                Some(arg) => arg.clone(),
                None => std::env::var("HOME")
                    .map_err(|_| std::io::Error::other("cd: HOME is not set"))?,
            };
            match std::env::set_current_dir(&target) {
                Ok(()) => {
                    self.last_status = Some(spar_process::PipelineStatus {
                        code: 0,
                        success: true,
                        processes: vec![],
                    });
                    Ok(spar_process::ExitStatus {
                        success: true,
                        code: Some(0),
                    })
                }
                Err(error) => Err(std::io::Error::new(
                    error.kind(),
                    format!("cd: {target}: {error}"),
                )),
            }
        }
    }

    let mut executor = NativeExecutor {
        options,
        stop: false,
        last_status: None,
    };
    spar_process::run_plan(plan, &mut executor).map(|outcome| {
        let status = executor
            .last_status
            .unwrap_or(spar_process::PipelineStatus {
                code: outcome.exit_code,
                success: outcome.success,
                processes: vec![],
            });
        let last = status.processes.last();
        ShellPlanOutcome {
            success: status.success,
            exit_code: status.code,
            signal: last.and_then(|process| process.signal),
            pid: last.map_or(0, |process| process.pid),
            pipeline: status.processes,
        }
    })
}

// ── Function call evaluation ──────────────────────────────────────────────────

impl Evaluator {
    fn allocate_opaque_promise(
        &mut self,
        import_alias: Option<String>,
        group: Option<String>,
        function: String,
        declaration: &FunctionDecl,
        bound_arguments: &HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        let id = self.next_promise_id;
        self.next_promise_id =
            self.next_promise_id
                .checked_add(1)
                .ok_or_else(|| EvalErr::Host {
                    message: "promise identity space exhausted".into(),
                })?;
        let handle = PromiseHandle::new(id);
        let arguments = declaration
            .params
            .iter()
            .filter_map(|parameter| bound_arguments.get(&parameter.name).cloned())
            .collect();
        self.pending_promises.push(PendingPromise {
            handle: handle.clone(),
            import_alias,
            group,
            function,
            arguments,
        });
        Ok(ConfigValue::Promise(handle))
    }

    /// Evaluate a named struct construction in module/config expressions.
    /// Marked constructors receive a partial `self` after field defaults run.
    fn eval_struct_constructor(
        &mut self,
        name: &str,
        type_arguments: &[SparType],
        args: &[CallArg],
        call_span: &Span,
        caller_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        let declaration = self
            .program
            .items
            .iter()
            .find_map(|item| match item {
                TopLevelItem::Struct(decl) if decl.name == name => Some(decl.clone()),
                _ => None,
            })
            .ok_or_else(|| EvalErr::PathNotFound {
                path: name.to_string(),
                span: call_span.clone(),
            })?;
        let constructor = if let Some((_, entry)) = self.symbols.constructor_for(name) {
            Some(
                self.program
                    .items
                    .iter()
                    .find_map(|item| match item {
                        TopLevelItem::Impl(implementation) => implementation
                            .methods
                            .iter()
                            .find(|method| method.function.name_span == entry.function.span)
                            .map(|method| method.function.clone()),
                        _ => None,
                    })
                    .ok_or_else(|| EvalErr::Fatal {
                        message: format!("resolved constructor body for '{name}' is unavailable"),
                        span: call_span.clone(),
                    })?,
            )
        } else {
            None
        };
        let supplied = self.eval_explicit_args(args, caller_scope)?;
        // Guard against a struct whose own default field values (directly,
        // or via another struct's defaults) construct it again — without
        // this, two structs whose defaults reference each other via
        // `Other()` constructor calls recurse until the stack overflows
        // instead of reporting a cyclic reference. Mirrors the
        // `evaluating_structs` guard `eval_struct_by_path` already uses for
        // the bare-name (no-call) nested-field-access path.
        let cycle_key = vec![name.to_string()];
        if self.evaluating_structs.contains(&cycle_key) {
            return Err(EvalErr::CyclicRef {
                name: name.to_string(),
                span: call_span.clone(),
            });
        }
        self.evaluating_structs.insert(cycle_key.clone());
        let result = (|| {
            let declared_fields = declaration.type_decl().fields;
            let mut fields = indexmap::IndexMap::new();
            for field in &declared_fields {
                let value = if constructor.is_none() {
                    supplied.get(&field.name).cloned()
                } else {
                    None
                };
                let value = match value {
                    Some(value) => value,
                    None => match &field.default {
                        Some(default) => self.eval_expr(default, &mut HashMap::new())?,
                        None if constructor.is_some() => continue,
                        None => {
                            return Err(EvalErr::Fatal {
                                message: format!(
                                    "struct '{name}' is missing required field '{}'",
                                    field.name
                                ),
                                span: call_span.clone(),
                            });
                        }
                    },
                };
                fields.insert(field.name.clone(), value);
            }
            let mut result =
                self.named_value(name, NominalKind::Struct, ConfigValue::Object(fields));
            if let ConfigValue::Nominal(nominal) = &mut result {
                nominal.type_arguments = type_arguments.to_vec();
            }
            if let Some(constructor) = constructor {
                let mut bound = supplied;
                bound.insert("self".into(), result);
                let allowed = declared_fields
                    .iter()
                    .map(|field| field.name.clone())
                    .collect();
                let previous = self.constructor_fields.replace(allowed);
                let execution = (|| {
                    self.eval_default_args(&constructor, &mut bound)?;
                    self.eval_declared_function_body(&constructor, &mut bound)
                })();
                self.constructor_fields = previous;
                execution?;
                result = bound.remove("self").ok_or_else(|| EvalErr::Fatal {
                    message: "constructor is missing self".into(),
                    span: call_span.clone(),
                })?;
                let ConfigValue::Nominal(nominal) = &result else {
                    return Err(EvalErr::Fatal {
                        message: "constructor replaced self".into(),
                        span: call_span.clone(),
                    });
                };
                let ConfigValue::Object(values) = &nominal.value else {
                    return Err(EvalErr::Fatal {
                        message: "constructor self has no fields".into(),
                        span: call_span.clone(),
                    });
                };
                for field in &declared_fields {
                    if !values.contains_key(&field.name) {
                        return Err(EvalErr::Fatal {
                            message: format!(
                                "constructor left field '{}' uninitialized",
                                field.name
                            ),
                            span: call_span.clone(),
                        });
                    }
                }
            }
            Ok(result)
        })();
        self.evaluating_structs.remove(&cycle_key);
        result
    }

    fn selected_overload(&self, name: &str, call_span: &Span) -> Option<Span> {
        if !self.symbols.overloads.contains_key(name) {
            return None;
        }
        self.symbols
            .overload_selections
            .lock()
            .expect("selection lock")
            .iter()
            .find(|((file, start, _), _)| *file == call_span.file && *start == call_span.start)
            .map(|(_, declaration)| declaration.clone())
    }

    fn eval_call(
        &mut self,
        name: &str,
        type_arguments: &[SparType],
        args: &[CallArg],
        call_span: &Span,
        caller_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        crate::recursion::with_stack(|| {
            self.eval_call_inner(name, type_arguments, args, call_span, caller_scope)
        })
    }

    #[inline(never)]
    fn eval_call_inner(
        &mut self,
        name: &str,
        type_arguments: &[SparType],
        args: &[CallArg],
        call_span: &Span,
        caller_scope: &mut HashMap<String, ConfigValue>,
    ) -> EvalResult_ {
        if name == "panic" {
            let message = args
                .iter()
                .find(|argument| argument.param_name == "message")
                .ok_or_else(|| EvalErr::Fatal {
                    message: "panic message argument is unavailable".into(),
                    span: Span::dummy(),
                })?;
            let span = message.span.clone();
            let value = self.eval_expr(&message.value, caller_scope)?;
            let ConfigValue::Str(message) = value else {
                return Err(EvalErr::Fatal {
                    message: "panic message must be str".into(),
                    span,
                });
            };
            return Err(EvalErr::Fatal { message, span });
        }
        if self.call_depth >= MAX_CALL_DEPTH {
            return Err(EvalErr::MaxCallDepth {
                name: name.to_string(),
            });
        }
        self.call_depth += 1;

        let selected = self.selected_overload(name, call_span);
        if self.symbols.overloads.contains_key(name) && selected.is_none() {
            self.call_depth -= 1;
            return Err(EvalErr::Fatal {
                message: format!("missing checked overload selection for '{name}'"),
                span: call_span.clone(),
            });
        }

        let segments: Vec<&str> = name.split("::").collect();

        if let Some((enum_name, variant, declared)) = self.symbols.enum_constructor(name) {
            let supplied = self.eval_explicit_args(args, caller_scope)?;
            let mut fields = indexmap::IndexMap::new();
            fields.insert(
                crate::runtime::VARIANT_TAG.into(),
                ConfigValue::Str(variant.clone()),
            );
            for (field, _) in declared {
                let value = supplied
                    .get(&field)
                    .cloned()
                    .ok_or_else(|| EvalErr::Fatal {
                        message: format!("enum variant '{name}' is missing field '{field}'"),
                        span: call_span.clone(),
                    })?;
                fields.insert(field, value);
            }
            self.call_depth -= 1;
            return Ok(self.named_value(
                &enum_name,
                NominalKind::Enum(variant),
                ConfigValue::Object(fields),
            ));
        }

        if segments.len() == 3 {
            // Cross-file functionGroup call: alias::Group::fn(args)
            let alias = segments[0];
            let group = segments[1];
            let fn_name = segments[2];
            if let Some(imported) = self.imported_programs.get(alias).cloned() {
                let func_decl = imported.program.items.iter().find_map(|item| {
                    if let TopLevelItem::FunctionGroup(g) = item {
                        if g.name == group && !g.is_private {
                            return g
                                .functions
                                .iter()
                                .find(|f| {
                                    f.name == fn_name
                                        && !f.is_private
                                        && selected.as_ref().is_none_or(|span| f.name_span == *span)
                                })
                                .cloned();
                        }
                    }
                    None
                });
                if let Some(fd) = func_decl {
                    let mut local_scope = self.eval_explicit_args(args, caller_scope)?;
                    if fd.is_async {
                        self.call_depth -= 1;
                        return self.allocate_opaque_promise(
                            Some(alias.to_string()),
                            Some(group.to_string()),
                            fn_name.to_string(),
                            &fd,
                            &local_scope,
                        );
                    }
                    let mut sub = Evaluator::new(imported.symbols, imported.program)
                        .with_module_identity(imported.identity);
                    sub.imported_programs = imported.imports;
                    sub.hosts = self.hosts.clone();
                    sub.natives = self.natives.clone();
                    // Imported functions execute in the caller's runtime session. Moving the
                    // context (rather than creating a fresh one rooted at the imported file)
                    // preserves cwd, environment, redirected IO, resources, and cancellation.
                    // Any intentional context mutations performed by the function therefore
                    // remain visible to its caller.
                    let caller_context = std::mem::replace(
                        &mut self.runtime_context,
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir),
                    );
                    sub.runtime_context = caller_context;
                    sub.effect_ledger = self.effect_ledger.clone();
                    sub.call_depth = self.call_depth;
                    let result = (|| {
                        sub.eval_default_args(&fd, &mut local_scope)?;
                        sub.eval_declared_function_body(&fd, &mut local_scope)
                    })();
                    self.runtime_context = std::mem::replace(
                        &mut sub.runtime_context,
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir),
                    );
                    self.absorb_diagnostics(&mut sub);
                    let result = result?.into_return().unwrap_or(ConfigValue::Int(0));
                    self.call_depth -= 1;
                    return Ok(result);
                }
            }
            self.call_depth -= 1;
            return Err(EvalErr::ImportRef {
                alias: alias.to_string(),
                symbol: format!("{group}::{fn_name}"),
            });
        }

        if segments.len() == 2 {
            let ns = segments[0];
            let fn_name = segments[1];

            // Local functionGroup call: Group::fn(args)
            let group_call = self.program.items.iter().find_map(|item| {
                if let TopLevelItem::FunctionGroup(g) = item {
                    if g.name == ns {
                        return g
                            .functions
                            .iter()
                            .find(|f| {
                                f.name == fn_name
                                    && selected.as_ref().is_none_or(|span| f.name_span == *span)
                            })
                            .cloned();
                    }
                }
                None
            });
            if let Some(fd) = group_call {
                let mut local_scope = self.eval_explicit_args(args, caller_scope)?;
                if fd.is_async {
                    self.call_depth -= 1;
                    return self.allocate_opaque_promise(
                        None,
                        Some(ns.to_string()),
                        fn_name.to_string(),
                        &fd,
                        &local_scope,
                    );
                }
                self.eval_default_args(&fd, &mut local_scope)?;
                let result = self
                    .eval_declared_function_body(&fd, &mut local_scope)?
                    .into_return()
                    .unwrap_or(ConfigValue::Int(0));
                self.call_depth -= 1;
                return Ok(result);
            }

            // Cross-file plain function call: alias::fn(args)
            if let Some(imported) = self.imported_programs.get(ns).cloned() {
                let func_decl = imported.program.items.iter().find_map(|item| {
                    if let TopLevelItem::Function(f) = item {
                        if f.name == fn_name
                            && !f.is_private
                            && selected.as_ref().is_none_or(|span| f.name_span == *span)
                        {
                            return Some(f.clone());
                        }
                    }
                    None
                });
                if let Some(fd) = func_decl {
                    let mut local_scope = self.eval_explicit_args(args, caller_scope)?;
                    if fd.is_async {
                        self.call_depth -= 1;
                        return self.allocate_opaque_promise(
                            Some(ns.to_string()),
                            None,
                            fn_name.to_string(),
                            &fd,
                            &local_scope,
                        );
                    }
                    let mut sub = Evaluator::new(imported.symbols, imported.program)
                        .with_module_identity(imported.identity);
                    sub.imported_programs = imported.imports;
                    sub.hosts = self.hosts.clone();
                    sub.natives = self.natives.clone();
                    // Imported functions execute in the caller's runtime session. Moving the
                    // context (rather than creating a fresh one rooted at the imported file)
                    // preserves cwd, environment, redirected IO, resources, and cancellation.
                    // Any intentional context mutations performed by the function therefore
                    // remain visible to its caller.
                    let caller_context = std::mem::replace(
                        &mut self.runtime_context,
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir),
                    );
                    sub.runtime_context = caller_context;
                    sub.effect_ledger = self.effect_ledger.clone();
                    sub.call_depth = self.call_depth;
                    let result = (|| {
                        sub.eval_default_args(&fd, &mut local_scope)?;
                        sub.eval_declared_function_body(&fd, &mut local_scope)
                    })();
                    self.runtime_context = std::mem::replace(
                        &mut sub.runtime_context,
                        crate::runtime::RuntimeContext::for_base_dir(&imported.base_dir),
                    );
                    self.absorb_diagnostics(&mut sub);
                    let result = result?.into_return().unwrap_or(ConfigValue::Int(0));
                    self.call_depth -= 1;
                    return Ok(result);
                }
            }
            // Registered host function: ns::fn(args)
            if let Some(host_fn) = self.hosts.get(ns, fn_name).cloned() {
                let bound = self.eval_explicit_args(args, caller_scope)?;
                let ordered: Vec<ConfigValue> = host_fn
                    .params
                    .iter()
                    .map(|(param_name, _)| bound[param_name].clone())
                    .collect();
                self.call_depth -= 1;
                return host_fn.call(&ordered).map_err(|e| EvalErr::Host {
                    message: e.to_string(),
                });
            }
            if let Some(signature) = self
                .symbols
                .natives
                .get(&(ns.to_string(), fn_name.to_string()))
                .cloned()
            {
                let bound = self.eval_explicit_args(args, caller_scope)?;
                let ordered = signature
                    .params
                    .iter()
                    .map(|(param_name, _)| {
                        bound
                            .get(param_name)
                            .cloned()
                            .map(crate::runtime::Value::from_config)
                            .ok_or_else(|| EvalErr::Host {
                                message: format!("missing native argument '{param_name}'"),
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                self.call_depth -= 1;
                return self
                    .natives
                    .call(signature.id, &mut self.runtime_context, &ordered, call_span)
                    .and_then(|value| value.try_into_config(call_span))
                    .map_err(|error| EvalErr::Host {
                        message: error.to_string(),
                    });
            }

            self.call_depth -= 1;
            return Err(EvalErr::ImportRef {
                alias: ns.to_string(),
                symbol: fn_name.to_string(),
            });
        }

        // 1 segment: local plain function call.
        let func_decl = self.program.items.iter().find_map(|item| {
            if let TopLevelItem::Function(f) = item {
                if f.name == name && selected.as_ref().is_none_or(|span| f.name_span == *span) {
                    return Some(f.clone());
                }
            }
            None
        });
        let Some(func_decl) = func_decl else {
            // Not a function: a canonical struct called as a constructor.
            // The resolver guarantees one of the two exists.
            self.call_depth -= 1;
            return self.eval_struct_constructor(
                name,
                type_arguments,
                args,
                call_span,
                caller_scope,
            );
        };

        let mut local_scope = self.eval_explicit_args(args, caller_scope)?;
        if func_decl.is_async {
            self.call_depth -= 1;
            return self.allocate_opaque_promise(
                None,
                None,
                name.to_string(),
                &func_decl,
                &local_scope,
            );
        }
        self.eval_default_args(&func_decl, &mut local_scope)?;

        let result = self
            .eval_declared_function_body(&func_decl, &mut local_scope)?
            .into_return()
            // resolver ensures every path returns, except a `void`
            // function's implicit fallthrough, whose value a caller can
            // never observe (the typechecker forbids storing it).
            .unwrap_or(ConfigValue::Int(0));

        self.call_depth -= 1;
        Ok(result)
    }

    fn eval_explicit_args(
        &mut self,
        args: &[CallArg],
        caller_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<HashMap<String, ConfigValue>, EvalErr> {
        let mut local_scope = HashMap::new();
        for arg in args {
            let value = self.eval_expr(&arg.value, caller_scope)?;
            local_scope.insert(arg.param_name.clone(), value);
        }
        Ok(local_scope)
    }

    fn eval_default_args(
        &mut self,
        function: &FunctionDecl,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<(), EvalErr> {
        for param in &function.params {
            if local_scope.contains_key(&param.name) {
                continue;
            }
            if let Some(default) = &param.default {
                let value = self.eval_expr(default, &mut HashMap::new())?;
                local_scope.insert(param.name.clone(), value);
            }
        }
        Ok(())
    }

    fn eval_declared_function_body(
        &mut self,
        function: &FunctionDecl,
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<StatementFlow, EvalErr> {
        let shell_result = matches!(&function.ret, SparType::Applied { name, arguments } if name == "ShellResult" && arguments.len() == 2);
        let previous_depth =
            std::mem::replace(&mut self.shell_result_depth, usize::from(shell_result));
        let result = match self.eval_func_stmts(&function.body.stmts, local_scope) {
            Err(EvalErr::Return(value)) => Ok(StatementFlow::Return(value)),
            other => other,
        };
        self.shell_result_depth = previous_depth;
        result
    }

    fn eval_func_stmts(
        &mut self,
        stmts: &[FuncStmt],
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<StatementFlow, EvalErr> {
        match self.eval_func_stmts_inner(stmts, local_scope) {
            Err(EvalErr::Break) => Ok(StatementFlow::Break),
            Err(EvalErr::Continue) => Ok(StatementFlow::Continue),
            other => other,
        }
    }

    fn eval_func_stmts_inner(
        &mut self,
        stmts: &[FuncStmt],
        local_scope: &mut HashMap<String, ConfigValue>,
    ) -> Result<StatementFlow, EvalErr> {
        for stmt in stmts {
            match stmt {
                FuncStmt::TupleBinding {
                    names, value, span, ..
                } => {
                    let value = self.eval_expr(value, local_scope)?;
                    let ConfigValue::List(items) = value else {
                        return Err(EvalErr::Fatal {
                            message: "tuple binding requires a tuple".into(),
                            span: span.clone(),
                        });
                    };
                    if items.len() != names.len() {
                        return Err(EvalErr::Fatal {
                            message: "tuple binding length mismatch".into(),
                            span: span.clone(),
                        });
                    }
                    for ((name, _), item) in names.iter().zip(items) {
                        local_scope.insert(name.clone(), item);
                    }
                }
                FuncStmt::LocalVar(lv) => {
                    let val = self.eval_expr(&lv.value.clone(), local_scope)?;
                    local_scope.insert(lv.name.clone(), val);
                }
                FuncStmt::Expression(expr, span) => {
                    // Where the statement's first command was written, so a
                    // spawn failure points at it instead of the whole block.
                    let first_command_span = match expr {
                        Expr::Shell(shell) => shell.steps.first().map(|(_, step)| match step {
                            ShellStep::Command(command) => command.program.span.clone(),
                            ShellStep::Pipeline(commands) => commands
                                .first()
                                .map(|command| command.program.span.clone())
                                .unwrap_or_else(|| span.clone()),
                            ShellStep::MixedPipeline(_) => span.clone(),
                        }),
                        _ => None,
                    };
                    let value = self.eval_expr(expr, local_scope)?;
                    if self.shell_result_depth > 0 || matches!(expr, Expr::Shell(s) if s.run_now) {
                        if let ConfigValue::Shell(mut plan) = value {
                            let cwd = spar_command::WorkingDirectory::Path(
                                self.runtime_context.cwd().to_string_lossy().into_owned(),
                            );
                            for (_, step) in &mut plan.steps {
                                match step {
                                    spar_command::Step::Command(command) => {
                                        if command.cwd.is_none() {
                                            command.cwd = Some(cwd.clone());
                                        }
                                    }
                                    spar_command::Step::Pipeline(pipeline) => {
                                        for command in &mut pipeline.commands {
                                            if command.cwd.is_none() {
                                                command.cwd = Some(cwd.clone());
                                            }
                                        }
                                    }
                                }
                            }
                            let options = spar_process::ExecutionOptions {
                                environment: Some(self.runtime_context.environment_pairs()),
                                ..spar_process::ExecutionOptions::default()
                            };
                            let outcome = execute_shell_plan_with_options(&plan, &options)
                                .map_err(|error| EvalErr::Fatal {
                                    message: crate::error::shell_spawn_message(
                                        plan_first_program(&plan),
                                        &error,
                                    ),
                                    span: first_command_span
                                        .clone()
                                        .unwrap_or_else(|| span.clone()),
                                })?;
                            self.runtime_context.set_last_exit_code(outcome.exit_code);
                        }
                    }
                }
                FuncStmt::Assignment { name, value, .. } => {
                    let value = self.eval_expr(value, local_scope)?;
                    if local_scope.contains_key(name) {
                        local_scope.insert(name.clone(), value);
                    } else {
                        self.global_cache.insert(name.clone(), value);
                    }
                }
                FuncStmt::FieldAssignment {
                    base,
                    fields,
                    value,
                    span,
                } => {
                    let value = self.eval_expr(value, local_scope)?;
                    let initializing_field = base == "self"
                        && fields.len() == 1
                        && self
                            .constructor_fields
                            .as_ref()
                            .is_some_and(|allowed| allowed.contains(&fields[0]));
                    if let Some(target) = local_scope.get_mut(base) {
                        assign_config_field_path(target, fields, value, span, initializing_field)?;
                    } else if let Some(target) = self.global_cache.get_mut(base) {
                        assign_config_field_path(target, fields, value, span, false)?;
                    } else {
                        return Err(EvalErr::PathNotFound {
                            path: base.clone(),
                            span: span.clone(),
                        });
                    }
                }
                FuncStmt::Return(ret_value, _) => {
                    let val = match ret_value {
                        // `void` functions never let this value escape — the
                        // typechecker forbids storing a void result — so a
                        // bare `return;` just needs any placeholder here.
                        ReturnValue::Void => ConfigValue::Int(0),
                        ReturnValue::Expr(e) => self.eval_expr(&e.clone(), local_scope)?,
                    };
                    return Ok(StatementFlow::Return(val));
                }
                FuncStmt::Break(_) => return Ok(StatementFlow::Break),
                FuncStmt::Continue(_) => return Ok(StatementFlow::Continue),
                FuncStmt::Try(statement) => {
                    let body_snapshot = local_scope.clone();
                    match self.eval_func_stmts(&statement.body, local_scope) {
                        Ok(flow) => {
                            restore_block_scope(local_scope, &body_snapshot, &statement.body, None);
                            if !matches!(flow, StatementFlow::Normal) {
                                return Ok(flow);
                            }
                        }
                        Err(
                            error @ (EvalErr::Fatal { .. }
                            | EvalErr::Return(_)
                            | EvalErr::Break
                            | EvalErr::Continue),
                        ) => return Err(error),
                        Err(error) => {
                            restore_block_scope(local_scope, &body_snapshot, &statement.body, None);
                            let handler_snapshot = local_scope.clone();
                            if let Some(name) = &statement.catch_name {
                                local_scope.insert(
                                    name.clone(),
                                    ConfigValue::Error {
                                        message: error.into_kl_error().to_string(),
                                        kind: "runtime".into(),
                                        code: 1,
                                        cause: None,
                                    },
                                );
                            }
                            let flow = self.eval_func_stmts(&statement.handler, local_scope)?;
                            restore_block_scope(
                                local_scope,
                                &handler_snapshot,
                                &statement.handler,
                                None,
                            );
                            if let Some(name) = &statement.catch_name {
                                match handler_snapshot.get(name) {
                                    Some(value) => {
                                        local_scope.insert(name.clone(), value.clone());
                                    }
                                    None => {
                                        local_scope.remove(name);
                                    }
                                }
                            }
                            if !matches!(flow, StatementFlow::Normal) {
                                return Ok(flow);
                            }
                        }
                    }
                }
                FuncStmt::For(statement) => {
                    let items = match self.eval_expr(&statement.iterable, local_scope)? {
                        ConfigValue::List(items) => items,
                        other => {
                            return Err(EvalErr::Fatal {
                                message: format!(
                                    "a `for` loop iterates a list, found {}",
                                    other.type_name()
                                ),
                                span: statement.span.clone(),
                            })
                        }
                    };
                    for (index, item) in items.into_iter().enumerate() {
                        let snapshot = local_scope.clone();
                        match &statement.binding {
                            ForBinding::Value { name, .. } => {
                                local_scope.insert(name.clone(), item);
                            }
                            ForBinding::Indexed {
                                index_name,
                                value_name,
                                ..
                            } => {
                                local_scope
                                    .insert(index_name.clone(), ConfigValue::Int(index as i64));
                                local_scope.insert(value_name.clone(), item);
                            }
                        }
                        let body = statement.body.clone();
                        let flow = self.eval_func_stmts(&body, local_scope)?;
                        restore_block_scope(
                            local_scope,
                            &snapshot,
                            &body,
                            Some(&statement.binding),
                        );
                        match flow {
                            StatementFlow::Normal | StatementFlow::Continue => {}
                            StatementFlow::Break => break,
                            flow @ StatementFlow::Return(_) => return Ok(flow),
                        }
                    }
                }
                FuncStmt::While(statement) => loop {
                    if let Some(condition) = &statement.condition {
                        match self.eval_expr(condition, local_scope) {
                            Ok(ConfigValue::Bool(true)) => {}
                            Ok(ConfigValue::Bool(false)) | Err(EvalErr::Break) => break,
                            Err(EvalErr::Continue) => continue,
                            Err(error) => return Err(error),
                            Ok(_) => unreachable!("typechecker ensures bool loop condition"),
                        }
                    }
                    let snapshot = local_scope.clone();
                    let body = statement.body.clone();
                    let flow = self.eval_func_stmts(&body, local_scope)?;
                    restore_block_scope(local_scope, &snapshot, &body, None);
                    match flow {
                        StatementFlow::Normal | StatementFlow::Continue => {}
                        StatementFlow::Break => break,
                        flow @ StatementFlow::Return(_) => return Ok(flow),
                    }
                },
                FuncStmt::If(if_stmt) => {
                    let cond = self.eval_expr(&if_stmt.condition.clone(), local_scope)?;
                    let branch = match cond {
                        ConfigValue::Bool(true) => if_stmt.then_stmts.clone(),
                        ConfigValue::Bool(false) => if_stmt.else_stmts.clone(),
                        _ => unreachable!("typechecker ensures bool condition"),
                    };
                    let snapshot = local_scope.clone();
                    let flow = self.eval_func_stmts(&branch, local_scope)?;
                    restore_block_scope(local_scope, &snapshot, &branch, None);
                    match flow {
                        StatementFlow::Normal => {}
                        flow => return Ok(flow),
                    }
                }
            }
        }
        Ok(StatementFlow::Normal)
    }
}

fn assign_config_field_path(
    target: &mut ConfigValue,
    fields: &[String],
    value: ConfigValue,
    span: &Span,
    allow_new_field: bool,
) -> Result<(), EvalErr> {
    let Some((field, rest)) = fields.split_first() else {
        return Err(EvalErr::Fatal {
            message: "field assignment requires a field path".into(),
            span: span.clone(),
        });
    };
    let got = target.type_name();
    if let ConfigValue::Nominal(nominal) = target {
        if nominal.kind == NominalKind::Struct {
            if nominal
                .private_fields
                .iter()
                .any(|private| private == field)
                && !private_nominal_access_allowed(
                    &nominal.identity,
                    nominal.private_owner_file,
                    span,
                )
            {
                return Err(EvalErr::Fatal {
                    message: format!("field '{field}' is private"),
                    span: span.clone(),
                });
            }
            return assign_config_field_path(
                &mut nominal.value,
                fields,
                value,
                span,
                allow_new_field,
            );
        }
    }
    let ConfigValue::Object(object) = target else {
        return Err(EvalErr::TypeMismatch {
            expected: "Record/struct",
            got,
        });
    };
    if rest.is_empty() {
        if !allow_new_field && !object.contains_key(field) {
            return Err(EvalErr::PathNotFound {
                path: field.clone(),
                span: span.clone(),
            });
        }
        object.insert(field.clone(), value);
        return Ok(());
    }
    let nested = object.get_mut(field).ok_or_else(|| EvalErr::PathNotFound {
        path: field.clone(),
        span: span.clone(),
    })?;
    assign_config_field_path(nested, rest, value, span, false)
}

fn object_field(value: ConfigValue, field: &str, span: &Span) -> EvalResult_ {
    match value {
        ConfigValue::Nominal(nominal) => {
            if nominal
                .private_fields
                .iter()
                .any(|private| private == field)
                && !private_nominal_access_allowed(
                    &nominal.identity,
                    nominal.private_owner_file,
                    span,
                )
            {
                return Err(EvalErr::Fatal {
                    message: format!("field '{field}' is private"),
                    span: span.clone(),
                });
            }
            object_field(nominal.value, field, span)
        }
        ConfigValue::Object(map) => map
            .get(field)
            .cloned()
            .ok_or_else(|| EvalErr::PathNotFound {
                path: field.to_string(),
                span: span.clone(),
            }),
        other => Err(EvalErr::TypeMismatch {
            expected: "Record/struct",
            got: other.type_name(),
        }),
    }
}

fn restore_block_scope(
    scope: &mut HashMap<String, ConfigValue>,
    snapshot: &HashMap<String, ConfigValue>,
    statements: &[FuncStmt],
    loop_binding: Option<&ForBinding>,
) {
    let mut declared: Vec<&str> = statements
        .iter()
        .flat_map(|statement| match statement {
            FuncStmt::LocalVar(declaration) => vec![declaration.name.as_str()],
            FuncStmt::TupleBinding { names, .. } => {
                names.iter().map(|(name, _)| name.as_str()).collect()
            }
            _ => Vec::new(),
        })
        .collect();
    if let Some(binding) = loop_binding {
        match binding {
            ForBinding::Value { name, .. } => declared.push(name),
            ForBinding::Indexed {
                index_name,
                value_name,
                ..
            } => {
                declared.push(index_name);
                declared.push(value_name);
            }
        }
    }
    for name in declared {
        if let Some(previous) = snapshot.get(name) {
            scope.insert(name.to_string(), previous.clone());
        } else {
            scope.remove(name);
        }
    }
}

/// First program of a shell plan, for error messages.
fn plan_first_program(plan: &spar_command::ShellPlan) -> &str {
    match plan.steps.first() {
        Some((_, spar_command::Step::Command(command))) => command.program.as_str(),
        Some((_, spar_command::Step::Pipeline(pipeline))) => pipeline
            .commands
            .first()
            .map(|command| command.program.as_str())
            .unwrap_or(""),
        None => "",
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_ok(src: &str) -> EvalResult {
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let table = crate::resolver::Resolver::new()
            .resolve(&program, &[])
            .expect("resolve");
        crate::typechecker::TypeChecker::check(&program, &table).expect("typecheck");
        Evaluator::evaluate(&program, &table).expect("eval failed")
    }

    fn eval_err(src: &str) -> Vec<String> {
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let table = crate::resolver::Resolver::new()
            .resolve(&program, &[])
            .expect("resolve");
        Evaluator::evaluate(&program, &table)
            .unwrap_err()
            .into_iter()
            .map(|e| e.to_string())
            .collect()
    }

    fn global(result: &EvalResult, name: &str) -> ConfigValue {
        result.globals[name].clone()
    }

    fn output_struct<'a>(
        result: &'a EvalResult,
        name: &str,
    ) -> &'a indexmap::IndexMap<String, ConfigValue> {
        let ConfigValue::Object(root) = &result.globals["sparOutput"] else {
            panic!("expected output root")
        };
        let ConfigValue::Nominal(nominal) = &root[name] else {
            panic!("expected nominal struct value")
        };
        assert_eq!(nominal.identity.name, name);
        assert_eq!(nominal.kind, NominalKind::Struct);
        let ConfigValue::Object(fields) = &nominal.value else {
            panic!("expected struct fields")
        };
        fields
    }

    fn struct_field(result: &EvalResult, path: &[&str], field: &str) -> ConfigValue {
        output_struct(result, path[0])[field].clone()
    }

    #[test]
    fn section_complete_when_var_references_its_field() {
        let src = r#"
struct Man { aster: int = 6; };
struct MetaData {
    tool:    string = "stackforge";
    version: int = Man().aster;
    flag:    bool = false;
};
var x: string = MetaData().tool;
var sparOutput: Record = { Man: Man(); MetaData: MetaData(); };
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let symbols = crate::resolver::Resolver::new()
            .resolve(&program, &[])
            .unwrap();
        let result = Evaluator::evaluate(&program, &symbols).unwrap();

        let metadata = output_struct(&result, "MetaData");

        assert!(
            metadata.contains_key("tool"),
            "MetaData must contain 'tool'"
        );
        assert!(
            metadata.contains_key("version"),
            "MetaData must contain 'version'"
        );
        assert!(
            metadata.contains_key("flag"),
            "MetaData must contain 'flag'"
        );
    }

    #[test]
    fn variable_can_reference_struct_field_correctly() {
        let src = r#"
struct Config { host: string = "localhost"; };
var endpoint: string = Config().host;
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let symbols = crate::resolver::Resolver::new()
            .resolve(&program, &[])
            .unwrap();
        let result = Evaluator::evaluate(&program, &symbols).unwrap();

        assert_eq!(
            result.globals.get("endpoint"),
            Some(&ConfigValue::Str("localhost".to_string()))
        );
    }

    #[test]
    fn test_int_literal() {
        let r = eval_ok("var x: int = 42;");
        assert_eq!(global(&r, "x"), ConfigValue::Int(42));
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn test_float_literal() {
        let r = eval_ok("var x: float = 3.14;");
        assert_eq!(global(&r, "x"), ConfigValue::Float(3.14));
    }

    #[test]
    fn test_bool_true() {
        let r = eval_ok("var x: bool = true;");
        assert_eq!(global(&r, "x"), ConfigValue::Bool(true));
    }

    #[test]
    fn test_bool_false() {
        let r = eval_ok("var x: bool = false;");
        assert_eq!(global(&r, "x"), ConfigValue::Bool(false));
    }

    #[test]
    fn test_string_literal() {
        let r = eval_ok(r#"var x: string = "keel";"#);
        assert_eq!(global(&r, "x"), ConfigValue::Str("keel".into()));
    }

    #[test]
    fn test_int_addition() {
        let r = eval_ok("var x: int = 10 + 32;");
        assert_eq!(global(&r, "x"), ConfigValue::Int(42));
    }

    #[test]
    fn test_int_multiplication() {
        let r = eval_ok("var x: int = 6 * 7;");
        assert_eq!(global(&r, "x"), ConfigValue::Int(42));
    }

    #[test]
    fn test_int_subtraction() {
        let r = eval_ok("var x: int = 50 - 8;");
        assert_eq!(global(&r, "x"), ConfigValue::Int(42));
    }

    #[test]
    fn test_int_division() {
        let r = eval_ok("var x: int = 84 / 2;");
        assert_eq!(global(&r, "x"), ConfigValue::Int(42));
    }

    #[test]
    fn test_float_arithmetic() {
        let r = eval_ok("var x: float = 3.0 * 1.5;");
        assert_eq!(global(&r, "x"), ConfigValue::Float(4.5));
    }

    #[test]
    fn test_division_by_zero_error() {
        let errs = eval_err("var x: int = 10 / 0;");
        assert!(
            errs.iter().any(|e| e.contains("division by zero")),
            "got: {errs:?}"
        );
    }

    #[test]
    fn test_string_concatenation() {
        let r = eval_ok(r#"var x: string = "hel" + "lo";"#);
        assert_eq!(global(&r, "x"), ConfigValue::Str("hello".into()));
    }

    #[test]
    fn test_string_interpolation_str_ref() {
        let r = eval_ok(
            r#"
            var name: string = "world";
            var msg: string = "hello ${global.name}";
        "#,
        );
        assert_eq!(global(&r, "msg"), ConfigValue::Str("hello world".into()));
    }

    #[test]
    fn test_string_interpolation_int_coerced() {
        let r = eval_ok(
            r#"
            var port: int = 3000;
            var bind: string = "0.0.0.0:${global.port}";
        "#,
        );
        assert_eq!(global(&r, "bind"), ConfigValue::Str("0.0.0.0:3000".into()));
    }

    #[test]
    fn test_str_coercion_of_int() {
        let r = eval_ok("var x: string = string(value: 42);");
        assert_eq!(global(&r, "x"), ConfigValue::Str("42".into()));
    }

    #[test]
    fn test_str_coercion_of_bool() {
        let r = eval_ok("var x: string = string(value: true);");
        assert_eq!(global(&r, "x"), ConfigValue::Str("true".into()));
    }

    #[test]
    fn test_env_var_set() {
        std::env::set_var("SPAR_TEST_VAR", "hello");
        let r = eval_ok(r#"var x: string = env(name: "SPAR_TEST_VAR");"#);
        std::env::remove_var("SPAR_TEST_VAR");
        assert_eq!(global(&r, "x"), ConfigValue::Str("hello".into()));
    }

    #[test]
    fn test_env_var_missing_error() {
        std::env::remove_var("SPAR_TEST_MISSING_XYZ");
        let errs = eval_err(r#"var x: string = env(name: "SPAR_TEST_MISSING_XYZ");"#);
        assert!(
            errs.iter()
                .any(|e| e.contains("not set") || e.contains("EnvVar")),
            "got: {errs:?}"
        );
    }

    #[test]
    fn test_env_fallback_var_set() {
        std::env::set_var("SPAR_TEST_VAR2", "set");
        let r = eval_ok(r#"var x: string = env(name: "SPAR_TEST_VAR2") ?? "default";"#);
        std::env::remove_var("SPAR_TEST_VAR2");
        assert_eq!(global(&r, "x"), ConfigValue::Str("set".into()));
    }

    #[test]
    fn test_env_fallback_var_missing() {
        std::env::remove_var("SPAR_TEST_MISSING_XYZ");
        let r = eval_ok(r#"var x: string = env(name: "SPAR_TEST_MISSING_XYZ") ?? "default";"#);
        assert_eq!(global(&r, "x"), ConfigValue::Str("default".into()));
    }

    #[test]
    fn test_namespace_ref_single_segment() {
        let r = eval_ok("var port: int = 3000; var copy: int = port;");
        assert_eq!(global(&r, "copy"), ConfigValue::Int(3000));
    }

    #[test]
    fn test_namespace_ref_global_prefix() {
        let r = eval_ok("var port: int = 3000; var copy: int = global.port;");
        assert_eq!(global(&r, "copy"), ConfigValue::Int(3000));
    }

    #[test]
    fn test_namespace_ref_struct_field() {
        let r = eval_ok("struct Db { pool: int = 5; }; var p: int = Db().pool;");
        assert_eq!(global(&r, "p"), ConfigValue::Int(5));
    }

    #[test]
    fn test_namespace_ref_nested_record_field_3seg() {
        // Bare `Server.rateLimit.enabled` (no instance call) is gone along
        // with struct-as-namespace access generally — `Server().rateLimit.enabled`
        // is the replacement, but only types cleanly through named-struct
        // fields end to end: a `Record`-typed intermediate field makes the
        // final `.enabled` access dynamically-typed, needing a `.asBool()`
        // bridge that this test's bare `eval_ok` (interpreted, not
        // compiled) evaluator can't run — method calls require the
        // compiled runtime. Use a named `RateLimit` struct instead so the
        // whole chain stays statically typed.
        let r = eval_ok(
            r#"
            struct RateLimit { enabled: bool = true; };
            struct Server { rateLimit: RateLimit = RateLimit(); };
            var isDone: bool = Server().rateLimit.enabled;
        "#,
        );
        assert_eq!(global(&r, "isDone"), ConfigValue::Bool(true));
    }

    #[test]
    fn test_forward_reference() {
        let r = eval_ok(
            r#"
            var bind: string = "host:${global.port}";
            var port: int = 9000;
        "#,
        );
        assert_eq!(global(&r, "bind"), ConfigValue::Str("host:9000".into()));
    }

    #[test]
    fn test_cycle_detection_error() {
        let errs = eval_err("var a: string = global.b; var b: string = global.a;");
        assert!(errs.iter().any(|e| e.contains("cyclic")), "got: {errs:?}");
    }

    #[test]
    fn test_simple_struct_evaluation() {
        let r = eval_ok(
            r#"struct Server { port: int = 8080; host: string = "localhost"; }; var sparOutput: Record = { Server: Server(); };"#,
        );
        assert_eq!(
            struct_field(&r, &["Server"], "port"),
            ConfigValue::Int(8080)
        );
        assert_eq!(
            struct_field(&r, &["Server"], "host"),
            ConfigValue::Str("localhost".into())
        );
    }

    #[test]
    fn test_struct_field_references_global() {
        let r =
            eval_ok("var timeout: int = 30; struct Db { timeout: int = global.timeout; }; var sparOutput: Record = { Db: Db(); };");
        assert_eq!(struct_field(&r, &["Db"], "timeout"), ConfigValue::Int(30));
    }

    #[test]
    fn test_spread_merges_fields() {
        let result = eval_ok("struct Defaults { workers: int = 4; timeout: int = 30; }; var server: Record = { ...Defaults(); port: 8080; };");
        let ConfigValue::Object(server) = &result.globals["server"] else {
            panic!("expected record");
        };
        assert_eq!(server["workers"], ConfigValue::Int(4));
        assert_eq!(server["port"], ConfigValue::Int(8080));
    }

    #[test]
    fn test_spread_explicit_overrides_spread() {
        let result = eval_ok("struct Defaults { workers: int = 4; port: int = 3000; }; var server: Record = { ...Defaults(); port: 8080; };");
        let ConfigValue::Object(server) = &result.globals["server"] else {
            panic!("expected record");
        };
        assert_eq!(server["workers"], ConfigValue::Int(4));
        assert_eq!(server["port"], ConfigValue::Int(8080));
    }

    #[test]
    fn test_dynamic_mixed_list() {
        let r = eval_ok(r#"dynamic var tags = [2026, "prod", true];"#);
        match global(&r, "tags") {
            ConfigValue::List(items) => {
                assert_eq!(items[0], ConfigValue::Int(2026));
                assert_eq!(items[1], ConfigValue::Str("prod".into()));
                assert_eq!(items[2], ConfigValue::Bool(true));
            }
            _ => panic!("expected list"),
        }
    }

    #[test]
    fn record_field_stays_nested_value_without_hidden_struct_identity() {
        let r = eval_ok(
            r#"struct Outer { inner: Record = { key: "v"; }; }; var sparOutput: Record = { Outer: Outer(); };"#,
        );
        let outer = output_struct(&r, "Outer");
        let ConfigValue::Object(inner) = &outer["inner"] else {
            panic!("inner must be a dynamic object value");
        };
        assert_eq!(inner["key"], ConfigValue::Str("v".into()));
        assert!(!r
            .structs
            .contains_key(&vec!["Outer".to_string(), "inner".to_string()]));
    }

    #[test]
    fn deeply_nested_records_stay_inline_values() {
        let r = eval_ok(
            "struct A { b: Record = { c: { val: 1; }; }; }; var sparOutput: Record = { A: A(); };",
        );
        let top = output_struct(&r, "A");
        let ConfigValue::Object(b) = &top["b"] else {
            panic!("b must be object")
        };
        let ConfigValue::Object(c) = &b["c"] else {
            panic!("c must be object")
        };
        assert_eq!(c["val"], ConfigValue::Int(1));
        assert_eq!(
            r.structs.len(),
            0,
            "nested records must not create named struct cache entries"
        );
    }

    // ── Group 5: early-return evaluator ──────────────────────────────────────

    #[test]
    fn early_return_scalar_function() {
        let r = eval_ok(
            r#"
            function double(x: int) -> int {
                return x * 2;
            };
            var n: int = double(x: 5);
        "#,
        );
        assert_eq!(global(&r, "n"), ConfigValue::Int(10));
    }

    #[test]
    fn early_return_from_if_branch() {
        let r = eval_ok(
            r#"
            function absVal(x: int) -> int {
                if x < 0 { return 0 - x; } else { return x; }
            };
            var a: int = absVal(x: 0 - 3);
            var b: int = absVal(x: 7);
        "#,
        );
        assert_eq!(global(&r, "a"), ConfigValue::Int(3));
        assert_eq!(global(&r, "b"), ConfigValue::Int(7));
    }

    #[test]
    fn early_return_in_then_branch_else_falls_through() {
        let r = eval_ok(
            r#"
            function clamp(x: int) -> int {
                if x > 100 { return 100; }
                else { return x; }
            };
            var a: int = clamp(x: 200);
            var b: int = clamp(x: 42);
        "#,
        );
        assert_eq!(global(&r, "a"), ConfigValue::Int(100));
        assert_eq!(global(&r, "b"), ConfigValue::Int(42));
    }

    #[test]
    fn named_struct_return_stays_a_normal_field_value() {
        let r = eval_ok(
            r#"
            struct Db { host: string = "localhost"; port: int = 5432; };
            fn makeDb() -> Db {
                return Db();
            };
            struct App { db: Db = makeDb(); };
            var sparOutput: Record = { App: App(); };
        "#,
        );
        let app = output_struct(&r, "App");
        let ConfigValue::Nominal(db) = &app["db"] else {
            panic!("db must be a Db value")
        };
        assert_eq!(db.identity.name, "Db");
        let ConfigValue::Object(db) = &db.value else {
            panic!("db must contain fields")
        };
        assert_eq!(db["host"], ConfigValue::Str("localhost".into()));
        assert_eq!(db["port"], ConfigValue::Int(5432));
        assert!(!r
            .structs
            .contains_key(&vec!["App".to_string(), "db".to_string()]));
    }

    #[test]
    fn local_var_used_in_return_after_if() {
        let r = eval_ok(
            r#"
            function choose(flag: bool) -> int {
                if flag { return 1; }
                else { return 99; }
            };
            var x: int = choose(flag: false);
        "#,
        );
        assert_eq!(global(&r, "x"), ConfigValue::Int(99));
    }

    #[test]
    fn compatibility_evaluator_catches_and_exposes_error_fields() {
        let r = eval_ok(
            r#"
            function recover() -> string {
                try { var impossible: int = 1 / 0; }
                catch err { return err.kind; }
                return "missed";
            };
            var kind: string = recover();
        "#,
        );
        assert_eq!(global(&r, "kind"), ConfigValue::Str("runtime".into()));
    }
}
