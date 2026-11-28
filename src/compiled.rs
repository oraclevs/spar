use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ast::{DecoderNamespace, Program, ShellJoin, SparType, TopLevelItem};
use crate::compiler::Compiler;
use crate::compiler::{Compilation, CompileOptions};
use crate::error::{Span, SparError};
use crate::loader::LoadedImport;
use crate::lowerer::{allocate_local_layout, lower_default, lower_function, LoweringContext};
use crate::resolver::SymbolTable;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ModuleId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct FunctionId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct LocalSlot(pub(crate) u32);

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct LocalLayout {
    pub parameter_slots: Vec<LocalSlot>,
    pub names: Vec<String>,
    #[allow(dead_code)] // Consumed by typed expression lowering in the next task.
    pub types: Vec<crate::ast::SparType>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum TypedOperation {
    UInt(crate::ast::BinOp),
    Fixed(crate::numeric::FixedKind, crate::ast::BinOp),
    FixedNeg(crate::numeric::FixedKind),
    IntAdd,
    FloatAdd,
    StringConcat,
    ShellConcat,
    IntSub,
    FloatSub,
    IntMul,
    FloatMul,
    IntDiv,
    FloatDiv,
    IntRem,
    FloatRem,
    IntEq,
    FloatEq,
    StringEq,
    BoolEq,
    IntNotEq,
    FloatNotEq,
    StringNotEq,
    BoolNotEq,
    /// Equality where at least one side is a dynamic (Record) value.
    DynamicEq,
    DynamicNotEq,
    DynamicLt,
    DynamicGt,
    DynamicLtEq,
    DynamicGtEq,
    IntLt,
    FloatLt,
    IntGt,
    FloatGt,
    IntLtEq,
    FloatLtEq,
    IntGtEq,
    FloatGtEq,
    BoolAnd,
    BoolOr,
    BoolNot,
    IntNeg,
    FloatNeg,
    Fallback,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledMethodTarget {
    Function(FunctionId),
    Native(crate::runtime::NativeMethodId),
    Bound { parameter: String, trait_name: String, method: String },
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledLValue {
    Local(LocalSlot),
    Global(String),
    Field {
        base: Box<CompiledLValue>,
        field: String,
    },
}

/// One `match` arm. `variant` is `None` for the `_` wildcard.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledMatchArm {
    pub variant: Option<String>,
    pub bindings: Vec<(String, LocalSlot)>,
    pub body: CompiledExpression,
}

// Spans are retained on every node so later diagnostics can point at them.
#[allow(dead_code)]
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledExpression {
    Constant(crate::ConfigValue, Span),
    Local(LocalSlot, Span),
    Global(String, Span),
    /// Internal placeholder used only in checked user-function/method calls.
    /// It preserves a skipped named parameter so the callee can evaluate that
    /// parameter's default expression in its own frame.
    DefaultArgument(Span),
    DirectCall {
        function: FunctionId,
        arguments: Vec<CompiledExpression>,
        type_bindings: Vec<(String, SparType)>,
        /// Static return type instantiated at this call site. Runtime-native
        /// reflection (for example typed JSON decoding) uses this to preserve
        /// generic type information across an otherwise-erased function call.
        return_type: Option<SparType>,
        span: Span,
    },
    MethodCall {
        target: CompiledMethodTarget,
        receiver: Option<Box<CompiledExpression>>,
        receiver_lvalue: Option<CompiledLValue>,
        arguments: Vec<CompiledExpression>,
        mutates_receiver: bool,
        return_type: Option<SparType>,
        span: Span,
    },
    FunctionRef {
        function: FunctionId,
        span: Span,
    },
    Closure {
        captures: Vec<(LocalSlot, CompiledExpression)>,
        parameter_slots: Vec<LocalSlot>,
        slot_count: usize,
        body: Vec<CompiledStatement>,
        module: ModuleId,
        span: Span,
    },
    Invoke {
        callee: Box<CompiledExpression>,
        arguments: Vec<CompiledExpression>,
        span: Span,
    },
    HostCall {
        namespace: String,
        name: String,
        arguments: Vec<CompiledExpression>,
        span: Span,
    },
    NativeCall {
        function: crate::runtime::NativeFunctionId,
        arguments: Vec<CompiledExpression>,
        /// Checked return type at the native call site. This may still contain
        /// a function type parameter; the runtime resolves it from the current
        /// generic call frame before invoking reified intrinsics.
        return_type: Option<SparType>,
        span: Span,
    },
    Convert {
        kind: String,
        value: Box<CompiledExpression>,
        span: Span,
    },
    Panic {
        message: Box<CompiledExpression>,
        span: Span,
    },
    ImportedValue {
        module: ModuleId,
        path: Vec<String>,
        span: Span,
    },
    StructConstruct {
        module: ModuleId,
        name: String,
        overrides: Vec<(String, CompiledExpression)>,
        span: Span,
    },
    List(Vec<CompiledExpression>, Span),
    Object(Vec<CompiledObjectItem>, Span),
    Map(Vec<CompiledObjectItem>, Span),
    Operation {
        operation: TypedOperation,
        operands: Vec<CompiledExpression>,
        span: Span,
    },
    Await {
        promise: Box<CompiledExpression>,
        span: Span,
    },
    Index {
        source: Box<CompiledExpression>,
        index: Box<CompiledExpression>,
        span: Span,
    },
    Field {
        base: Box<CompiledExpression>,
        field: String,
        span: Span,
    },
    Interpolation(Vec<CompiledStringPart>, Span),
    Match {
        scrutinee: Box<CompiledExpression>,
        arms: Vec<CompiledMatchArm>,
        span: Span,
    },
    /// Constructs a payload-enum variant; `fields` follow the declaration order.
    Variant {
        enum_name: String,
        variant: String,
        fields: Vec<(String, CompiledExpression)>,
        span: Span,
    },
    Comprehension {
        binding: LocalSlot,
        source: Box<CompiledExpression>,
        body: Box<CompiledExpression>,
        span: Span,
    },
    Shell(CompiledShellExpr),
    /// Deferred shell value whose plan contains byte/value bridge stages.
    /// It captures the current frame at runtime like a statement-backed shell
    /// program because a mixed pipeline cannot be represented by spar-command.
    MixedShell(CompiledShellExpr),
    ShellProgram {
        body: Vec<CompiledStatement>,
        span: Span,
    },
    ExecShell(CompiledShellExpr),
    CommandSubstitution(CompiledShellExpr),
}

impl CompiledExpression {
    /// True for a `~ cmd` statement expression, which always runs.
    pub(crate) fn runs_now(&self) -> bool {
        matches!(self, CompiledExpression::Shell(shell) | CompiledExpression::MixedShell(shell) if shell.run_now)
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellExpr {
    pub steps: Vec<(ShellJoin, CompiledShellStep)>,
    pub span: Span,
    pub run_now: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledShellStep {
    Command(Box<CompiledShellCommand>),
    Pipeline(Vec<CompiledShellCommand>),
    MixedPipeline(Box<CompiledShellMixedPipeline>),
}

#[allow(dead_code)]
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledDecoderArg {
    pub name: String,
    pub value: CompiledExpression,
    pub span: Span,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellDecodeStage {
    pub namespace: Option<DecoderNamespace>,
    pub name: String,
    pub args: Vec<CompiledDecoderArg>,
    pub span: Span,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellMixedPipeline {
    pub input: Vec<CompiledShellCommand>,
    pub decoder: CompiledShellDecodeStage,
    pub stages: Vec<CompiledShellStructuredStage>,
    /// `None` when the pipeline has no `to`; see `ShellMixedPipeline::encoder`.
    pub encoder_format: Option<String>,
    pub encoder_span: Span,
    pub encoder_redirect: Option<CompiledShellRedirect>,
    pub output: Vec<CompiledShellCommand>,
    pub span: Span,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellStructuredStage {
    pub input_slot: LocalSlot,
    pub expression: CompiledExpression,
    pub span: Span,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellCommand {
    pub environment: Vec<(String, CompiledShellWord)>,
    pub program: CompiledShellWord,
    pub args: Vec<CompiledShellWord>,
    pub stdin: Option<CompiledShellRedirect>,
    pub stdout: Option<CompiledShellRedirect>,
    pub stderr: Option<CompiledShellRedirect>,
    pub redirections: Vec<CompiledShellFdRedirect>,
    pub background: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellFdRedirect {
    pub fd: u32,
    pub target: CompiledShellFdRedirectTarget,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledShellFdRedirectTarget {
    File(CompiledShellRedirect),
    Duplicate(u32),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellRedirect {
    pub target: CompiledShellWord,
    #[serde(with = "crate::compiled::redirect_mode_serde")]
    pub mode: spar_command::RedirectMode,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledShellWord {
    pub parts: Vec<CompiledShellWordPart>,
    pub span: Span,
    pub glob: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledShellWordPart {
    Literal(String),
    Expression(CompiledExpression),
    Environment(String),
    CommandSubstitution(CompiledShellExpr),
}

#[allow(dead_code)] // Fully consumed by the compiled runtime in Task 5.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledObjectItem {
    Field {
        name: String,
        value: CompiledExpression,
    },
    Spread(CompiledExpression),
}

#[allow(dead_code)] // Fully consumed by the compiled runtime in Task 5.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledStringPart {
    Literal(String),
    Expression(CompiledExpression),
}

#[allow(dead_code)] // Fully consumed by the compiled runtime in Task 5.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompiledStatement {
    TupleBinding {
        slots: Vec<LocalSlot>,
        value: CompiledExpression,
        span: Span,
    },
    StoreLocal {
        slot: LocalSlot,
        value: CompiledExpression,
        span: Span,
    },
    StoreGlobal {
        name: String,
        value: CompiledExpression,
        span: Span,
    },
    StoreFieldLocal {
        slot: LocalSlot,
        fields: Vec<String>,
        value: CompiledExpression,
        span: Span,
    },
    StoreFieldGlobal {
        name: String,
        fields: Vec<String>,
        value: CompiledExpression,
        span: Span,
    },
    Expression(CompiledExpression, Span),
    If {
        condition: CompiledExpression,
        then_body: Vec<CompiledStatement>,
        else_body: Vec<CompiledStatement>,
        span: Span,
    },
    For {
        index_slot: Option<LocalSlot>,
        value_slot: LocalSlot,
        iterable: CompiledExpression,
        body: Vec<CompiledStatement>,
        span: Span,
    },
    /// `while cond { .. }`; `condition` is `None` for `loop { .. }`.
    While {
        condition: Option<CompiledExpression>,
        body: Vec<CompiledStatement>,
        span: Span,
    },
    Return(Option<CompiledExpression>, Span),
    Break(Span),
    Continue(Span),
    Try {
        body: Vec<CompiledStatement>,
        catch_slot: Option<LocalSlot>,
        handler: Vec<CompiledStatement>,
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) struct FunctionKey {
    pub module: ModuleId,
    pub group: Option<String>,
    pub name: String,
}

#[allow(dead_code)] // Read by lowering/runtime tasks added in this phase.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CheckedProgram {
    pub program: Program,
    pub symbols: SymbolTable,
    pub imports: HashMap<String, LoadedImport>,
}

#[allow(dead_code)] // Expanded and executed by subsequent phase tasks.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledFunction {
    pub id: FunctionId,
    pub key: FunctionKey,
    pub name: String,
    pub parameter_slots: Vec<LocalSlot>,
    pub slot_count: usize,
    pub local_layout: LocalLayout,
    pub default_values: Vec<Option<CompiledExpression>>,
    pub return_type: SparType,
    pub is_async: bool,
    pub body: Vec<CompiledStatement>,
    pub span: Span,
}

impl CompiledFunction {
    #[cfg(test)]
    pub(crate) fn debug_slot_names(&self) -> Vec<&str> {
        self.local_layout.names.iter().map(String::as_str).collect()
    }
}

#[allow(dead_code)] // Graph fields become active when imports are lowered.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledModule {
    pub id: ModuleId,
    pub identity: PathBuf,
    pub checked: CheckedProgram,
    pub import_modules: HashMap<String, ModuleId>,
    pub functions: Vec<CompiledFunction>,
    pub runtime_initializers: Vec<CompiledInitializer>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct CompiledInitializer {
    pub name: String,
    pub value: CompiledExpression,
    pub slot_count: usize,
    pub span: Span,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompiledCachePayload {
    format: u32,
    compiler_version: String,
    entry: ModuleId,
    modules: Vec<CompiledModule>,
    entry_main: Option<FunctionId>,
}

const COMPILED_CACHE_FORMAT: u32 = 5;
const COMPILED_CACHE_MAGIC: &[u8] = b"SPARBC2\0";
const MAX_COMPILED_CACHE_BYTES: usize = 64 * 1024 * 1024;

pub struct CompiledProgram {
    #[allow(dead_code)] // Used by entry dispatch once Runtime is installed.
    pub(crate) entry: ModuleId,
    pub(crate) modules: Vec<CompiledModule>,
    function_locations: Vec<(ModuleId, usize)>,
    /// Register bytecode for the primitive-typed subset of functions.
    pub(crate) vm: crate::vm::VmProgram,
    /// Universal bytecode for every function (tree-walker fallback nodes).
    pub(crate) bc: crate::runtime::bytecode::BcProgram,
    #[allow(dead_code)] // Used by entry dispatch once Runtime is installed.
    pub(crate) entry_main: Option<FunctionId>,
    pub(crate) options: CompileOptions,
}

impl CompiledProgram {
    /// Portable checked and lowered program. The caller must validate all source,
    /// package, runtime, and executable inputs before reusing these bytes.
    pub fn to_cache_bytes(&self) -> Result<Vec<u8>, String> {
        let payload = CompiledCachePayload {
            format: COMPILED_CACHE_FORMAT,
            compiler_version: env!("CARGO_PKG_VERSION").into(),
            entry: self.entry,
            modules: self.modules.clone(),
            entry_main: self.entry_main,
        };
        let mut bytes = COMPILED_CACHE_MAGIC.to_vec();
        bytes.extend(bitcode::serialize(&payload).map_err(|error| format!("cannot serialize compiled program: {error}"))?);
        Ok(bytes)
    }

    /// Restores checked modules and lowered functions without parsing or
    /// resolving source. VM tiers are rebuilt from those lowered functions.
    pub fn from_cache_bytes(bytes: &[u8], options: CompileOptions) -> Result<std::sync::Arc<Self>, String> {
        if bytes.len() > MAX_COMPILED_CACHE_BYTES || !bytes.starts_with(COMPILED_CACHE_MAGIC) {
            return Err("invalid compiled program cache header or size".into());
        }
        let payload: CompiledCachePayload = bitcode::deserialize(&bytes[COMPILED_CACHE_MAGIC.len()..])
            .map_err(|error| format!("invalid compiled program: {error}"))?;
        if payload.format != COMPILED_CACHE_FORMAT || payload.compiler_version != env!("CARGO_PKG_VERSION") {
            return Err("compiled program format or compiler version changed".into());
        }
        if payload.modules.is_empty() || payload.entry.0 as usize >= payload.modules.len() {
            return Err("compiled program has no valid entry module".into());
        }
        let count = payload.modules.iter().map(|module| module.functions.len()).sum::<usize>();
        let mut locations = vec![None; count];
        for module in &payload.modules {
            if module.id.0 as usize >= payload.modules.len() {
                return Err("compiled program contains invalid module ID".into());
            }
            for (index, function) in module.functions.iter().enumerate() {
                let Some(slot) = locations.get_mut(function.id.0 as usize) else {
                    return Err("compiled program contains invalid function ID".into());
                };
                if slot.replace((module.id, index)).is_some() {
                    return Err("compiled program contains duplicate function ID".into());
                }
            }
        }
        let function_locations = locations.into_iter().collect::<Option<Vec<_>>>()
            .ok_or_else(|| "compiled program has a missing function ID".to_string())?;
        let vm = crate::vm::VmProgram::build(
            payload.modules.iter().flat_map(|module| module.functions.iter()),
            function_locations.len(),
        );
        let bc = crate::runtime::bytecode::BcProgram::build(
            payload.modules.iter().flat_map(|module| module.functions.iter()),
            function_locations.len(),
        );
        Ok(std::sync::Arc::new(Self {
            entry: payload.entry,
            modules: payload.modules,
            function_locations,
            vm,
            bc,
            entry_main: payload.entry_main,
            options,
        }))
    }

    pub fn from_compilation(
        compilation: Compilation,
        options: CompileOptions,
    ) -> Result<Self, Vec<SparError>> {
        if !compilation.errors.is_empty() {
            return Err(compilation.errors);
        }
        let entry_checked = checked_from_compilation(compilation)?;
        let mut builder = ModuleGraphBuilder::new(options.clone());
        builder.add_entry(entry_checked)?;
        builder.lower_functions().map_err(|error| vec![error])?;
        builder.lower_callable_initializers().map_err(|error| vec![error])?;
        let entry_main = builder
            .modules
            .first()
            .ok_or_else(|| {
                vec![SparError::EvalError {
                    message: "internal lowering error: entry module is unavailable".into(),
                    span: Span::dummy(),
                }]
            })?
            .functions
            .iter()
            .find(|function| function.key.group.is_none() && function.name == "main")
            .map(|function| function.id);

        let mut function_locations = vec![(ModuleId(0), 0); builder.next_function as usize];
        for module in &builder.modules {
            for (index, function) in module.functions.iter().enumerate() {
                function_locations[function.id.0 as usize] = (module.id, index);
            }
        }

        let vm = crate::vm::VmProgram::build(
            builder
                .modules
                .iter()
                .flat_map(|module| module.functions.iter()),
            function_locations.len(),
        );

        let bc = crate::runtime::bytecode::BcProgram::build(
            builder
                .modules
                .iter()
                .flat_map(|module| module.functions.iter()),
            function_locations.len(),
        );

        Ok(Self {
            entry: ModuleId(0),
            function_locations,
            vm,
            bc,
            modules: builder.modules,
            entry_main,
            options,
        })
    }

    /// Bytecode listing of the functions lowered to the register VM.
    pub fn disassemble(&self) -> String {
        self.vm.disassemble()
    }

    pub(crate) fn function(&self, id: FunctionId) -> Option<&CompiledFunction> {
        let (module, index) = *self.function_locations.get(id.0 as usize)?;
        self.modules.get(module.0 as usize)?.functions.get(index)
    }

    /// Source and environment files whose content affects this compiled graph.
    /// The embedding application also tracks its package lock and runtime inputs.
    pub fn source_dependencies(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for module in &self.modules {
            if module.identity != Path::new("<source>")
                && !crate::stdlib::is_bundled_std_path(&module.identity) {
                paths.push(module.identity.clone());
            }
            if module.id == self.entry {
                if let Some(load_env) = &module.checked.program.load_env {
                    paths.push(self.options.base_dir.join(load_env));
                }
            }
        }
        paths.sort();
        paths.dedup();
        paths
    }

    /// Base directory captured when this program was compiled.
    ///
    /// Embedders can use this to construct a matching `RuntimeContext`
    /// without exposing the rest of the compiler's internal options.
    pub fn base_dir(&self) -> &Path {
        &self.options.base_dir
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.options.source_path.as_deref()
    }

    /// The compiled function backing `task_name`'s native `run{}` block, if
    /// `task_lowering::inject_task_functions` synthesized one for it (i.e.,
    /// the task's selected run block is Spar-language, not `run bash {}` /
    /// a shebang script).
    pub fn task_entry(&self, task_name: &str) -> Option<FunctionId> {
        self.modules.first()?.functions.iter().find_map(|function| {
            (function.key.group.as_deref() == Some(crate::task_lowering::TASK_FUNCTION_GROUP)
                && function.name == task_name)
                .then_some(function.id)
        })
    }

    /// Resolve a top-level callable in the entry module. Imported callables
    /// use their source-visible `alias::name` spelling.
    pub fn function_entry(&self, name: &str) -> Option<FunctionId> {
        let entry = self.modules.get(self.entry.0 as usize)?;
        let parts: Vec<_> = name.split("::").collect();
        let (module, group, function) = match parts.as_slice() {
            [function] => (entry, None, *function),
            [namespace, function] => {
                if entry.functions.iter().any(|item| {
                    item.key.group.as_deref() == Some(*namespace) && item.name == *function
                }) {
                    (entry, Some(*namespace), *function)
                } else {
                    (
                        self.modules
                            .get(entry.import_modules.get(*namespace)?.0 as usize)?,
                        None,
                        *function,
                    )
                }
            }
            [alias, group, function] => (
                self.modules
                    .get(entry.import_modules.get(*alias)?.0 as usize)?,
                Some(*group),
                *function,
            ),
            _ => return None,
        };
        module.functions.iter().find_map(|item| {
            (item.key.group.as_deref() == group && item.name == function).then_some(item.id)
        })
    }

    /// Number of functions declared by the program's own modules; the
    /// bundled standard library is an implementation detail and not counted.
    pub fn function_count(&self) -> usize {
        self.modules
            .iter()
            .map(|module| {
                function_declarations(&module.checked.program)
                    .into_iter()
                    .filter(|declaration| !declaration.trusted_native)
                    .count()
            })
            .sum()
    }

    pub(crate) fn compilation_with_errors(&self, errors: Vec<SparError>) -> Compilation {
        let entry = self.modules.get(self.entry.0 as usize);
        Compilation {
            program: entry.map(|module| module.checked.program.clone()),
            symbols: entry.map(|module| module.checked.symbols.clone()),
            imports: entry
                .map(|module| module.checked.imports.clone())
                .unwrap_or_default(),
            result: None,
            tasks: None,
            task_exprs: Vec::new(),
            native_task_names: Vec::new(),
            errors,
        }
    }

    #[cfg(test)]
    pub(crate) fn debug_function_keys(&self) -> Vec<String> {
        self.modules
            .iter()
            .flat_map(|module| {
                let module_name = if module.id == self.entry {
                    "<source>".to_string()
                } else {
                    module
                        .identity
                        .file_name()
                        .unwrap_or(module.identity.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                };
                module
                    .functions
                    .iter()
                    .map(move |function| match &function.key.group {
                        Some(group) => format!("{module_name}::{group}::{}", function.name),
                        None => format!("{module_name}::{}", function.name),
                    })
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn debug_operations(&self) -> Vec<TypedOperation> {
        let mut operations = Vec::new();
        self.visit_expressions(|expression| {
            if let CompiledExpression::Operation { operation, .. } = expression {
                operations.push(*operation);
            }
        });
        operations
    }

    #[cfg(test)]
    pub(crate) fn debug_direct_call_ids(&self) -> Vec<FunctionId> {
        let mut calls = Vec::new();
        self.visit_expressions(|expression| {
            if let CompiledExpression::DirectCall { function, .. } = expression {
                calls.push(*function);
            }
        });
        calls
    }

    #[cfg(test)]
    pub(crate) fn debug_local_read_slots(&self) -> Vec<LocalSlot> {
        let mut slots = Vec::new();
        self.visit_expressions(|expression| {
            if let CompiledExpression::Local(slot, _) = expression {
                slots.push(*slot);
            }
        });
        slots
    }

    #[cfg(test)]
    fn visit_expressions(&self, mut visit: impl FnMut(&CompiledExpression)) {
        for function in self
            .modules
            .iter()
            .flat_map(|module| module.functions.iter())
        {
            for default in function.default_values.iter().flatten() {
                visit_expression(default, &mut visit);
            }
            visit_statements(&function.body, &mut visit);
        }
    }
}

#[cfg(test)]
fn visit_statements(statements: &[CompiledStatement], visit: &mut impl FnMut(&CompiledExpression)) {
    for statement in statements {
        match statement {
            CompiledStatement::StoreLocal { value, .. }
            | CompiledStatement::TupleBinding { value, .. }
            | CompiledStatement::StoreGlobal { value, .. }
            | CompiledStatement::StoreFieldLocal { value, .. }
            | CompiledStatement::StoreFieldGlobal { value, .. }
            | CompiledStatement::Expression(value, _) => visit_expression(value, visit),
            CompiledStatement::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                visit_expression(condition, visit);
                visit_statements(then_body, visit);
                visit_statements(else_body, visit);
            }
            CompiledStatement::For { iterable, body, .. } => {
                visit_expression(iterable, visit);
                visit_statements(body, visit);
            }
            CompiledStatement::While {
                condition, body, ..
            } => {
                if let Some(condition) = condition {
                    visit_expression(condition, visit);
                }
                visit_statements(body, visit);
            }
            CompiledStatement::Return(value, _) => {
                if let Some(value) = value {
                    visit_expression(value, visit);
                }
            }
            CompiledStatement::Break(_) | CompiledStatement::Continue(_) => {}
            CompiledStatement::Try { .. } => {}
        }
    }
}

#[cfg(test)]
fn visit_expression(expression: &CompiledExpression, visit: &mut impl FnMut(&CompiledExpression)) {
    visit(expression);
    match expression {
        CompiledExpression::MethodCall {
            receiver,
            arguments,
            ..
        } => {
            if let Some(receiver) = receiver {
                visit_expression(receiver, visit);
            }
            for argument in arguments {
                visit_expression(argument, visit);
            }
        }
        CompiledExpression::DirectCall { arguments, .. }
        | CompiledExpression::HostCall { arguments, .. }
        | CompiledExpression::NativeCall { arguments, .. }
        | CompiledExpression::List(arguments, _)
        | CompiledExpression::Operation {
            operands: arguments,
            ..
        } => {
            for argument in arguments {
                visit_expression(argument, visit);
            }
        }
        CompiledExpression::StructConstruct { overrides, .. } => {
            for (_, value) in overrides {
                visit_expression(value, visit);
            }
        }
        CompiledExpression::Object(items, _) | CompiledExpression::Map(items, _) => {
            for item in items {
                match item {
                    CompiledObjectItem::Field { value, .. } | CompiledObjectItem::Spread(value) => {
                        visit_expression(value, visit)
                    }
                }
            }
        }
        CompiledExpression::Await { promise, .. } => visit_expression(promise, visit),
        CompiledExpression::Invoke {
            callee, arguments, ..
        } => {
            visit_expression(callee, visit);
            for argument in arguments {
                visit_expression(argument, visit);
            }
        }
        CompiledExpression::Closure { captures, body, .. } => {
            for (_, capture) in captures {
                visit_expression(capture, visit);
            }
            visit_statements(body, visit);
        }
        CompiledExpression::Convert { value, .. } => visit_expression(value, visit),
        CompiledExpression::Panic { message, .. } => visit_expression(message, visit),
        CompiledExpression::Index { source, index, .. } => {
            visit_expression(source, visit);
            visit_expression(index, visit);
        }
        CompiledExpression::Field { base, .. } => visit_expression(base, visit),
        CompiledExpression::Interpolation(parts, _) => {
            for part in parts {
                if let CompiledStringPart::Expression(value) = part {
                    visit_expression(value, visit);
                }
            }
        }
        CompiledExpression::Comprehension { source, body, .. } => {
            visit_expression(source, visit);
            visit_expression(body, visit);
        }
        CompiledExpression::Match { scrutinee, arms, .. } => {
            visit_expression(scrutinee, visit);
            for arm in arms {
                visit_expression(&arm.body, visit);
            }
        }
        CompiledExpression::Variant { fields, .. } => {
            for (_, value) in fields {
                visit_expression(value, visit);
            }
        }
        CompiledExpression::ShellProgram { body, .. } => visit_statements(body, visit),
        CompiledExpression::MixedShell(shell) => {
            for (_, step) in &shell.steps {
                if let CompiledShellStep::MixedPipeline(pipeline) = step {
                    for stage in &pipeline.stages {
                        visit_expression(&stage.expression, visit);
                    }
                }
            }
        }
        CompiledExpression::Constant(_, _)
        | CompiledExpression::Local(_, _)
        | CompiledExpression::Global(_, _)
        | CompiledExpression::DefaultArgument(_)
        | CompiledExpression::FunctionRef { .. }
        | CompiledExpression::ImportedValue { .. }
        | CompiledExpression::Shell(_)
        | CompiledExpression::ExecShell(_)
        | CompiledExpression::CommandSubstitution(_) => {}
    }
}

fn checked_from_compilation(compilation: Compilation) -> Result<CheckedProgram, Vec<SparError>> {
    if !compilation.errors.is_empty() {
        return Err(compilation.errors);
    }
    let program = compilation.program.ok_or_else(|| {
        vec![SparError::EvalError {
            message: "internal lowering error: successful compilation has no program".into(),
            span: Span::dummy(),
        }]
    })?;
    let symbols = compilation.symbols.ok_or_else(|| {
        vec![SparError::EvalError {
            message: "internal lowering error: successful compilation has no symbols".into(),
            span: Span::dummy(),
        }]
    })?;
    Ok(CheckedProgram {
        program,
        symbols,
        imports: compilation.imports,
    })
}

struct ModuleGraphBuilder {
    options: CompileOptions,
    modules: Vec<CompiledModule>,
    identities: HashMap<PathBuf, ModuleId>,
    next_function: u32,
}

impl ModuleGraphBuilder {
    fn new(options: CompileOptions) -> Self {
        Self {
            options,
            modules: Vec::new(),
            identities: HashMap::new(),
            next_function: 0,
        }
    }

    fn add_entry(&mut self, checked: CheckedProgram) -> Result<ModuleId, Vec<SparError>> {
        let identity = self
            .options
            .source_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("<source>"));
        self.add_module(identity, checked)
    }

    fn add_module(
        &mut self,
        identity: PathBuf,
        checked: CheckedProgram,
    ) -> Result<ModuleId, Vec<SparError>> {
        let cache_identity = identity.canonicalize().unwrap_or_else(|_| identity.clone());
        if let Some(id) = self.identities.get(&cache_identity) {
            return Ok(*id);
        }

        let id = ModuleId(self.modules.len() as u32);
        self.identities.insert(cache_identity, id);
        let functions = self.compile_function_headers(id, &checked.program, &checked.symbols);
        let mut imports: Vec<(String, PathBuf, PathBuf, Option<crate::package::ModuleLocator>)> = checked
            .imports
            .iter()
            .map(|(alias, import)| {
                (
                    alias.clone(),
                    import.resolved_path.clone(),
                    import.module_root.clone(),
                    import.locator.clone(),
                )
            })
            .collect();
        imports.sort_by(|left, right| left.0.cmp(&right.0));

        self.modules.push(CompiledModule {
            id,
            identity,
            checked,
            import_modules: HashMap::new(),
            functions,
            runtime_initializers: Vec::new(),
        });

        for (alias, path, module_root, scoped_locator) in imports {
            let module_id = if let Some(existing) = self
                .identities
                .get(&path.canonicalize().unwrap_or_else(|_| path.clone()))
            {
                *existing
            } else {
                let source = crate::stdlib::read_module_source(&path).map_err(|error| {
                    vec![SparError::ResolveError {
                        message: format!("cannot read import file '{}': {error}", path.display()),
                        hint: None,
                        span: Span::dummy(),
                    }]
                })?;
                let file_id = crate::source_map::register(&path.display().to_string(), &source);
                let import_options = CompileOptions {
                    file_id,
                    base_dir: path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .to_path_buf(),
                    module_root: Some(module_root),
                    source_path: Some(path.clone()),
                    evaluate: false,
                    locator: scoped_locator,
                    ..self.options.clone()
                };
                let compilation = Compiler::new(import_options).compile(&source);
                let imported = checked_from_compilation(compilation)?;
                self.add_module(path, imported)?
            };
            self.modules
                .get_mut(id.0 as usize)
                .ok_or_else(|| {
                    vec![SparError::EvalError {
                        message: format!("internal lowering error: unknown module ID {}", id.0),
                        span: Span::dummy(),
                    }]
                })?
                .import_modules
                .insert(alias, module_id);
        }
        Ok(id)
    }

    fn lower_functions(&mut self) -> Result<(), SparError> {
        let function_ids: HashMap<FunctionKey, FunctionId> = self
            .modules
            .iter()
            .flat_map(|module| {
                module
                    .functions
                    .iter()
                    .map(|function| (function.key.clone(), function.id))
            })
            .collect();
        let parameters: HashMap<FunctionId, Vec<(String, SparType)>> = self
            .modules
            .iter()
            .flat_map(|module| {
                function_declarations(&module.checked.program)
                    .into_iter()
                    .zip(module.functions.iter())
                    .map(|(declaration, function)| {
                        (
                            function.id,
                            declaration
                                .params
                                .iter()
                                .map(|parameter| (parameter.name.clone(), parameter.ty.clone()))
                                .collect(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let returns: HashMap<FunctionId, SparType> = self.modules.iter().flat_map(|module| {
            module.functions.iter().map(|function| (function.id, function.return_type.clone()))
        }).collect();
        let lowered = self
            .modules
            .iter()
            .map(|module| {
                function_declarations(&module.checked.program)
                    .into_iter()
                    .map(|declaration| {
                        lower_function(
                            declaration,
                            &module.checked.symbols,
                            LoweringContext {
                                module: module.id,
                                imports: &module.import_modules,
                                functions: &function_ids,
                                parameters: &parameters,
                                returns: &returns,
                            },
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (module, lowered_functions) in self.modules.iter_mut().zip(lowered) {
            for (function, lowered) in module.functions.iter_mut().zip(lowered_functions) {
                function.parameter_slots = lowered.layout.parameter_slots.clone();
                function.slot_count = lowered.layout.names.len();
                function.local_layout = lowered.layout;
                function.default_values = lowered.defaults;
                function.body = lowered.body;
            }
        }
        Ok(())
    }

    fn lower_callable_initializers(&mut self) -> Result<(), SparError> {
        let function_ids: HashMap<FunctionKey, FunctionId> = self.modules.iter().flat_map(|module| {
            module.functions.iter().map(|function| (function.key.clone(), function.id))
        }).collect();
        let parameters: HashMap<FunctionId, Vec<(String, SparType)>> = self.modules.iter().flat_map(|module| {
            function_declarations(&module.checked.program).into_iter().zip(module.functions.iter()).map(|(declaration, function)| {
                (function.id, declaration.params.iter().map(|parameter| (parameter.name.clone(), parameter.ty.clone())).collect())
            }).collect::<Vec<_>>()
        }).collect();
        let returns: HashMap<FunctionId, SparType> = self.modules.iter().flat_map(|module| {
            module.functions.iter().map(|function| (function.id, function.return_type.clone()))
        }).collect();
        for module in &mut self.modules {
            for item in &module.checked.program.items {
                let TopLevelItem::Var(declaration) = item else { continue };
                let (SparType::Function { .. }, Some(value)) = (&declaration.ty, &declaration.value) else { continue };
                let (value, slot_count) = lower_default(value, &declaration.ty, &module.checked.symbols, LoweringContext {
                    module: module.id,
                    imports: &module.import_modules,
                    functions: &function_ids,
                    parameters: &parameters,
                    returns: &returns,
                })?;
                module.runtime_initializers.push(CompiledInitializer {
                    name: declaration.name.clone(), value, slot_count, span: declaration.span.clone(),
                });
            }
        }
        Ok(())
    }

    fn compile_function_headers(
        &mut self,
        module: ModuleId,
        program: &Program,
        symbols: &SymbolTable,
    ) -> Vec<CompiledFunction> {
        let mut functions = Vec::new();
        for item in &program.items {
            match item {
                TopLevelItem::Function(function) => {
                    functions.push(self.function_header(module, None, function, symbols));
                }
                TopLevelItem::FunctionGroup(group) => {
                    for function in &group.functions {
                        functions.push(self.function_header(
                            module,
                            Some(group.name.clone()),
                            function,
                            symbols,
                        ));
                    }
                }
                TopLevelItem::Impl(implementation) => {
                    let owner = match &implementation.target {
                        SparType::Named(name) => name.clone(),
                        SparType::Applied { name, .. } => name.clone(),
                        _ => continue,
                    };
                    for method in &implementation.methods {
                        functions.push(self.function_header(
                            module,
                            Some(format!("impl:{owner}")),
                            &method.function,
                            symbols,
                        ));
                    }
                }
                _ => {}
            }
        }
        functions
    }

    fn function_header(
        &mut self,
        module: ModuleId,
        group: Option<String>,
        function: &crate::ast::FunctionDecl,
        symbols: &SymbolTable,
    ) -> CompiledFunction {
        let id = FunctionId(self.next_function);
        self.next_function += 1;
        let local_layout = allocate_local_layout(function, symbols);
        CompiledFunction {
            id,
            key: FunctionKey {
                module,
                group,
                name: function.name.clone(),
            },
            name: function.name.clone(),
            parameter_slots: local_layout.parameter_slots.clone(),
            slot_count: local_layout.names.len(),
            local_layout,
            default_values: Vec::new(),
            return_type: function.ret.clone(),
            is_async: function.is_async,
            body: Vec::new(),
            span: function.span.clone(),
        }
    }
}

pub(crate) fn function_declarations(program: &Program) -> Vec<&crate::ast::FunctionDecl> {
    program
        .items
        .iter()
        .flat_map(|item| match item {
            TopLevelItem::Function(function) => vec![function],
            TopLevelItem::FunctionGroup(group) => group.functions.iter().collect(),
            TopLevelItem::Impl(implementation) => implementation
                .methods
                .iter()
                .map(|method| &method.function)
                .collect(),
            _ => Vec::new(),
        })
        .collect()
}

pub(crate) mod redirect_mode_serde {
    use serde::{Deserialize, Deserializer, Serializer};
    use spar_command::RedirectMode;

    pub fn serialize<S: Serializer>(mode: &RedirectMode, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(matches!(mode, RedirectMode::Append))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<RedirectMode, D::Error> {
        Ok(if bool::deserialize(deserializer)? {
            RedirectMode::Append
        } else {
            RedirectMode::Truncate
        })
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use crate::runtime::{PreparedRuntime, RuntimeContext, Value};

    #[test]
    fn compiled_cache_roundtrip_preserves_callable() {
        let options = CompileOptions { evaluate: false, ..CompileOptions::default() };
        let source = "fn configuration() -> int { return 42; };";
        let compiled = CompiledProgram::from_compilation(
            Compiler::new(options.clone()).compile(source), options.clone(),
        ).unwrap();
        let bytes = compiled.to_cache_bytes().unwrap();
        let restored = CompiledProgram::from_cache_bytes(&bytes, options).unwrap();
        let function = restored.function_entry("configuration").unwrap();
        let runtime = PreparedRuntime::new(
            std::sync::Arc::clone(&restored),
            RuntimeContext::for_base_dir(restored.base_dir()),
        ).unwrap();
        let value = runtime.call(
            Value::Function(function), vec![],
            RuntimeContext::for_base_dir(restored.base_dir()),
        ).unwrap();
        assert_eq!(value, Value::Int(42));
        assert!(CompiledProgram::from_cache_bytes(b"not a snapshot", CompileOptions::default()).is_err());
        assert!(CompiledProgram::from_cache_bytes(b"{}", CompileOptions::default()).is_err());
        let mut corrupt = bytes.clone();
        corrupt[0] ^= 0xff;
        assert!(CompiledProgram::from_cache_bytes(&corrupt, CompileOptions::default()).is_err());
        assert!(CompiledProgram::from_cache_bytes(&bytes[..COMPILED_CACHE_MAGIC.len() + 1], CompileOptions::default()).is_err());
        let oversized = vec![0; MAX_COMPILED_CACHE_BYTES + 1];
        assert!(CompiledProgram::from_cache_bytes(&oversized, CompileOptions::default()).is_err());
    }
}


pub(crate) mod map_as_pairs {
    use std::collections::HashMap;
    use std::hash::Hash;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<K, V, S>(map: &HashMap<K, V>, serializer: S) -> Result<S::Ok, S::Error>
    where K: Serialize + Eq + Hash, V: Serialize, S: Serializer {
        map.iter().collect::<Vec<_>>().serialize(serializer)
    }

    pub fn deserialize<'de, K, V, D>(deserializer: D) -> Result<HashMap<K, V>, D::Error>
    where K: Deserialize<'de> + Eq + Hash, V: Deserialize<'de>, D: Deserializer<'de> {
        Vec::<(K, V)>::deserialize(deserializer).map(IntoIterator::into_iter).map(Iterator::collect)
    }
}
