use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::depgraph::DeclId;
use crate::error::{Span, SparError};
use crate::loader::LoadedImport;
use crate::naming;

struct LoopDepthGuard<'a> {
    depth: &'a std::cell::Cell<usize>,
    previous: usize,
}

impl Drop for LoopDepthGuard<'_> {
    fn drop(&mut self) {
        self.depth.set(self.previous);
    }
}

fn find_exec_shell_span(expr: &Expr) -> Option<Span> {
    match expr {
        Expr::Scope {
            statements, tail, ..
        } => statements
            .iter()
            .find_map(|stmt| match stmt {
                Statement::LocalVar(local) => find_exec_shell_span(&local.value),
                Statement::TupleBinding { value, .. }
                | Statement::Assignment { value, .. }
                | Statement::FieldAssignment { value, .. }
                | Statement::Expression(value, _)
                | Statement::Return(ReturnValue::Expr(value), _) => find_exec_shell_span(value),
                _ => None,
            })
            .or_else(|| tail.as_ref().and_then(|tail| find_exec_shell_span(tail))),
        Expr::Match {
            scrutinee, arms, ..
        } => find_exec_shell_span(scrutinee)
            .or_else(|| arms.iter().find_map(|arm| find_exec_shell_span(&arm.body))),
        Expr::ExecShell(shell) => Some(shell.span.clone()),
        Expr::Shell(_)
        | Expr::CommandSubstitution(_)
        | Expr::Literal(_)
        | Expr::NamespaceRef(_) => None,
        Expr::String(string) => string.parts.iter().find_map(|part| match part {
            StringPart::Literal(_) => None,
            StringPart::Expr(expr) => find_exec_shell_span(expr),
        }),
        Expr::FieldAccess { base, .. } | Expr::Grouped(base, _) | Expr::TupleField { base, .. } => {
            find_exec_shell_span(base)
        }
        Expr::MethodCall { receiver, args, .. } => find_exec_shell_span(receiver).or_else(|| {
            args.iter()
                .find_map(|argument| find_exec_shell_span(&argument.value))
        }),
        Expr::StructuredPipe { input, stage, .. } => {
            find_exec_shell_span(input).or_else(|| find_exec_shell_span(stage))
        }
        Expr::FnCall(call) => call
            .args
            .iter()
            .find_map(|argument| find_exec_shell_span(&argument.value)),
        Expr::BinaryOp(binary) => {
            find_exec_shell_span(&binary.lhs).or_else(|| find_exec_shell_span(&binary.rhs))
        }
        Expr::List(items, _) | Expr::Tuple(items, _) => items.iter().find_map(find_exec_shell_span),
        Expr::Call { args, .. } => args
            .iter()
            .find_map(|argument| find_exec_shell_span(&argument.value)),
        Expr::Unary { operand, .. } => find_exec_shell_span(operand),
        Expr::Await { value, .. } | Expr::Cast { value, .. } => find_exec_shell_span(value),
        Expr::Index { source, index, .. } => {
            find_exec_shell_span(source).or_else(|| find_exec_shell_span(index))
        }
        Expr::Comprehension { source, body, .. } => {
            find_exec_shell_span(source).or_else(|| find_exec_shell_span(body))
        }
        Expr::Object(items, _) => find_exec_shell_span_in_items(items),
        Expr::Closure { body, .. } => match body {
            ClosureBody::Expr(value) => find_exec_shell_span(value),
            ClosureBody::Block(body) => body.stmts.iter().find_map(|stmt| match stmt {
                Statement::Expression(expr, _) => find_exec_shell_span(expr),
                Statement::LocalVar(local) => find_exec_shell_span(&local.value),
                Statement::TupleBinding { value, .. } => find_exec_shell_span(value),
                Statement::Assignment { value, .. } | Statement::FieldAssignment { value, .. } => {
                    find_exec_shell_span(value)
                }
                Statement::Return(ReturnValue::Expr(value), _) => find_exec_shell_span(value),
                _ => None,
            }),
        },
    }
}

fn find_exec_shell_span_in_items(items: &[ObjectItem]) -> Option<Span> {
    items.iter().find_map(|item| match item {
        ObjectItem::MapEntry { key, value, .. } => {
            find_exec_shell_span(key).or_else(|| find_exec_shell_span(value))
        }
        ObjectItem::Field(field) => match &field.value {
            Some(FieldValue::Expr(expr)) => find_exec_shell_span(expr),
            Some(FieldValue::Object(items)) => find_exec_shell_span_in_items(items),
            None => None,
        },
        ObjectItem::Spread(spread) => find_exec_shell_span(&spread.expr),
    })
}

// ── Exhaustiveness / scope-exit analysis (pure; no resolver state needed) ─────

/// If `stmts` always returns on every path, returns `None`.
/// Otherwise returns `Some(scope)` — names in scope after the sequence falls through.
pub(crate) fn sequence_exit_scope(stmts: &[FuncStmt]) -> Option<HashMap<String, Option<SparType>>> {
    let mut scope: HashMap<String, Option<SparType>> = HashMap::new();
    for stmt in stmts {
        match stmt {
            FuncStmt::Return(_, _) => return None,
            FuncStmt::LocalVar(local) => {
                scope.insert(local.name.clone(), local.ty.clone());
            }
            FuncStmt::TupleBinding { names, ty, .. } => {
                for (index, (name, _)) in names.iter().enumerate() {
                    let item = match ty {
                        Some(SparType::Tuple(items)) => items.get(index).cloned(),
                        _ => None,
                    };
                    scope.insert(name.clone(), item);
                }
            }
            FuncStmt::Expression(Expr::Call { name, .. }, _) if name == "panic" => return None,
            FuncStmt::Expression(_, _) => {}
            FuncStmt::Assignment { .. } | FuncStmt::FieldAssignment { .. } => {}
            FuncStmt::Break(_) | FuncStmt::Continue(_) => {}
            FuncStmt::If(if_stmt) => {
                let then_exit = sequence_exit_scope(&if_stmt.then_stmts);
                let else_exit = sequence_exit_scope(&if_stmt.else_stmts);
                match (then_exit, else_exit) {
                    (None, None) => return None,
                    (Some(names), None) | (None, Some(names)) => scope.extend(names),
                    (Some(then_names), Some(else_names)) => {
                        for (name, ty) in &then_names {
                            if else_names.contains_key(name) {
                                scope.insert(name.clone(), ty.clone());
                            }
                        }
                    }
                }
            }
            // A for-loop never guarantees execution (iterable may be empty).
            FuncStmt::For(_) => {}
            // `loop` with no `break` of its own never falls through; a `while`
            // may run zero times.
            FuncStmt::While(statement) => {
                if statement.condition.is_none() && !contains_own_break(&statement.body) {
                    return None;
                }
            }
            FuncStmt::Try(statement) => {
                let body_exit = sequence_exit_scope(&statement.body);
                let handler_exit = sequence_exit_scope(&statement.handler);
                if body_exit.is_none() && handler_exit.is_none() {
                    return None;
                }
            }
        }
    }
    Some(scope)
}

/// Whether `body` has a `break` that targets the loop that owns it (a `break` inside a
/// nested loop targets that loop instead).
pub(crate) fn contains_own_break(body: &[FuncStmt]) -> bool {
    body.iter().any(|stmt| match stmt {
        FuncStmt::Break(_) => true,
        FuncStmt::If(if_stmt) => {
            contains_own_break(&if_stmt.then_stmts) || contains_own_break(&if_stmt.else_stmts)
        }
        FuncStmt::Try(try_stmt) => {
            contains_own_break(&try_stmt.body) || contains_own_break(&try_stmt.handler)
        }
        _ => false,
    })
}

pub(crate) fn stmts_always_return(stmts: &[FuncStmt]) -> bool {
    sequence_exit_scope(stmts).is_none()
}

fn func_stmt_span(stmt: &FuncStmt) -> Span {
    match stmt {
        FuncStmt::LocalVar(l) => l.span.clone(),
        FuncStmt::TupleBinding { span, .. } => span.clone(),
        FuncStmt::Expression(_, span) => span.clone(),
        FuncStmt::Assignment { span, .. } | FuncStmt::FieldAssignment { span, .. } => span.clone(),
        FuncStmt::If(i) => i.span.clone(),
        FuncStmt::Return(_, s) => s.clone(),
        FuncStmt::For(statement) => statement.span.clone(),
        FuncStmt::While(statement) => statement.span.clone(),
        FuncStmt::Break(span) | FuncStmt::Continue(span) => span.clone(),
        FuncStmt::Try(statement) => statement.span.clone(),
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum GlobalEntry {
    Var {
        ty: SparType,
        exported: bool,
        mutable: bool,
        span: Span,
    },
    Dynamic {
        span: Span,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StructEntry {
    pub fields: HashMap<String, FieldEntry>,
    pub exported: bool,
    pub private: bool,
    /// The struct's `-> TypeName` binding, if any. Only ever set for a
    /// top-level struct (nested structs can't declare their own binding —
    /// their shape comes from the enclosing binding's `TypeFieldShape`).
    /// Lets the typechecker resolve a spread source's declared shape
    /// without needing to walk back through the raw `Program` AST.
    pub type_binding: Option<SparType>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FieldEntry {
    /// `None` when the field's type is inferred from a `-> TypeName`
    /// binding rather than declared explicitly (see `FieldDecl.ty`).
    pub ty: Option<SparType>,
    #[serde(default)]
    pub is_private: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportEntry {
    pub path: String,
    pub span: Span,
    #[serde(default)]
    pub global_types: HashMap<String, SparType>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FunctionEntry {
    pub type_parameters: Vec<TypeParameter>,
    pub params: Vec<(String, SparType)>,
    pub default_params: HashSet<String>,
    pub ret: SparType,
    pub is_async: bool,
    #[serde(default)]
    pub is_const: bool,
    pub span: Span,
    pub closure_deps: HashSet<DeclId>,
    pub is_private: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MethodEntry {
    pub function: FunctionEntry,
    pub owner: String,
    pub has_receiver: bool,
    pub receiver_mutable: bool,
    #[serde(default)]
    pub is_constructor: bool,
    /// Present for runtime-native methods. User `impl` methods leave this unset.
    pub native_method: Option<crate::runtime::NativeMethodId>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypeEntry {
    pub type_parameters: Vec<TypeParameter>,
    #[serde(default)]
    pub alias: Option<SparType>,
    pub fields: Vec<TypeField>,
    pub exported: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FunctionGroupEntry {
    pub is_private: bool,
    pub functions: HashMap<String, FunctionEntry>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EnumEntry {
    pub variants: Vec<String>,
    /// Named fields per variant; unit variants are absent or empty.
    pub variant_fields: HashMap<String, Vec<(String, SparType)>>,
    pub exported: bool,
    pub span: Span,
}

pub type EnumConstructor = (String, String, Vec<(String, SparType)>);

impl SymbolTable {
    pub fn constructor_for(&self, owner: &str) -> Option<(&str, &MethodEntry)> {
        self.methods
            .get(owner)?
            .iter()
            .find_map(|(name, method)| method.is_constructor.then_some((name.as_str(), method)))
    }

    /// `Enum::Variant` for a payload variant: `(enum, variant, declared fields)`.
    pub fn enum_constructor(&self, name: &str) -> Option<EnumConstructor> {
        let (enum_name, variant) = name.split_once("::")?;
        let fields = self.enums.get(enum_name)?.variant_fields.get(variant)?;
        Some((enum_name.to_string(), variant.to_string(), fields.clone()))
    }
}

impl EnumEntry {
    /// True when at least one variant carries fields; such enums use the payload runtime shape.
    pub fn is_payload(&self) -> bool {
        !self.variant_fields.is_empty()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskEntry {
    pub params: Vec<(String, SparType)>,
    #[serde(default)]
    pub default_params: HashSet<String>,
    #[serde(default)]
    pub variadic_params: HashSet<String>,
    pub depends_on: Vec<String>,
    pub span: Span,
    pub name_span: Span,
}

pub type OverloadSelections = std::sync::Arc<std::sync::Mutex<HashMap<(u32, usize, usize), Span>>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SymbolTable {
    pub globals: HashMap<String, GlobalEntry>,
    #[serde(with = "crate::compiled::map_as_pairs")]
    pub structs: HashMap<Vec<String>, StructEntry>,
    pub imports: HashMap<String, ImportEntry>,
    pub functions: HashMap<String, FunctionEntry>,
    /// Additional same-name declarations, in source order. The first remains
    /// in `functions` so existing single-function lookup stays unchanged.
    #[serde(default)]
    pub overloads: HashMap<String, Vec<FunctionEntry>>,
    /// Call name span -> selected declaration name span, filled by type checking.
    #[serde(skip)]
    pub overload_selections: OverloadSelections,
    pub imported_functions: HashMap<String, FunctionEntry>,
    pub methods: HashMap<String, HashMap<String, MethodEntry>>,
    /// Qualified imported method -> namespace alias and provider impl owner.
    #[serde(default)]
    pub imported_method_targets: HashMap<String, (String, String)>,
    pub traits: HashMap<String, TraitDecl>,
    pub trait_impls: HashSet<(String, String)>,
    pub types: HashMap<String, TypeEntry>,
    pub enums: HashMap<String, EnumEntry>,
    pub function_groups: HashMap<String, FunctionGroupEntry>,
    pub tasks: HashMap<String, TaskEntry>,
    /// Registered host functions' signatures, keyed by (namespace, name) —
    /// empty unless the resolver was built with `Resolver::new().with_hosts(...)`.
    #[serde(with = "crate::compiled::map_as_pairs")]
    pub hosts: HashMap<(String, String), crate::host::HostSignature>,
    /// Built-in/private runtime-native function signatures.
    #[serde(with = "crate::compiled::map_as_pairs")]
    pub natives: HashMap<(String, String), crate::runtime::NativeSignature>,
    /// Interactive input may `await` at the top level (the session runs the
    /// expression inside an async wrapper); ordinary programs may not.
    pub top_level_await: bool,
    /// Values of top-level `const` declarations, evaluated at compile time.
    pub constants: HashMap<String, crate::ConfigValue>,
    #[serde(skip)]
    pub warnings: Vec<naming::NamingWarning>,
}

impl SymbolTable {
    pub fn implements_trait(&self, ty: &SparType, trait_name: &str) -> bool {
        let Some(declaration) = self.traits.get(trait_name) else {
            return false;
        };
        if trait_identity(declaration).starts_with("builtin::")
            && core_primitive_trait(ty, trait_name)
        {
            return true;
        }
        let owner = match ty {
            SparType::Named(name) | SparType::Applied { name, .. } => name,
            _ => return false,
        };
        self.trait_impls
            .contains(&(trait_identity(declaration), owner.clone()))
    }

    pub fn lookup_task(&self, name: &str) -> Option<&TaskEntry> {
        self.tasks.get(name)
    }
    pub fn lookup_global(&self, name: &str) -> Option<&GlobalEntry> {
        self.globals.get(name)
    }

    pub fn lookup_struct(&self, path: &[String]) -> Option<&StructEntry> {
        self.structs.get(path)
    }

    pub fn lookup_import(&self, alias: &str) -> Option<&ImportEntry> {
        self.imports.get(alias)
    }

    pub fn lookup_function(&self, name: &str) -> Option<&FunctionEntry> {
        self.functions.get(name)
    }

    pub fn lookup_function_group(&self, name: &str) -> Option<&FunctionGroupEntry> {
        self.function_groups.get(name)
    }

    pub fn lookup_method(&self, owner: &str, name: &str) -> Option<&MethodEntry> {
        self.methods
            .get(owner)
            .and_then(|methods| methods.get(name))
            .or_else(|| {
                (owner != "Any")
                    .then(|| {
                        self.methods
                            .get("Any")
                            .and_then(|methods| methods.get(name))
                    })
                    .flatten()
            })
    }

    pub fn lookup_type(&self, name: &str) -> Option<&TypeEntry> {
        self.types.get(name)
    }
}

fn trait_identity(declaration: &TraitDecl) -> String {
    declaration.origin.as_ref().map_or_else(
        || format!("local::{}", declaration.name),
        |origin| {
            format!(
                "{}::{}",
                origin.display(),
                declaration
                    .origin_name
                    .as_deref()
                    .unwrap_or(&declaration.name)
            )
        },
    )
}

fn core_primitive_trait(ty: &SparType, trait_name: &str) -> bool {
    match ty {
        SparType::Str | SparType::Int | SparType::UInt | SparType::Bool => matches!(
            trait_name,
            "Debug" | "Clone" | "PartialEq" | "Eq" | "Hash" | "Default"
        ),
        SparType::Fixed(kind) if kind.is_integer() => matches!(
            trait_name,
            "Debug" | "Clone" | "PartialEq" | "Eq" | "Hash" | "Default"
        ),
        SparType::Float | SparType::Fixed(_) => {
            matches!(trait_name, "Debug" | "Clone" | "PartialEq" | "Default")
        }
        _ => false,
    }
}

fn scoped_native_signatures(
    program: &Program,
    registry: &crate::runtime::NativeRegistry,
) -> HashMap<(String, String), crate::runtime::NativeSignature> {
    let mut signatures = registry.signatures();
    for item in &program.items {
        let TopLevelItem::Struct(decl) = item else {
            continue;
        };
        let Some((path, original)) = &decl.origin else {
            continue;
        };
        if !crate::stdlib::is_bundled_std_path(path) {
            continue;
        }
        for signature in signatures.values_mut() {
            crate::loader::rename_spar_type(&mut signature.ret, original, &decl.name);
            for (_, ty) in &mut signature.params {
                crate::loader::rename_spar_type(ty, original, &decl.name);
            }
        }
    }
    signatures
}

// ── Levenshtein + suggestion helpers ─────────────────────────────────────────

pub(crate) fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let m = a.len();
    let n = b.len();
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, val) in dp[0].iter_mut().enumerate() {
        *val = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            dp[i][j] = if a[i - 1] == b[j - 1] {
                dp[i - 1][j - 1]
            } else {
                1 + dp[i - 1][j].min(dp[i][j - 1]).min(dp[i - 1][j - 1])
            };
        }
    }
    dp[m][n]
}

pub(crate) fn suggest(
    name: &str,
    candidates: impl Iterator<Item = impl AsRef<str>>,
) -> Option<String> {
    candidates
        .map(|c| {
            let s = c.as_ref().to_string();
            let d = levenshtein(name, &s);
            (s, d)
        })
        .filter(|(_, d)| *d > 0 && *d <= 2)
        .min_by_key(|(_, d)| *d)
        .map(|(s, _)| format!("did you mean `{s}`?"))
}

// ── Resolver ──────────────────────────────────────────────────────────────────

pub struct Resolver {
    globals: HashMap<String, GlobalEntry>,
    structs: HashMap<Vec<String>, StructEntry>,
    imports: HashMap<String, ImportEntry>,
    functions: HashMap<String, FunctionEntry>,
    overloads: HashMap<String, Vec<FunctionEntry>>,
    types: HashMap<String, TypeEntry>,
    enums: HashMap<String, EnumEntry>,
    function_groups: HashMap<String, FunctionGroupEntry>,
    tasks: HashMap<String, TaskEntry>,
    loaded_exports: HashMap<String, HashSet<String>>, // alias → exported names
    imported_functions: HashMap<String, FunctionEntry>,
    methods: HashMap<String, HashMap<String, MethodEntry>>,
    traits: HashMap<String, TraitDecl>,
    trait_impls: HashSet<(String, String)>,
    foreign_structs: HashSet<String>,
    hosts: crate::host::HostRegistry,
    natives: crate::runtime::NativeRegistry,
    errors: Vec<SparError>,
    warnings: std::cell::RefCell<Vec<naming::NamingWarning>>,
    current_struct: Option<Vec<String>>,
    current_type_parameters: Vec<TypeParameter>,
    current_native_trusted: bool,
    current_impl: Option<String>,
    current_impl_type: Option<SparType>,
    current_trait_signature: bool,
    active_loop_depth: std::cell::Cell<usize>,
}

impl Resolver {
    fn trait_type_matches(expected: &SparType, actual: &SparType, target: &SparType) -> bool {
        match (expected, actual) {
            (SparType::Named(name), _) if name == "Self" => {
                actual == target || matches!(actual, SparType::Named(other) if other == "Self")
            }
            (SparType::List(left), SparType::List(right)) => {
                Self::trait_type_matches(left, right, target)
            }
            (
                SparType::FixedList {
                    element: left,
                    length: left_length,
                },
                SparType::FixedList {
                    element: right,
                    length: right_length,
                },
            ) => left_length == right_length && Self::trait_type_matches(left, right, target),
            (SparType::Tuple(left), SparType::Tuple(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(a, b)| Self::trait_type_matches(a, b, target))
            }
            (SparType::Union(left), SparType::Union(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(a, b)| Self::trait_type_matches(a, b, target))
            }
            (
                SparType::Applied {
                    name: left_name,
                    arguments: left,
                },
                SparType::Applied {
                    name: right_name,
                    arguments: right,
                },
            ) => {
                left_name == right_name
                    && left.len() == right.len()
                    && left
                        .iter()
                        .zip(right)
                        .all(|(a, b)| Self::trait_type_matches(a, b, target))
            }
            (
                SparType::Function {
                    params: left,
                    return_type: left_ret,
                },
                SparType::Function {
                    params: right,
                    return_type: right_ret,
                },
            ) => {
                left.len() == right.len()
                    && left.iter().zip(right).all(|(a, b)| {
                        a.name == b.name && Self::trait_type_matches(&a.ty, &b.ty, target)
                    })
                    && Self::trait_type_matches(left_ret, right_ret, target)
            }
            _ => expected == actual,
        }
    }

    fn supports_map_key_type(&self, ty: &SparType, parameters: &[TypeParameter]) -> bool {
        match ty {
            SparType::Str
            | SparType::Int
            | SparType::UInt
            | SparType::Fixed(_)
            | SparType::Float
            | SparType::Bool => true,
            SparType::Named(name) => {
                self.enum_has_stable_key_equality(name, &mut HashSet::new())
                    || self.struct_has_key_contract(name)
            }
            SparType::Applied { name, arguments } => {
                self.struct_has_key_contract(name)
                    && arguments
                        .iter()
                        .all(|argument| self.supports_map_key_type(argument, parameters))
            }
            SparType::TypeParameter(name) => parameters.iter().any(|parameter| {
                parameter.name == *name
                    && ["Eq", "Hash"]
                        .iter()
                        .all(|bound| parameter.bounds.iter().any(|declared| declared == bound))
            }),
            _ => false,
        }
    }

    fn struct_has_key_contract(&self, name: &str) -> bool {
        self.structs.contains_key(&vec![name.to_string()])
            && ["Eq", "Hash"].iter().all(|trait_name| {
                self.traits.get(*trait_name).is_some_and(|declaration| {
                    trait_identity(declaration).starts_with("builtin::")
                        && self
                            .trait_impls
                            .contains(&(trait_identity(declaration), name.to_string()))
                })
            })
    }

    fn stable_struct_key_field(&self, ty: &SparType) -> bool {
        match ty {
            SparType::Str | SparType::Int | SparType::UInt | SparType::Bool => true,
            SparType::Fixed(kind) => kind.is_integer(),
            SparType::Named(name) => {
                self.enum_has_stable_key_equality(name, &mut HashSet::new())
                    || self.struct_has_key_contract(name)
            }
            SparType::Applied { name, arguments } => {
                self.struct_has_key_contract(name)
                    && arguments.iter().all(|ty| self.stable_struct_key_field(ty))
            }
            _ => false,
        }
    }

    fn enum_has_stable_key_equality(&self, name: &str, visiting: &mut HashSet<String>) -> bool {
        let Some(entry) = self.enums.get(name) else {
            return false;
        };
        if !visiting.insert(name.to_string()) {
            return false;
        }
        // shortcut: payload enums use ordinary Value equality, so recursive
        // payloads and nested floats need the trait-backed key contract.
        let stable = entry
            .variant_fields
            .values()
            .flatten()
            .all(|(_, ty)| match ty {
                SparType::Str | SparType::Int | SparType::UInt | SparType::Bool => true,
                SparType::Fixed(kind) if kind.is_integer() => true,
                SparType::Named(nested) => self.enum_has_stable_key_equality(nested, visiting),
                _ => false,
            });
        visiting.remove(name);
        stable
    }

    fn function_entry_for_call(&self, name: &str) -> Option<FunctionEntry> {
        let segments: Vec<&str> = name.split("::").collect();
        match segments.as_slice() {
            [function] => self.functions.get(*function).cloned(),
            [group, function] => self
                .function_groups
                .get(*group)
                .and_then(|entry| entry.functions.get(*function))
                .cloned()
                .or_else(|| self.imported_functions.get(name).cloned()),
            _ => None,
        }
    }

    fn resolve_call_type_arguments(
        &self,
        name: &str,
        arguments: &[SparType],
        span: &Span,
    ) -> Result<(), SparError> {
        for argument in arguments {
            self.validate_explicit_type_argument(argument, span)?;
        }
        if let Some(entry) = self.function_entry_for_call(name) {
            let arity = entry.type_parameters.len();
            if arity == 0 && !arguments.is_empty() {
                return Err(SparError::ResolveError {
                    message: format!("function '{name}' does not accept type arguments"),
                    hint: None,
                    span: span.clone(),
                });
            } else if arguments.len() > arity {
                return Err(SparError::ResolveError {
                    message: format!(
                        "function '{name}' accepts at most {arity} type argument{}, found {}",
                        if arity == 1 { "" } else { "s" },
                        arguments.len()
                    ),
                    hint: None,
                    span: span.clone(),
                });
            }
            for (parameter, argument) in entry.type_parameters.iter().zip(arguments) {
                if parameter.is_const != matches!(argument, SparType::ConstLength(_)) {
                    return Err(SparError::ResolveError {
                        message: format!(
                            "parameter '{}' expects {}",
                            parameter.name,
                            if parameter.is_const {
                                "a compile-time integer"
                            } else {
                                "a type"
                            }
                        ),
                        hint: None,
                        span: span.clone(),
                    });
                }
            }
            return Ok(());
        }

        let segments: Vec<&str> = name.split("::").collect();
        if let [namespace, function] = segments.as_slice() {
            if let Some((_, native)) = self.natives.get(namespace, function) {
                return validate_external_type_argument_arity(
                    "native function",
                    name,
                    &native.params,
                    &native.ret,
                    arguments,
                    span,
                );
            }
            if let Some(host) = self.hosts.get(namespace, function) {
                return validate_external_type_argument_arity(
                    "host function",
                    name,
                    &host.params,
                    &host.ret,
                    arguments,
                    span,
                );
            }
        }
        Ok(())
    }

    fn validate_explicit_type_argument(&self, ty: &SparType, span: &Span) -> Result<(), SparError> {
        match ty {
            SparType::UInt | SparType::Fixed(_) => Ok(()),
            SparType::TypeParameter(name) => {
                if self
                    .current_type_parameters
                    .iter()
                    .any(|parameter| parameter.name == *name)
                {
                    Ok(())
                } else {
                    Err(SparError::ResolveError {
                        message: format!("unknown type parameter '{name}'"),
                        hint: None,
                        span: span.clone(),
                    })
                }
            }
            SparType::Named(name) => {
                if matches!(
                    name.as_str(),
                    "Map" | "Lookup" | "Result" | "ShellResult" | "MapEntry"
                ) && !self.types.contains_key(name)
                {
                    Err(SparError::ResolveError {
                        message: format!("type '{name}' expects 2 type arguments"),
                        hint: None,
                        span: span.clone(),
                    })
                } else if matches!(
                    name.as_str(),
                    "Promise" | "Table" | "Stream" | "Sequence" | "Option"
                ) {
                    Err(SparError::ResolveError {
                        message: format!("type '{name}' expects 1 type argument"),
                        hint: None,
                        span: span.clone(),
                    })
                } else if matches!(name.as_str(), "Record" | "Schema" | "Args")
                    || self.types.contains_key(name)
                    || self.enums.contains_key(name)
                    || self.structs.contains_key(&vec![name.clone()])
                {
                    Ok(())
                } else {
                    Err(SparError::ResolveError {
                        message: format!("undefined type: `{name}` is not declared"),
                        hint: None,
                        span: span.clone(),
                    })
                }
            }
            SparType::Applied { name, arguments } => {
                if name == "Map"
                    && arguments.first().is_some_and(|key| {
                        !self.supports_map_key_type(key, &self.current_type_parameters)
                    })
                {
                    let key = &arguments[0];
                    return Err(SparError::ResolveError {
                        message: format!("map key type `{}` has no established stable equality and hash contract", crate::typechecker::display_type(key)),
                        hint: Some("use `string`, `int`, `bool`, `float`, or an enum whose payload fields have stable equality; struct keys need checked Eq and Hash implementations".into()),
                        span: span.clone(),
                    });
                }
                if matches!(
                    name.as_str(),
                    "Map" | "Lookup" | "Result" | "ShellResult" | "MapEntry"
                ) {
                    if arguments.len() != 2 {
                        return Err(SparError::ResolveError {
                            message: format!(
                                "type '{name}' expects 2 type arguments, found {}",
                                arguments.len()
                            ),
                            hint: None,
                            span: span.clone(),
                        });
                    }
                    for argument in arguments {
                        self.validate_explicit_type_argument(argument, span)?;
                    }
                    return Ok(());
                }
                if matches!(
                    name.as_str(),
                    "Promise" | "Table" | "Stream" | "Sequence" | "Option"
                ) {
                    if arguments.len() != 1 {
                        return Err(SparError::ResolveError {
                            message: format!(
                                "type '{name}' expects 1 type argument, found {}",
                                arguments.len()
                            ),
                            hint: None,
                            span: span.clone(),
                        });
                    }
                    return self.validate_explicit_type_argument(&arguments[0], span);
                }
                let Some(entry) = self.types.get(name) else {
                    return Err(SparError::ResolveError {
                        message: format!("undefined type: `{name}` is not declared"),
                        hint: None,
                        span: span.clone(),
                    });
                };
                if entry.type_parameters.len() != arguments.len() {
                    return Err(SparError::ResolveError {
                        message: format!(
                            "type '{name}' expects {} type argument{}, found {}",
                            entry.type_parameters.len(),
                            if entry.type_parameters.len() == 1 {
                                ""
                            } else {
                                "s"
                            },
                            arguments.len()
                        ),
                        hint: None,
                        span: span.clone(),
                    });
                }
                for (parameter, argument) in entry.type_parameters.iter().zip(arguments) {
                    if parameter.is_const != matches!(argument, SparType::ConstLength(_)) {
                        return Err(SparError::ResolveError {
                            message: format!(
                                "parameter '{}' expects {}",
                                parameter.name,
                                if parameter.is_const {
                                    "a compile-time integer"
                                } else {
                                    "a type"
                                }
                            ),
                            hint: None,
                            span: span.clone(),
                        });
                    }
                }
                for argument in arguments {
                    self.validate_explicit_type_argument(argument, span)?;
                }
                Ok(())
            }
            SparType::List(inner) => self.validate_explicit_type_argument(inner, span),
            SparType::FixedList { element, .. } => {
                self.validate_explicit_type_argument(element, span)
            }
            SparType::ConstLength(length) => match length.as_ref() {
                FixedListLength::Resolved(_) => Ok(()),
                FixedListLength::Parameter(name)
                    if self
                        .current_type_parameters
                        .iter()
                        .any(|parameter| parameter.is_const && parameter.name == *name) =>
                {
                    Ok(())
                }
                _ => Err(SparError::ResolveError {
                    message: "const argument must be a nonnegative compile-time integer".into(),
                    hint: None,
                    span: span.clone(),
                }),
            },
            SparType::Union(members) => {
                for member in members {
                    self.validate_explicit_type_argument(member, span)?;
                }
                Ok(())
            }
            SparType::Tuple(items) => {
                for item in items {
                    self.validate_explicit_type_argument(item, span)?;
                }
                Ok(())
            }
            SparType::Function {
                params,
                return_type,
            } => {
                for param in params {
                    self.validate_explicit_type_argument(&param.ty, span)?;
                }
                self.validate_explicit_type_argument(return_type, span)
            }
            SparType::Any
            | SparType::Str
            | SparType::Int
            | SparType::Float
            | SparType::Bool
            | SparType::InlineRecord
            | SparType::Void
            | SparType::Shell
            | SparType::Error => Ok(()),
        }
    }

    pub fn new() -> Self {
        Self {
            globals: HashMap::new(),
            structs: HashMap::new(),
            imports: HashMap::new(),
            functions: HashMap::new(),
            overloads: HashMap::new(),
            types: HashMap::new(),
            enums: HashMap::new(),
            function_groups: HashMap::new(),
            tasks: HashMap::new(),
            loaded_exports: HashMap::new(),
            imported_functions: HashMap::new(),
            methods: HashMap::new(),
            traits: HashMap::new(),
            trait_impls: HashSet::new(),
            foreign_structs: HashSet::new(),
            hosts: crate::host::HostRegistry::default(),
            natives: crate::stdlib::native_registry(),
            errors: Vec::new(),
            warnings: std::cell::RefCell::new(Vec::new()),
            current_struct: None,
            current_type_parameters: Vec::new(),
            current_native_trusted: false,
            current_impl: None,
            current_impl_type: None,
            current_trait_signature: false,
            active_loop_depth: std::cell::Cell::new(0),
        }
    }

    /// Makes `ns::fn(...)` calls into `hosts`' registered namespaces
    /// resolve instead of erroring as undefined — chainable so existing
    /// `Resolver::new().resolve(...)` call sites are unaffected.
    pub fn with_hosts(mut self, hosts: crate::host::HostRegistry) -> Self {
        self.hosts = hosts;
        self
    }

    pub fn with_natives(mut self, natives: crate::runtime::NativeRegistry) -> Self {
        self.natives = natives;
        self
    }

    fn with_loaded(exports: HashMap<String, HashSet<String>>) -> Self {
        Self {
            globals: HashMap::new(),
            structs: HashMap::new(),
            imports: HashMap::new(),
            functions: HashMap::new(),
            overloads: HashMap::new(),
            types: HashMap::new(),
            enums: HashMap::new(),
            function_groups: HashMap::new(),
            tasks: HashMap::new(),
            loaded_exports: exports,
            imported_functions: HashMap::new(),
            methods: HashMap::new(),
            traits: HashMap::new(),
            trait_impls: HashSet::new(),
            foreign_structs: HashSet::new(),
            hosts: crate::host::HostRegistry::default(),
            // Imported-module resolution is still ordinary Spar resolution.
            // In particular, bundled std/prelude functions may contain
            // trusted calls such as `nativeIo::println` or
            // `nativeCore::len`.  Starting this internal resolver with an
            // empty registry made those calls appear undefined on code paths
            // that did not subsequently replace the registry.  Keep the same
            // default as `Resolver::new()` and `CompileOptions::default()`;
            // callers that need a custom registry still overwrite it in
            // `resolve_with_imports_hosts_and_natives`.
            natives: crate::stdlib::native_registry(),
            errors: Vec::new(),
            warnings: std::cell::RefCell::new(Vec::new()),
            current_struct: None,
            current_type_parameters: Vec::new(),
            current_native_trusted: false,
            current_impl: None,
            current_impl_type: None,
            current_trait_signature: false,
            active_loop_depth: std::cell::Cell::new(0),
        }
    }

    /// Resolve a program with no imports (or with a pre-built slice of imports).
    /// The instance-method form enables `Resolver::new().resolve(&prog, &[])`.
    pub fn resolve(
        mut self,
        program: &Program,
        loaded_imports: &[LoadedImport],
    ) -> Result<SymbolTable, Vec<SparError>> {
        // Populate loaded_exports from the slice (use path stem as alias)
        for li in loaded_imports {
            let alias = li
                .path
                .rsplit('/')
                .next()
                .unwrap_or(&li.path)
                .trim_end_matches(".spar")
                .to_string();
            self.loaded_exports
                .insert(alias.clone(), li.exports.clone());
            for (name, declaration) in &li.functions {
                let entry = self.build_function_entry(declaration);
                self.imported_functions.insert(
                    format!(
                        "{}::{name}",
                        li.path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&li.path)
                            .trim_end_matches(".spar")
                    ),
                    entry,
                );
            }
            for (name, declarations) in &li.overloads {
                let qualified = format!("{alias}::{name}");
                for declaration in declarations {
                    let entry = self.build_function_entry(declaration);
                    self.overloads
                        .entry(qualified.clone())
                        .or_default()
                        .push(entry);
                }
            }
            for group in li.function_groups.values() {
                self.register_imported_function_group(&alias, group);
            }
            for (name, declaration) in &li.enums {
                self.register_imported_enum(&alias, name, declaration);
            }
        }
        self.register_native_methods();
        self.register(program);
        for import in self.imports.values_mut() {
            if let Some(loaded) = loaded_imports
                .iter()
                .find(|loaded| loaded.path == import.path)
            {
                import.global_types = loaded.global_types.clone();
            }
        }
        self.check_function_group_import_collisions();
        self.infer_global_types(program);
        self.resolve_program(program);
        self.resolve_function_bodies(program);
        let named_imports: HashMap<String, LoadedImport> = loaded_imports
            .iter()
            .map(|import| {
                let alias = import
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&import.path)
                    .trim_end_matches(".spar")
                    .to_string();
                (alias, import.clone())
            })
            .collect();
        let (constants, const_errors) =
            crate::constants::check_program_with_imports(program, &named_imports);
        self.errors.extend(const_errors);
        if self.errors.is_empty() {
            Ok(SymbolTable {
                globals: self.globals,
                structs: self.structs,
                imports: self.imports,
                functions: self.functions,
                overloads: self.overloads,
                overload_selections: Default::default(),
                imported_functions: self.imported_functions,
                methods: self.methods,
                imported_method_targets: HashMap::new(),
                traits: self.traits,
                trait_impls: self.trait_impls,
                types: self.types,
                enums: self.enums,
                function_groups: self.function_groups,
                tasks: self.tasks,
                hosts: self.hosts.signatures(),
                natives: scoped_native_signatures(program, &self.natives),
                top_level_await: false,
                constants,
                warnings: self.warnings.into_inner(),
            })
        } else {
            Err(self.errors)
        }
    }

    pub fn resolve_with_imports(
        program: &Program,
        loaded: &HashMap<String, LoadedImport>,
    ) -> Result<SymbolTable, Vec<SparError>> {
        Self::resolve_with_imports_and_hosts(program, loaded, crate::host::HostRegistry::default())
    }

    pub fn resolve_with_imports_and_hosts(
        program: &Program,
        loaded: &HashMap<String, LoadedImport>,
        hosts: crate::host::HostRegistry,
    ) -> Result<SymbolTable, Vec<SparError>> {
        Self::resolve_with_imports_hosts_and_natives(
            program,
            loaded,
            hosts,
            crate::stdlib::native_registry(),
        )
    }

    pub fn resolve_with_imports_hosts_and_natives(
        program: &Program,
        loaded: &HashMap<String, LoadedImport>,
        hosts: crate::host::HostRegistry,
        natives: crate::runtime::NativeRegistry,
    ) -> Result<SymbolTable, Vec<SparError>> {
        Self::resolve_with_imports_hosts_and_natives_with_warnings(program, loaded, hosts, natives)
            .0
    }

    pub fn resolve_with_imports_hosts_and_natives_with_warnings(
        program: &Program,
        loaded: &HashMap<String, LoadedImport>,
        hosts: crate::host::HostRegistry,
        natives: crate::runtime::NativeRegistry,
    ) -> (
        Result<SymbolTable, Vec<SparError>>,
        Vec<naming::NamingWarning>,
    ) {
        // Build alias → exported names map
        let exports: HashMap<String, HashSet<String>> = loaded
            .iter()
            .map(|(alias, li)| (alias.clone(), li.exports.clone()))
            .collect();

        let mut r = Resolver::with_loaded(exports);
        r.hosts = hosts;
        r.natives = natives;
        r.register_native_methods();
        let mut imported_method_targets = HashMap::new();
        for (alias, loaded_import) in loaded {
            for (name, declaration) in &loaded_import.functions {
                let entry = r.build_function_entry(declaration);
                r.imported_functions
                    .insert(format!("{alias}::{name}"), entry);
            }
            for (name, declarations) in &loaded_import.overloads {
                let qualified = format!("{alias}::{name}");
                for declaration in declarations {
                    let entry = r.build_function_entry(declaration);
                    r.overloads
                        .entry(qualified.clone())
                        .or_default()
                        .push(entry);
                }
            }
            for group in loaded_import.function_groups.values() {
                r.register_imported_function_group(alias, group);
            }
            for (name, declaration) in &loaded_import.enums {
                r.register_imported_enum(alias, name, declaration);
            }
            for (name, declaration) in &loaded_import.structs {
                let qualified = format!("{alias}::{name}");
                let ty = declaration.type_decl();
                r.types.insert(
                    qualified.clone(),
                    TypeEntry {
                        type_parameters: ty.type_parameters,
                        alias: ty.alias,
                        fields: ty.fields,
                        exported: false,
                        span: declaration.span.clone(),
                    },
                );
                let fields = declaration
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        ObjectItem::Field(field) => Some((
                            field.name.clone(),
                            FieldEntry {
                                ty: field.ty.clone(),
                                is_private: field.is_private,
                                span: field.span.clone(),
                            },
                        )),
                        _ => None,
                    })
                    .collect();
                r.structs.insert(
                    vec![qualified],
                    StructEntry {
                        fields,
                        type_binding: declaration
                            .type_binding
                            .as_ref()
                            .map(|binding| binding.ty.clone()),
                        exported: false,
                        private: true,
                        span: declaration.span.clone(),
                    },
                );
            }
            for (canonical, declaration) in &loaded_import.hidden_structs {
                let ty = declaration.type_decl();
                r.types.entry(canonical.clone()).or_insert(TypeEntry {
                    type_parameters: ty.type_parameters,
                    alias: ty.alias,
                    fields: ty.fields,
                    exported: false,
                    span: declaration.span.clone(),
                });
                let fields = declaration
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        ObjectItem::Field(field) => Some((
                            field.name.clone(),
                            FieldEntry {
                                ty: field.ty.clone(),
                                is_private: field.is_private,
                                span: field.span.clone(),
                            },
                        )),
                        _ => None,
                    })
                    .collect();
                r.structs
                    .entry(vec![canonical.clone()])
                    .or_insert(StructEntry {
                        fields,
                        type_binding: declaration
                            .type_binding
                            .as_ref()
                            .map(|binding| binding.ty.clone()),
                        exported: false,
                        private: true,
                        span: declaration.span.clone(),
                    });
            }
            for (name, methods) in &loaded_import.methods {
                let owner = format!("{alias}::{name}");
                for method in methods {
                    let method_name = method.declaration.function.name.clone();
                    let function = r.build_function_entry(&method.declaration.function);
                    if method.declaration.receiver.is_none() && !function.is_private {
                        r.imported_functions
                            .insert(format!("{owner}::{method_name}"), function.clone());
                    }
                    let entry = MethodEntry {
                        function,
                        owner: owner.clone(),
                        has_receiver: method.declaration.receiver.is_some(),
                        receiver_mutable: method
                            .declaration
                            .receiver
                            .as_ref()
                            .is_some_and(|receiver| receiver.mutable),
                        is_constructor: method
                            .declaration
                            .function
                            .attributes
                            .iter()
                            .any(|attribute| attribute.name == "constructor"),
                        native_method: None,
                    };
                    if r.methods
                        .entry(owner.clone())
                        .or_default()
                        .insert(method_name.clone(), entry)
                        .is_some()
                    {
                        r.push_error(
                            format!(
                                "method '{method_name}' is already defined for struct '{owner}'"
                            ),
                            method.declaration.function.name_span.clone(),
                        );
                    }
                    imported_method_targets.insert(
                        format!("{owner}::{method_name}"),
                        (alias.clone(), method.module_owner.clone()),
                    );
                }
            }
        }
        r.register(program);
        for (alias, import) in &mut r.imports {
            if let Some(loaded_import) = loaded.get(alias) {
                import.global_types = loaded_import.global_types.clone();
            }
        }
        r.check_function_group_import_collisions();
        r.infer_global_types(program);
        r.resolve_program(program);
        r.resolve_function_bodies(program);
        let (constants, const_errors) =
            crate::constants::check_program_with_imports(program, loaded);
        r.errors.extend(const_errors);
        let warnings = r.warnings.into_inner();
        if r.errors.is_empty() {
            let symbols = SymbolTable {
                globals: r.globals,
                structs: r.structs,
                imports: r.imports,
                functions: r.functions,
                overloads: r.overloads,
                overload_selections: Default::default(),
                imported_functions: r.imported_functions,
                methods: r.methods,
                imported_method_targets,
                traits: r.traits,
                trait_impls: r.trait_impls,
                types: r.types,
                enums: r.enums,
                function_groups: r.function_groups,
                tasks: r.tasks,
                hosts: r.hosts.signatures(),
                natives: scoped_native_signatures(program, &r.natives),
                top_level_await: false,
                constants,
                warnings: warnings.clone(),
            };
            (Ok(symbols), warnings)
        } else {
            (Err(r.errors), warnings)
        }
    }

    /// Validates a host-function call's named arguments against its
    /// declared params: every arg name must be declared, and every
    /// declared param must be present — host functions take no defaults.
    fn check_host_call_args(
        &mut self,
        host_fn: &crate::host::HostFunction,
        args: &[CallArg],
        name_span: &Span,
    ) {
        let param_names: HashSet<&str> = host_fn.params.iter().map(|(n, _)| n.as_str()).collect();
        for arg in args {
            if !param_names.contains(arg.param_name.as_str()) {
                self.push_error(
                    format!(
                        "host function '{}::{}' has no param '{}'",
                        host_fn.namespace, host_fn.name, arg.param_name
                    ),
                    arg.param_name_span.clone(),
                );
            }
        }
        let given: HashSet<&str> = args.iter().map(|a| a.param_name.as_str()).collect();
        for (name, _) in &host_fn.params {
            if !given.contains(name.as_str()) {
                self.push_error(
                    format!(
                        "call to host function '{}::{}' is missing required argument '{name}'",
                        host_fn.namespace, host_fn.name
                    ),
                    name_span.clone(),
                );
            }
        }
    }

    fn check_native_call_args(
        &mut self,
        module: &str,
        name: &str,
        signature: &crate::runtime::NativeSignature,
        args: &[CallArg],
        name_span: &Span,
    ) {
        let param_names: HashSet<&str> = signature
            .params
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        for arg in args {
            if !param_names.contains(arg.param_name.as_str()) {
                self.push_error(
                    format!(
                        "native function '{module}::{name}' has no param '{}'",
                        arg.param_name
                    ),
                    arg.param_name_span.clone(),
                );
            }
        }
        let given: HashSet<&str> = args.iter().map(|arg| arg.param_name.as_str()).collect();
        for (param_name, _) in &signature.params {
            if !given.contains(param_name.as_str()) {
                self.push_error(
                    format!(
                        "call to native function '{module}::{name}' is missing required argument '{param_name}'"
                    ),
                    name_span.clone(),
                );
            }
        }
    }

    fn push_error(&mut self, message: impl Into<String>, span: Span) {
        self.errors.push(SparError::ResolveError {
            message: message.into(),
            hint: None,
            span,
        });
    }

    fn push_error_hint(&mut self, message: impl Into<String>, hint: Option<String>, span: Span) {
        self.errors.push(SparError::ResolveError {
            message: message.into(),
            hint,
            span,
        });
    }

    fn check_function_group_import_collisions(&mut self) {
        let colliding: Vec<(String, Span)> = self
            .function_groups
            .iter()
            .filter(|(name, _)| self.imports.contains_key(name.as_str()))
            .map(|(name, entry)| (name.clone(), entry.span.clone()))
            .collect();
        for (name, span) in colliding {
            self.push_error(
                format!(
                    "functionGroup '{name}' has the same name as an import alias — \
                     rename one of them to avoid ambiguous '{name}::...' calls"
                ),
                span,
            );
        }
    }
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new()
    }
}

fn collect_type_parameters(ty: &SparType, out: &mut Vec<String>) {
    match ty {
        SparType::TypeParameter(name) => out.push(name.clone()),
        SparType::List(inner) => collect_type_parameters(inner, out),
        SparType::FixedList { element, .. } => collect_type_parameters(element, out),
        SparType::Tuple(items) => {
            for item in items {
                collect_type_parameters(item, out);
            }
        }
        SparType::Applied { arguments, .. } => {
            for argument in arguments {
                collect_type_parameters(argument, out);
            }
        }
        SparType::Function {
            params,
            return_type,
        } => {
            for param in params {
                collect_type_parameters(&param.ty, out);
            }
            collect_type_parameters(return_type, out);
        }
        _ => {}
    }
}

fn external_type_parameter_names(params: &[(String, SparType)], ret: &SparType) -> Vec<String> {
    let mut names = Vec::new();
    for (_, ty) in params {
        collect_type_parameters(ty, &mut names);
    }
    collect_type_parameters(ret, &mut names);
    let mut seen = HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
}

fn validate_external_type_argument_arity(
    kind: &str,
    name: &str,
    params: &[(String, SparType)],
    ret: &SparType,
    arguments: &[SparType],
    span: &Span,
) -> Result<(), SparError> {
    let arity = external_type_parameter_names(params, ret).len();
    if arity == 0 && !arguments.is_empty() {
        return Err(SparError::ResolveError {
            message: format!("{kind} '{name}' does not accept type arguments"),
            hint: None,
            span: span.clone(),
        });
    }
    if arguments.len() > arity {
        return Err(SparError::ResolveError {
            message: format!(
                "{kind} '{name}' accepts at most {arity} type argument{}, found {}",
                if arity == 1 { "" } else { "s" },
                arguments.len()
            ),
            hint: None,
            span: span.clone(),
        });
    }
    Ok(())
}

// ── Pass 1: Registration ──────────────────────────────────────────────────────

impl Resolver {
    fn register(&mut self, program: &Program) {
        for item in &program.items {
            if let TopLevelItem::Trait(decl) = item {
                self.register_trait(decl);
            }
        }
        for item in &program.items {
            match item {
                TopLevelItem::Import(decl) => self.register_import(decl),
                TopLevelItem::Var(_) => {}
                TopLevelItem::Dynamic(decl) => self.register_dynamic(decl),
                TopLevelItem::Struct(decl) => self.register_struct(decl),
                TopLevelItem::Trait(_) => {}
                TopLevelItem::Impl(_) => {}
                TopLevelItem::Function(decl) => self.register_function(decl),
                TopLevelItem::Schema(_) => {}
                TopLevelItem::Type(decl) => self.register_type(decl),
                TopLevelItem::Enum(decl) => self.register_enum(decl),
                TopLevelItem::FunctionGroup(decl) => self.register_function_group(decl),
                TopLevelItem::SchemaFrom(_) => {} // never reaches the resolver — schema files aren't resolved (loader.rs handles them out-of-band)
                TopLevelItem::Task(_) => {}
                TopLevelItem::Statement(_) => {}
            }
        }
        for item in &program.items {
            if let TopLevelItem::Impl(decl) = item {
                self.register_impl(decl);
            }
        }
        for item in &program.items {
            match item {
                TopLevelItem::Var(decl) => self.register_var(decl),
                TopLevelItem::Task(decl) => self.register_task(decl),
                _ => {}
            }
        }
        for item in &program.items {
            let TopLevelItem::Impl(decl) = item else {
                continue;
            };
            if decl.trait_name.as_deref() != Some("Hash") {
                continue;
            }
            let Some(owner) = self.impl_target_name(&decl.target) else {
                continue;
            };
            if !self.struct_has_key_contract(&owner) {
                self.push_error(format!("Hash for '{owner}' requires Eq"), decl.span.clone());
                continue;
            }
            let fields: Vec<_> = self
                .structs
                .get(&vec![owner.clone()])
                .into_iter()
                .flat_map(|entry| {
                    entry.fields.iter().filter_map(|(name, field)| {
                        field.ty.as_ref().map(|ty| (name.clone(), ty.clone()))
                    })
                })
                .collect();
            for (field, ty) in fields {
                if !self.stable_struct_key_field(&ty)
                    && !matches!(&ty, SparType::TypeParameter(name) if decl.type_parameters.iter().any(|parameter| parameter.name == *name && parameter.bounds.contains(&"Eq".to_string()) && parameter.bounds.contains(&"Hash".to_string())))
                {
                    self.push_error(
                        format!(
                            "field '{field}' of '{owner}' lacks a stable Eq and Hash key contract"
                        ),
                        decl.span.clone(),
                    );
                }
            }
        }
    }

    fn register_type(&mut self, decl: &TypeDecl) {
        if decl.name == "Self" {
            self.push_error(
                "`Self` is reserved for the implementing type",
                decl.name_span.clone(),
            );
            return;
        }
        if decl.name == "Schema" {
            self.push_error(
                "'Schema' is reserved and cannot be used as a type name — \
                 it already means a `schema Name {...}` file-level contract",
                decl.name_span.clone(),
            );
            return;
        }

        if !naming::is_pascal_case(&decl.name) {
            self.push_error_hint(
                format!(
                    "type name '{}' must be PascalCase (start with an uppercase letter, no underscores)",
                    decl.name
                ),
                Some(naming::pascal_case_hint(&decl.name)),
                decl.name_span.clone(),
            );
            // Do NOT return — continue registering so other errors can be found
        }

        if self.types.contains_key(&decl.name) {
            self.push_error(
                format!("type '{}' is already defined", decl.name),
                decl.name_span.clone(),
            );
            return;
        }

        if self.enums.contains_key(&decl.name) {
            self.push_error(
                format!(
                    "'{}' is already declared as an enum — a type can't share a name with an enum",
                    decl.name
                ),
                decl.name_span.clone(),
            );
            return;
        }

        self.types.insert(
            decl.name.clone(),
            TypeEntry {
                type_parameters: decl.type_parameters.clone(),
                alias: decl.alias.clone(),
                fields: decl.fields.clone(),
                exported: decl.exported,
                span: decl.span.clone(),
            },
        );
    }

    fn register_enum(&mut self, decl: &EnumDecl) {
        if decl.name == "Self" {
            self.push_error(
                "`Self` is reserved for the implementing type",
                decl.name_span.clone(),
            );
            return;
        }
        if !naming::is_pascal_case(&decl.name) {
            self.push_error_hint(
                format!(
                    "enum name '{}' must be PascalCase (start with an uppercase letter, no underscores)",
                    decl.name
                ),
                Some(naming::pascal_case_hint(&decl.name)),
                decl.name_span.clone(),
            );
            // Do NOT return — continue registering so other errors can be found
        }

        if self.types.contains_key(&decl.name) {
            self.push_error(
                format!(
                    "'{}' is already declared as a type — an enum can't share a name with a type",
                    decl.name
                ),
                decl.name_span.clone(),
            );
            return;
        }

        if self.enums.contains_key(&decl.name) {
            self.push_error(
                format!("enum '{}' is already defined", decl.name),
                decl.name_span.clone(),
            );
            return;
        }

        // A payload variant is callable as `Enum::Variant(field: value, ...)`; registering it as a
        // function lets name resolution and type checking treat it like any other call. The
        // lowerer turns the call into a variant value instead of a function call.
        for variant in decl
            .variants
            .iter()
            .filter(|variant| !variant.fields.is_empty())
        {
            self.functions.insert(
                format!("{}::{}", decl.name, variant.name),
                FunctionEntry {
                    type_parameters: Vec::new(),
                    params: variant.fields.clone(),
                    default_params: HashSet::new(),
                    ret: SparType::Named(decl.name.clone()),
                    is_async: false,
                    is_const: false,
                    span: decl.span.clone(),
                    closure_deps: HashSet::new(),
                    is_private: false,
                },
            );
        }
        self.enums.insert(
            decl.name.clone(),
            EnumEntry {
                variants: decl
                    .variants
                    .iter()
                    .map(|variant| variant.name.clone())
                    .collect(),
                variant_fields: decl
                    .variants
                    .iter()
                    .filter(|variant| !variant.fields.is_empty())
                    .map(|variant| (variant.name.clone(), variant.fields.clone()))
                    .collect(),
                exported: decl.exported,
                span: decl.span.clone(),
            },
        );
    }

    fn register_function(&mut self, decl: &FunctionDecl) {
        let entry = self.build_function_entry(decl);
        if let Some(first) = self.functions.get(&decl.name) {
            let same_parameters = |other: &FunctionEntry| {
                other.params.len() == entry.params.len()
                    && other
                        .params
                        .iter()
                        .zip(&entry.params)
                        .all(|(left, right)| left == right)
            };
            if same_parameters(first)
                || self
                    .overloads
                    .get(&decl.name)
                    .is_some_and(|others| others.iter().any(same_parameters))
            {
                self.push_error(
                    format!(
                        "function '{}' has a duplicate parameter signature",
                        decl.name
                    ),
                    decl.name_span.clone(),
                );
            } else {
                self.overloads
                    .entry(decl.name.clone())
                    .or_default()
                    .push(entry);
            }
        } else {
            self.functions.insert(decl.name.clone(), entry);
        }
    }

    fn register_imported_function_group(&mut self, alias: &str, group: &FunctionGroupDecl) {
        for declaration in group
            .functions
            .iter()
            .filter(|function| !function.is_private)
        {
            let qualified = format!("{alias}::{}::{}", group.name, declaration.name);
            let entry = self.build_function_entry(declaration);
            match self.imported_functions.entry(qualified.clone()) {
                std::collections::hash_map::Entry::Occupied(_) => {
                    self.overloads.entry(qualified).or_default().push(entry);
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(entry);
                }
            }
        }
    }

    fn register_imported_enum(&mut self, alias: &str, name: &str, declaration: &EnumDecl) {
        self.enums.insert(
            format!("{alias}::{name}"),
            EnumEntry {
                variants: declaration
                    .variants
                    .iter()
                    .map(|variant| variant.name.clone())
                    .collect(),
                variant_fields: declaration
                    .variants
                    .iter()
                    .filter(|variant| !variant.fields.is_empty())
                    .map(|variant| (variant.name.clone(), variant.fields.clone()))
                    .collect(),
                exported: false,
                span: declaration.span.clone(),
            },
        );
    }

    /// Builds a `FunctionEntry` for a single function declaration — naming
    /// convention checks, param validation, and signature capture. Does NOT
    /// check for duplicate names (top-level and functionGroup callers use
    /// different maps and different duplicate-detection scopes) and does NOT
    /// insert into any map — callers own that.
    fn build_function_entry(&mut self, decl: &FunctionDecl) -> FunctionEntry {
        self.validate_type_parameters(&decl.type_parameters);
        if !naming::is_lower_camel_case(&decl.name) {
            self.push_error_hint(
                format!("function name '{}' must be lowerCamelCase", decl.name),
                Some(naming::lower_camel_case_hint(&decl.name)),
                decl.name_span.clone(),
            );
            // continue — still register so subsequent errors can be found
        }
        let mut params: Vec<(String, SparType)> = Vec::new();
        for param in &decl.params {
            if matches!(param.ty, SparType::InlineRecord) {
                self.push_error(
                    format!(
                        "param '{}': struct type is not allowed for function parameters",
                        param.name
                    ),
                    param.span.clone(),
                );
                // Do NOT return — collect further errors
            }
            if !naming::is_lower_camel_case(&param.name) {
                self.push_error_hint(
                    format!("param '{}' must be lowerCamelCase", param.name),
                    Some(naming::lower_camel_case_hint(&param.name)),
                    param.span.clone(),
                );
            }
            params.push((param.name.clone(), param.ty.clone()));
        }
        FunctionEntry {
            type_parameters: decl.type_parameters.clone(),
            params,
            default_params: decl
                .params
                .iter()
                .filter(|param| param.default.is_some())
                .map(|param| param.name.clone())
                .collect(),
            ret: decl.ret.clone(),
            is_async: decl.is_async,
            is_const: decl.is_const,
            span: decl.name_span.clone(),
            closure_deps: HashSet::new(), // computed in Pass 3
            is_private: decl.is_private,
        }
    }

    fn register_function_group(&mut self, decl: &FunctionGroupDecl) {
        if self.function_groups.contains_key(&decl.name) {
            self.push_error(
                format!("functionGroup '{}' is already defined", decl.name),
                decl.name_span.clone(),
            );
            return;
        }
        if !naming::is_pascal_case(&decl.name) {
            self.push_error_hint(
                format!(
                    "functionGroup name '{};' must be PascalCase (start with an uppercase letter, no underscores)",
                    decl.name
                ),
                Some(naming::pascal_case_hint(&decl.name)),
                decl.name_span.clone(),
            );
        }

        let mut functions: HashMap<String, FunctionEntry> = HashMap::new();
        for f in &decl.functions {
            let entry = self.build_function_entry(f);
            if let Some(first) = functions.get(&f.name) {
                let qualified = format!("{}::{}", decl.name, f.name);
                let duplicate = std::iter::once(first)
                    .chain(self.overloads.get(&qualified).into_iter().flatten())
                    .any(|other| {
                        other.params.len() == entry.params.len()
                            && other
                                .params
                                .iter()
                                .zip(&entry.params)
                                .all(|(left, right)| left == right)
                    });
                if duplicate {
                    self.push_error(
                        format!("function '{}' has a duplicate parameter signature in functionGroup '{}'", f.name, decl.name),
                        f.name_span.clone(),
                    );
                } else {
                    self.overloads.entry(qualified).or_default().push(entry);
                }
            } else {
                functions.insert(f.name.clone(), entry);
            }
        }

        self.function_groups.insert(
            decl.name.clone(),
            FunctionGroupEntry {
                is_private: decl.is_private,
                functions,
                span: decl.span.clone(),
            },
        );
    }

    fn impl_target_name(&self, ty: &SparType) -> Option<String> {
        match ty {
            SparType::Named(name) => Some(name.clone()),
            SparType::Applied { name, .. } => Some(name.clone()),
            SparType::Str => Some("string".into()),
            SparType::List(_) => Some("List".into()),
            _ => None,
        }
    }

    fn register_native_methods(&mut self) {
        for ((_owner, name), signature) in self.natives.method_signatures() {
            let owner = signature.owner.clone();
            let mut type_parameter_names = Vec::new();
            collect_type_parameters(&signature.receiver, &mut type_parameter_names);
            for (_, ty) in &signature.params {
                collect_type_parameters(ty, &mut type_parameter_names);
            }
            collect_type_parameters(&signature.ret, &mut type_parameter_names);
            if owner == "Any" && name == "is" {
                type_parameter_names.push("T".into());
            }
            type_parameter_names.sort();
            type_parameter_names.dedup();
            let type_parameters = type_parameter_names
                .into_iter()
                .map(|name| TypeParameter {
                    name,
                    bounds: Vec::new(),
                    is_const: false,
                    span: Span::dummy(),
                })
                .collect();
            let mut params = vec![("self".to_string(), signature.receiver.clone())];
            params.extend(signature.params.clone());
            let function = FunctionEntry {
                type_parameters,
                params,
                default_params: HashSet::new(),
                ret: signature.ret.clone(),
                is_async: matches!(
                    signature.execution,
                    crate::runtime::NativeExecutionKind::Async
                ),
                is_const: false,
                span: Span::dummy(),
                closure_deps: HashSet::new(),
                is_private: signature.private,
            };
            self.methods.entry(owner.clone()).or_default().insert(
                name,
                MethodEntry {
                    function,
                    owner,
                    has_receiver: true,
                    receiver_mutable: signature.receiver_mode.is_mutable(),
                    is_constructor: false,
                    native_method: Some(signature.id),
                },
            );
        }
    }

    fn register_trait(&mut self, decl: &TraitDecl) {
        if decl.name == "Self" {
            self.push_error(
                "`Self` is reserved for the implementing type",
                decl.name_span.clone(),
            );
            return;
        }
        if self.traits.contains_key(&decl.name) {
            self.push_error(
                format!("trait '{}' is already defined", decl.name),
                decl.name_span.clone(),
            );
            return;
        }
        let mut names = HashSet::new();
        for method in &decl.methods {
            if !naming::is_lower_camel_case(&method.function.name) {
                self.push_error_hint(
                    format!(
                        "method name '{}' must be lowerCamelCase",
                        method.function.name
                    ),
                    Some(naming::lower_camel_case_hint(&method.function.name)),
                    method.function.name_span.clone(),
                );
            }
            for param in &method.function.params {
                if !naming::is_lower_camel_case(&param.name) {
                    self.push_error_hint(
                        format!("param '{}' must be lowerCamelCase", param.name),
                        Some(naming::lower_camel_case_hint(&param.name)),
                        param.span.clone(),
                    );
                }
            }
            if !names.insert(method.function.name.as_str()) {
                self.push_error(
                    format!(
                        "trait '{}' repeats method '{}'",
                        decl.name, method.function.name
                    ),
                    method.function.name_span.clone(),
                );
            }
            if !method.function.type_parameters.is_empty() {
                self.push_error(
                    "generic trait methods require checked bounds and are not supported yet",
                    method.function.name_span.clone(),
                );
            }
            if method
                .function
                .params
                .iter()
                .any(|parameter| parameter.default.is_some())
            {
                self.push_error(
                    "default trait method parameters are not supported yet",
                    method.function.name_span.clone(),
                );
            }
        }
        self.traits.insert(decl.name.clone(), decl.clone());
    }

    fn register_impl(&mut self, decl: &ImplDecl) {
        let Some(owner) = self.impl_target_name(&decl.target) else {
            self.push_error("impl target must be a struct", decl.span.clone());
            return;
        };
        let path = vec![owner.clone()];
        let Some(_) = self.structs.get(&path) else {
            self.push_error(
                format!("impl target '{owner}' must be a struct"),
                decl.span.clone(),
            );
            return;
        };
        if let Some(trait_name) = &decl.trait_name {
            let Some(requirement) = self.traits.get(trait_name).cloned() else {
                self.push_error(
                    format!("trait '{trait_name}' is not declared or imported"),
                    decl.span.clone(),
                );
                return;
            };
            let trait_identity = trait_identity(&requirement);
            if !self.trait_impls.insert((trait_identity, owner.clone())) {
                self.push_error(
                    format!("trait '{trait_name}' is already implemented for '{owner}'"),
                    decl.span.clone(),
                );
                return;
            }
            if decl.origin.is_none()
                && requirement.origin_package
                && self.foreign_structs.contains(&owner)
            {
                self.push_error(format!("orphan impl: ownership of imported trait '{trait_name}' and imported type '{owner}' cannot be proven in this source"), decl.span.clone());
                return;
            }
            for required in &requirement.methods {
                let expected = &required.function;
                let Some(actual) = decl
                    .methods
                    .iter()
                    .find(|method| method.function.name == expected.name)
                else {
                    self.push_error(
                        format!(
                            "impl {trait_name} for {owner} is missing method '{}'",
                            expected.name
                        ),
                        decl.span.clone(),
                    );
                    continue;
                };
                let found = &actual.function;
                let expected_types_match =
                    expected
                        .params
                        .iter()
                        .zip(&found.params)
                        .all(|(required, supplied)| {
                            required.name == supplied.name
                                && Self::trait_type_matches(
                                    &required.ty,
                                    &supplied.ty,
                                    &decl.target,
                                )
                                && required.default.is_some() == supplied.default.is_some()
                        });
                if expected.params.len() != found.params.len()
                    || !expected_types_match
                    || !Self::trait_type_matches(&expected.ret, &found.ret, &decl.target)
                    || expected.is_async != found.is_async
                    || required.receiver.as_ref().map(|receiver| receiver.mutable)
                        != actual.receiver.as_ref().map(|receiver| receiver.mutable)
                    || found.is_private
                {
                    self.push_error(
                        format!(
                            "method '{}' does not match trait '{trait_name}' signature",
                            expected.name
                        ),
                        found.name_span.clone(),
                    );
                }
            }
            for extra in &decl.methods {
                if !requirement
                    .methods
                    .iter()
                    .any(|method| method.function.name == extra.function.name)
                {
                    self.push_error(
                        format!(
                            "method '{}' is not declared by trait '{trait_name}'",
                            extra.function.name
                        ),
                        extra.function.name_span.clone(),
                    );
                }
            }
        }
        for method in &decl.methods {
            let name = method.function.name.clone();
            let is_constructor = method
                .function
                .attributes
                .iter()
                .any(|attribute| attribute.name == "constructor");
            if is_constructor
                && self
                    .methods
                    .get(&owner)
                    .is_some_and(|methods| methods.values().any(|entry| entry.is_constructor))
            {
                self.push_error(
                    format!("struct '{owner}' has more than one #[constructor] method"),
                    method.function.name_span.clone(),
                );
                continue;
            }
            if self
                .methods
                .get(&owner)
                .is_some_and(|methods| methods.contains_key(&name))
            {
                self.errors.push(SparError::ResolveError {
                    message: format!("method '{name}' is already defined for struct '{owner}'"),
                    hint: None,
                    span: method.function.name_span.clone(),
                });
                continue;
            }
            let mut function = self.build_function_entry(&method.function);
            for (_, ty) in &mut function.params {
                *ty = crate::typechecker::replace_trait_self(ty, &decl.target);
            }
            function.ret = crate::typechecker::replace_trait_self(&function.ret, &decl.target);
            let entry = MethodEntry {
                function,
                owner: owner.clone(),
                has_receiver: method.receiver.is_some(),
                receiver_mutable: method
                    .receiver
                    .as_ref()
                    .is_some_and(|receiver| receiver.mutable),
                is_constructor,
                native_method: None,
            };
            self.methods
                .entry(owner.clone())
                .or_default()
                .insert(name, entry);
        }
    }

    fn register_task(&mut self, decl: &TaskDecl) {
        if self.tasks.contains_key(&decl.name) {
            self.push_error(
                format!("task '{}' is already defined", decl.name),
                decl.name_span.clone(),
            );
            return;
        }
        if !naming::is_pascal_case(decl.name.rsplit("::").next().unwrap_or(&decl.name)) {
            self.push_error_hint(
                format!(
                    "task name '{}' must be PascalCase (start with an uppercase letter, no underscores)",
                    decl.name
                ),
                Some(naming::pascal_case_hint(&decl.name)),
                decl.name_span.clone(),
            );
        }
        let params = decl
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty.clone()))
            .collect();
        let depends_on = decl.depends_on.iter().map(|d| d.name.clone()).collect();
        self.tasks.insert(
            decl.name.clone(),
            TaskEntry {
                params,
                default_params: decl
                    .params
                    .iter()
                    .filter(|param| param.default.is_some() || param.variadic)
                    .map(|param| param.name.clone())
                    .collect(),
                variadic_params: decl
                    .params
                    .iter()
                    .filter(|param| param.variadic)
                    .map(|param| param.name.clone())
                    .collect(),
                depends_on,
                span: decl.span.clone(),
                name_span: decl.name_span.clone(),
            },
        );
    }

    fn register_import(&mut self, decl: &ImportDecl) {
        // Schema imports are consumed by the validation pass; Selective /
        // TypeSelective imports are already spliced away by
        // loader::expand_imports before resolve ever runs — only a plain
        // aliased import reaches this function.
        let alias = match &decl.kind {
            ImportKind::Aliased(alias) | ImportKind::Bare(alias) => alias,
            _ => return,
        };

        let namespace = alias.clone().unwrap_or_else(|| {
            decl.path
                .rsplit('/')
                .next()
                .unwrap_or(&decl.path)
                .trim_end_matches(".spar")
                .to_string()
        });

        if !naming::is_value_name(&namespace) {
            self.push_error_hint(
                format!(
                    "import alias '{}' must start with a lowercase letter (snake_case or camelCase)",
                    namespace
                ),
                Some(naming::value_name_hint(&namespace)),
                decl.span.clone(),
            );
        }

        if self.imports.contains_key(&namespace) {
            self.push_error(
                format!("duplicate import namespace `{namespace}` — use `as` to give one an alias"),
                decl.span.clone(),
            );
            return;
        }

        self.imports.insert(
            namespace,
            ImportEntry {
                path: decl.path.clone(),
                span: decl.span.clone(),
                global_types: HashMap::new(),
            },
        );
    }

    fn warn_const_name(&self, name: &str, span: &Span) {
        let Some(warning) = naming::NamingWarning::for_const(name, span) else {
            return;
        };
        let mut warnings = self.warnings.borrow_mut();
        if !warnings.iter().any(|existing| {
            existing.span.file == warning.span.file
                && existing.span.start == warning.span.start
                && existing.message == warning.message
        }) {
            warnings.push(warning);
        }
    }

    fn inference_symbols(&self, program: &Program) -> SymbolTable {
        SymbolTable {
            globals: self.globals.clone(),
            structs: self.structs.clone(),
            imports: self.imports.clone(),
            functions: self.functions.clone(),
            overloads: self.overloads.clone(),
            overload_selections: Default::default(),
            imported_functions: self.imported_functions.clone(),
            methods: self.methods.clone(),
            imported_method_targets: HashMap::new(),
            traits: self.traits.clone(),
            trait_impls: self.trait_impls.clone(),
            types: self.types.clone(),
            enums: self.enums.clone(),
            function_groups: self.function_groups.clone(),
            tasks: self.tasks.clone(),
            hosts: self.hosts.signatures(),
            natives: scoped_native_signatures(program, &self.natives),
            top_level_await: false,
            constants: HashMap::new(),
            warnings: Vec::new(),
        }
    }

    fn infer_global_types(&mut self, program: &Program) {
        let declarations: HashMap<_, _> = program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Var(decl) if decl.ty.is_none() => Some((decl.name.clone(), decl)),
                _ => None,
            })
            .collect();
        if declarations.is_empty() || !self.errors.is_empty() {
            return;
        }

        let mut symbols = self.inference_symbols(program);
        // Runtime initialization must ignore closure bodies: they run later.
        // Type inference must still know the types of globals captured by a
        // closure whose return type is inferred from its body.
        let mut graph = crate::evaluator::Evaluator::dependency_graph(program, &symbols);
        for (name, decl) in &declarations {
            if let Some(value) = &decl.value {
                let mut type_deps = HashSet::new();
                self.collect_closure_deps_expr(value, &HashSet::new(), &mut type_deps);
                graph
                    .entry(DeclId::Global(name.clone()))
                    .or_default()
                    .extend(type_deps);
            }
        }
        let mut pending: HashSet<String> = declarations.keys().cloned().collect();
        let mut failed = HashSet::new();
        while !pending.is_empty() {
            let mut ready: Vec<_> = pending
                .iter()
                .filter(|name| {
                    graph
                        .get(&DeclId::Global((*name).clone()))
                        .is_none_or(|deps| {
                            deps.iter().all(|dep| match dep {
                                DeclId::Global(name) => !pending.contains(name),
                                DeclId::Struct(_) => true,
                            })
                        })
                })
                .cloned()
                .collect();
            ready.sort();
            if ready.is_empty() {
                let mut names: Vec<_> = pending.into_iter().collect();
                names.sort();
                let span = declarations[&names[0]].span.clone();
                self.push_error(
                    format!("cyclic inferred variable types: {}", names.join(", ")),
                    span,
                );
                return;
            }
            for name in ready {
                pending.remove(&name);
                let decl = declarations[&name];
                let Some(value) = &decl.value else {
                    self.push_error(
                        format!("cannot infer type of variable '{name}' without an initializer"),
                        decl.span.clone(),
                    );
                    failed.insert(name);
                    continue;
                };
                let failed_dependency =
                    graph
                        .get(&DeclId::Global(name.clone()))
                        .is_some_and(|deps| {
                            deps.iter().any(|dep| {
                        matches!(dep, DeclId::Global(dependency) if failed.contains(dependency))
                    })
                        });
                let inferred = (!failed_dependency)
                    .then(|| crate::typechecker::TypeChecker::infer_expression(value, &symbols))
                    .flatten()
                    .filter(|ty| !matches!(ty, SparType::Void | SparType::InlineRecord));
                let Some(ty) = inferred else {
                    self.push_error_hint(
                        format!("cannot infer type of variable '{name}'"),
                        Some("add an explicit type annotation".into()),
                        decl.span.clone(),
                    );
                    failed.insert(name);
                    continue;
                };
                if let Some(GlobalEntry::Var { ty: target, .. }) = self.globals.get_mut(&name) {
                    *target = ty.clone();
                }
                if let Some(GlobalEntry::Var { ty: target, .. }) = symbols.globals.get_mut(&name) {
                    *target = ty;
                }
            }
        }
    }

    fn register_var(&mut self, decl: &VarDecl) {
        if self.globals.contains_key(&decl.name) {
            self.push_error(
                format!(
                    "duplicate declaration: `{}` is already declared in the global scope",
                    decl.name
                ),
                decl.span.clone(),
            );
            return;
        }
        if decl.is_const {
            self.warn_const_name(&decl.name, &decl.span);
        } else if !naming::is_lower_camel_case(&decl.name) {
            self.push_error_hint(
                format!("variable '{}' must be lowerCamelCase", decl.name),
                Some(naming::lower_camel_case_hint(&decl.name)),
                decl.span.clone(),
            );
        }
        self.globals.insert(
            decl.name.clone(),
            GlobalEntry::Var {
                ty: decl.ty.clone().unwrap_or(SparType::Any),
                exported: decl.exported,
                mutable: decl.mutable,
                span: decl.span.clone(),
            },
        );
    }

    fn register_dynamic(&mut self, decl: &DynamicDecl) {
        if self.globals.contains_key(&decl.name) {
            self.push_error(
                format!(
                    "duplicate declaration: `{}` is already declared in the global scope",
                    decl.name
                ),
                decl.span.clone(),
            );
            return;
        }
        self.globals.insert(
            decl.name.clone(),
            GlobalEntry::Dynamic {
                span: decl.span.clone(),
            },
        );
    }

    fn register_struct(&mut self, decl: &StructDecl) {
        if decl.name == "Self" {
            self.push_error(
                "`Self` is reserved for the implementing type",
                decl.span.clone(),
            );
            return;
        }
        if decl.origin_package {
            self.foreign_structs.insert(decl.name.clone());
        }
        self.register_type(&decl.type_decl());
        if decl.name == "global" {
            self.push_error(
                "`global` is a reserved namespace and cannot be used as a struct name",
                decl.span.clone(),
            );
            return;
        }

        if !naming::is_pascal_case(&decl.name) {
            self.push_error_hint(
                format!(
                    "struct name '{}' must be PascalCase (start with an uppercase letter, no underscores)",
                    decl.name
                ),
                Some(naming::pascal_case_hint(&decl.name)),
                decl.span.clone(),
            );
        }

        let path = vec![decl.name.clone()];
        if self.structs.contains_key(&path) {
            self.push_error(
                format!("duplicate struct `{}`", decl.name),
                decl.span.clone(),
            );
            return;
        }

        let mut fields = HashMap::new();
        for item in &decl.items {
            if let ObjectItem::Field(field) = item {
                if fields.contains_key(&field.name) {
                    self.push_error(
                        format!("duplicate field `{}` in struct `{}`", field.name, decl.name),
                        field.span.clone(),
                    );
                    continue;
                }
                if !naming::is_value_name(&field.name) {
                    self.push_error_hint(
                        format!(
                            "field '{}' must start with a lowercase letter (snake_case or camelCase)",
                            field.name
                        ),
                        Some(naming::value_name_hint(&field.name)),
                        field.span.clone(),
                    );
                }
                fields.insert(
                    field.name.clone(),
                    FieldEntry {
                        ty: field.ty.clone(),
                        is_private: field.is_private,
                        span: field.span.clone(),
                    },
                );
            }
        }

        self.structs.insert(
            path,
            StructEntry {
                fields,
                type_binding: decl.type_binding.as_ref().map(|binding| binding.ty.clone()),
                exported: decl.exported,
                private: decl.private,
                span: decl.span.clone(),
            },
        );
    }
}

// ── Pass 2: Resolution ────────────────────────────────────────────────────────

impl Resolver {
    fn resolve_program(&mut self, program: &Program) {
        let mut module_locals = HashSet::new();
        let mut module_mutable = HashSet::new();
        for item in &program.items {
            match item {
                TopLevelItem::Import(_) => {}
                TopLevelItem::Var(decl) => {
                    if let Some(ty) = &decl.ty {
                        self.check_named_type_exists(ty, &decl.span);
                    }
                    if let Some(val) = &decl.value {
                        self.resolve_expr(val);
                    }
                }
                TopLevelItem::Dynamic(decl) => {
                    if let Some(val) = &decl.value {
                        self.resolve_expr(val);
                    }
                }
                TopLevelItem::Struct(decl) => self.resolve_struct(decl),
                TopLevelItem::Trait(decl) => {
                    self.current_trait_signature = true;
                    for method in &decl.methods {
                        for parameter in &method.function.params {
                            self.resolve_type_reference(
                                &parameter.ty,
                                &method.function.type_parameters,
                                &parameter.span,
                            );
                        }
                        self.resolve_type_reference(
                            &method.function.ret,
                            &method.function.type_parameters,
                            &method.function.ret_span,
                        );
                    }
                    self.current_trait_signature = false;
                }
                TopLevelItem::Impl(decl) => {
                    let previous_impl_type = self.current_impl_type.replace(decl.target.clone());
                    for method in &decl.methods {
                        for parameter in &method.function.params {
                            self.resolve_type_reference(
                                &parameter.ty,
                                &method.function.type_parameters,
                                &parameter.span,
                            );
                        }
                        self.resolve_type_reference(
                            &method.function.ret,
                            &method.function.type_parameters,
                            &method.function.ret_span,
                        );
                    }
                    self.current_impl_type = previous_impl_type;
                }
                TopLevelItem::Function(f) => {
                    for p in &f.params {
                        self.resolve_type_reference(&p.ty, &f.type_parameters, &p.span);
                    }
                    self.resolve_type_reference(&f.ret, &f.type_parameters, &f.ret_span);
                } // function BODIES still handled in resolve_function_bodies
                TopLevelItem::Schema(_) => {}
                TopLevelItem::Type(decl) => self.resolve_type(decl),
                TopLevelItem::Enum(decl) => {
                    for variant in &decl.variants {
                        let mut seen = HashSet::new();
                        for (field, ty) in &variant.fields {
                            if !seen.insert(field.as_str()) {
                                self.push_error(
                                    format!(
                                        "variant '{}::{}' declares field '{field}' twice",
                                        decl.name, variant.name
                                    ),
                                    decl.name_span.clone(),
                                );
                            }
                            self.resolve_type_reference(ty, &[], &decl.name_span);
                        }
                    }
                }
                TopLevelItem::FunctionGroup(g) => {
                    for f in &g.functions {
                        for p in &f.params {
                            self.resolve_type_reference(&p.ty, &f.type_parameters, &p.span);
                        }
                        self.resolve_type_reference(&f.ret, &f.type_parameters, &f.ret_span);
                    }
                }
                TopLevelItem::SchemaFrom(_) => {} // never reaches the resolver — schema files aren't resolved (loader.rs handles them out-of-band)
                TopLevelItem::Task(decl) => self.resolve_task(decl),
                TopLevelItem::Statement(statement) => {
                    self.resolve_func_stmts(
                        std::slice::from_ref(statement),
                        &mut module_locals,
                        &mut module_mutable,
                        0,
                        false,
                    );
                }
            }
        }
    }

    /// Pass 3: resolve function bodies and compute closure dependencies.
    fn resolve_function_bodies(&mut self, program: &Program) {
        for item in &program.items {
            match item {
                TopLevelItem::Function(f) => {
                    let deps = self.resolve_one_function_body(f);
                    if let Some(entry) = self
                        .functions
                        .get_mut(&f.name)
                        .filter(|entry| entry.span == f.name_span)
                    {
                        entry.closure_deps = deps;
                    } else if let Some(entry) =
                        self.overloads.get_mut(&f.name).and_then(|entries| {
                            entries.iter_mut().find(|entry| entry.span == f.name_span)
                        })
                    {
                        entry.closure_deps = deps;
                    }
                }
                TopLevelItem::FunctionGroup(g) => {
                    for f in &g.functions {
                        let deps = self.resolve_one_function_body(f);
                        if let Some(entry) = self
                            .function_groups
                            .get_mut(&g.name)
                            .and_then(|ge| ge.functions.get_mut(&f.name))
                            .filter(|entry| entry.span == f.name_span)
                        {
                            entry.closure_deps = deps;
                        } else if let Some(entry) = self
                            .overloads
                            .get_mut(&format!("{}::{}", g.name, f.name))
                            .and_then(|entries| {
                                entries.iter_mut().find(|entry| entry.span == f.name_span)
                            })
                        {
                            entry.closure_deps = deps;
                        }
                    }
                }
                TopLevelItem::Impl(decl) => {
                    let Some(owner) = self.impl_target_name(&decl.target) else {
                        continue;
                    };
                    for method in &decl.methods {
                        let previous_impl = self.current_impl.replace(owner.clone());
                        let previous_impl_type =
                            self.current_impl_type.replace(decl.target.clone());
                        let mut mutable = HashSet::new();
                        if method
                            .receiver
                            .as_ref()
                            .is_some_and(|receiver| receiver.mutable)
                        {
                            mutable.insert("self".to_string());
                        }
                        let deps =
                            self.resolve_one_function_body_with_mutable(&method.function, mutable);
                        self.current_impl = previous_impl;
                        self.current_impl_type = previous_impl_type;
                        if let Some(entry) = self
                            .methods
                            .get_mut(&owner)
                            .and_then(|methods| methods.get_mut(&method.function.name))
                        {
                            entry.function.closure_deps = deps;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Resolves a single function's body (statement resolution, exhaustive-
    /// return check, unreachable-code check, closure-dependency collection),
    /// used for both top-level functions and functions nested in a
    /// functionGroup. Returns the computed closure deps; the caller decides
    /// which map to store them in.
    fn resolve_one_function_body(&mut self, f: &FunctionDecl) -> HashSet<DeclId> {
        self.resolve_one_function_body_with_mutable(f, HashSet::new())
    }

    fn resolve_one_function_body_with_mutable(
        &mut self,
        f: &FunctionDecl,
        mut mutable_names: HashSet<String>,
    ) -> HashSet<DeclId> {
        let previous_type_parameters =
            std::mem::replace(&mut self.current_type_parameters, f.type_parameters.clone());
        let previous_native_trusted =
            std::mem::replace(&mut self.current_native_trusted, f.trusted_native);
        let param_names: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        let mut local_names = param_names.clone();

        let mut earlier_params = HashSet::new();
        for param in &f.params {
            if let Some(default) = &param.default {
                if let Err(error) = self.resolve_expr_with_locals(default, &earlier_params) {
                    self.errors.push(error);
                }
            }
            earlier_params.insert(param.name.clone());
        }

        self.resolve_func_stmts(&f.body.stmts, &mut local_names, &mut mutable_names, 0, true);

        if f.ret != SparType::Void && !stmts_always_return(&f.body.stmts) {
            self.errors.push(SparError::ResolveError {
                message: format!(
                    "function '{}' does not guarantee a value is returned on every \
                     possible path — add a 'return' that covers the remaining case(s)",
                    f.name
                ),
                hint: None,
                span: f.span.clone(),
            });
        }

        let stmts = f.body.stmts.clone();
        self.check_unreachable(&stmts);

        let mut deps: HashSet<DeclId> = HashSet::new();
        for param in &f.params {
            if let Some(default) = &param.default {
                self.collect_closure_deps_expr(default, &HashSet::new(), &mut deps);
            }
        }
        self.collect_closure_deps_stmts(&f.body.stmts, &param_names, &mut deps);
        self.current_type_parameters = previous_type_parameters;
        self.current_native_trusted = previous_native_trusted;
        deps
    }

    fn check_unreachable(&mut self, stmts: &[FuncStmt]) {
        let mut terminated = false;
        for stmt in stmts {
            if terminated {
                self.errors.push(SparError::ResolveError {
                    message: "unreachable code: every path before this statement \
                               already returns, so it can never execute"
                        .to_string(),
                    hint: None,
                    span: func_stmt_span(stmt),
                });
            }
            match stmt {
                FuncStmt::Return(_, _) | FuncStmt::Break(_) | FuncStmt::Continue(_) => {
                    terminated = true;
                }
                FuncStmt::LocalVar(_) | FuncStmt::TupleBinding { .. } => {}
                FuncStmt::Expression(_, _) => {}
                FuncStmt::Assignment { .. } | FuncStmt::FieldAssignment { .. } => {}
                FuncStmt::If(if_stmt) => {
                    let then_stmts = if_stmt.then_stmts.clone();
                    let else_stmts = if_stmt.else_stmts.clone();
                    self.check_unreachable(&then_stmts);
                    self.check_unreachable(&else_stmts);
                    if stmts_always_return(&then_stmts) && stmts_always_return(&else_stmts) {
                        terminated = true;
                    }
                }
                FuncStmt::For(statement) => {
                    let body = statement.body.clone();
                    self.check_unreachable(&body);
                    // A for-loop never sets terminated — iterable may be empty.
                }
                FuncStmt::While(statement) => {
                    let body = statement.body.clone();
                    self.check_unreachable(&body);
                    if statement.condition.is_none() && !contains_own_break(&body) {
                        terminated = true;
                    }
                }
                FuncStmt::Try(statement) => {
                    self.check_unreachable(&statement.body);
                    self.check_unreachable(&statement.handler);
                    if stmts_always_return(&statement.body)
                        && stmts_always_return(&statement.handler)
                    {
                        terminated = true;
                    }
                }
            }
        }
    }

    /// Resolves a task's expressions. Metadata fields (`description`,
    /// `default`, `quiet`, `cwd`, `env` values) may only reference ordinary
    /// global/struct names — they're pre-evaluated by `task_lowering`
    /// before any task runs, so a task parameter (whose value isn't known
    /// until the CLI binds it) can't appear there. Only the `run` block's
    /// `${...}` interpolations may reference task parameters, via the same
    /// locals-aware resolution function bodies use.
    fn resolve_task(&mut self, decl: &TaskDecl) {
        for dep in &decl.depends_on {
            let Some(target) = self.tasks.get(&dep.name).cloned() else {
                let candidates: Vec<String> = self.tasks.keys().cloned().collect();
                let hint = suggest(&dep.name, candidates.iter().map(|s| s.as_str()));
                self.push_error_hint(
                    format!(
                        "task '{}' depends on unknown task '{}'",
                        decl.name, dep.name
                    ),
                    hint,
                    dep.span.clone(),
                );
                continue;
            };
            let mut seen = HashSet::new();
            for arg in &dep.args {
                if !seen.insert(arg.param_name.as_str())
                    && !target.variadic_params.contains(&arg.param_name)
                {
                    self.push_error(
                        format!(
                            "task '{}' dependency '{}' repeats argument '{}'",
                            decl.name, dep.name, arg.param_name
                        ),
                        arg.param_name_span.clone(),
                    );
                } else if !target
                    .params
                    .iter()
                    .any(|(name, _)| *name == arg.param_name)
                {
                    self.push_error(
                        format!(
                            "task '{}' has no parameter named '{}'",
                            dep.name, arg.param_name
                        ),
                        arg.param_name_span.clone(),
                    );
                }
            }
            for (name, _) in &target.params {
                if !seen.contains(name.as_str()) && !target.default_params.contains(name) {
                    self.push_error(
                        format!(
                            "task '{}' dependency '{}' is missing required argument '{}'",
                            decl.name, dep.name, name
                        ),
                        dep.span.clone(),
                    );
                }
            }
        }

        if let Some(expr) = &decl.description {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.default {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.quiet {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.private {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.group {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.confirm {
            self.resolve_expr(expr);
        }
        if let Some(expr) = &decl.cwd {
            self.resolve_expr(expr);
        }
        for (_, value) in &decl.env {
            self.resolve_expr(value);
        }

        for param in &decl.params {
            self.check_named_type_exists(&param.ty, &param.span);
            if let Some(default) = &param.default {
                self.resolve_expr(default);
            }
        }

        let locals: HashSet<String> = decl.params.iter().map(|p| p.name.clone()).collect();
        for block in &decl.run_blocks {
            match &block.body {
                RunBody::Bash(commands) => {
                    for command in commands {
                        for part in &command.parts {
                            if let ShellTemplatePart::Expr(expr) = part {
                                if let Err(e) = self.resolve_expr_with_locals(expr, &locals) {
                                    self.errors.push(e);
                                }
                            }
                        }
                    }
                }
                RunBody::Native(shell) => {
                    if let Err(e) =
                        self.resolve_expr_with_locals(&Expr::Shell(shell.clone()), &locals)
                    {
                        self.errors.push(e);
                    }
                }
            }
        }
    }

    fn resolve_struct(&mut self, decl: &StructDecl) {
        self.validate_type_parameters(&decl.type_parameters);
        let prev_struct = self.current_struct.take();
        if let Some(binding) = &decl.type_binding {
            self.resolve_type_reference(&binding.ty, &[], &binding.span);
        }
        for item in &decl.items {
            match item {
                ObjectItem::MapEntry { key, value, .. } => {
                    self.resolve_expr(key);
                    self.resolve_expr(value);
                }
                ObjectItem::Field(f) => {
                    if let Some(ty) = &f.ty {
                        self.resolve_type_reference(ty, &decl.type_parameters, &f.span);
                    }
                    match &f.value {
                        Some(FieldValue::Expr(val)) => self.resolve_expr(val),
                        Some(FieldValue::Object(sub_items)) => {
                            self.resolve_nested_fields(sub_items);
                        }
                        None => {}
                    }
                }
                ObjectItem::Spread(s) => self.resolve_spread(s),
            }
        }
        self.current_struct = prev_struct;
    }

    fn resolve_nested_fields(&mut self, items: &[ObjectItem]) {
        for item in items {
            match item {
                ObjectItem::MapEntry { key, value, .. } => {
                    self.resolve_expr(key);
                    self.resolve_expr(value);
                }
                ObjectItem::Field(field) => {
                    if let Some(ty) = &field.ty {
                        self.check_named_type_exists(ty, &field.span);
                    }
                    match &field.value {
                        Some(FieldValue::Expr(val)) => self.resolve_expr(val),
                        Some(FieldValue::Object(sub)) => self.resolve_nested_fields(sub),
                        None => {}
                    }
                }
                ObjectItem::Spread(s) => self.resolve_spread(s),
            }
        }
    }

    fn resolve_type(&mut self, decl: &TypeDecl) {
        if let Some(alias) = &decl.alias {
            self.validate_type_parameters(&decl.type_parameters);
            self.resolve_type_reference(alias, &decl.type_parameters, &decl.span);
            return;
        }
        self.validate_type_parameters(&decl.type_parameters);
        self.resolve_type_fields(&decl.fields, &decl.type_parameters);
    }

    fn resolve_type_fields(&mut self, fields: &[TypeField], parameters: &[TypeParameter]) {
        for field in fields {
            match &field.shape {
                TypeFieldShape::Primitive(ty) => {
                    self.resolve_type_reference(ty, parameters, &field.span)
                }
                TypeFieldShape::Named(name) => self.resolve_type_reference(
                    &SparType::Named(name.clone()),
                    parameters,
                    &field.span,
                ),
                TypeFieldShape::TypeParameter(name) => self.resolve_type_reference(
                    &SparType::TypeParameter(name.clone()),
                    parameters,
                    &field.span,
                ),
                TypeFieldShape::Applied { name, arguments } => self.resolve_type_reference(
                    &SparType::Applied {
                        name: name.clone(),
                        arguments: arguments.clone(),
                    },
                    parameters,
                    &field.span,
                ),
                TypeFieldShape::InlineRecord(nested) => {
                    self.resolve_type_fields(nested, parameters)
                }
            }
            if let Some(default) = &field.default {
                self.resolve_expr(default);
            }
        }
    }

    fn validate_type_parameters(&mut self, parameters: &[TypeParameter]) {
        let mut seen = HashSet::new();
        for parameter in parameters {
            if parameter.name == "Self" {
                self.push_error(
                    "`Self` is reserved for the implementing type",
                    parameter.span.clone(),
                );
                continue;
            }
            if !parameter.is_const && !naming::is_pascal_case(&parameter.name) {
                self.push_error_hint(
                    format!("type parameter '{}' must be PascalCase", parameter.name),
                    Some(naming::pascal_case_hint(&parameter.name)),
                    parameter.span.clone(),
                );
            }
            if !seen.insert(parameter.name.as_str()) {
                self.push_error(
                    format!("duplicate type parameter '{}'", parameter.name),
                    parameter.span.clone(),
                );
            }
            let mut bounds = HashSet::new();
            for bound in &parameter.bounds {
                if !bounds.insert(bound.as_str()) {
                    self.push_error(
                        format!("duplicate trait bound '{bound}'"),
                        parameter.span.clone(),
                    );
                } else if !self.traits.contains_key(bound) {
                    self.push_error(
                        format!("trait bound '{bound}' is not declared or imported"),
                        parameter.span.clone(),
                    );
                }
            }
        }
    }

    fn resolve_type_reference(&mut self, ty: &SparType, parameters: &[TypeParameter], span: &Span) {
        match ty {
            SparType::UInt | SparType::Fixed(_) => {}
            SparType::TypeParameter(name) => {
                if !parameters.iter().any(|parameter| parameter.name == *name)
                    && !self
                        .current_type_parameters
                        .iter()
                        .any(|parameter| parameter.name == *name)
                {
                    self.push_error(format!("unknown type parameter '{name}'"), span.clone());
                }
            }
            SparType::Named(name) => {
                if name == "Self" {
                    if self.current_trait_signature || self.current_impl_type.is_some() {
                        return;
                    }
                    self.push_error("`Self` is only available in a trait or impl", span.clone());
                    return;
                }
                if matches!(
                    name.as_str(),
                    "Map" | "Lookup" | "Result" | "ShellResult" | "MapEntry"
                ) && !self.types.contains_key(name)
                {
                    self.push_error(
                        format!("type '{name}' expects 2 type arguments"),
                        span.clone(),
                    );
                } else if matches!(
                    name.as_str(),
                    "Promise" | "Table" | "Stream" | "Sequence" | "Option"
                ) {
                    self.push_error(
                        format!("type '{name}' expects 1 type argument"),
                        span.clone(),
                    );
                } else if let Some(entry) = self.types.get(name) {
                    if !entry.type_parameters.is_empty() {
                        self.push_error(
                            format!(
                                "type '{name}' expects {} type argument{}",
                                entry.type_parameters.len(),
                                if entry.type_parameters.len() == 1 {
                                    ""
                                } else {
                                    "s"
                                }
                            ),
                            span.clone(),
                        );
                    }
                } else if matches!(name.as_str(), "Record" | "Schema" | "Args") {
                    // Built-in structured runtime types.
                } else if self.structs.contains_key(&vec![name.clone()]) {
                    // Canonical structs are nominal runtime types as well as values.
                } else if !self.enums.contains_key(name) {
                    let candidates: Vec<String> = self
                        .types
                        .keys()
                        .chain(self.enums.keys())
                        .chain(
                            self.structs
                                .iter()
                                .filter(|(path, _struct)| path.len() == 1)
                                .map(|(path, _)| &path[0]),
                        )
                        .cloned()
                        .collect();
                    let hint = suggest(name, candidates.iter().map(|candidate| candidate.as_str()));
                    self.push_error_hint(
                        format!("undefined type: `{name}` is not declared"),
                        hint,
                        span.clone(),
                    );
                }
            }
            SparType::Applied { name, arguments } => {
                if name == "Map"
                    && arguments
                        .first()
                        .is_some_and(|key| !self.supports_map_key_type(key, parameters))
                {
                    let key = &arguments[0];
                    self.push_error_hint(
                        format!("map key type `{}` has no established stable equality and hash contract", crate::typechecker::display_type(key)),
                        Some("use `string`, `int`, `bool`, `float`, or an enum whose payload fields have stable equality; struct keys need checked Eq and Hash implementations".into()),
                        span.clone(),
                    );
                }
                if matches!(
                    name.as_str(),
                    "Map" | "Lookup" | "Result" | "ShellResult" | "MapEntry"
                ) {
                    if arguments.len() != 2 {
                        self.push_error(
                            format!(
                                "type '{name}' expects 2 type arguments, found {}",
                                arguments.len()
                            ),
                            span.clone(),
                        );
                    }
                } else if matches!(
                    name.as_str(),
                    "Promise" | "Table" | "Stream" | "Sequence" | "Option"
                ) {
                    if arguments.len() != 1 {
                        self.push_error(
                            format!(
                                "type '{name}' expects 1 type argument, found {}",
                                arguments.len()
                            ),
                            span.clone(),
                        );
                    }
                } else if let Some(entry) = self.types.get(name).cloned() {
                    let expected = entry.type_parameters.len();
                    if expected != arguments.len() {
                        self.push_error(
                            format!(
                                "type '{name}' expects {expected} type argument{}, found {}",
                                if expected == 1 { "" } else { "s" },
                                arguments.len()
                            ),
                            span.clone(),
                        );
                    }
                    let declared_parameters = entry.type_parameters.clone();
                    for (declared, argument) in declared_parameters.iter().zip(arguments) {
                        if declared.is_const != matches!(argument, SparType::ConstLength(_)) {
                            self.push_error(
                                format!(
                                    "parameter '{}' expects {}",
                                    declared.name,
                                    if declared.is_const {
                                        "a compile-time integer"
                                    } else {
                                        "a type"
                                    }
                                ),
                                span.clone(),
                            );
                            continue;
                        }
                        for bound in &declared.bounds {
                            let satisfies = match argument {
                                SparType::TypeParameter(name) => {
                                    parameters.iter().any(|parameter| {
                                        parameter.name == *name && parameter.bounds.contains(bound)
                                    })
                                }
                                SparType::Named(owner) | SparType::Applied { name: owner, .. } => {
                                    self.traits.get(bound).is_some_and(|declaration| {
                                        self.trait_impls
                                            .contains(&(trait_identity(declaration), owner.clone()))
                                    })
                                }
                                _ => {
                                    self.traits.get(bound).is_some_and(|declaration| {
                                        trait_identity(declaration).starts_with("builtin::")
                                    }) && core_primitive_trait(argument, bound)
                                }
                            };
                            if !satisfies {
                                self.push_error(
                                    format!(
                                        "type '{}' does not implement trait '{}' required by '{}'",
                                        crate::typechecker::display_type(argument),
                                        bound,
                                        declared.name
                                    ),
                                    span.clone(),
                                );
                            }
                        }
                    }
                } else if self.enums.contains_key(name) {
                    self.push_error(
                        format!("type '{name}' does not accept type arguments"),
                        span.clone(),
                    );
                } else {
                    self.push_error(
                        format!("undefined type: `{name}` is not declared"),
                        span.clone(),
                    );
                }
                for argument in arguments {
                    self.resolve_type_reference(argument, parameters, span);
                }
            }
            SparType::List(inner) => self.resolve_type_reference(inner, parameters, span),
            SparType::FixedList { element, length } => {
                self.resolve_type_reference(element, parameters, span);
                if let FixedListLength::Parameter(name) = length.as_ref() {
                    if !parameters
                        .iter()
                        .chain(&self.current_type_parameters)
                        .any(|parameter| parameter.is_const && parameter.name == *name)
                    {
                        self.push_error(format!("unknown const parameter '{name}'"), span.clone());
                    }
                }
            }
            SparType::ConstLength(length) => {
                if let FixedListLength::Parameter(name) = length.as_ref() {
                    if !parameters
                        .iter()
                        .chain(&self.current_type_parameters)
                        .any(|parameter| parameter.is_const && parameter.name == *name)
                    {
                        self.push_error(format!("unknown const parameter '{name}'"), span.clone());
                    }
                }
            }
            SparType::Union(members) => {
                for member in members {
                    self.resolve_type_reference(member, parameters, span);
                }
            }
            SparType::Tuple(items) => {
                for item in items {
                    self.resolve_type_reference(item, parameters, span);
                }
            }
            SparType::Function {
                params,
                return_type,
            } => {
                for param in params {
                    self.resolve_type_reference(&param.ty, parameters, span);
                }
                self.resolve_type_reference(return_type, parameters, span);
            }
            SparType::Any
            | SparType::Str
            | SparType::Int
            | SparType::Float
            | SparType::Bool
            | SparType::InlineRecord
            | SparType::Void
            | SparType::Shell
            | SparType::Error => {}
        }
    }

    /// Checks that a `SparType::Named(name)` — including nested inside
    /// `List(...)` — refers to a declared type. No-op for every other
    /// `SparType` variant. Mirrors the "undefined type" error
    /// `resolve_type_fields` already raises for `TypeFieldShape::Named`.
    fn check_named_type_exists(&mut self, ty: &SparType, span: &Span) {
        self.resolve_type_reference(ty, &[], span);
    }

    fn resolve_struct_constructor_args(
        &mut self,
        name: &str,
        _type_arguments: &[SparType],
        args: &[CallArg],
        _span: &Span,
    ) -> bool {
        let path = vec![name.to_string()];
        let Some(struct_entry) = self.structs.get(&path).cloned() else {
            return false;
        };
        let constructor_parameters = self
            .methods
            .get(name)
            .and_then(|methods| methods.values().find(|method| method.is_constructor))
            .map(|method| {
                method
                    .function
                    .params
                    .iter()
                    .skip(1)
                    .map(|(name, _)| name.clone())
                    .collect::<HashSet<_>>()
            });
        let mut seen = HashSet::new();
        for arg in args {
            if !constructor_parameters.as_ref().map_or_else(
                || struct_entry.fields.contains_key(&arg.param_name),
                |parameters| parameters.contains(&arg.param_name),
            ) {
                self.push_error(
                    format!(
                        "struct '{name}' has no constructor parameter '{}'",
                        arg.param_name
                    ),
                    arg.param_name_span.clone(),
                );
            } else if !seen.insert(arg.param_name.clone()) {
                self.push_error(
                    format!("duplicate constructor field '{}'", arg.param_name),
                    arg.param_name_span.clone(),
                );
            }
            self.resolve_expr(&arg.value);
        }
        true
    }

    fn resolve_struct_constructor_args_with_locals(
        &self,
        name: &str,
        _type_arguments: &[SparType],
        args: &[CallArg],
        _span: &Span,
        locals: &HashSet<String>,
    ) -> Result<bool, SparError> {
        let path = vec![name.to_string()];
        let Some(struct_entry) = self.structs.get(&path) else {
            return Ok(false);
        };
        let constructor_parameters = self
            .methods
            .get(name)
            .and_then(|methods| methods.values().find(|method| method.is_constructor))
            .map(|method| {
                method
                    .function
                    .params
                    .iter()
                    .skip(1)
                    .map(|(name, _)| name.clone())
                    .collect::<HashSet<_>>()
            });
        let mut seen = HashSet::new();
        for arg in args {
            if !constructor_parameters.as_ref().map_or_else(
                || struct_entry.fields.contains_key(&arg.param_name),
                |parameters| parameters.contains(&arg.param_name),
            ) {
                return Err(SparError::ResolveError {
                    message: format!(
                        "struct '{name}' has no constructor parameter '{}'",
                        arg.param_name
                    ),
                    hint: None,
                    span: arg.param_name_span.clone(),
                });
            }
            if !seen.insert(arg.param_name.clone()) {
                return Err(SparError::ResolveError {
                    message: format!("duplicate constructor field '{}'", arg.param_name),
                    hint: None,
                    span: arg.param_name_span.clone(),
                });
            }
            self.resolve_expr_with_locals(&arg.value, locals)?;
        }
        Ok(true)
    }

    /// True for `Enum::Variant` where the variant declares fields (a constructor call).
    fn symbols_enum_constructor(&self, name: &str) -> bool {
        name.split_once("::").is_some_and(|(enum_name, variant)| {
            self.enums
                .get(enum_name)
                .is_some_and(|entry| entry.variant_fields.contains_key(variant))
        })
    }

    /// Validates a match pattern and returns the locals it binds.
    fn validate_pattern(&self, pattern: &Pattern) -> Result<HashSet<String>, SparError> {
        let mut bound = HashSet::new();
        let Pattern::Variant {
            enum_name,
            variant,
            bindings,
            span,
        } = pattern
        else {
            match pattern {
                Pattern::OptionSome { binding, .. }
                | Pattern::ResultOk { binding, .. }
                | Pattern::ResultErr { binding, .. }
                | Pattern::Type { binding, .. } => {
                    if let Some(binding) = binding {
                        bound.insert(binding.clone());
                    }
                }
                Pattern::Struct { bindings, .. } => {
                    bound.extend(bindings.iter().map(|binding| binding.local.clone()));
                }
                _ => {}
            }
            return Ok(bound);
        };
        let error = |message: String, hint: Option<String>, span: &Span| SparError::ResolveError {
            message,
            hint,
            span: span.clone(),
        };
        let Some(entry) = self.enums.get(enum_name.as_str()) else {
            return Err(error(format!("`{enum_name}` is not an enum"), None, span));
        };
        if !entry.variants.iter().any(|candidate| candidate == variant) {
            let hint = suggest(variant, entry.variants.iter().map(|s| s.as_str()));
            return Err(error(
                format!("`{variant}` is not a variant of enum `{enum_name}`"),
                hint,
                span,
            ));
        }
        let fields = entry
            .variant_fields
            .get(variant)
            .cloned()
            .unwrap_or_default();
        for binding in bindings {
            if !fields.iter().any(|(name, _)| name == &binding.field) {
                let hint = suggest(&binding.field, fields.iter().map(|(name, _)| name.as_str()));
                return Err(error(
                    format!(
                        "variant `{enum_name}::{variant}` has no field `{}`",
                        binding.field
                    ),
                    hint,
                    &binding.span,
                ));
            }
            bound.insert(binding.local.clone());
        }
        Ok(bound)
    }

    fn resolve_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Scope {
                statements, tail, ..
            } => {
                if let Err(error) = self.resolve_scope_with_locals(
                    statements,
                    tail.as_deref(),
                    &HashSet::new(),
                    self.active_loop_depth.get(),
                ) {
                    self.errors.push(error);
                }
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.resolve_expr(scrutinee);
                for arm in arms {
                    match self.validate_pattern(&arm.pattern) {
                        Ok(bound) => {
                            if let Some(guard) = &arm.guard {
                                if let Err(error) = self.resolve_expr_with_locals(guard, &bound) {
                                    self.errors.push(error);
                                }
                            }
                            if let Err(error) = self.resolve_expr_with_locals(&arm.body, &bound) {
                                self.errors.push(error);
                            }
                        }
                        Err(error) => self.errors.push(error),
                    }
                }
            }
            Expr::Object(items, _) => self.resolve_nested_fields(items),
            Expr::Literal(_) => {}
            Expr::NamespaceRef(nr) => self.resolve_namespace_ref(nr),
            Expr::FieldAccess {
                base, field, span, ..
            } => self.resolve_field_access(base, field, span),
            Expr::MethodCall { receiver, args, .. } => {
                if !self.is_static_method_receiver(receiver, &HashSet::new()) {
                    self.resolve_expr(receiver);
                }
                for argument in args {
                    self.resolve_expr(argument);
                }
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.resolve_expr(input);
                match self.pipe_stage_with_input(input, stage) {
                    Some(injected) => self.resolve_expr(&injected),
                    None if matches!(stage.as_ref(), Expr::NamespaceRef(reference)
                            if matches!(reference.segments.as_slice(), [group, function]
                                if self.function_groups.get(group)
                                    .is_some_and(|entry| entry.functions.contains_key(function)))) =>
                        {}
                    None => self.resolve_expr(stage),
                }
            }
            Expr::Closure {
                params,
                return_type,
                body,
                span,
            } => {
                for param in params {
                    if !naming::is_lower_camel_case(&param.name) {
                        self.push_error_hint(
                            format!("param '{}' must be lowerCamelCase", param.name),
                            Some(naming::lower_camel_case_hint(&param.name)),
                            param.span.clone(),
                        );
                    }
                    if let Some(ty) = &param.ty {
                        self.check_named_type_exists(ty, &param.span);
                    }
                }
                if let Some(ty) = return_type {
                    self.check_named_type_exists(ty, span);
                }
                let mut locals = HashSet::new();
                for param in params {
                    locals.insert(param.name.clone());
                }
                match body {
                    ClosureBody::Expr(value) => {
                        if let Err(error) = self.resolve_expr_with_locals(value, &locals) {
                            self.errors.push(error);
                        }
                    }
                    ClosureBody::Block(body) => {
                        let mut mutable = HashSet::new();
                        self.resolve_func_stmts(&body.stmts, &mut locals, &mut mutable, 0, true);
                    }
                }
            }
            Expr::FnCall(fc) => {
                for arg in &fc.args {
                    self.resolve_expr(arg);
                }
            }
            Expr::BinaryOp(op) => {
                self.resolve_expr(&op.lhs);
                self.resolve_expr(&op.rhs);
            }
            Expr::String(s) => {
                for part in &s.parts {
                    if let StringPart::Expr(e) = part {
                        self.resolve_expr(e);
                    }
                }
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.resolve_expr(item);
                }
            }
            Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
                self.resolve_expr(inner)
            }
            Expr::Call {
                name,
                name_span,
                type_arguments,
                args,
                ..
            } => {
                if name == "Self" || name.starts_with("Self::") {
                    let Some(target) = &self.current_impl_type else {
                        self.push_error(
                            "`Self` is only available in a trait or impl",
                            name_span.clone(),
                        );
                        return;
                    };
                    let owner = self
                        .impl_target_name(target)
                        .expect("registered impl target");
                    let mut bound = expr.clone();
                    if let Expr::Call {
                        name,
                        type_arguments,
                        ..
                    } = &mut bound
                    {
                        *name = name
                            .strip_prefix("Self::")
                            .map_or_else(|| owner.clone(), |method| format!("{owner}::{method}"));
                        if name == &owner && type_arguments.is_empty() {
                            if let SparType::Applied { arguments, .. } = target {
                                *type_arguments = arguments.clone();
                            }
                        }
                    }
                    self.resolve_expr(&bound);
                    return;
                }
                if name == "panic" {
                    if !type_arguments.is_empty() {
                        self.push_error("panic does not accept type arguments", name_span.clone());
                    }
                    if args.len() != 1 || args[0].param_name != "message" {
                        self.push_error(
                            "panic requires exactly one argument named 'message'",
                            name_span.clone(),
                        );
                    }
                    for argument in args {
                        self.resolve_expr(&argument.value);
                    }
                    return;
                }
                if self.symbols_enum_constructor(name) {
                    for argument in args {
                        self.resolve_expr(&argument.value);
                    }
                    return;
                }
                if matches!(
                    self.globals.get(name),
                    Some(GlobalEntry::Var {
                        ty: SparType::Function { .. },
                        ..
                    })
                ) {
                    if !type_arguments.is_empty() {
                        self.push_error(
                            "function-valued global does not accept explicit type arguments",
                            name_span.clone(),
                        );
                    }
                    for argument in args {
                        self.resolve_expr(&argument.value);
                    }
                    return;
                }
                if self.resolve_struct_constructor_args(name, type_arguments, args, name_span) {
                    return;
                }
                if self.overloads.contains_key(name) {
                    for argument in type_arguments {
                        if let Err(error) =
                            self.validate_explicit_type_argument(argument, name_span)
                        {
                            self.errors.push(error);
                        }
                    }
                    for arg in args {
                        self.resolve_expr(&arg.value);
                    }
                    return;
                }
                if let Err(error) =
                    self.resolve_call_type_arguments(name, type_arguments, name_span)
                {
                    self.errors.push(error);
                }
                let segments: Vec<&str> = name.split("::").collect();
                match segments.len() {
                    3 => {
                        // Cross-file functionGroup call: alias::Group::fn(...)
                        let alias = segments[0];
                        let group = segments[1];
                        if self.imports.contains_key(alias)
                            || self.loaded_exports.contains_key(alias)
                        {
                            if let Some(exports) = self.loaded_exports.get(alias) {
                                if !exports.contains(group) {
                                    self.push_error(
                                        format!("'{group}' is not exported by import '{alias}'"),
                                        name_span.clone(),
                                    );
                                }
                            }
                            // `fn_name` existence within the group is deferred:
                            // `loaded_exports` is a flat name-only set, it
                            // doesn't carry a group's inner function names.
                        } else {
                            self.push_error(
                                format!("undefined function '{name}'"),
                                name_span.clone(),
                            );
                        }
                        for arg in args {
                            self.resolve_expr(&arg.value);
                        }
                    }
                    2 => {
                        let ns = segments[0];
                        let fn_name = segments[1];
                        if self
                            .methods
                            .get(ns)
                            .and_then(|methods| methods.get(fn_name))
                            .is_some_and(|method| !method.has_receiver)
                        {
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        } else if let Some(group) = self.function_groups.get(ns) {
                            if !group.functions.contains_key(fn_name) {
                                self.push_error(
                                    format!(
                                        "function '{fn_name}' not found in functionGroup '{ns}'"
                                    ),
                                    name_span.clone(),
                                );
                            }
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        } else if self.imports.contains_key(ns)
                            || self.loaded_exports.contains_key(ns)
                        {
                            if let Some(exports) = self.loaded_exports.get(ns) {
                                if !exports.contains(fn_name) {
                                    self.push_error(
                                        format!("function '{fn_name}' not exported from '{ns}'"),
                                        name_span.clone(),
                                    );
                                }
                            }
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        } else if let Some(host_fn) = self.hosts.get(ns, fn_name).cloned() {
                            self.check_host_call_args(&host_fn, args, name_span);
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        } else if let Some(signature) = self.natives.signature(ns, fn_name) {
                            if signature.private && !self.current_native_trusted {
                                self.push_error(
                                    format!(
                                        "private native capability '{ns}::{fn_name}' is available only to trusted standard/host libraries"
                                    ),
                                    name_span.clone(),
                                );
                            } else {
                                self.check_native_call_args(
                                    ns, fn_name, &signature, args, name_span,
                                );
                            }
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        } else {
                            self.push_error(
                                format!("undefined function '{name}'"),
                                name_span.clone(),
                            );
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        }
                    }
                    _ => {
                        // 1 segment: local plain function call.
                        if let Some(entry) = self.functions.get(name.as_str()).cloned() {
                            let param_names: HashSet<String> =
                                entry.params.iter().map(|(n, _)| n.clone()).collect();
                            let mut seen: HashSet<String> = HashSet::new();
                            for arg in args {
                                if !param_names.contains(&arg.param_name) {
                                    self.push_error(
                                        format!(
                                            "function '{}' has no param '{}'",
                                            name, arg.param_name
                                        ),
                                        arg.param_name_span.clone(),
                                    );
                                } else if !seen.insert(arg.param_name.clone()) {
                                    self.push_error(
                                        format!("duplicate argument '{}'", arg.param_name),
                                        arg.param_name_span.clone(),
                                    );
                                }
                                self.resolve_expr(&arg.value);
                            }
                            let missing: Vec<_> = param_names
                                .iter()
                                .filter(|p| {
                                    !seen.contains(p.as_str())
                                        && !entry.default_params.contains(p.as_str())
                                })
                                .collect();
                            if !missing.is_empty() {
                                self.push_error(
                                    format!(
                                        "missing arguments for function '{}': {:?}",
                                        name, missing
                                    ),
                                    name_span.clone(),
                                );
                            }
                        } else {
                            self.push_error(
                                format!("undefined function '{name}'"),
                                name_span.clone(),
                            );
                            for arg in args {
                                self.resolve_expr(&arg.value);
                            }
                        }
                    }
                }
            }
            Expr::Unary { operand, .. } => self.resolve_expr(operand),
            Expr::Await { value, .. } => self.resolve_expr(value),
            Expr::Cast {
                value,
                target,
                span,
                ..
            } => {
                self.resolve_expr(value);
                self.resolve_type_reference(target, &[], span);
            }
            Expr::Index { source, index, .. } => {
                self.resolve_expr(source);
                self.resolve_expr(index);
            }
            Expr::Comprehension {
                var_name,
                source,
                body,
                ..
            } => {
                self.resolve_expr(source);
                // The body can reference the comprehension variable
                let mut locals = HashSet::new();
                locals.insert(var_name.clone());
                if let Err(e) = self.resolve_expr_with_locals(body, &locals) {
                    self.errors.push(e);
                }
            }
            Expr::Shell(_) | Expr::CommandSubstitution(_) => {}
            Expr::ExecShell(shell) => self.push_error(
                "`exec` cannot appear at module scope — move it inside a function body",
                shell.span.clone(),
            ),
        }
    }

    /// `value | f(name: arg)` passes `value` as `f`'s first parameter. Returns
    /// the stage as an ordinary named call with that argument filled in, so the
    /// usual argument checks see the complete call. `None` when the stage is not
    /// a named call to a function whose signature is known here.
    /// A shell mixed-pipeline stage (`from csv | where(predicate: ...)`
    /// inside a `shell { ... }` block) gets its first argument filled in
    /// implicitly by the piped-in bytes at lowering/eval time — see
    /// runtime.rs's `input_slot` handling of `CompiledShellMixedPipeline`.
    /// Unlike a plain-expression `x | f(...)`, there's no `input` AST
    /// node here to splice in (the value comes from the shell pipe at
    /// runtime), so resolve just exempts that first param from "missing
    /// argument" validation the same way it already exempts a defaulted
    /// param, instead of building an injected call like
    /// `pipe_stage_with_input` does.
    fn resolve_pipeline_stage(
        &self,
        stage: &Expr,
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        let (name, args, name_span) = match stage {
            Expr::Call {
                name,
                args,
                name_span,
                ..
            } => (name, args, name_span),
            Expr::FnCall(fc) => (&fc.name, &fc.args, &fc.span),
            _ => return self.resolve_expr_with_locals(stage, locals),
        };
        let segments: Vec<&str> = name.split("::").collect();
        let entry = match segments.as_slice() {
            [function] => self
                .functions
                .get(*function)
                .or_else(|| self.imported_functions.get(*function)),
            [group, function] => self
                .function_groups
                .get(*group)
                .and_then(|entry| entry.functions.get(*function))
                .or_else(|| self.imported_functions.get(name.as_str())),
            _ => None,
        };
        let Some(entry) = entry else {
            // Unlike an ordinary call, don't raise "undefined function"
            // here — typecheck's pipe_stage_parameter_types already gives
            // a better message for this exact spot (e.g. suggesting
            // `use pkg std::data::{ where };" for a std/data
            // function used unimported), so defer to it. Still resolve
            // each argument's own value so nested errors aren't missed.
            for arg in args {
                self.resolve_expr_with_locals(&arg.value, locals)?;
            }
            return Ok(());
        };
        // Shell mixed stages retain their first-unsupplied binding rule until
        // the deferred shell grammar is migrated. Ordinary value pipelines
        // use the first declared parameter in pipe_stage_with_input.
        let supplied: HashSet<&str> = args.iter().map(|a| a.param_name.as_str()).collect();
        let implicit_param = entry
            .params
            .iter()
            .find(|(name, _)| !supplied.contains(name.as_str()))
            .map(|(name, _)| name.clone());
        let param_names: HashSet<String> = entry.params.iter().map(|(n, _)| n.clone()).collect();
        let mut seen: HashSet<String> = HashSet::new();
        for arg in args {
            if !param_names.contains(&arg.param_name) {
                return Err(SparError::ResolveError {
                    message: format!("function '{name}' has no param '{}'", arg.param_name),
                    hint: None,
                    span: arg.param_name_span.clone(),
                });
            }
            if !seen.insert(arg.param_name.clone()) {
                return Err(SparError::ResolveError {
                    message: format!("duplicate argument '{}'", arg.param_name),
                    hint: None,
                    span: arg.param_name_span.clone(),
                });
            }
            self.resolve_expr_with_locals(&arg.value, locals)?;
        }
        let missing: Vec<_> = param_names
            .iter()
            .filter(|p| {
                !seen.contains(p.as_str())
                    && !entry.default_params.contains(p.as_str())
                    && implicit_param.as_deref() != Some(p.as_str())
            })
            .collect();
        if !missing.is_empty() {
            return Err(SparError::ResolveError {
                message: format!("missing arguments for function '{name}': {:?}", missing),
                hint: None,
                span: name_span.clone(),
            });
        }
        Ok(())
    }

    fn pipe_stage_with_input(&self, input: &Expr, stage: &Expr) -> Option<Expr> {
        // An ordinary call like `where(...)` parses as `Expr::FnCall`, not
        // `Expr::Call` (that variant is for calls carrying explicit
        // `<T>` type arguments, e.g. a generic struct constructor) — this
        // used to only handle `Expr::Call`, so every `| where(...)`-style
        // stage silently skipped implicit-argument injection and then
        // failed resolve with a bogus "missing arguments" error.
        let (name, args, span) = match stage {
            Expr::Call {
                name, args, span, ..
            } => (name, args, span),
            Expr::FnCall(fc) => (&fc.name, &fc.args, &fc.span),
            _ => return None,
        };
        let segments: Vec<&str> = name.split("::").collect();
        // Value pipelines always bind the first declared parameter, even if
        // an explicit argument also names it; ordinary call checking then
        // reports that duplicate binding.
        let implicit_param = match segments.as_slice() {
            [function] => self
                .functions
                .get(*function)
                .or_else(|| self.imported_functions.get(*function)),
            [group, function] => self
                .function_groups
                .get(*group)
                .and_then(|entry| entry.functions.get(*function))
                .or_else(|| self.imported_functions.get(name.as_str())),
            _ => None,
        }?
        .params
        .first()?
        .0
        .clone();
        let mut injected = Vec::with_capacity(args.len() + 1);
        injected.push(CallArg {
            param_name: implicit_param,
            param_name_span: span.clone(),
            value: input.clone(),
            span: span.clone(),
        });
        injected.extend(args.iter().cloned());
        Some(match stage {
            Expr::Call {
                name_span,
                type_arguments,
                ..
            } => Expr::Call {
                name: name.clone(),
                name_span: name_span.clone(),
                type_arguments: type_arguments.clone(),
                args: injected,
                span: span.clone(),
            },
            _ => Expr::FnCall(FnCall {
                name: name.clone(),
                args: injected,
                span: span.clone(),
            }),
        })
    }

    /// `Struct.function(...)`: the receiver names a canonical struct (and no
    /// local shadows it), so it is a type path rather than a value reference.
    fn is_static_method_receiver(&self, receiver: &Expr, locals: &HashSet<String>) -> bool {
        let Expr::NamespaceRef(reference) = receiver else {
            return false;
        };
        let [name] = reference.segments.as_slice() else {
            return false;
        };
        !locals.contains(name) && self.structs.contains_key(&vec![name.clone()])
    }

    fn resolve_namespace_ref(&mut self, nr: &NamespaceRef) {
        match nr.segments.as_slice() {
            // ── 1 segment ────────────────────────────────────────────────────
            [name] => {
                if name == "_" {
                    // `_` is the embedder-provided previous interactive value.
                    // The runtime reports a useful error when no value exists yet.
                    return;
                }
                if name == "self" || name == "global" {
                    // Bare self/global (not followed by `.field`) is never
                    // a value on its own — FieldAccess resolution handles
                    // the `self.x`/`global.x` case before ever calling
                    // this function on a bare self/global NamespaceRef.
                    self.push_error(
                        format!(
                            "`{name}` must be followed by `.field` — bare `{name}` is not a value"
                        ),
                        nr.span.clone(),
                    );
                    return;
                }
                if !self.globals.contains_key(name.as_str())
                    && !self.functions.contains_key(name.as_str())
                    && !self.imported_functions.contains_key(name.as_str())
                {
                    let candidates: Vec<String> = self
                        .globals
                        .keys()
                        .chain(self.functions.keys())
                        .chain(self.imported_functions.keys())
                        .cloned()
                        .collect();
                    let hint = suggest(name, candidates.iter().map(|s| s.as_str()));
                    self.push_error_hint(
                        format!(
                            "undefined reference: `{name}` is not declared in the global scope"
                        ),
                        hint,
                        nr.span.clone(),
                    );
                }
            }

            // ── 2+ segments — enum variant or import-alias item ONLY ────────
            [ns, name] => {
                if let Some(entry) = self.enums.get(ns.as_str()) {
                    if !entry.variants.iter().any(|v| v == name) {
                        let hint = suggest(name, entry.variants.iter().map(|s| s.as_str()));
                        self.push_error_hint(
                            format!("`{name}` is not a variant of enum `{ns}`"),
                            hint,
                            nr.span.clone(),
                        );
                    }
                } else if self.imports.contains_key(ns.as_str()) {
                    if let Some(exports) = self.loaded_exports.get(ns.as_str()) {
                        if !exports.contains(name.as_str()) {
                            self.push_error(
                                format!("'{}' is not exported by import '{ns}'", name),
                                nr.span.clone(),
                            );
                        }
                    }
                } else if self.migration_hint_target(ns) {
                    self.push_error(
                        format!("field access via '::' is no longer supported — use '.' instead (e.g. '{ns}.{name}')"),
                        nr.span.clone(),
                    );
                } else {
                    let hint = suggest(
                        ns,
                        self.imports
                            .keys()
                            .chain(self.enums.keys())
                            .map(|s| s.as_str()),
                    );
                    self.push_error_hint(
                        format!("undefined namespace: `{ns}` is not an import alias or enum"),
                        hint,
                        nr.span.clone(),
                    );
                }
            }

            [] => {}
            // 3+ segments: alias::EnumName::Variant or similarly nested
            // static lookups — deferred, same "no error unless the alias
            // itself is unknown" policy as the 2-segment import-alias case.
            [first, ..] => {
                if !self.imports.contains_key(first.as_str())
                    && !self.enums.contains_key(first.as_str())
                {
                    if self.migration_hint_target(first) {
                        self.push_error(
                            "field access via '::' is no longer supported — use '.' instead"
                                .to_string(),
                            nr.span.clone(),
                        );
                    } else {
                        self.push_error(
                            format!(
                                "undefined namespace: `{first}` is not an import alias or enum"
                            ),
                            nr.span.clone(),
                        );
                    }
                }
            }
        }
    }

    /// True if `name` is something that used to be a valid `::` field-
    /// access prefix before this session's dot-notation change — a
    /// struct, `self`, `global`, or a known var — used only to decide
    /// whether an unresolvable `::` reference gets the specific migration
    /// hint or the generic "undefined namespace" message.
    fn migration_hint_target(&self, name: &str) -> bool {
        name == "self"
            || name == "global"
            || self.structs.contains_key(&vec![name.to_string()])
            || self.globals.contains_key(name)
    }

    fn struct_has_field(&self, entry: &StructEntry, field: &str) -> bool {
        if entry.fields.contains_key(field) {
            return true;
        }
        let type_name = match entry.type_binding.as_ref() {
            Some(SparType::Named(name)) | Some(SparType::Applied { name, .. }) => name,
            _ => return false,
        };
        self.types
            .get(type_name)
            .is_some_and(|decl| decl.fields.iter().any(|candidate| candidate.name == field))
    }

    fn resolve_field_access(&mut self, base: &Expr, field: &str, span: &Span) {
        if let Expr::NamespaceRef(nr) = base {
            // An import alias is a valid dot-access base (`shared.port`).
            // Export validation already happened while collecting imports.
            if nr.segments.len() == 1 && self.imports.contains_key(&nr.segments[0]) {
                return;
            }
            if nr.segments == ["self"] {
                let Some(struct_path) = self.current_struct.clone() else {
                    self.push_error(
                        "`self` can only be used inside a struct's own field values".to_string(),
                        span.clone(),
                    );
                    return;
                };
                if let Some(entry) = self.structs.get(&struct_path) {
                    if !self.struct_has_field(entry, field) {
                        let hint = suggest(field, entry.fields.keys().map(|s| s.as_str()));
                        self.push_error_hint(
                            format!(
                                "undefined reference: `{field}` is not a field in struct `[{}]`",
                                struct_path.join(".")
                            ),
                            hint,
                            span.clone(),
                        );
                    }
                }
                return;
            }
            if nr.segments == ["global"] {
                // global.x IS a direct name lookup (not a value's field) —
                // same check today's `ns == "global"` branches already did.
                if !self.globals.contains_key(field) {
                    let candidates: Vec<String> = self.globals.keys().cloned().collect();
                    let hint = suggest(field, candidates.iter().map(|s| s.as_str()));
                    self.push_error_hint(
                        format!(
                            "undefined reference: `{field}` is not declared in the global scope"
                        ),
                        hint,
                        span.clone(),
                    );
                }
                return;
            }
            // A bare name naming a top-level struct (e.g. `Database.pool`)
            // is a struct-field access — check field existence directly,
            // same as the old `Section::field` 2-segment check did.
            let key = vec![nr.segments.first().cloned().unwrap_or_default()];
            if nr.segments.len() == 1 && self.structs.contains_key(&key) {
                self.push_error(format!("struct '{}' is a declaration; construct an instance before accessing '{field}'", nr.segments[0]), span.clone());
                return;
            }
        }
        // General case: resolve `base` like any other expression (var
        // lookup, index, call, nested FieldAccess, ...) and defer field-
        // existence entirely to the typechecker.
        self.resolve_expr(base);
    }

    fn check_field_access_with_locals(
        &self,
        base: &Expr,
        field: &str,
        span: &Span,
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        if let Expr::NamespaceRef(nr) = base {
            if nr.segments.len() == 1 && self.imports.contains_key(&nr.segments[0]) {
                return Ok(());
            }
            if nr.segments == ["self"] {
                let struct_path = self.current_struct.clone().or_else(|| {
                    if locals.contains("self") {
                        self.current_impl.as_ref().map(|owner| vec![owner.clone()])
                    } else {
                        None
                    }
                });
                let Some(struct_path) = struct_path else {
                    return Err(SparError::ResolveError {
                        message: "`self` can only be used inside a struct field value or instance impl method"
                            .to_string(),
                        hint: None,
                        span: span.clone(),
                    });
                };
                if let Some(entry) = self.structs.get(&struct_path) {
                    if !self.struct_has_field(entry, field) {
                        let hint = suggest(field, entry.fields.keys().map(|s| s.as_str()));
                        return Err(SparError::ResolveError {
                            message: format!(
                                "undefined reference: `{field}` is not a field in struct `[{}]`",
                                struct_path.join(".")
                            ),
                            hint,
                            span: span.clone(),
                        });
                    }
                }
                return Ok(());
            }
            if nr.segments == ["global"] {
                if self.globals.contains_key(field) {
                    return Ok(());
                }
                let candidates: Vec<String> = self.globals.keys().cloned().collect();
                let hint = suggest(field, candidates.iter().map(|s| s.as_str()));
                return Err(SparError::ResolveError {
                    message: format!(
                        "undefined reference: `{field}` is not declared in the global scope"
                    ),
                    hint,
                    span: span.clone(),
                });
            }
            if nr.segments.len() == 1 && !locals.contains(&nr.segments[0]) {
                let key = vec![nr.segments[0].clone()];
                if self.structs.contains_key(&key) {
                    return Err(SparError::ResolveError {
                        message: format!("struct '{}' is a declaration; construct an instance before accessing '{field}'", nr.segments[0]),
                        hint: None, span: span.clone(),
                    });
                }
            }
        }
        self.resolve_expr_with_locals(base, locals)
    }

    // ── Function body helpers ─────────────────────────────────────────────────

    fn resolve_func_stmts(
        &mut self,
        stmts: &[FuncStmt],
        local_names: &mut HashSet<String>,
        mutable_names: &mut HashSet<String>,
        loop_depth: usize,
        allow_exec_shell: bool,
    ) {
        let previous_loop_depth = self.active_loop_depth.replace(loop_depth);
        for stmt in stmts {
            match stmt {
                FuncStmt::TupleBinding {
                    names,
                    ty,
                    value,
                    span,
                } => {
                    self.reject_module_exec_shell(value, allow_exec_shell);
                    if let Some(ty) = ty {
                        self.check_named_type_exists(ty, span);
                    }
                    if let Err(error) = self.resolve_expr_with_locals(value, local_names) {
                        self.errors.push(error);
                    }
                    for (name, name_span) in names {
                        if !naming::is_lower_camel_case(name) {
                            self.errors.push(SparError::ResolveError {
                                message: format!("local variable '{name}' must be lowerCamelCase"),
                                hint: Some(naming::lower_camel_case_hint(name)),
                                span: name_span.clone(),
                            });
                        }
                        local_names.insert(name.clone());
                        mutable_names.remove(name);
                    }
                }
                FuncStmt::LocalVar(lv) => {
                    self.reject_module_exec_shell(&lv.value, allow_exec_shell);
                    if let Some(ty) = &lv.ty {
                        self.check_named_type_exists(ty, &lv.span);
                    }
                    if let Err(e) = self.resolve_expr_with_locals(&lv.value, local_names) {
                        self.errors.push(e);
                    }
                    if lv.is_const {
                        self.warn_const_name(&lv.name, &lv.span);
                    } else if !naming::is_lower_camel_case(&lv.name) {
                        self.errors.push(SparError::ResolveError {
                            message: format!("local variable '{}' must be lowerCamelCase", lv.name),
                            hint: Some(naming::lower_camel_case_hint(&lv.name)),
                            span: lv.span.clone(),
                        });
                    }
                    local_names.insert(lv.name.clone());
                    if lv.mutable {
                        mutable_names.insert(lv.name.clone());
                    } else {
                        mutable_names.remove(&lv.name);
                    }
                }
                FuncStmt::Expression(expr, _) => {
                    self.reject_module_exec_shell(expr, allow_exec_shell);
                    if let Err(error) = self.resolve_expr_with_locals(expr, local_names) {
                        self.errors.push(error);
                    }
                }
                FuncStmt::Assignment { name, value, span } => {
                    self.reject_module_exec_shell(value, allow_exec_shell);
                    if let Err(error) = self.resolve_expr_with_locals(value, local_names) {
                        self.errors.push(error);
                    }
                    let exists_locally = local_names.contains(name);
                    let exists_globally = self.globals.contains_key(name);
                    let mutable = if exists_locally {
                        mutable_names.contains(name)
                    } else {
                        matches!(
                            self.globals.get(name),
                            Some(GlobalEntry::Var { mutable: true, .. })
                        )
                    };
                    if !exists_locally && !exists_globally {
                        self.errors.push(SparError::ResolveError {
                            message: format!("cannot assign to '{name}': binding is not declared"),
                            hint: None,
                            span: span.clone(),
                        });
                    } else if !mutable {
                        self.errors.push(SparError::ResolveError {
                            message: format!("cannot assign to immutable binding '{name}'"),
                            hint: Some(format!(
                                "declare it as `var mut {name}: ...` to allow assignment"
                            )),
                            span: span.clone(),
                        });
                    }
                }
                FuncStmt::FieldAssignment {
                    base,
                    fields,
                    value,
                    span,
                } => {
                    self.reject_module_exec_shell(value, allow_exec_shell);
                    if let Err(error) = self.resolve_expr_with_locals(value, local_names) {
                        self.errors.push(error);
                    }
                    let exists_locally = local_names.contains(base);
                    let exists_globally = self.globals.contains_key(base);
                    let mutable = if exists_locally {
                        mutable_names.contains(base)
                    } else {
                        matches!(
                            self.globals.get(base),
                            Some(GlobalEntry::Var { mutable: true, .. })
                        )
                    };
                    if !exists_locally && !exists_globally {
                        self.errors.push(SparError::ResolveError {
                            message: format!("cannot assign to '{base}': binding is not declared"),
                            hint: None,
                            span: span.clone(),
                        });
                    } else if !mutable {
                        self.errors.push(SparError::ResolveError {
                            message: format!("cannot assign to immutable binding '{base}'"),
                            hint: Some(format!(
                                "declare it as `var mut {base}: ...` to allow assignment"
                            )),
                            span: span.clone(),
                        });
                    }
                    let mut expression = Expr::NamespaceRef(NamespaceRef {
                        segments: vec![base.clone()],
                        span: span.clone(),
                    });
                    for field in fields {
                        expression = Expr::FieldAccess {
                            base: Box::new(expression),
                            field: field.clone(),
                            field_span: span.clone(),
                            span: span.clone(),
                        };
                    }
                    if let Err(error) = self.resolve_expr_with_locals(&expression, local_names) {
                        self.errors.push(error);
                    }
                }
                FuncStmt::Return(ret_value, _) => match ret_value {
                    ReturnValue::Void => {}
                    ReturnValue::Expr(e) => {
                        self.reject_module_exec_shell(e, allow_exec_shell);
                        if let Err(err) = self.resolve_expr_with_locals(e, local_names) {
                            self.errors.push(err);
                        }
                    }
                },
                FuncStmt::Break(span) | FuncStmt::Continue(span) if loop_depth == 0 => {
                    let keyword = if matches!(stmt, FuncStmt::Break(_)) {
                        "break"
                    } else {
                        "continue"
                    };
                    self.errors.push(SparError::ResolveError {
                        message: format!("'{keyword}' is only valid inside a loop"),
                        hint: None,
                        span: span.clone(),
                    });
                }
                FuncStmt::Break(_) | FuncStmt::Continue(_) => {}
                FuncStmt::For(statement) => {
                    self.reject_module_exec_shell(&statement.iterable, allow_exec_shell);
                    if let Err(e) = self.resolve_expr_with_locals(&statement.iterable, local_names)
                    {
                        self.errors.push(e);
                    }
                    let mut loop_scope = local_names.clone();
                    let mut loop_mutable = mutable_names.clone();
                    match &statement.binding {
                        ForBinding::Value { name, span } => {
                            if !naming::is_lower_camel_case(name) {
                                self.push_error_hint(
                                    format!("local variable '{name}' must be lowerCamelCase"),
                                    Some(naming::lower_camel_case_hint(name)),
                                    span.clone(),
                                );
                            }
                            loop_scope.insert(name.clone());
                        }
                        ForBinding::Indexed {
                            index_name,
                            index_span,
                            value_name,
                            value_span,
                        } => {
                            for (name, span) in [(index_name, index_span), (value_name, value_span)]
                            {
                                if !naming::is_lower_camel_case(name) {
                                    self.push_error_hint(
                                        format!("local variable '{name}' must be lowerCamelCase"),
                                        Some(naming::lower_camel_case_hint(name)),
                                        span.clone(),
                                    );
                                }
                            }
                            loop_scope.insert(index_name.clone());
                            loop_scope.insert(value_name.clone());
                        }
                    }
                    let body = statement.body.clone();
                    self.resolve_func_stmts(
                        &body,
                        &mut loop_scope,
                        &mut loop_mutable,
                        loop_depth + 1,
                        allow_exec_shell,
                    );
                }
                FuncStmt::While(statement) => {
                    if let Some(condition) = &statement.condition {
                        self.reject_module_exec_shell(condition, allow_exec_shell);
                        if let Err(e) = self.resolve_expr_with_locals(condition, local_names) {
                            self.errors.push(e);
                        }
                    }
                    let mut loop_scope = local_names.clone();
                    let mut loop_mutable = mutable_names.clone();
                    let body = statement.body.clone();
                    self.resolve_func_stmts(
                        &body,
                        &mut loop_scope,
                        &mut loop_mutable,
                        loop_depth + 1,
                        allow_exec_shell,
                    );
                }
                FuncStmt::Try(statement) => {
                    let mut body_scope = local_names.clone();
                    let mut body_mutable = mutable_names.clone();
                    self.resolve_func_stmts(
                        &statement.body,
                        &mut body_scope,
                        &mut body_mutable,
                        loop_depth,
                        allow_exec_shell,
                    );
                    let mut catch_scope = local_names.clone();
                    let mut catch_mutable = mutable_names.clone();
                    if let Some(name) = &statement.catch_name {
                        if !naming::is_lower_camel_case(name) {
                            self.push_error_hint(
                                format!("local variable '{name}' must be lowerCamelCase"),
                                Some(naming::lower_camel_case_hint(name)),
                                statement.catch_span.clone(),
                            );
                        }
                        catch_scope.insert(name.clone());
                    }
                    self.resolve_func_stmts(
                        &statement.handler,
                        &mut catch_scope,
                        &mut catch_mutable,
                        loop_depth,
                        allow_exec_shell,
                    );
                }
                FuncStmt::If(if_stmt) => {
                    self.reject_module_exec_shell(&if_stmt.condition, allow_exec_shell);
                    if let Err(e) = self.resolve_expr_with_locals(&if_stmt.condition, local_names) {
                        self.errors.push(e);
                    }
                    let mut then_scope = local_names.clone();
                    let mut then_mutable = mutable_names.clone();
                    let then_stmts = if_stmt.then_stmts.clone();
                    let else_stmts = if_stmt.else_stmts.clone();
                    self.resolve_func_stmts(
                        &then_stmts,
                        &mut then_scope,
                        &mut then_mutable,
                        loop_depth,
                        allow_exec_shell,
                    );
                    let mut else_scope = local_names.clone();
                    let mut else_mutable = mutable_names.clone();
                    self.resolve_func_stmts(
                        &else_stmts,
                        &mut else_scope,
                        &mut else_mutable,
                        loop_depth,
                        allow_exec_shell,
                    );

                    // Branch declarations are lexical to their own blocks.
                    // Only assignments to an already-visible outer binding may
                    // affect enclosing state; declarations never merge out.
                }
            }
        }
        self.active_loop_depth.set(previous_loop_depth);
    }

    fn resolve_closure_stmts_with_locals(
        &self,
        stmts: &[FuncStmt],
        outer: &HashSet<String>,
    ) -> Result<(), SparError> {
        let mut locals = outer.clone();
        for stmt in stmts {
            match stmt {
                FuncStmt::TupleBinding { names, value, .. } => {
                    self.resolve_expr_with_locals(value, &locals)?;
                    for (name, span) in names {
                        if !naming::is_lower_camel_case(name) {
                            return Err(SparError::ResolveError {
                                message: format!("local variable '{name}' must be lowerCamelCase"),
                                hint: Some(naming::lower_camel_case_hint(name)),
                                span: span.clone(),
                            });
                        }
                        locals.insert(name.clone());
                    }
                }
                FuncStmt::LocalVar(local) => {
                    self.resolve_expr_with_locals(&local.value, &locals)?;
                    if local.is_const {
                        self.warn_const_name(&local.name, &local.span);
                    } else if !naming::is_lower_camel_case(&local.name) {
                        return Err(SparError::ResolveError {
                            message: format!(
                                "local variable '{}' must be lowerCamelCase",
                                local.name
                            ),
                            hint: Some(naming::lower_camel_case_hint(&local.name)),
                            span: local.span.clone(),
                        });
                    }
                    locals.insert(local.name.clone());
                }
                FuncStmt::Assignment { value, .. }
                | FuncStmt::FieldAssignment { value, .. }
                | FuncStmt::Expression(value, _) => {
                    self.resolve_expr_with_locals(value, &locals)?;
                }
                FuncStmt::Return(ReturnValue::Expr(value), _) => {
                    self.resolve_expr_with_locals(value, &locals)?;
                }
                FuncStmt::Return(ReturnValue::Void, _)
                | FuncStmt::Break(_)
                | FuncStmt::Continue(_) => {}
                FuncStmt::If(statement) => {
                    self.resolve_expr_with_locals(&statement.condition, &locals)?;
                    self.resolve_closure_stmts_with_locals(&statement.then_stmts, &locals)?;
                    self.resolve_closure_stmts_with_locals(&statement.else_stmts, &locals)?;
                }
                FuncStmt::For(statement) => {
                    self.resolve_expr_with_locals(&statement.iterable, &locals)?;
                    let mut loop_locals = locals.clone();
                    match &statement.binding {
                        ForBinding::Value { name, span } => {
                            if !naming::is_lower_camel_case(name) {
                                return Err(SparError::ResolveError {
                                    message: format!(
                                        "local variable '{name}' must be lowerCamelCase"
                                    ),
                                    hint: Some(naming::lower_camel_case_hint(name)),
                                    span: span.clone(),
                                });
                            }
                            loop_locals.insert(name.clone());
                        }
                        ForBinding::Indexed {
                            index_name,
                            index_span,
                            value_name,
                            value_span,
                        } => {
                            for (name, span) in [(index_name, index_span), (value_name, value_span)]
                            {
                                if !naming::is_lower_camel_case(name) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "local variable '{name}' must be lowerCamelCase"
                                        ),
                                        hint: Some(naming::lower_camel_case_hint(name)),
                                        span: span.clone(),
                                    });
                                }
                            }
                            loop_locals.insert(index_name.clone());
                            loop_locals.insert(value_name.clone());
                        }
                    }
                    self.resolve_closure_stmts_with_locals(&statement.body, &loop_locals)?;
                }
                FuncStmt::While(statement) => {
                    if let Some(condition) = &statement.condition {
                        self.resolve_expr_with_locals(condition, &locals)?;
                    }
                    self.resolve_closure_stmts_with_locals(&statement.body, &locals)?;
                }
                FuncStmt::Try(statement) => {
                    self.resolve_closure_stmts_with_locals(&statement.body, &locals)?;
                    let mut catch_locals = locals.clone();
                    if let Some(name) = &statement.catch_name {
                        if !naming::is_lower_camel_case(name) {
                            return Err(SparError::ResolveError {
                                message: format!("local variable '{name}' must be lowerCamelCase"),
                                hint: Some(naming::lower_camel_case_hint(name)),
                                span: statement.catch_span.clone(),
                            });
                        }
                        catch_locals.insert(name.clone());
                    }
                    self.resolve_closure_stmts_with_locals(&statement.handler, &catch_locals)?;
                }
            }
        }
        Ok(())
    }

    /// Locals-aware sibling of `resolve_nested_fields`, for an object
    /// literal appearing inside a function body (a local var's value, a
    /// return value, ...) where names may refer to locals/params instead
    /// of globals. A spread's own expression is resolved the same way any
    /// other locals-aware expression is — via `resolve_expr_with_locals`
    /// itself, not the (non-locals-aware, `&mut self`) `resolve_spread`.
    fn resolve_nested_fields_with_locals(
        &self,
        items: &[ObjectItem],
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        for item in items {
            match item {
                ObjectItem::MapEntry { key, value, .. } => {
                    self.resolve_expr_with_locals(key, locals)?;
                    self.resolve_expr_with_locals(value, locals)?;
                }
                ObjectItem::Field(f) => match &f.value {
                    Some(FieldValue::Expr(e)) => self.resolve_expr_with_locals(e, locals)?,
                    Some(FieldValue::Object(sub)) => {
                        self.resolve_nested_fields_with_locals(sub, locals)?
                    }
                    None => {}
                },
                ObjectItem::Spread(sp) => self.resolve_expr_with_locals(&sp.expr, locals)?,
            }
        }
        Ok(())
    }

    /// Validate an expression inside a function body, allowing locals to shadow globals.
    fn resolve_scope_with_locals(
        &self,
        statements: &[Statement],
        tail: Option<&Expr>,
        outer: &HashSet<String>,
        loop_depth: usize,
    ) -> Result<(), SparError> {
        let previous = self.active_loop_depth.replace(loop_depth);
        let _guard = LoopDepthGuard {
            depth: &self.active_loop_depth,
            previous,
        };
        let mut locals = outer.clone();
        for statement in statements {
            match statement {
                Statement::LocalVar(local) => {
                    self.resolve_expr_with_locals(&local.value, &locals)?;
                    if local.is_const {
                        self.warn_const_name(&local.name, &local.span);
                    } else if !naming::is_lower_camel_case(&local.name) {
                        return Err(SparError::ResolveError {
                            message: format!(
                                "local variable '{}' must be lowerCamelCase",
                                local.name
                            ),
                            hint: Some(naming::lower_camel_case_hint(&local.name)),
                            span: local.span.clone(),
                        });
                    }
                    locals.insert(local.name.clone());
                }
                Statement::TupleBinding { names, value, .. } => {
                    self.resolve_expr_with_locals(value, &locals)?;
                    for (name, span) in names {
                        if !naming::is_lower_camel_case(name) {
                            return Err(SparError::ResolveError {
                                message: format!("local variable '{name}' must be lowerCamelCase"),
                                hint: Some(naming::lower_camel_case_hint(name)),
                                span: span.clone(),
                            });
                        }
                    }
                    locals.extend(names.iter().map(|(name, _)| name.clone()));
                }
                Statement::Assignment { value, .. }
                | Statement::FieldAssignment { value, .. }
                | Statement::Expression(value, _)
                | Statement::Return(ReturnValue::Expr(value), _) => {
                    self.resolve_expr_with_locals(value, &locals)?;
                }
                Statement::If(branch) => {
                    self.resolve_expr_with_locals(&branch.condition, &locals)?;
                    self.resolve_scope_with_locals(&branch.then_stmts, None, &locals, loop_depth)?;
                    self.resolve_scope_with_locals(&branch.else_stmts, None, &locals, loop_depth)?;
                }
                Statement::For(looped) => {
                    self.resolve_expr_with_locals(&looped.iterable, &locals)?;
                    let mut inner = locals.clone();
                    match &looped.binding {
                        ForBinding::Value { name, span } => {
                            if !naming::is_lower_camel_case(name) {
                                return Err(SparError::ResolveError {
                                    message: format!(
                                        "local variable '{name}' must be lowerCamelCase"
                                    ),
                                    hint: Some(naming::lower_camel_case_hint(name)),
                                    span: span.clone(),
                                });
                            }
                            inner.insert(name.clone());
                        }
                        ForBinding::Indexed {
                            index_name,
                            index_span,
                            value_name,
                            value_span,
                        } => {
                            for (name, span) in [(index_name, index_span), (value_name, value_span)]
                            {
                                if !naming::is_lower_camel_case(name) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "local variable '{name}' must be lowerCamelCase"
                                        ),
                                        hint: Some(naming::lower_camel_case_hint(name)),
                                        span: span.clone(),
                                    });
                                }
                            }
                            inner.insert(index_name.clone());
                            inner.insert(value_name.clone());
                        }
                    }
                    self.resolve_scope_with_locals(&looped.body, None, &inner, loop_depth + 1)?;
                }
                Statement::While(looped) => {
                    if let Some(condition) = &looped.condition {
                        self.resolve_expr_with_locals(condition, &locals)?;
                    }
                    self.resolve_scope_with_locals(&looped.body, None, &locals, loop_depth + 1)?;
                }
                Statement::Try(attempt) => {
                    self.resolve_scope_with_locals(&attempt.body, None, &locals, loop_depth)?;
                    let mut inner = locals.clone();
                    if let Some(name) = &attempt.catch_name {
                        if !naming::is_lower_camel_case(name) {
                            return Err(SparError::ResolveError {
                                message: format!("local variable '{name}' must be lowerCamelCase"),
                                hint: Some(naming::lower_camel_case_hint(name)),
                                span: attempt.catch_span.clone(),
                            });
                        }
                        inner.insert(name.clone());
                    }
                    self.resolve_scope_with_locals(&attempt.handler, None, &inner, loop_depth)?;
                }
                Statement::Break(span) | Statement::Continue(span) if loop_depth == 0 => {
                    let keyword = if matches!(statement, Statement::Break(_)) {
                        "break"
                    } else {
                        "continue"
                    };
                    return Err(SparError::ResolveError {
                        message: format!("'{keyword}' is only valid inside a loop"),
                        hint: None,
                        span: span.clone(),
                    });
                }
                Statement::Break(_)
                | Statement::Continue(_)
                | Statement::Return(ReturnValue::Void, _) => {}
            }
        }
        if let Some(tail) = tail {
            self.resolve_expr_with_locals(tail, &locals)?;
        }
        Ok(())
    }

    fn resolve_expr_with_locals(
        &self,
        expr: &Expr,
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        match expr {
            Expr::Scope {
                statements, tail, ..
            } => self.resolve_scope_with_locals(
                statements,
                tail.as_deref(),
                locals,
                self.active_loop_depth.get(),
            ),
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.resolve_expr_with_locals(scrutinee, locals)?;
                for arm in arms {
                    let mut inner = locals.clone();
                    inner.extend(self.validate_pattern(&arm.pattern)?);
                    if let Some(guard) = &arm.guard {
                        self.resolve_expr_with_locals(guard, &inner)?;
                    }
                    self.resolve_expr_with_locals(&arm.body, &inner)?;
                }
                Ok(())
            }
            Expr::Object(items, _) => self.resolve_nested_fields_with_locals(items, locals),
            Expr::Literal(_) => Ok(()),
            Expr::String(s) => {
                for part in &s.parts {
                    if let StringPart::Expr(e) = part {
                        self.resolve_expr_with_locals(e, locals)?;
                    }
                }
                Ok(())
            }
            Expr::NamespaceRef(nr) => self.check_ns_ref_with_locals(nr, locals),
            Expr::FieldAccess {
                base, field, span, ..
            } => self.check_field_access_with_locals(base, field, span, locals),
            Expr::MethodCall { receiver, args, .. } => {
                if !self.is_static_method_receiver(receiver, locals) {
                    self.resolve_expr_with_locals(receiver, locals)?;
                }
                for argument in args {
                    self.resolve_expr_with_locals(argument, locals)?;
                }
                Ok(())
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.resolve_expr_with_locals(input, locals)?;
                match self.pipe_stage_with_input(input, stage) {
                    Some(injected) => self.resolve_expr_with_locals(&injected, locals),
                    None if matches!(stage.as_ref(), Expr::NamespaceRef(reference)
                            if matches!(reference.segments.as_slice(), [group, function]
                                if self.function_groups.get(group)
                                    .is_some_and(|entry| entry.functions.contains_key(function)))) =>
                    {
                        Ok(())
                    }
                    None => self.resolve_expr_with_locals(stage, locals),
                }
            }
            Expr::Closure { params, body, .. } => {
                let mut closure_locals = locals.clone();
                for param in params {
                    if !naming::is_lower_camel_case(&param.name) {
                        return Err(SparError::ResolveError {
                            message: format!("param '{}' must be lowerCamelCase", param.name),
                            hint: Some(naming::lower_camel_case_hint(&param.name)),
                            span: param.span.clone(),
                        });
                    }
                    closure_locals.insert(param.name.clone());
                }
                match body {
                    ClosureBody::Expr(value) => {
                        self.resolve_expr_with_locals(value, &closure_locals)
                    }
                    ClosureBody::Block(body) => {
                        let mut own: HashSet<String> =
                            params.iter().map(|param| param.name.clone()).collect();
                        reject_captured_assignments(&body.stmts, &mut own, locals)?;
                        self.resolve_closure_stmts_with_locals(&body.stmts, &closure_locals)
                    }
                }
            }
            Expr::FnCall(fc) => {
                for arg in &fc.args {
                    self.resolve_expr_with_locals(arg, locals)?;
                }
                Ok(())
            }
            Expr::BinaryOp(b) => {
                self.resolve_expr_with_locals(&b.lhs, locals)?;
                self.resolve_expr_with_locals(&b.rhs, locals)
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.resolve_expr_with_locals(item, locals)?;
                }
                Ok(())
            }
            Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
                self.resolve_expr_with_locals(inner, locals)
            }
            Expr::Call {
                name,
                name_span,
                type_arguments,
                args,
                span,
            } => {
                if name == "Self" || name.starts_with("Self::") {
                    let Some(target) = &self.current_impl_type else {
                        return Err(SparError::ResolveError {
                            message: "`Self` is only available in a trait or impl".into(),
                            hint: None,
                            span: name_span.clone(),
                        });
                    };
                    let owner = self
                        .impl_target_name(target)
                        .expect("registered impl target");
                    let mut bound = expr.clone();
                    if let Expr::Call {
                        name,
                        type_arguments,
                        ..
                    } = &mut bound
                    {
                        *name = name
                            .strip_prefix("Self::")
                            .map_or_else(|| owner.clone(), |method| format!("{owner}::{method}"));
                        if name == &owner && type_arguments.is_empty() {
                            if let SparType::Applied { arguments, .. } = target {
                                *type_arguments = arguments.clone();
                            }
                        }
                    }
                    return self.resolve_expr_with_locals(&bound, locals);
                }
                // A dot call on an imported namespace is lowered to a qualified
                // call by the parser. Reject a same-named local instead of
                // silently calling the import.
                if span.start < name_span.start {
                    if let Some((namespace, _)) = name.split_once("::") {
                        if locals.contains(namespace) {
                            return Err(SparError::ResolveError {
                                message: format!(
                                    "local variable '{namespace}' shadows an imported module"
                                ),
                                hint: Some("rename the local variable or the import alias".into()),
                                span: name_span.clone(),
                            });
                        }
                    }
                }
                if name == "panic" {
                    if !type_arguments.is_empty() {
                        return Err(SparError::ResolveError {
                            message: "panic does not accept type arguments".into(),
                            hint: None,
                            span: name_span.clone(),
                        });
                    }
                    if args.len() != 1 || args[0].param_name != "message" {
                        return Err(SparError::ResolveError {
                            message: "panic requires exactly one argument named 'message'".into(),
                            hint: None,
                            span: name_span.clone(),
                        });
                    }
                    return self.resolve_expr_with_locals(&args[0].value, locals);
                }
                if self.symbols_enum_constructor(name) {
                    for arg in args {
                        self.resolve_expr_with_locals(&arg.value, locals)?;
                    }
                    return Ok(());
                }
                if locals.contains(name) {
                    if !type_arguments.is_empty() {
                        return Err(SparError::ResolveError {
                            message: "local callable does not accept explicit type arguments"
                                .into(),
                            hint: None,
                            span: name_span.clone(),
                        });
                    }
                    for arg in args {
                        self.resolve_expr_with_locals(&arg.value, locals)?;
                    }
                    return Ok(());
                }
                if matches!(
                    self.globals.get(name),
                    Some(GlobalEntry::Var {
                        ty: SparType::Function { .. },
                        ..
                    })
                ) {
                    if !type_arguments.is_empty() {
                        return Err(SparError::ResolveError {
                            message:
                                "function-valued global does not accept explicit type arguments"
                                    .into(),
                            hint: None,
                            span: name_span.clone(),
                        });
                    }
                    for arg in args {
                        self.resolve_expr_with_locals(&arg.value, locals)?;
                    }
                    return Ok(());
                }
                if !name.contains("::")
                    && self.resolve_struct_constructor_args_with_locals(
                        name,
                        type_arguments,
                        args,
                        name_span,
                        locals,
                    )?
                {
                    return Ok(());
                }
                if self.overloads.contains_key(name) {
                    for argument in type_arguments {
                        self.validate_explicit_type_argument(argument, name_span)?;
                    }
                    for arg in args {
                        self.resolve_expr_with_locals(&arg.value, locals)?;
                    }
                    return Ok(());
                }
                self.resolve_call_type_arguments(name, type_arguments, name_span)?;
                let segments: Vec<&str> = name.split("::").collect();
                match segments.len() {
                    3 => {
                        let alias = segments[0];
                        let group = segments[1];
                        if self.imports.contains_key(alias)
                            || self.loaded_exports.contains_key(alias)
                        {
                            if let Some(exports) = self.loaded_exports.get(alias) {
                                if !exports.contains(group) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "'{group}' is not exported by import '{alias}'"
                                        ),
                                        hint: None,
                                        span: name_span.clone(),
                                    });
                                }
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        Err(SparError::ResolveError {
                            message: format!("undefined function '{name}'"),
                            hint: None,
                            span: name_span.clone(),
                        })
                    }
                    2 => {
                        let ns = segments[0];
                        let fn_name = segments[1];
                        if let Some(declaration) = self.traits.get(ns) {
                            let Some(method) = declaration
                                .methods
                                .iter()
                                .find(|candidate| candidate.function.name == fn_name)
                            else {
                                return Err(SparError::ResolveError {
                                    message: format!("trait '{ns}' has no method '{fn_name}'"),
                                    hint: None,
                                    span: name_span.clone(),
                                });
                            };
                            if method.receiver.is_none() {
                                return Err(SparError::ResolveError { message: format!("trait-qualified static call '{name}' needs a concrete type; use `Type::{fn_name}()`"), hint: None, span: name_span.clone() });
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        if let Some(parameter) = self
                            .current_type_parameters
                            .iter()
                            .find(|parameter| parameter.name == ns)
                        {
                            let matches: Vec<_> = parameter
                                .bounds
                                .iter()
                                .filter_map(|bound| {
                                    self.traits.get(bound).and_then(|declaration| {
                                        declaration.methods.iter().find(|candidate| {
                                            candidate.function.name == fn_name
                                                && candidate.receiver.is_none()
                                        })
                                    })
                                })
                                .collect();
                            if matches.len() > 1 {
                                return Err(SparError::ResolveError { message: format!("static method '{fn_name}' is ambiguous for type parameter '{ns}'"), hint: None, span: name_span.clone() });
                            }
                            if !matches.is_empty() {
                                for arg in args {
                                    self.resolve_expr_with_locals(&arg.value, locals)?;
                                }
                                return Ok(());
                            }
                        }
                        if self
                            .methods
                            .get(ns)
                            .and_then(|methods| methods.get(fn_name))
                            .is_some_and(|method| !method.has_receiver)
                        {
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        if let Some(group) = self.function_groups.get(ns) {
                            if !group.functions.contains_key(fn_name) {
                                return Err(SparError::ResolveError {
                                    message: format!(
                                        "function '{fn_name}' not found in functionGroup '{ns}'"
                                    ),
                                    hint: None,
                                    span: name_span.clone(),
                                });
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        if self.imports.contains_key(ns) || self.loaded_exports.contains_key(ns) {
                            if let Some(exports) = self.loaded_exports.get(ns) {
                                if !exports.contains(fn_name) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "function '{fn_name}' not exported from '{ns}'"
                                        ),
                                        hint: None,
                                        span: name_span.clone(),
                                    });
                                }
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        if let Some(host_fn) = self.hosts.get(ns, fn_name) {
                            let param_names: HashSet<&str> =
                                host_fn.params.iter().map(|(n, _)| n.as_str()).collect();
                            for arg in args {
                                if !param_names.contains(arg.param_name.as_str()) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "host function '{ns}::{fn_name}' has no param '{}'",
                                            arg.param_name
                                        ),
                                        hint: None,
                                        span: arg.param_name_span.clone(),
                                    });
                                }
                            }
                            let given: HashSet<&str> =
                                args.iter().map(|a| a.param_name.as_str()).collect();
                            for (param_name, _) in &host_fn.params {
                                if !given.contains(param_name.as_str()) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "call to host function '{ns}::{fn_name}' is missing \
                                             required argument '{param_name}'"
                                        ),
                                        hint: None,
                                        span: name_span.clone(),
                                    });
                                }
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        if let Some(signature) = self.natives.signature(ns, fn_name) {
                            if signature.private && !self.current_native_trusted {
                                return Err(SparError::ResolveError {
                                    message: format!(
                                        "private native capability '{ns}::{fn_name}' is available only to trusted standard/host libraries"
                                    ),
                                    hint: None,
                                    span: name_span.clone(),
                                });
                            }
                            let param_names: HashSet<&str> = signature
                                .params
                                .iter()
                                .map(|(name, _)| name.as_str())
                                .collect();
                            for arg in args {
                                if !param_names.contains(arg.param_name.as_str()) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "native function '{ns}::{fn_name}' has no param '{}'",
                                            arg.param_name
                                        ),
                                        hint: None,
                                        span: arg.param_name_span.clone(),
                                    });
                                }
                            }
                            let given: HashSet<&str> =
                                args.iter().map(|a| a.param_name.as_str()).collect();
                            for (param_name, _) in &signature.params {
                                if !given.contains(param_name.as_str()) {
                                    return Err(SparError::ResolveError {
                                        message: format!(
                                            "call to native function '{ns}::{fn_name}' is missing \
                                             required argument '{param_name}'"
                                        ),
                                        hint: None,
                                        span: name_span.clone(),
                                    });
                                }
                            }
                            for arg in args {
                                self.resolve_expr_with_locals(&arg.value, locals)?;
                            }
                            return Ok(());
                        }
                        Err(SparError::ResolveError {
                            message: format!("undefined function '{name}'"),
                            hint: None,
                            span: name_span.clone(),
                        })
                    }
                    _ => {
                        let entry = self.functions.get(name.as_str()).ok_or_else(|| {
                            SparError::ResolveError {
                                message: format!("undefined function '{name}'"),
                                hint: None,
                                span: name_span.clone(),
                            }
                        })?;
                        let param_names: HashSet<String> =
                            entry.params.iter().map(|(n, _)| n.clone()).collect();
                        let mut seen: HashSet<String> = HashSet::new();
                        for arg in args {
                            if !param_names.contains(&arg.param_name) {
                                return Err(SparError::ResolveError {
                                    message: format!(
                                        "function '{name}' has no param '{}'",
                                        arg.param_name
                                    ),
                                    hint: None,
                                    span: arg.param_name_span.clone(),
                                });
                            }
                            if !seen.insert(arg.param_name.clone()) {
                                return Err(SparError::ResolveError {
                                    message: format!("duplicate argument '{}'", arg.param_name),
                                    hint: None,
                                    span: arg.param_name_span.clone(),
                                });
                            }
                            self.resolve_expr_with_locals(&arg.value, locals)?;
                        }
                        let missing: Vec<_> = param_names
                            .iter()
                            .filter(|p| {
                                !seen.contains(p.as_str())
                                    && !entry.default_params.contains(p.as_str())
                            })
                            .collect();
                        if !missing.is_empty() {
                            return Err(SparError::ResolveError {
                                message: format!(
                                    "missing arguments for function '{name}': {:?}",
                                    missing
                                ),
                                hint: None,
                                span: name_span.clone(),
                            });
                        }
                        Ok(())
                    }
                }
            }
            Expr::Unary { operand, .. } => self.resolve_expr_with_locals(operand, locals),
            Expr::Await { value, .. } => self.resolve_expr_with_locals(value, locals),
            Expr::Cast { value, .. } => {
                self.resolve_expr_with_locals(value, locals)?;
                Ok(())
            }
            Expr::Index { source, index, .. } => {
                self.resolve_expr_with_locals(source, locals)?;
                self.resolve_expr_with_locals(index, locals)
            }
            Expr::Comprehension {
                var_name,
                source,
                body,
                ..
            } => {
                self.resolve_expr_with_locals(source, locals)?;
                let mut inner_locals = locals.clone();
                inner_locals.insert(var_name.clone());
                self.resolve_expr_with_locals(body, &inner_locals)
            }
            Expr::Shell(shell) => self.resolve_shell_program(shell, locals),
            Expr::ExecShell(_) | Expr::CommandSubstitution(_) => Ok(()),
        }
    }

    fn resolve_shell_program(
        &self,
        shell: &ShellExpr,
        outer_locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        let mut visible = outer_locals.clone();
        let mut shell_locals = HashSet::new();
        self.resolve_shell_statements(
            &shell.statements,
            outer_locals,
            &mut visible,
            &mut shell_locals,
        )?;
        // A block made only of commands is flattened into `steps` (its
        // `statements` are cleared), and command words hold `${...}`
        // interpolations too — resolve those against the surrounding scope.
        for (_, step) in &shell.steps {
            match step {
                ShellStep::Command(command) => {
                    self.resolve_shell_command_words(command, outer_locals)?
                }
                ShellStep::Pipeline(commands) => {
                    for command in commands {
                        self.resolve_shell_command_words(command, outer_locals)?;
                    }
                }
                ShellStep::MixedPipeline(pipeline) => {
                    for command in pipeline.input.iter().chain(pipeline.output.iter()) {
                        self.resolve_shell_command_words(command, outer_locals)?;
                    }
                    for arg in &pipeline.decoder.args {
                        self.resolve_expr_with_locals(&arg.value, outer_locals)?;
                    }
                    for stage in &pipeline.stages {
                        self.resolve_pipeline_stage(stage, outer_locals)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn resolve_shell_command_words(
        &self,
        command: &ShellCommandExpr,
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        let redirect_words = command
            .stdin
            .iter()
            .chain(command.stdout.iter())
            .chain(command.stderr.iter())
            .map(|redirect| &redirect.target)
            .chain(
                command
                    .redirections
                    .iter()
                    .filter_map(|fd| match &fd.target {
                        ShellFdRedirectTarget::File(redirect) => Some(&redirect.target),
                        ShellFdRedirectTarget::Duplicate(_) => None,
                    }),
            );
        for word in std::iter::once(&command.program)
            .chain(command.environment.iter().map(|entry| &entry.value))
            .chain(command.args.iter())
            .chain(redirect_words)
        {
            for part in &word.parts {
                match part {
                    ShellWordPart::Expr(expr) => self.resolve_expr_with_locals(expr, locals)?,
                    ShellWordPart::CommandSubstitution(inner) => {
                        self.resolve_shell_program(inner, locals)?
                    }
                    ShellWordPart::Literal(_) | ShellWordPart::Environment(_) => {}
                }
            }
        }
        Ok(())
    }

    fn resolve_shell_statements(
        &self,
        statements: &[Statement],
        captured: &HashSet<String>,
        visible: &mut HashSet<String>,
        shell_locals: &mut HashSet<String>,
    ) -> Result<(), SparError> {
        for statement in statements {
            match statement {
                Statement::TupleBinding { names, value, .. } => {
                    self.resolve_expr_with_locals(value, visible)?;
                    for (name, _) in names {
                        visible.insert(name.clone());
                        shell_locals.insert(name.clone());
                    }
                }
                Statement::LocalVar(local) => {
                    self.resolve_expr_with_locals(&local.value, visible)?;
                    visible.insert(local.name.clone());
                    shell_locals.insert(local.name.clone());
                }
                Statement::Assignment { name, value, span } => {
                    if captured.contains(name) && !shell_locals.contains(name) {
                        return Err(SparError::ResolveError {
                            message: format!("cannot mutate captured binding `{name}` inside deferred shell program"),
                            hint: Some("copy it into a local mutable shell variable first".into()),
                            span: span.clone(),
                        });
                    }
                    self.resolve_expr_with_locals(value, visible)?;
                }
                Statement::FieldAssignment {
                    base, value, span, ..
                } => {
                    if captured.contains(base) && !shell_locals.contains(base) {
                        return Err(SparError::ResolveError {
                            message: format!("cannot mutate captured binding `{base}` inside deferred shell program"),
                            hint: Some("copy it into a local mutable shell variable first".into()),
                            span: span.clone(),
                        });
                    }
                    self.resolve_expr_with_locals(value, visible)?;
                }
                Statement::Expression(expression, _) => {
                    self.resolve_expr_with_locals(expression, visible)?;
                }
                Statement::If(statement) => {
                    self.resolve_expr_with_locals(&statement.condition, visible)?;
                    let mut then_visible = visible.clone();
                    let mut then_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.then_stmts,
                        captured,
                        &mut then_visible,
                        &mut then_locals,
                    )?;
                    let mut else_visible = visible.clone();
                    let mut else_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.else_stmts,
                        captured,
                        &mut else_visible,
                        &mut else_locals,
                    )?;
                }
                Statement::For(statement) => {
                    self.resolve_expr_with_locals(&statement.iterable, visible)?;
                    let mut body_visible = visible.clone();
                    match &statement.binding {
                        ForBinding::Value { name, .. } => {
                            body_visible.insert(name.clone());
                        }
                        ForBinding::Indexed {
                            index_name,
                            value_name,
                            ..
                        } => {
                            body_visible.insert(index_name.clone());
                            body_visible.insert(value_name.clone());
                        }
                    }
                    let mut body_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.body,
                        captured,
                        &mut body_visible,
                        &mut body_locals,
                    )?;
                }
                Statement::While(statement) => {
                    if let Some(condition) = &statement.condition {
                        self.resolve_expr_with_locals(condition, visible)?;
                    }
                    let mut body_visible = visible.clone();
                    let mut body_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.body,
                        captured,
                        &mut body_visible,
                        &mut body_locals,
                    )?;
                }
                Statement::Return(value, _) => match value {
                    ReturnValue::Void => {}
                    ReturnValue::Expr(expression) => {
                        self.resolve_expr_with_locals(expression, visible)?
                    }
                },
                Statement::Try(statement) => {
                    let mut body_visible = visible.clone();
                    let mut body_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.body,
                        captured,
                        &mut body_visible,
                        &mut body_locals,
                    )?;
                    let mut handler_visible = visible.clone();
                    if let Some(name) = &statement.catch_name {
                        handler_visible.insert(name.clone());
                    }
                    let mut handler_locals = shell_locals.clone();
                    self.resolve_shell_statements(
                        &statement.handler,
                        captured,
                        &mut handler_visible,
                        &mut handler_locals,
                    )?;
                }
                Statement::Break(_) | Statement::Continue(_) => {}
            }
        }
        Ok(())
    }

    /// Namespace-ref validation that returns Result (used in function body context).
    fn check_ns_ref_with_locals(
        &self,
        nr: &NamespaceRef,
        locals: &HashSet<String>,
    ) -> Result<(), SparError> {
        match nr.segments.as_slice() {
            [name] => {
                if name == "status" || name == "lastJob" || name == "_" {
                    return Ok(());
                }
                if locals.contains(name) {
                    return Ok(());
                }
                if name == "self" || name == "global" {
                    return Err(SparError::ResolveError {
                        message: format!(
                            "`{name}` must be followed by `.field` — bare `{name}` is not a value"
                        ),
                        hint: None,
                        span: nr.span.clone(),
                    });
                }
                if self.globals.contains_key(name.as_str())
                    || self.functions.contains_key(name.as_str())
                    || self.imported_functions.contains_key(name.as_str())
                {
                    return Ok(());
                }
                let candidates: Vec<String> = self
                    .globals
                    .keys()
                    .chain(self.functions.keys())
                    .chain(self.imported_functions.keys())
                    .cloned()
                    .collect();
                let hint = suggest(name, candidates.iter().map(|s| s.as_str()));
                Err(SparError::ResolveError {
                    message: format!(
                        "undefined reference: `{name}` is not declared in the global scope"
                    ),
                    hint,
                    span: nr.span.clone(),
                })
            }
            [ns, name] => {
                if let Some(entry) = self.enums.get(ns.as_str()) {
                    if entry.variants.iter().any(|v| v == name) {
                        return Ok(());
                    }
                    let hint = suggest(name, entry.variants.iter().map(|s| s.as_str()));
                    return Err(SparError::ResolveError {
                        message: format!("`{name}` is not a variant of enum `{ns}`"),
                        hint,
                        span: nr.span.clone(),
                    });
                }
                if self.imports.contains_key(ns.as_str()) {
                    return Ok(()); // defer import ref validation
                }
                if self.migration_hint_target(ns) {
                    return Err(SparError::ResolveError {
                        message: format!("field access via '::' is no longer supported — use '.' instead (e.g. '{ns}.{name}')"),
                        hint: None,
                        span: nr.span.clone(),
                    });
                }
                Err(SparError::ResolveError {
                    message: format!("undefined namespace: `{ns}` is not an import alias or enum"),
                    hint: None,
                    span: nr.span.clone(),
                })
            }
            [] => Ok(()),
            // 3+ segments: alias::EnumName::Variant or similarly nested
            // static lookups — deferred, same policy as the 2-segment
            // import-alias case.
            [first, ..] => {
                if self.imports.contains_key(first.as_str())
                    || self.enums.contains_key(first.as_str())
                {
                    Ok(())
                } else if self.migration_hint_target(first) {
                    Err(SparError::ResolveError {
                        message: "field access via '::' is no longer supported — use '.' instead"
                            .to_string(),
                        hint: None,
                        span: nr.span.clone(),
                    })
                } else {
                    Err(SparError::ResolveError {
                        message: format!(
                            "undefined namespace: `{first}` is not an import alias or enum"
                        ),
                        hint: None,
                        span: nr.span.clone(),
                    })
                }
            }
        }
    }

    // ── Closure dependency analysis ───────────────────────────────────────────

    fn collect_closure_deps_expr(
        &self,
        expr: &Expr,
        local_names: &HashSet<String>,
        deps: &mut HashSet<DeclId>,
    ) {
        match expr {
            Expr::Scope {
                statements, tail, ..
            } => {
                self.collect_closure_deps_stmts(statements, local_names, deps);
                let mut inner = local_names.clone();
                for statement in statements {
                    match statement {
                        Statement::LocalVar(local) => {
                            inner.insert(local.name.clone());
                        }
                        Statement::TupleBinding { names, .. } => {
                            inner.extend(names.iter().map(|(name, _)| name.clone()));
                        }
                        _ => {}
                    }
                }
                if let Some(tail) = tail {
                    self.collect_closure_deps_expr(tail, &inner, deps);
                }
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.collect_closure_deps_expr(scrutinee, local_names, deps);
                for arm in arms {
                    let mut inner = local_names.clone();
                    if let Ok(bound) = self.validate_pattern(&arm.pattern) {
                        inner.extend(bound);
                    }
                    if let Some(guard) = &arm.guard {
                        self.collect_closure_deps_expr(guard, &inner, deps);
                    }
                    self.collect_closure_deps_expr(&arm.body, &inner, deps);
                }
            }
            Expr::NamespaceRef(nr) => {
                match nr.segments.as_slice() {
                    [name] => {
                        if !local_names.contains(name) {
                            if self.globals.contains_key(name.as_str()) {
                                deps.insert(DeclId::Global(name.clone()));
                            }
                            // Check if name is a top-level struct name
                            if self
                                .structs
                                .keys()
                                .any(|k| k.first().map(|s| s.as_str()) == Some(name.as_str()))
                            {
                                deps.insert(DeclId::Struct(name.clone()));
                            }
                        }
                    }
                    [top, ..] => {
                        // e.g. Server::host — top-level struct name is segments[0]
                        if self
                            .structs
                            .keys()
                            .any(|k| k.first().map(|s| s.as_str()) == Some(top.as_str()))
                        {
                            deps.insert(DeclId::Struct(top.clone()));
                        }
                    }
                    [] => {}
                }
            }
            Expr::Closure { params, body, .. } => {
                let mut inner = local_names.clone();
                for param in params {
                    inner.insert(param.name.clone());
                }
                match body {
                    ClosureBody::Expr(value) => self.collect_closure_deps_expr(value, &inner, deps),
                    ClosureBody::Block(body) => {
                        for stmt in &body.stmts {
                            match stmt {
                                Statement::LocalVar(local) => {
                                    self.collect_closure_deps_expr(&local.value, &inner, deps);
                                    inner.insert(local.name.clone());
                                }
                                Statement::Assignment { value, .. }
                                | Statement::FieldAssignment { value, .. }
                                | Statement::Expression(value, _) => {
                                    self.collect_closure_deps_expr(value, &inner, deps);
                                }
                                Statement::Return(ReturnValue::Expr(value), _) => {
                                    self.collect_closure_deps_expr(value, &inner, deps)
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            Expr::MethodCall { receiver, args, .. } => {
                self.collect_closure_deps_expr(receiver, local_names, deps);
                for argument in args {
                    self.collect_closure_deps_expr(argument, local_names, deps);
                }
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.collect_closure_deps_expr(input, local_names, deps);
                self.collect_closure_deps_expr(stage, local_names, deps);
            }
            Expr::FieldAccess { base, .. } => {
                self.collect_closure_deps_expr(base, local_names, deps);
            }
            Expr::Call { name, args, .. } => {
                for arg in args {
                    self.collect_closure_deps_expr(&arg.value, local_names, deps);
                }
                // Transitively include the called function's closure deps
                if let Some(fe) = self.functions.get(name) {
                    for d in &fe.closure_deps {
                        deps.insert(d.clone());
                    }
                }
            }
            Expr::BinaryOp(b) => {
                self.collect_closure_deps_expr(&b.lhs, local_names, deps);
                self.collect_closure_deps_expr(&b.rhs, local_names, deps);
            }
            Expr::Unary { operand, .. } => {
                self.collect_closure_deps_expr(operand, local_names, deps);
            }
            Expr::Await { value, .. } | Expr::Cast { value, .. } => {
                self.collect_closure_deps_expr(value, local_names, deps);
            }
            Expr::Comprehension {
                var_name,
                source,
                body,
                ..
            } => {
                self.collect_closure_deps_expr(source, local_names, deps);
                let mut inner = local_names.clone();
                inner.insert(var_name.clone());
                self.collect_closure_deps_expr(body, &inner, deps);
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.collect_closure_deps_expr(item, local_names, deps);
                }
            }
            Expr::Grouped(inner, _) | Expr::TupleField { base: inner, .. } => {
                self.collect_closure_deps_expr(inner, local_names, deps);
            }
            Expr::FnCall(fc) => {
                for arg in &fc.args {
                    self.collect_closure_deps_expr(arg, local_names, deps);
                }
            }
            Expr::String(s) => {
                for part in &s.parts {
                    if let StringPart::Expr(e) = part {
                        self.collect_closure_deps_expr(e, local_names, deps);
                    }
                }
            }
            Expr::Index { source, index, .. } => {
                self.collect_closure_deps_expr(source, local_names, deps);
                self.collect_closure_deps_expr(index, local_names, deps);
            }
            Expr::Object(items, _) => {
                for item in items {
                    match item {
                        ObjectItem::MapEntry { key, value, .. } => {
                            self.collect_closure_deps_expr(key, local_names, deps);
                            self.collect_closure_deps_expr(value, local_names, deps);
                        }
                        ObjectItem::Field(f) => {
                            if let Some(FieldValue::Expr(e)) = &f.value {
                                self.collect_closure_deps_expr(e, local_names, deps);
                            }
                        }
                        ObjectItem::Spread(sp) => {
                            self.collect_closure_deps_expr(&sp.expr, local_names, deps);
                        }
                    }
                }
            }
            Expr::Shell(_)
            | Expr::ExecShell(_)
            | Expr::CommandSubstitution(_)
            | Expr::Literal(_) => {}
        }
    }

    fn reject_module_exec_shell(&mut self, expr: &Expr, allow_exec_shell: bool) {
        if !allow_exec_shell {
            let Some(span) = find_exec_shell_span(expr) else {
                return;
            };
            self.push_error(
                "`exec` cannot appear at module scope — move it inside a function body",
                span,
            );
        }
    }

    fn collect_closure_deps_stmts(
        &self,
        stmts: &[FuncStmt],
        local_names: &HashSet<String>,
        deps: &mut HashSet<DeclId>,
    ) {
        let mut locals = local_names.clone();
        for stmt in stmts {
            match stmt {
                FuncStmt::TupleBinding { names, value, .. } => {
                    self.collect_closure_deps_expr(value, &locals, deps);
                    for (name, _) in names {
                        locals.insert(name.clone());
                    }
                }
                FuncStmt::LocalVar(lv) => {
                    self.collect_closure_deps_expr(&lv.value, &locals, deps);
                    locals.insert(lv.name.clone());
                }
                FuncStmt::Expression(expr, _) => {
                    self.collect_closure_deps_expr(expr, &locals, deps);
                }
                FuncStmt::Assignment { value, .. } | FuncStmt::FieldAssignment { value, .. } => {
                    self.collect_closure_deps_expr(value, &locals, deps);
                }
                FuncStmt::Break(_) | FuncStmt::Continue(_) => {}
                FuncStmt::Return(ret_value, _) => match ret_value {
                    ReturnValue::Void => {}
                    ReturnValue::Expr(e) => self.collect_closure_deps_expr(e, &locals, deps),
                },
                FuncStmt::For(statement) => {
                    self.collect_closure_deps_expr(&statement.iterable, &locals, deps);
                    let mut loop_locals = locals.clone();
                    match &statement.binding {
                        ForBinding::Value { name, .. } => {
                            loop_locals.insert(name.clone());
                        }
                        ForBinding::Indexed {
                            index_name,
                            value_name,
                            ..
                        } => {
                            loop_locals.insert(index_name.clone());
                            loop_locals.insert(value_name.clone());
                        }
                    }
                    self.collect_closure_deps_stmts(&statement.body, &loop_locals, deps);
                }
                FuncStmt::If(if_stmt) => {
                    self.collect_closure_deps_expr(&if_stmt.condition, &locals, deps);
                    self.collect_closure_deps_stmts(&if_stmt.then_stmts, &locals, deps);
                    self.collect_closure_deps_stmts(&if_stmt.else_stmts, &locals, deps);
                }
                FuncStmt::While(statement) => {
                    if let Some(condition) = &statement.condition {
                        self.collect_closure_deps_expr(condition, &locals, deps);
                    }
                    self.collect_closure_deps_stmts(&statement.body, &locals, deps);
                }
                FuncStmt::Try(_) => {}
            }
        }
    }

    fn resolve_spread(&mut self, spread: &SpreadStmt) {
        self.resolve_expr(&spread.expr);
    }
}

/// Closures capture the enclosing function's variables by value, when the closure is created.
/// Assigning to one inside the closure would only change the closure's own copy for that call and
/// silently vanish, so it is rejected. Module-level `var mut` bindings are shared, not captured.
fn reject_captured_assignments(
    stmts: &[FuncStmt],
    own: &mut HashSet<String>,
    captured: &HashSet<String>,
) -> Result<(), SparError> {
    let reject = |name: &String, span: &Span, field: bool| -> Result<(), SparError> {
        Err(SparError::ResolveError {
            message: format!(
                "cannot assign to '{name}' inside a closure: it is a local of the enclosing function, and closures capture a copy{}",
                if field { " (assigning to its field changes only that copy)" } else { "" }
            ),
            hint: Some(
                "return the new value from the closure, or keep shared state in a module-level `var mut`".into(),
            ),
            span: span.clone(),
        })
    };
    for stmt in stmts {
        match stmt {
            FuncStmt::Assignment { name, span, .. }
                if !own.contains(name) && captured.contains(name) =>
            {
                return reject(name, span, false);
            }
            FuncStmt::FieldAssignment { base, span, .. }
                if !own.contains(base) && captured.contains(base) =>
            {
                return reject(base, span, true);
            }
            FuncStmt::LocalVar(local) => {
                own.insert(local.name.clone());
            }
            FuncStmt::TupleBinding { names, .. } => {
                own.extend(names.iter().map(|(name, _)| name.clone()));
            }
            FuncStmt::If(statement) => {
                reject_captured_assignments(&statement.then_stmts, &mut own.clone(), captured)?;
                reject_captured_assignments(&statement.else_stmts, &mut own.clone(), captured)?;
            }
            FuncStmt::For(statement) => {
                let mut inner = own.clone();
                match &statement.binding {
                    ForBinding::Value { name, .. } => {
                        inner.insert(name.clone());
                    }
                    ForBinding::Indexed {
                        index_name,
                        value_name,
                        ..
                    } => {
                        inner.insert(index_name.clone());
                        inner.insert(value_name.clone());
                    }
                }
                reject_captured_assignments(&statement.body, &mut inner, captured)?;
            }
            FuncStmt::While(statement) => {
                reject_captured_assignments(&statement.body, &mut own.clone(), captured)?;
            }
            FuncStmt::Try(statement) => {
                reject_captured_assignments(&statement.body, &mut own.clone(), captured)?;
                let mut handler = own.clone();
                if let Some(name) = &statement.catch_name {
                    handler.insert(name.clone());
                }
                reject_captured_assignments(&statement.handler, &mut handler, captured)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_ok(src: &str) -> SymbolTable {
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        Resolver::new()
            .resolve(&program, &[])
            .expect("resolve failed")
    }

    fn resolve_err(src: &str) -> Vec<String> {
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        Resolver::new()
            .resolve(&program, &[])
            .unwrap_err()
            .into_iter()
            .map(|e| e.to_string())
            .collect()
    }

    fn has_error(src: &str, fragment: &str) -> bool {
        resolve_err(src).iter().any(|e| e.contains(fragment))
    }

    #[test]
    fn default_resolver_paths_keep_bundled_std_native_registry() {
        let src = r#"
            function bridge(message: string) -> void {
                nativeIo::println(value: message);
            };
        "#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let mut program = crate::parser::Parser::new(tokens).parse().expect("parse");
        crate::loader::mark_program_trusted_native(&mut program);

        let direct = Resolver::new()
            .resolve(&program, &[])
            .expect("Resolver::new must expose bundled std native signatures");
        assert!(direct
            .natives
            .contains_key(&("nativeIo".to_string(), "println".to_string())));

        let imported = Resolver::resolve_with_imports_and_hosts(
            &program,
            &std::collections::HashMap::new(),
            crate::host::HostRegistry::default(),
        )
        .expect("import-aware resolver must expose bundled std native signatures");
        assert!(imported
            .natives
            .contains_key(&("nativeIo".to_string(), "println".to_string())));
    }

    #[test]
    fn test_clean_program() {
        let src = r#"
            var port: int = 3000;
            var name: string = "keel";
            struct Server { bind: string = "0.0.0.0"; };
        "#;
        let table = resolve_ok(src);
        assert!(table.globals.contains_key("port"));
        assert!(table.structs.contains_key(&vec!["Server".to_string()]));
    }

    #[test]
    fn test_valid_global_ref() {
        let src = r#"
            var port: int = 3000;
            var bind: string = "test";
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_undefined_single_segment() {
        assert!(has_error("var bind: string = port;", "undefined reference"));
        assert!(has_error("var bind: string = port;", "port"));
    }

    #[test]
    fn test_valid_global_ns_ref() {
        let src = r#"
            var port: int = 3000;
            var bind: string = global.port;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_undefined_global_ns_ref() {
        assert!(has_error("var bind: string = global.missing;", "missing"));
        assert!(has_error(
            "var bind: string = global.missing;",
            "not declared"
        ));
    }

    #[test]
    fn test_valid_struct_field_ref() {
        let src = r#"
            struct Database { pool: int = 5; };
            var p: int = Database().pool;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_undefined_struct_namespace() {
        assert!(has_error("var x: string = cache::host;", "cache"));
        assert!(has_error(
            "var x: string = cache::host;",
            "undefined namespace"
        ));
    }

    #[test]
    fn test_undefined_field_in_known_struct() {
        let src = r#"
            struct Database { pool: int = 5; };
            var x: int = Database.timeout;
        "#;
        assert!(has_error(src, "timeout"));
        assert!(has_error(src, "construct an instance"));
    }

    #[test]
    fn test_valid_three_segment_ref() {
        let src = r#"
            struct Server { port: int = 3000; };
            var p: int = Server().port;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_undefined_struct_in_three_segment() {
        assert!(has_error("var x: int = ghost.port;", "ghost"));
        assert!(has_error("var x: int = ghost.port;", "not declared"));
    }

    #[test]
    fn test_undefined_field_in_three_segment() {
        let src = r#"
            struct Server { port: int = 3000; };
            var x: string = Server.host;
        "#;
        assert!(has_error(src, "host"));
        assert!(has_error(src, "construct an instance"));
    }

    #[test]
    fn test_import_alias_ref_deferred() {
        let src = r#"
            use mod base as config;
            var v: string = config::version;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_import_three_segment_deferred() {
        let src = r#"
            use mod base as config;
            var v: string = config::db::pool;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_unknown_namespace_error() {
        assert!(has_error("var x: string = unknown::value;", "unknown"));
        assert!(has_error(
            "var x: string = unknown::value;",
            "undefined namespace"
        ));
    }

    #[test]
    fn test_local_spread_valid() {
        let src = r#"
            struct Defaults { workers: int = 4; };
            var server: Record = { ...Defaults(); };
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_local_spread_undefined() {
        assert!(has_error(
            "var server: Record = { ...missingDefaults; };",
            "missingDefaults"
        ));
        assert!(has_error(
            "var server: Record = { ...missingDefaults; };",
            "not declared"
        ));
    }

    #[test]
    fn test_global_spread_valid() {
        let src = r#"
            struct Defaults { workers: int = 4; };
            var defaults: Defaults = Defaults(); var server: Record = { ...global.defaults; };
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_import_alias_spread_deferred() {
        let src = r#"
            use mod base as config;
            var server: Record = { ...config::defaults; };
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_duplicate_global_var() {
        let src = r#"
            var port: int = 3000;
            var port: int = 8080;
        "#;
        assert!(has_error(src, "duplicate"));
        assert!(has_error(src, "port"));
    }

    #[test]
    fn test_duplicate_struct() {
        let src = r#"
            struct Server { port: int = 3000; };
            struct Server { host: string = "localhost"; };
        "#;
        assert!(has_error(src, "duplicate struct"));
        assert!(has_error(src, "Server"));
    }

    #[test]
    fn test_duplicate_import_namespace() {
        let src = r#"
            use mod a as config;
            use mod b as config;
        "#;
        assert!(has_error(src, "duplicate import namespace"));
        assert!(has_error(src, "config"));
    }

    #[test]
    fn test_global_reserved_struct_name() {
        assert!(has_error("struct global { port: int = 3000; };", "global"));
        assert!(has_error(
            "struct global { port: int = 3000; };",
            "reserved"
        ));
    }

    #[test]
    fn test_duplicate_field_in_struct() {
        let src = "struct Server { port: int = 3000; port: int = 8080; };";
        assert!(has_error(src, "duplicate field"));
        assert!(has_error(src, "port"));
    }

    #[test]
    fn test_multiple_errors_collected() {
        let src = r#"
            var x: string = missing_a;
            var y: string = missing_b;
        "#;
        assert_eq!(resolve_err(src).len(), 2);
    }

    #[test]
    fn test_forward_reference() {
        let src = r#"
            var bind: string = global.port;
            var port: int = 3000;
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_interp_string_valid_ref() {
        let src = r#"
            var host: string = "localhost";
            var url: string = "http://${global.host}";
        "#;
        resolve_ok(src);
    }

    #[test]
    fn test_interp_string_invalid_ref() {
        let src = r#"var url: string = "http://${global::missing}";"#;
        assert!(has_error(src, "missing"));
    }

    #[test]
    fn test_symbol_table_import_entry() {
        let src = r#"use mod config::base as cfg;"#;
        let table = resolve_ok(src);
        assert!(table.imports.contains_key("cfg"));
        assert_eq!(table.imports["cfg"].path, "config/base");
    }

    #[test]
    fn test_import_stem_namespace() {
        let src = r#"use mod base;"#;
        let table = resolve_ok(src);
        assert!(table.imports.contains_key("base"));
    }

    #[test]
    fn struct_lowercase_start_is_naming_error() {
        let src = "struct metaData { port: int = 8080; };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let errs = Resolver::new().resolve(&program, &[]).unwrap_err();
        assert!(
            errs.iter().any(|e| matches!(e, SparError::ResolveError { message, hint, .. }
                if message.contains("PascalCase") && hint.as_deref() == Some("rename to 'MetaData'")
            )),
            "expected PascalCase error with hint 'MetaData', got: {:?}", errs
        );
    }

    #[test]
    fn variable_uppercase_start_is_naming_error() {
        let src = r#"var BaseUrl: string = "x";"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let errs = Resolver::new().resolve(&program, &[]).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { message, .. }
                    if message.contains("lowerCamelCase")
                )),
            "expected lowerCamelCase error for 'BaseUrl', got: {:?}",
            errs
        );
    }

    #[test]
    fn snake_case_field_and_camel_case_variable_are_accepted() {
        let src = "struct Server { pool_size: int = 5; };\nvar baseUrl: string = \"x\";";
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        assert!(Resolver::new().resolve(&program, &[]).is_ok());
    }

    #[test]
    fn uppercase_field_hint_is_snake_case() {
        let src = "struct Server { PoolSize: int = 5; };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let errs = Resolver::new().resolve(&program, &[]).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { hint, .. }
            if hint.as_deref() == Some("rename to 'pool_size'"))),
            "{errs:?}"
        );
    }

    #[test]
    fn valid_pascal_struct_name_passes() {
        let src = "struct Server { port: int = 8080; };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let result = Resolver::new().resolve(&program, &[]);
        let has_naming_err = result
            .as_ref()
            .err()
            .map(|es| {
                es.iter().any(|e| {
                    matches!(e, SparError::ResolveError { message, .. }
                if message.contains("PascalCase") || message.contains("camelCase"))
                })
            })
            .unwrap_or(false);
        assert!(
            !has_naming_err,
            "'Server' is valid PascalCase — must not produce a naming error"
        );
    }

    #[test]
    fn valid_camel_variable_passes() {
        let src = r#"var baseUrl: string = "x";"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let result = Resolver::new().resolve(&program, &[]);
        let has_naming_err = result
            .as_ref()
            .err()
            .map(|es| {
                es.iter().any(|e| {
                    matches!(e, SparError::ResolveError { message, .. }
                if message.contains("camelCase"))
                })
            })
            .unwrap_or(false);
        assert!(
            !has_naming_err,
            "'baseUrl' is valid camelCase — must not produce a naming error"
        );
    }

    #[test]
    fn dynamic_record_field_does_not_register_nested_struct() {
        let src = r#"struct Outer { inner: Record = { key: "v"; }; };"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let symbols = Resolver::new().resolve(&program, &[]).unwrap();
        assert!(
            !symbols
                .structs
                .contains_key(&vec!["Outer".to_string(), "inner".to_string()]),
            "dynamic Record fields must not create hidden nested struct symbols"
        );
    }

    #[test]
    fn private_struct_resolves_and_is_referenceable() {
        use crate::typechecker::TypeChecker;
        use crate::{Lexer, Parser};
        let src = r#"
private struct Defaults { timeout: int = 30; };
struct Server { timeout: int = Defaults().timeout; };
"#;
        let tokens = Lexer::new(src).tokenize().unwrap();
        let program = Parser::new(tokens).parse().unwrap();
        let symbols = Resolver::new().resolve(&program, &[]).unwrap();
        assert!(TypeChecker::check(&program, &symbols).is_ok());
        let path = vec!["Defaults".to_string()];
        assert!(
            symbols.structs.contains_key(&path),
            "Defaults must be in symbol table"
        );
        assert!(
            symbols.structs[&path].private,
            "Defaults must be marked private"
        );
    }

    #[test]
    fn cross_file_function_call_resolves_ok() {
        use std::fs;
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("base.spar"),
            r#"export function main() -> int { return 42; };"#,
        )
        .unwrap();

        let src = r#"use mod base as base; var port: int = base::main();"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = crate::loader::ImportLoader::new(dir.path());
        let imports = crate::loader::collect_imports(&program, &mut loader).unwrap();
        assert!(
            Resolver::resolve_with_imports(&program, &imports).is_ok(),
            "cross-file function call via alias must not produce undefined-function error"
        );
    }

    #[test]
    fn cross_file_function_call_inside_struct_resolves_ok() {
        use std::fs;
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("base.spar"),
            r#"export function main() -> int { return 42; };"#,
        )
        .unwrap();

        let src = r#"use mod base as base; struct Server { port: int = base::main(); };"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = crate::loader::ImportLoader::new(dir.path());
        let imports = crate::loader::collect_imports(&program, &mut loader).unwrap();
        let result = Resolver::resolve_with_imports(&program, &imports);
        assert!(
            result.is_ok(),
            "cross-file function call inside struct must resolve ok, got: {:?}",
            result.unwrap_err()
        );
    }

    #[test]
    fn cross_file_function_call_unexported_errors() {
        use std::fs;
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("base.spar"),
            r#"private function secret() -> int { return 1; };"#,
        )
        .unwrap();

        let src = r#"use mod base as base; var x: int = base::secret();"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = crate::loader::ImportLoader::new(dir.path());
        let imports = crate::loader::collect_imports(&program, &mut loader).unwrap();
        let result = Resolver::resolve_with_imports(&program, &imports);
        assert!(
            result.is_err(),
            "calling private cross-file function must error"
        );
        let errs = result.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { message, .. }
                    if message.contains("secret") || message.contains("not exported")
                )),
            "error must mention the unexported function, got: {:?}",
            errs
        );
    }

    #[test]
    fn resolve_with_imports_validates_exported_field() {
        use std::fs;
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("db.spar"),
            r#"export var host: string = "localhost";"#,
        )
        .unwrap();

        let src = r#"use mod db as db; var endpoint: string = db::host;"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = crate::loader::ImportLoader::new(dir.path());
        let imports = crate::loader::collect_imports(&program, &mut loader).unwrap();
        assert!(Resolver::resolve_with_imports(&program, &imports).is_ok());
    }

    #[test]
    fn resolve_with_imports_errors_on_nonexported_field() {
        use std::fs;
        use tempfile::tempdir;
        let dir = tempdir().unwrap();
        // db.keel exports 'host' but NOT 'port'
        fs::write(
            dir.path().join("db.spar"),
            r#"export var host: string = "localhost";"#,
        )
        .unwrap();

        let src = r#"use mod db as db; var x: string = db::port;"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut loader = crate::loader::ImportLoader::new(dir.path());
        let imports = crate::loader::collect_imports(&program, &mut loader).unwrap();
        let result = Resolver::resolve_with_imports(&program, &imports);
        assert!(
            result.is_err(),
            "referencing non-exported field must be an error"
        );
        let errs = result.unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { message, .. }
                    if message.contains("port") || message.contains("not exported")
                )),
            "error must mention the missing field, got: {:?}",
            errs
        );
    }

    #[test]
    fn resolve_single_file_still_defers_import_refs() {
        // Normal resolve() must still defer (no error) for import alias refs
        let src = r#"use mod base as config; var v: string = config::version;"#;
        resolve_ok(src); // existing helper that calls Resolver::resolve
    }

    #[test]
    fn function_with_cascading_early_returns_is_exhaustive() {
        let src = r#"
function classify(score: int) -> string {
    if score >= 90 { return "A"; }
    if score >= 80 { return "B"; }
    return "C";
};
"#;
        resolve_ok(src);
    }

    #[test]
    fn function_missing_fallback_return_is_not_exhaustive() {
        let src = r#"
function classify(score: int) -> string {
    if score >= 90 { return "A"; }
    if score >= 80 { return "B"; }
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let errs = Resolver::new().resolve(&program, &[]).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { message, .. }
            if message.contains("does not guarantee a value is returned"))),
            "got: {:?}",
            errs
        );
    }

    #[test]
    fn if_else_both_returning_is_exhaustive() {
        let src = r#"
function pick(debug: bool) -> int {
    if debug { return 9000; } else { return 8080; }
};
"#;
        resolve_ok(src);
    }

    #[test]
    fn nonterminal_branch_local_does_not_escape() {
        let src = r#"
function f(useDefault: bool) -> string {
    if useDefault {
        return "default-value";
    } else {
        var computed: string = "computed-value";
    }
    return computed;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        assert!(Resolver::new().resolve(&program, &[]).is_err());
    }

    #[test]
    fn unreachable_code_after_exhaustive_if_is_flagged() {
        let src = r#"
function f(debug: bool) -> int {
    if debug { return 1; } else { return 2; }
    var dead: int = 5;
    return dead;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let errs = Resolver::new().resolve(&program, &[]).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| matches!(e, SparError::ResolveError { message, .. }
            if message.contains("unreachable"))),
            "got: {:?}",
            errs
        );
    }

    #[test]
    fn bare_if_with_unused_local_and_no_else_resolves_fine() {
        let src = r#"
function f(flag: bool) -> int {
    if flag {
        var unused: int = 1;
    }
    return 0;
};
"#;
        resolve_ok(src);
    }

    #[test]
    fn bare_if_referencing_its_own_local_afterward_is_undefined() {
        let src = r#"
function f(flag: bool) -> int {
    if flag {
        var x: int = 1;
    }
    return x;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        assert!(
            Resolver::new().resolve(&program, &[]).is_err(),
            "x must be undefined outside the bare if"
        );
    }

    #[test]
    fn nested_branch_local_does_not_escape() {
        let src = r#"
function f(a: bool, b: bool) -> int {
    if a {
        if b { var x: int = 1; } else { var x: int = 2; }
    } else {
        var x: int = 3;
    }
    return x;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        assert!(Resolver::new().resolve(&program, &[]).is_err());
    }

    #[test]
    fn closure_deps_do_not_include_local_shadow() {
        // var appName shadows a global; return appName should NOT add appName to closure_deps
        let src = r#"
            var appName: string = "global";
            function f(x: string) -> string {
                var appName: string = "local";
                return appName;
            };
        "#;
        let sym = resolve_ok(src);
        let f = &sym.functions["f"];
        // appName is locally declared inside f; it should NOT appear as a closure dep
        assert!(!f
            .closure_deps
            .iter()
            .any(|d| matches!(d, DeclId::Global(n) if n == "appName")));
    }
}
