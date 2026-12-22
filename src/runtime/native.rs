use std::collections::HashMap;
use std::sync::Arc;

use crate::ast::SparType;
use crate::error::{Span, SparError};

use super::context::RuntimeContext;
use super::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NativeFunctionId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct NativeMethodId(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NativeExecutionKind {
    Sync,
    Async,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReceiverMode {
    Shared,
    Mutable,
}

impl ReceiverMode {
    pub const fn is_mutable(self) -> bool {
        matches!(self, Self::Mutable)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeIntrinsic {
    JsonParse,
    PromiseRace,
    PromiseTimeout,
    TimeSleep,
    TimeCancelSleep,
    DataMap,
    DataFilter,
    DataTake,
    DataSkip,
    DataFirst,
    DataLast,
    DataCollect,
    DataCollectTable,
    DataCount,
    DataSortBy,
    DataGroupBy,
    DataUnique,
    DataUniqueBy,
    DataFlatten,
    DataGet,
    DataSelect,
    DataSchema,
    DataInspect,
    DataFind,
    DataFindIndex,
    DataAny,
    DataEvery,
    CoreMapGetOrElse,
    CoreRecordGetAs,
    CoreDynamicIs,
    CoreDynamicTryAs,
    CoreStringParse,
    CoreOptionUnwrapOrElse,
    CoreOptionMap,
    CoreOptionFilter,
    CoreOptionAndThen,
    CoreOptionOrElse,
    CoreResultMap,
    CoreResultMapErr,
    CoreResultAndThen,
    CoreResultOrElse,
    /// A native-module function that calls back into Spar; the index selects the module function.
    External(u32),
}

pub type NativeCallback =
    Arc<dyn Fn(&mut RuntimeContext, &[Value]) -> Result<Value, SparError> + Send + Sync + 'static>;
pub type NativeMutableCallback = Arc<
    dyn Fn(&mut RuntimeContext, &mut Value, &[Value]) -> Result<Value, SparError>
        + Send
        + Sync
        + 'static,
>;

#[derive(Clone)]
pub struct NativeMethod {
    pub owner: String,
    pub name: String,
    pub receiver: SparType,
    pub params: Vec<(String, SparType)>,
    pub ret: SparType,
    pub execution: NativeExecutionKind,
    pub private: bool,
    pub receiver_mode: ReceiverMode,
    pub(crate) handler: NativeHandler,
}

impl NativeMethod {
    pub fn sync(
        owner: impl Into<String>,
        name: impl Into<String>,
        receiver: SparType,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        callback: impl Fn(&mut RuntimeContext, &[Value]) -> Result<Value, SparError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
            receiver,
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Sync,
            private,
            receiver_mode: ReceiverMode::Shared,
            handler: NativeHandler::Callback(Arc::new(callback)),
        }
    }

    pub fn sync_mut(
        owner: impl Into<String>,
        name: impl Into<String>,
        receiver: SparType,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        callback: impl Fn(&mut RuntimeContext, &mut Value, &[Value]) -> Result<Value, SparError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
            receiver,
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Sync,
            private,
            receiver_mode: ReceiverMode::Mutable,
            handler: NativeHandler::MutableCallback(Arc::new(callback)),
        }
    }

    pub fn intrinsic(
        owner: impl Into<String>,
        name: impl Into<String>,
        receiver: SparType,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        intrinsic: NativeIntrinsic,
    ) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
            receiver,
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Sync,
            private,
            receiver_mode: ReceiverMode::Shared,
            handler: NativeHandler::Intrinsic(intrinsic),
        }
    }
}

#[derive(Clone)]
pub struct NativeFunction {
    pub module: String,
    pub name: String,
    pub params: Vec<(String, SparType)>,
    pub ret: SparType,
    pub execution: NativeExecutionKind,
    pub private: bool,
    pub(crate) handler: NativeHandler,
}

#[derive(Clone)]
pub(crate) enum NativeHandler {
    Callback(NativeCallback),
    MutableCallback(NativeMutableCallback),
    Intrinsic(NativeIntrinsic),
}

impl NativeFunction {
    pub fn sync(
        module: impl Into<String>,
        name: impl Into<String>,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        callback: impl Fn(&mut RuntimeContext, &[Value]) -> Result<Value, SparError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Sync,
            private,
            handler: NativeHandler::Callback(Arc::new(callback)),
        }
    }

    pub fn intrinsic(
        module: impl Into<String>,
        name: impl Into<String>,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        intrinsic: NativeIntrinsic,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Async,
            private,
            handler: NativeHandler::Intrinsic(intrinsic),
        }
    }

    pub fn sync_intrinsic(
        module: impl Into<String>,
        name: impl Into<String>,
        params: Vec<(&str, SparType)>,
        ret: SparType,
        private: bool,
        intrinsic: NativeIntrinsic,
    ) -> Self {
        Self {
            module: module.into(),
            name: name.into(),
            params: params
                .into_iter()
                .map(|(name, ty)| (name.to_string(), ty))
                .collect(),
            ret,
            execution: NativeExecutionKind::Sync,
            private,
            handler: NativeHandler::Intrinsic(intrinsic),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NativeSignature {
    pub id: NativeFunctionId,
    pub params: Vec<(String, SparType)>,
    pub ret: SparType,
    pub execution: NativeExecutionKind,
    pub private: bool,
}

#[derive(Clone, Debug)]
pub struct NativeMethodSignature {
    pub id: NativeMethodId,
    pub owner: String,
    pub receiver: SparType,
    pub params: Vec<(String, SparType)>,
    pub ret: SparType,
    pub execution: NativeExecutionKind,
    pub private: bool,
    pub receiver_mode: ReceiverMode,
    pub native: bool,
}

#[derive(Clone, Default)]
pub struct NativeRegistry {
    functions: Vec<NativeFunction>,
    by_name: HashMap<(String, String), NativeFunctionId>,
    methods: Vec<NativeMethod>,
    methods_by_name: HashMap<(String, String), NativeMethodId>,
    /// Opaque named types declared by native modules (resource handles).
    types: Vec<String>,
}

impl NativeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keep signatures and IDs intact for manifest evaluation, while granting
    /// only environment reads. The callback records input *names*; values stay
    /// in the caller's private runtime context and are never recorded here.
    pub(crate) fn restricted_for_manifest(
        mut self,
        input_names: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    ) -> Self {
        for function in &mut self.functions {
            let module = function.module.clone();
            let name = function.name.clone();
            function.handler = if module == "nativeEnv" && (name == "get" || name == "has") {
                let input_names = Arc::clone(&input_names);
                NativeHandler::Callback(Arc::new(move |context, args| {
                    let Some(Value::String(key)) = args.first() else {
                        return Err(SparError::EvalError {
                            message: "manifest environment read requires a string name".into(),
                            span: Span::dummy(),
                        });
                    };
                    input_names
                        .lock()
                        .expect("manifest input names lock")
                        .insert(key.clone());
                    if name == "has" {
                        Ok(Value::Bool(context.env_contains(key)))
                    } else {
                        Ok(Value::String(context.env_get(key).unwrap_or("").to_owned()))
                    }
                }))
            } else {
                NativeHandler::Callback(Arc::new(move |_, _| {
                    Err(SparError::EvalError {
                        message: format!("manifest capability denied: {module}::{name}"),
                        span: Span::dummy(),
                    })
                }))
            };
        }
        for method in &mut self.methods {
            let owner = method.owner.clone();
            let name = method.name.clone();
            method.handler = NativeHandler::Callback(Arc::new(move |_, _| {
                Err(SparError::EvalError {
                    message: format!("manifest capability denied: {owner}.{name}"),
                    span: Span::dummy(),
                })
            }));
        }
        self
    }

    /// Declares an opaque named type (e.g. a native resource) so signatures can mention it.
    pub fn declare_type(&mut self, name: impl Into<String>) {
        let name = name.into();
        if !self.types.contains(&name) {
            self.types.push(name);
        }
    }

    pub fn declared_types(&self) -> &[String] {
        &self.types
    }

    pub fn register(&mut self, function: NativeFunction) -> Result<NativeFunctionId, SparError> {
        let key = (function.module.clone(), function.name.clone());
        if self.by_name.contains_key(&key) {
            return Err(SparError::EvalError {
                message: format!(
                    "native function '{}::{}' is already registered",
                    key.0, key.1
                ),
                span: Span::dummy(),
            });
        }
        let id = NativeFunctionId(self.functions.len() as u32);
        self.functions.push(function);
        self.by_name.insert(key, id);
        Ok(id)
    }

    pub fn register_method(&mut self, method: NativeMethod) -> Result<NativeMethodId, SparError> {
        let key = (method.owner.clone(), method.name.clone());
        if self.methods_by_name.contains_key(&key) {
            return Err(SparError::EvalError {
                message: format!("native method '{}.{}' is already registered", key.0, key.1),
                span: Span::dummy(),
            });
        }
        let id = NativeMethodId(self.methods.len() as u32);
        self.methods.push(method);
        self.methods_by_name.insert(key, id);
        Ok(id)
    }

    /// Registers every function of `other` that is not already present.
    /// Existing entries (and their ids) win, so an embedder's own natives
    /// are never shadowed by the ones merged in behind them.
    pub fn extend_missing(&mut self, other: &NativeRegistry) {
        for t in &other.types {
            self.declare_type(t.clone());
        }
        for function in &other.functions {
            let key = (function.module.clone(), function.name.clone());
            if !self.by_name.contains_key(&key) {
                let _ = self.register(function.clone());
            }
        }
        for method in &other.methods {
            let key = (method.owner.clone(), method.name.clone());
            if !self.methods_by_name.contains_key(&key) {
                let _ = self.register_method(method.clone());
            }
        }
    }

    pub fn get(&self, module: &str, name: &str) -> Option<(NativeFunctionId, &NativeFunction)> {
        let id = *self.by_name.get(&(module.to_string(), name.to_string()))?;
        self.functions
            .get(id.0 as usize)
            .map(|function| (id, function))
    }

    pub fn signature(&self, module: &str, name: &str) -> Option<NativeSignature> {
        let (id, function) = self.get(module, name)?;
        Some(NativeSignature {
            id,
            params: function.params.clone(),
            ret: function.ret.clone(),
            execution: function.execution,
            private: function.private,
        })
    }

    pub fn signatures(&self) -> HashMap<(String, String), NativeSignature> {
        self.by_name
            .iter()
            .filter_map(|(key, id)| {
                self.functions.get(id.0 as usize).map(|function| {
                    (
                        key.clone(),
                        NativeSignature {
                            id: *id,
                            params: function.params.clone(),
                            ret: function.ret.clone(),
                            execution: function.execution,
                            private: function.private,
                        },
                    )
                })
            })
            .collect()
    }

    pub fn method_signature(&self, owner: &str, name: &str) -> Option<NativeMethodSignature> {
        let id = *self
            .methods_by_name
            .get(&(owner.to_string(), name.to_string()))?;
        let method = self.methods.get(id.0 as usize)?;
        Some(NativeMethodSignature {
            id,
            owner: method.owner.clone(),
            receiver: method.receiver.clone(),
            params: method.params.clone(),
            ret: method.ret.clone(),
            execution: method.execution,
            private: method.private,
            receiver_mode: method.receiver_mode,
            native: true,
        })
    }

    pub fn method_signatures(&self) -> HashMap<(String, String), NativeMethodSignature> {
        self.methods_by_name
            .iter()
            .filter_map(|(key, id)| {
                self.methods.get(id.0 as usize).map(|method| {
                    (
                        key.clone(),
                        NativeMethodSignature {
                            id: *id,
                            owner: method.owner.clone(),
                            receiver: method.receiver.clone(),
                            params: method.params.clone(),
                            ret: method.ret.clone(),
                            execution: method.execution,
                            private: method.private,
                            receiver_mode: method.receiver_mode,
                            native: true,
                        },
                    )
                })
            })
            .collect()
    }

    pub fn intrinsic(&self, id: NativeFunctionId) -> Option<NativeIntrinsic> {
        let function = self.functions.get(id.0 as usize)?;
        match &function.handler {
            NativeHandler::Intrinsic(intrinsic) => Some(*intrinsic),
            NativeHandler::Callback(_) | NativeHandler::MutableCallback(_) => None,
        }
    }

    pub fn method_intrinsic(&self, id: NativeMethodId) -> Option<NativeIntrinsic> {
        let method = self.methods.get(id.0 as usize)?;
        match &method.handler {
            NativeHandler::Intrinsic(intrinsic) => Some(*intrinsic),
            NativeHandler::Callback(_) | NativeHandler::MutableCallback(_) => None,
        }
    }

    /// These builtins return an existing value that may be a dynamic Record field.
    pub(crate) fn method_has_passthrough_result(&self, id: NativeMethodId) -> bool {
        self.methods.get(id.0 as usize).is_some_and(|method| {
            (method.owner == "Record" && matches!(method.name.as_str(), "get" | "remove"))
                || (method.owner == "Option"
                    && matches!(method.name.as_str(), "unwrap" | "expect" | "unwrapOr"))
                || (method.owner == "Result" && matches!(method.name.as_str(), "unwrap" | "expect"))
        })
    }

    pub fn call(
        &self,
        id: NativeFunctionId,
        context: &mut RuntimeContext,
        args: &[Value],
        span: &Span,
    ) -> Result<Value, SparError> {
        let function = self
            .functions
            .get(id.0 as usize)
            .ok_or_else(|| SparError::EvalError {
                message: format!("unknown native function ID {}", id.0),
                span: span.clone(),
            })?;
        match &function.handler {
            NativeHandler::Callback(callback) => {
                callback(context, args).map_err(|error| with_call_span(error, span))
            }
            NativeHandler::MutableCallback(_) => Err(SparError::EvalError {
                message: format!(
                    "native function '{}::{}' cannot use a mutable method callback",
                    function.module, function.name
                ),
                span: span.clone(),
            }),
            NativeHandler::Intrinsic(_) => Err(SparError::EvalError {
                message: format!(
                    "native runtime intrinsic '{}::{}' can only execute in the compiled runtime",
                    function.module, function.name
                ),
                span: span.clone(),
            }),
        }
    }

    pub fn call_method(
        &self,
        id: NativeMethodId,
        context: &mut RuntimeContext,
        args: &[Value],
        span: &Span,
    ) -> Result<Value, SparError> {
        let method = self
            .methods
            .get(id.0 as usize)
            .ok_or_else(|| SparError::EvalError {
                message: format!("unknown native method ID {}", id.0),
                span: span.clone(),
            })?;
        match &method.handler {
            NativeHandler::Callback(callback) => {
                callback(context, args).map_err(|error| with_call_span(error, span))
            }
            NativeHandler::MutableCallback(_) => Err(SparError::EvalError {
                message: format!(
                    "mutable native method '{}.{}' requires mutable receiver dispatch",
                    method.owner, method.name
                ),
                span: span.clone(),
            }),
            NativeHandler::Intrinsic(_) => Err(SparError::EvalError {
                message: format!(
                    "native runtime intrinsic '{}.{}' cannot execute as a method",
                    method.owner, method.name
                ),
                span: span.clone(),
            }),
        }
    }

    pub fn call_method_mut(
        &self,
        id: NativeMethodId,
        context: &mut RuntimeContext,
        receiver: &mut Value,
        args: &[Value],
        span: &Span,
    ) -> Result<Value, SparError> {
        let method = self
            .methods
            .get(id.0 as usize)
            .ok_or_else(|| SparError::EvalError {
                message: format!("unknown native method ID {}", id.0),
                span: span.clone(),
            })?;
        match &method.handler {
            NativeHandler::MutableCallback(callback) => {
                callback(context, receiver, args).map_err(|error| with_call_span(error, span))
            }
            NativeHandler::Callback(_) => Err(SparError::EvalError {
                message: format!(
                    "native method '{}.{}' is not mutable",
                    method.owner, method.name
                ),
                span: span.clone(),
            }),
            NativeHandler::Intrinsic(_) => Err(SparError::EvalError {
                message: format!(
                    "native runtime intrinsic '{}.{}' cannot execute as a mutable method",
                    method.owner, method.name
                ),
                span: span.clone(),
            }),
        }
    }
}

fn with_call_span(error: SparError, call_span: &Span) -> SparError {
    fn span_is_dummy(span: &Span) -> bool {
        span.start == 0 && span.end == 0 && span.line == 0 && span.col == 0
    }

    match error {
        SparError::LexError { message, span } if span_is_dummy(&span) => SparError::LexError {
            message,
            span: call_span.clone(),
        },
        SparError::ParseError { message, span } if span_is_dummy(&span) => SparError::ParseError {
            message,
            span: call_span.clone(),
        },
        SparError::ResolveError {
            message,
            hint,
            span,
        } if span_is_dummy(&span) => SparError::ResolveError {
            message,
            hint,
            span: call_span.clone(),
        },
        SparError::TypeError {
            message,
            hint,
            span,
        } if span_is_dummy(&span) => SparError::TypeError {
            message,
            hint,
            span: call_span.clone(),
        },
        SparError::EvalError { message, span } if span_is_dummy(&span) => SparError::EvalError {
            message,
            span: call_span.clone(),
        },
        SparError::SchemaError { message, span } if span_is_dummy(&span) => {
            SparError::SchemaError {
                message,
                span: call_span.clone(),
            }
        }
        other => other,
    }
}

impl std::fmt::Debug for NativeRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names = self.by_name.keys().cloned().collect::<Vec<_>>();
        names.sort();
        formatter
            .debug_struct("NativeRegistry")
            .field("functions", &names)
            .finish()
    }
}
