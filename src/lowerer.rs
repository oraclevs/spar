use std::collections::HashMap;

use crate::ast::{
    BinOp, ClosureBody, Expr, FieldValue, ForBinding, FunctionDecl, Literal, ObjectItem, Program,
    ReturnValue, ShellCommandExpr, ShellExpr, ShellFdRedirectTarget, ShellRedirect, ShellStep,
    ShellWord, ShellWordPart, SparType, Statement, StringPart, TypeParameter, UnOp,
};
use crate::ast::{Pattern, PatternLiteral};
use crate::compiled::{
    CompiledDecoderArg, CompiledExpression, CompiledLValue, CompiledMatchArm, CompiledMethodTarget,
    CompiledObjectItem, CompiledPattern, CompiledShellCommand, CompiledShellDecodeStage,
    CompiledShellExpr, CompiledShellMixedPipeline, CompiledShellRedirect, CompiledShellStep,
    CompiledShellStructuredStage, CompiledShellWord, CompiledShellWordPart, CompiledStatement,
    CompiledStringPart, FunctionId, FunctionKey, LocalLayout, LocalSlot, ModuleId, TypedOperation,
};
use crate::error::{Span, SparError};
use crate::resolver::SymbolTable;
use crate::typechecker::{
    infer_expression_with_locals_and_parameters, match_applied_argument, substitute_type,
    unify_generic, TypeSubstitution,
};

fn method_owner_name(ty: &SparType) -> Option<String> {
    match ty {
        SparType::Named(name) | SparType::TypeParameter(name) => Some(name.clone()),
        SparType::Applied { name, .. } => Some(name.clone()),
        SparType::Str => Some("string".into()),
        SparType::Int => Some("int".into()),
        SparType::Float => Some("float".into()),
        SparType::Bool => Some("bool".into()),
        SparType::List(_) | SparType::FixedList { .. } => Some("List".into()),
        SparType::InlineRecord => Some("Record".into()),
        SparType::Void => None,
        _ => Some("Any".into()),
    }
}

fn mixed_decoder_stream_type(decoder: &crate::ast::ShellDecodeStage) -> SparType {
    let registry = crate::structured_input::StructuredInputRegistry::builtin();
    let element = registry
        .resolve(
            decoder.decoder.namespace,
            &decoder.decoder.name,
            &decoder.decoder.span,
        )
        .ok()
        .map(|resolved| {
            use crate::structured_input::DecoderOutputShape;
            match resolved
                .descriptor
                .stream_item
                .unwrap_or(resolved.descriptor.normalized_output)
            {
                DecoderOutputShape::Scalar => SparType::Str,
                DecoderOutputShape::List => {
                    SparType::List(Box::new(SparType::Named("Record".into())))
                }
                DecoderOutputShape::Record | DecoderOutputShape::Table => {
                    SparType::Named("Record".into())
                }
            }
        })
        .unwrap_or_else(|| SparType::Named("Record".into()));
    SparType::Applied {
        name: "Stream".into(),
        arguments: vec![element],
    }
}

pub(crate) fn allocate_local_layout(function: &FunctionDecl, symbols: &SymbolTable) -> LocalLayout {
    let mut allocator = LocalAllocator::new_with_parameters(symbols, &function.type_parameters);
    let parameter_slots = function
        .params
        .iter()
        .map(|parameter| allocator.allocate(parameter.name.clone(), parameter.ty.clone()))
        .collect();
    allocator.visit_statements(&function.body.stmts);
    LocalLayout {
        parameter_slots,
        names: allocator.names,
        types: allocator.types,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LoweringContext<'a> {
    pub module: ModuleId,
    pub self_type: Option<&'a SparType>,
    pub program: &'a Program,
    pub imports: &'a HashMap<String, ModuleId>,
    pub functions: &'a HashMap<FunctionKey, FunctionId>,
    pub parameters: &'a HashMap<FunctionId, Vec<(String, SparType)>>,
    pub returns: &'a HashMap<FunctionId, SparType>,
}

pub(crate) struct LoweredFunction {
    pub layout: LocalLayout,
    pub defaults: Vec<Option<CompiledExpression>>,
    pub body: Vec<CompiledStatement>,
}

pub(crate) fn lower_function(
    function: &FunctionDecl,
    symbols: &SymbolTable,
    context: LoweringContext<'_>,
) -> Result<LoweredFunction, SparError> {
    let mut lowerer = FunctionLowerer {
        constructor_stack: Vec::new(),
        locals: LocalAllocator::new_with_parameters(symbols, &function.type_parameters),
        context,
        return_type: context.self_type.map_or_else(
            || function.ret.clone(),
            |owner| crate::typechecker::replace_trait_self(&function.ret, owner),
        ),
        generic_parameters: function.type_parameters.clone(),
    };
    lowerer.locals.self_type = context.self_type.cloned();
    let parameter_slots = function
        .params
        .iter()
        .map(|parameter| {
            lowerer.locals.allocate(
                parameter.name.clone(),
                context.self_type.map_or_else(
                    || parameter.ty.clone(),
                    |owner| crate::typechecker::replace_trait_self(&parameter.ty, owner),
                ),
            )
        })
        .collect();
    let defaults = function
        .params
        .iter()
        .map(|parameter| {
            parameter
                .default
                .as_ref()
                .map(|value| lowerer.lower_expression_expected(value, Some(&parameter.ty)))
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()?;
    let body = lowerer.lower_statements(&function.body.stmts)?;
    Ok(LoweredFunction {
        layout: LocalLayout {
            parameter_slots,
            names: lowerer.locals.names,
            types: lowerer.locals.types,
        },
        defaults,
        body,
    })
}

struct LocalAllocator<'a> {
    symbols: &'a SymbolTable,
    type_parameters: Vec<TypeParameter>,
    self_type: Option<SparType>,
    scopes: Vec<HashMap<String, (LocalSlot, SparType)>>,
    names: Vec<String>,
    types: Vec<SparType>,
    /// Values of local `const` bindings, keyed by slot so shadowing is exact.
    const_values: HashMap<LocalSlot, crate::ConfigValue>,
}

pub(crate) fn lower_default(
    expression: &Expr,
    expected: &SparType,
    symbols: &SymbolTable,
    context: LoweringContext<'_>,
) -> Result<(CompiledExpression, usize), SparError> {
    let mut lowerer = FunctionLowerer {
        constructor_stack: Vec::new(),
        locals: LocalAllocator::new(symbols),
        context,
        return_type: SparType::Void,
        generic_parameters: Vec::new(),
    };
    let expression = lowerer.lower_expression_expected(expression, Some(expected))?;
    Ok((expression, lowerer.locals.names.len()))
}

/// Whether a folded constant is representable as declared type `ty` without conversion.
fn value_fits(value: &crate::ConfigValue, ty: &SparType) -> bool {
    if let (crate::ConfigValue::Fixed(value), SparType::Fixed(kind)) = (value, ty) {
        return value.kind() == *kind;
    }
    if matches!(
        (value, ty),
        (crate::ConfigValue::Int(_), SparType::Int)
            | (crate::ConfigValue::UInt(_), SparType::UInt)
            | (crate::ConfigValue::Float(_), SparType::Float)
            | (crate::ConfigValue::Bool(_), SparType::Bool)
            | (crate::ConfigValue::Str(_), SparType::Str)
    ) {
        return true;
    }
    match (value, ty) {
        (_, SparType::Any) => true,
        (crate::ConfigValue::Object(_), SparType::Named(name)) if name == "Record" => true,
        (crate::ConfigValue::Nominal(_), SparType::Named(_) | SparType::Applied { .. }) => true,
        (crate::ConfigValue::List(values), SparType::List(element)) => {
            values.iter().all(|value| value_fits(value, element))
        }
        (crate::ConfigValue::List(values), SparType::FixedList { element, length }) => {
            matches!(length.as_ref(), crate::ast::FixedListLength::Resolved(expected) if *expected == values.len())
                && values.iter().all(|value| value_fits(value, element))
        }
        (crate::ConfigValue::List(values), SparType::Tuple(elements)) => {
            values.len() == elements.len()
                && values
                    .iter()
                    .zip(elements)
                    .all(|(value, ty)| value_fits(value, ty))
        }
        (_, SparType::Union(members)) => members.iter().any(|ty| value_fits(value, ty)),
        _ => false,
    }
}

impl<'a> LocalAllocator<'a> {
    fn new(symbols: &'a SymbolTable) -> Self {
        Self::new_with_parameters(symbols, &[])
    }

    fn new_with_parameters(symbols: &'a SymbolTable, type_parameters: &[TypeParameter]) -> Self {
        Self {
            symbols,
            type_parameters: type_parameters.to_vec(),
            self_type: None,
            scopes: vec![HashMap::new()],
            names: Vec::new(),
            types: Vec::new(),
            const_values: HashMap::new(),
        }
    }

    /// Constant value of bare name `name` as seen from the current scope: a local `const`
    /// (found through its slot), or a top-level `const` not shadowed by any local.
    fn const_lookup(&self, name: &str) -> Option<crate::ConfigValue> {
        if name.contains("::") {
            return self.symbols.constants.get(name).cloned();
        }
        match self.lookup_typed(name) {
            Some((slot, _)) => self.const_values.get(&slot).cloned(),
            None => {
                let value = self.symbols.constants.get(name)?;
                match self.symbols.globals.get(name) {
                    Some(crate::resolver::GlobalEntry::Var { ty, .. }) if value_fits(value, ty) => {
                        Some(value.clone())
                    }
                    _ => None,
                }
            }
        }
    }

    fn allocate(&mut self, name: String, ty: SparType) -> LocalSlot {
        let slot = LocalSlot(self.names.len() as u32);
        self.names.push(name.clone());
        self.types.push(ty.clone());
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, (slot, ty));
        }
        slot
    }

    fn lookup(&self, name: &str) -> Option<LocalSlot> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(|(slot, _)| *slot))
    }

    fn lookup_typed(&self, name: &str) -> Option<(LocalSlot, SparType)> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(|(slot, ty)| (*slot, ty.clone())))
    }

    fn visible_bindings(&self) -> Vec<(String, LocalSlot, SparType)> {
        let mut bindings = HashMap::<String, (LocalSlot, SparType)>::new();
        for scope in &self.scopes {
            for (name, (slot, ty)) in scope {
                bindings.insert(name.clone(), (*slot, ty.clone()));
            }
        }
        bindings
            .into_iter()
            .map(|(name, (slot, ty))| (name, slot, ty))
            .collect()
    }

    fn visible_types(&self) -> HashMap<String, SparType> {
        let mut types = HashMap::new();
        for scope in &self.scopes {
            for (name, (_, ty)) in scope {
                types.insert(name.clone(), ty.clone());
            }
        }
        types
    }

    fn expression_type(&self, expression: &Expr) -> Option<SparType> {
        infer_expression_with_locals_and_parameters(
            expression,
            self.symbols,
            &self.visible_types(),
            &self.type_parameters,
            self.self_type.as_ref(),
        )
    }

    /// Names and types a pattern binds, in pattern order.
    fn pattern_binding_types(
        &self,
        scrutinee_type: Option<&SparType>,
        pattern: &Pattern,
    ) -> Vec<(String, SparType)> {
        match pattern {
            Pattern::Variant {
                enum_name,
                variant,
                bindings,
                ..
            } => {
                let Some(fields) = self
                    .symbols
                    .enums
                    .get(enum_name)
                    .and_then(|entry| entry.variant_fields.get(variant))
                else {
                    return Vec::new();
                };
                bindings
                    .iter()
                    .filter_map(|binding| {
                        fields
                            .iter()
                            .find(|(name, _)| *name == binding.field)
                            .map(|(_, ty)| (binding.local.clone(), ty.clone()))
                    })
                    .collect()
            }
            Pattern::OptionSome {
                binding: Some(name),
                ..
            } => match_applied_argument(scrutinee_type, "Option", 1, 0)
                .map(|ty| vec![(name.clone(), ty)])
                .unwrap_or_default(),
            Pattern::ResultOk {
                binding: Some(name),
                ..
            }
            | Pattern::ResultErr {
                binding: Some(name),
                ..
            } => {
                let index = usize::from(matches!(pattern, Pattern::ResultErr { .. }));
                match_applied_argument(scrutinee_type, "Result", 2, index)
                    .map(|ty| vec![(name.clone(), ty)])
                    .unwrap_or_default()
            }
            Pattern::Type {
                ty,
                binding: Some(name),
                ..
            } => vec![(name.clone(), ty.clone())],
            Pattern::Struct {
                type_name,
                bindings,
                ..
            } => self
                .symbols
                .structs
                .get(&vec![type_name.clone()])
                .map(|entry| {
                    bindings
                        .iter()
                        .filter_map(|binding| {
                            entry
                                .fields
                                .get(&binding.field)
                                .and_then(|field| field.ty.clone())
                                .map(|ty| (binding.local.clone(), ty))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn with_scope(&mut self, visit: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        visit(self);
        self.scopes.pop();
    }

    fn visit_statements(&mut self, statements: &[Statement]) {
        for statement in statements {
            match statement {
                Statement::TupleBinding {
                    names, ty, value, ..
                } => {
                    self.visit_expression(value);
                    if let Some(SparType::Tuple(items)) =
                        ty.clone().or_else(|| self.expression_type(value))
                    {
                        for ((name, _), ty) in names.iter().zip(items) {
                            self.allocate(name.clone(), ty);
                        }
                    }
                }
                Statement::LocalVar(local) => {
                    self.visit_expression(&local.value);
                    if let Some(ty) = local
                        .ty
                        .clone()
                        .or_else(|| self.expression_type(&local.value))
                    {
                        self.allocate(local.name.clone(), ty);
                    }
                }
                Statement::Assignment { value, .. }
                | Statement::FieldAssignment { value, .. }
                | Statement::Expression(value, _) => {
                    self.visit_expression(value);
                }
                Statement::If(statement) => {
                    self.visit_expression(&statement.condition);
                    self.with_scope(|this| this.visit_statements(&statement.then_stmts));
                    self.with_scope(|this| this.visit_statements(&statement.else_stmts));
                }
                Statement::Return(value, _) => self.visit_return(value),
                Statement::For(statement) => {
                    self.visit_expression(&statement.iterable);
                    let element_type = match self.expression_type(&statement.iterable) {
                        Some(SparType::List(element) | SparType::FixedList { element, .. }) => {
                            Some(*element)
                        }
                        _ => None,
                    };
                    self.with_scope(|this| {
                        if let Some(element_type) = element_type {
                            match &statement.binding {
                                ForBinding::Value { name, .. } => {
                                    this.allocate(name.clone(), element_type);
                                }
                                ForBinding::Indexed {
                                    index_name,
                                    value_name,
                                    ..
                                } => {
                                    this.allocate(index_name.clone(), SparType::Int);
                                    this.allocate(value_name.clone(), element_type);
                                }
                            }
                        }
                        this.visit_statements(&statement.body);
                    });
                }
                Statement::While(statement) => {
                    if let Some(condition) = &statement.condition {
                        self.visit_expression(condition);
                    }
                    self.with_scope(|this| this.visit_statements(&statement.body));
                }
                Statement::Break(_) | Statement::Continue(_) => {}
                Statement::Try(_) => {}
            }
        }
    }

    fn visit_return(&mut self, value: &ReturnValue) {
        match value {
            ReturnValue::Void => {}
            ReturnValue::Expr(expression) => self.visit_expression(expression),
        }
    }

    fn visit_expression(&mut self, expression: &Expr) {
        match expression {
            Expr::Scope {
                statements, tail, ..
            } => {
                self.with_scope(|this| {
                    this.visit_statements(statements);
                    if let Some(tail) = tail {
                        this.visit_expression(tail);
                    }
                });
            }
            Expr::Comprehension {
                var_name,
                source,
                body,
                ..
            } => {
                self.visit_expression(source);
                let element_type = match self.expression_type(source) {
                    Some(SparType::List(element) | SparType::FixedList { element, .. }) => {
                        Some(*element)
                    }
                    _ => None,
                };
                self.with_scope(|this| {
                    if let Some(element_type) = element_type {
                        this.allocate(var_name.clone(), element_type);
                    }
                    this.visit_expression(body);
                });
            }
            Expr::Closure { params, body, .. } => {
                self.with_scope(|this| {
                    for param in params {
                        if let Some(ty) = &param.ty {
                            this.allocate(param.name.clone(), ty.clone());
                        }
                    }
                    match body {
                        ClosureBody::Expr(value) => this.visit_expression(value),
                        ClosureBody::Block(body) => this.visit_statements(&body.stmts),
                    }
                });
            }
            Expr::FnCall(call) => {
                for argument in &call.args {
                    self.visit_expression(&argument.value);
                }
            }
            Expr::BinaryOp(operation) => {
                self.visit_expression(&operation.lhs);
                self.visit_expression(&operation.rhs);
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.visit_expression(scrutinee);
                let scrutinee_type = self.expression_type(scrutinee);
                for arm in arms {
                    self.with_scope(|this| {
                        for (local, field_type) in
                            this.pattern_binding_types(scrutinee_type.as_ref(), &arm.pattern)
                        {
                            this.allocate(local, field_type);
                        }
                        if let Some(guard) = &arm.guard {
                            this.visit_expression(guard);
                        }
                        this.visit_expression(&arm.body);
                    });
                }
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.visit_expression(item);
                }
            }
            Expr::Grouped(inner, _)
            | Expr::TupleField { base: inner, .. }
            | Expr::Unary { operand: inner, .. }
            | Expr::Await { value: inner, .. }
            | Expr::Cast { value: inner, .. } => {
                self.visit_expression(inner);
            }
            Expr::Call { args, .. } => {
                for argument in args {
                    self.visit_expression(&argument.value);
                }
            }
            Expr::Index { source, index, .. } => {
                self.visit_expression(source);
                self.visit_expression(index);
            }
            Expr::MethodCall { receiver, args, .. } => {
                self.visit_expression(receiver);
                for argument in args {
                    self.visit_expression(&argument.value);
                }
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.visit_expression(input);
                self.visit_expression(stage);
            }
            Expr::FieldAccess { base, .. } => self.visit_expression(base),
            Expr::Object(items, _) => {
                for item in items {
                    match item {
                        ObjectItem::Field(field) => match &field.value {
                            Some(FieldValue::Expr(value)) => self.visit_expression(value),
                            Some(FieldValue::Object(_)) | None => {}
                        },
                        ObjectItem::Spread(spread) => self.visit_expression(&spread.expr),
                        ObjectItem::MapEntry { key, value, .. } => {
                            self.visit_expression(key);
                            self.visit_expression(value);
                        }
                    }
                }
            }
            Expr::String(string) => {
                for part in &string.parts {
                    if let StringPart::Expr(expression) = part {
                        self.visit_expression(expression);
                    }
                }
            }
            Expr::Literal(_)
            | Expr::NamespaceRef(_)
            | Expr::Shell(_)
            | Expr::ExecShell(_)
            | Expr::CommandSubstitution(_) => {}
        }
    }
}

struct FunctionLowerer<'a> {
    constructor_stack: Vec<String>,
    locals: LocalAllocator<'a>,
    context: LoweringContext<'a>,
    return_type: SparType,
    generic_parameters: Vec<TypeParameter>,
}

impl FunctionLowerer<'_> {
    fn lower_match_pattern(
        &mut self,
        pattern: &Pattern,
        scrutinee_type: Option<&SparType>,
    ) -> CompiledPattern {
        let slots = self
            .locals
            .pattern_binding_types(scrutinee_type, pattern)
            .into_iter()
            .map(|(name, ty)| {
                let slot = self.locals.allocate(name.clone(), ty);
                (name, slot)
            })
            .collect::<HashMap<_, _>>();
        let bind = |name: &Option<String>| {
            name.as_ref()
                .and_then(|name| slots.get(name).copied())
                .map(CompiledPattern::Bind)
                .unwrap_or(CompiledPattern::Wildcard)
        };
        match pattern {
            Pattern::Wildcard(_) => CompiledPattern::Wildcard,
            Pattern::Literal(value, _) => {
                let value = match value {
                    PatternLiteral::Int(value) => crate::ConfigValue::Int(*value),
                    PatternLiteral::UInt(value) => crate::ConfigValue::UInt(*value),
                    PatternLiteral::FixedInt(kind, value) => crate::ConfigValue::Fixed(
                        crate::numeric::FixedValue::from_integer(*kind, i128::from(*value))
                            .expect("fixed literal validated by lexer"),
                    ),
                    PatternLiteral::FixedFloat(value) => {
                        crate::ConfigValue::Fixed(crate::numeric::FixedValue::F32(*value))
                    }
                    PatternLiteral::Float(value) => crate::ConfigValue::Float(*value),
                    PatternLiteral::Bool(value) => crate::ConfigValue::Bool(*value),
                    PatternLiteral::Str(value) => crate::ConfigValue::Str(value.clone()),
                };
                CompiledPattern::Literal(value)
            }
            Pattern::Variant {
                enum_name,
                variant,
                bindings,
                ..
            } => CompiledPattern::Variant {
                enum_name: enum_name.clone(),
                variant: variant.clone(),
                fields: bindings
                    .iter()
                    .map(|binding| {
                        (
                            binding.field.clone(),
                            slots
                                .get(&binding.local)
                                .copied()
                                .map(CompiledPattern::Bind)
                                .unwrap_or(CompiledPattern::Wildcard),
                        )
                    })
                    .collect(),
            },
            Pattern::OptionSome { binding, .. } => {
                CompiledPattern::OptionSome(Box::new(bind(binding)))
            }
            Pattern::OptionNone(_) => CompiledPattern::OptionNone,
            Pattern::ResultOk { binding, .. } => CompiledPattern::ResultOk(Box::new(bind(binding))),
            Pattern::ResultErr { binding, .. } => {
                CompiledPattern::ResultErr(Box::new(bind(binding)))
            }
            Pattern::Type { ty, binding, .. } => CompiledPattern::Type {
                ty: ty.clone(),
                binding: binding.as_ref().and_then(|name| slots.get(name).copied()),
            },
            Pattern::Struct {
                type_name,
                bindings,
                ..
            } => CompiledPattern::Struct {
                type_name: type_name.clone(),
                fields: bindings
                    .iter()
                    .map(|binding| {
                        (
                            binding.field.clone(),
                            slots
                                .get(&binding.local)
                                .copied()
                                .map(CompiledPattern::Bind)
                                .unwrap_or(CompiledPattern::Wildcard),
                        )
                    })
                    .collect(),
            },
        }
    }

    fn lower_statements(
        &mut self,
        statements: &[Statement],
    ) -> Result<Vec<CompiledStatement>, SparError> {
        statements
            .iter()
            .map(|statement| self.lower_statement(statement))
            .collect()
    }

    fn lower_block(
        &mut self,
        statements: &[Statement],
    ) -> Result<Vec<CompiledStatement>, SparError> {
        self.locals.scopes.push(HashMap::new());
        let result = self.lower_statements(statements);
        self.locals.scopes.pop();
        result
    }

    fn lower_statement(&mut self, statement: &Statement) -> Result<CompiledStatement, SparError> {
        Ok(match statement {
            Statement::TupleBinding {
                names,
                ty,
                value,
                span,
            } => {
                let tuple_ty = ty
                    .clone()
                    .or_else(|| self.locals.expression_type(value))
                    .ok_or_else(|| internal_lowering("missing checked tuple binding type", span))?;
                let SparType::Tuple(items) = &tuple_ty else {
                    return Err(internal_lowering("tuple binding source is not tuple", span));
                };
                let compiled_value = self.lower_expression_expected(value, Some(&tuple_ty))?;
                let slots = names
                    .iter()
                    .zip(items)
                    .map(|((name, _), ty)| self.locals.allocate(name.clone(), ty.clone()))
                    .collect();
                CompiledStatement::TupleBinding {
                    slots,
                    value: compiled_value,
                    span: span.clone(),
                }
            }
            Statement::LocalVar(local) => {
                let ty = local
                    .ty
                    .clone()
                    .or_else(|| self.locals.expression_type(&local.value))
                    .ok_or_else(|| internal_lowering("missing checked local type", &local.span))?;
                let ty = self.context.self_type.map_or_else(
                    || ty.clone(),
                    |owner| crate::typechecker::replace_trait_self(&ty, owner),
                );
                let value = self.lower_expression_expected(&local.value, Some(&ty))?;
                // Evaluate a `const` before its own slot exists so it cannot see itself.
                let folded = if local.is_const {
                    crate::constants::eval_with_program(
                        &local.value,
                        &|name| self.locals.const_lookup(name),
                        &local.span,
                        Some(self.context.program),
                    )
                    .ok()
                    .filter(|value| value_fits(value, &ty))
                } else {
                    None
                };
                let slot = self.locals.allocate(local.name.clone(), ty);
                let value = match folded {
                    Some(folded) => {
                        self.locals.const_values.insert(slot, folded.clone());
                        CompiledExpression::Constant(folded, local.span.clone())
                    }
                    None => value,
                };
                CompiledStatement::StoreLocal {
                    slot,
                    value,
                    span: local.span.clone(),
                }
            }
            Statement::Assignment { name, value, span } => {
                if let Some((slot, ty)) = self.locals.lookup_typed(name) {
                    CompiledStatement::StoreLocal {
                        slot,
                        value: self.lower_expression_expected(value, Some(&ty))?,
                        span: span.clone(),
                    }
                } else {
                    let expected =
                        self.locals
                            .symbols
                            .globals
                            .get(name)
                            .and_then(|entry| match entry {
                                crate::resolver::GlobalEntry::Var { ty, .. } => Some(ty.clone()),
                                crate::resolver::GlobalEntry::Dynamic { .. } => None,
                            });
                    CompiledStatement::StoreGlobal {
                        name: name.clone(),
                        value: self.lower_expression_expected(value, expected.as_ref())?,
                        span: span.clone(),
                    }
                }
            }
            Statement::FieldAssignment {
                base,
                fields,
                value,
                span,
            } => {
                let mut expected = self
                    .locals
                    .lookup_typed(base)
                    .map(|(_, ty)| ty)
                    .or_else(|| {
                        self.locals
                            .symbols
                            .globals
                            .get(base)
                            .and_then(|entry| match entry {
                                crate::resolver::GlobalEntry::Var { ty, .. } => Some(ty.clone()),
                                crate::resolver::GlobalEntry::Dynamic { .. } => None,
                            })
                    });
                for field in fields {
                    expected = expected.and_then(|owner| {
                        crate::typechecker::TypeChecker::field_type(
                            &owner,
                            field,
                            self.locals.symbols,
                        )
                    });
                }
                let value = self.lower_expression_expected(value, expected.as_ref())?;
                match self.locals.lookup(base) {
                    Some(slot) => CompiledStatement::StoreFieldLocal {
                        slot,
                        fields: fields.clone(),
                        value,
                        span: span.clone(),
                    },
                    None => CompiledStatement::StoreFieldGlobal {
                        name: base.clone(),
                        fields: fields.clone(),
                        value,
                        span: span.clone(),
                    },
                }
            }
            Statement::Expression(expression, span) => {
                CompiledStatement::Expression(self.lower_expression(expression)?, span.clone())
            }
            Statement::If(statement) => CompiledStatement::If {
                condition: self.lower_expression(&statement.condition)?,
                then_body: self.lower_block(&statement.then_stmts)?,
                else_body: self.lower_block(&statement.else_stmts)?,
                span: statement.span.clone(),
            },
            Statement::Return(value, span) => {
                let value = match value {
                    ReturnValue::Void => None,
                    ReturnValue::Expr(expression) => {
                        let expected = self.return_type.clone();
                        Some(self.lower_expression_expected(expression, Some(&expected))?)
                    }
                };
                CompiledStatement::Return(value, span.clone())
            }
            Statement::For(statement) => {
                let iterable = self.lower_expression(&statement.iterable)?;
                let element_type = match self.locals.expression_type(&statement.iterable) {
                    Some(SparType::List(element) | SparType::FixedList { element, .. }) => *element,
                    _ => {
                        return Err(internal_lowering(
                            "missing checked loop type",
                            &statement.span,
                        ))
                    }
                };
                self.locals.scopes.push(HashMap::new());
                let (index_slot, value_slot) = match &statement.binding {
                    ForBinding::Value { name, .. } => {
                        (None, self.locals.allocate(name.clone(), element_type))
                    }
                    ForBinding::Indexed {
                        index_name,
                        value_name,
                        ..
                    } => (
                        Some(self.locals.allocate(index_name.clone(), SparType::Int)),
                        self.locals.allocate(value_name.clone(), element_type),
                    ),
                };
                let body = self.lower_statements(&statement.body);
                self.locals.scopes.pop();
                CompiledStatement::For {
                    index_slot,
                    value_slot,
                    iterable,
                    body: body?,
                    span: statement.span.clone(),
                }
            }
            Statement::While(statement) => {
                let condition = match &statement.condition {
                    Some(condition) => Some(self.lower_expression(condition)?),
                    None => None,
                };
                self.locals.scopes.push(HashMap::new());
                let body = self.lower_statements(&statement.body);
                self.locals.scopes.pop();
                CompiledStatement::While {
                    condition,
                    body: body?,
                    span: statement.span.clone(),
                }
            }
            Statement::Break(span) => CompiledStatement::Break(span.clone()),
            Statement::Continue(span) => CompiledStatement::Continue(span.clone()),
            Statement::Try(ts) => {
                self.locals.scopes.push(HashMap::new());
                let catch_slot = ts
                    .catch_name
                    .as_ref()
                    .map(|name| self.locals.allocate(name.clone(), SparType::Error));
                let handler = self.lower_statements(&ts.handler)?;
                self.locals.scopes.pop();
                CompiledStatement::Try {
                    body: self.lower_statements(&ts.body)?,
                    catch_slot,
                    handler,
                    span: ts.span.clone(),
                }
            }
        })
    }

    fn lower_expression(&mut self, expression: &Expr) -> Result<CompiledExpression, SparError> {
        self.lower_expression_expected(expression, None)
    }

    fn lower_expression_expected(
        &mut self,
        expression: &Expr,
        expected: Option<&SparType>,
    ) -> Result<CompiledExpression, SparError> {
        let span = expression_span(expression);
        if let Expr::Unary {
            op: UnOp::Neg,
            operand,
            ..
        } = expression
        {
            if matches!(operand.as_ref(), Expr::Literal(Literal::UInt(value)) if *value == (1u64 << 63))
            {
                return Ok(CompiledExpression::Constant(
                    crate::ConfigValue::Int(i64::MIN),
                    span,
                ));
            }
            let literal = match operand.as_ref() {
                Expr::Literal(Literal::FixedInt(kind, value)) => Some((*kind, *value)),
                Expr::Literal(Literal::Int(value)) => match expected {
                    Some(SparType::Fixed(kind)) => Some((*kind, *value)),
                    _ => None,
                },
                _ => None,
            };
            if let Some((kind, magnitude)) = literal {
                if kind.permits_negation() && kind.is_integer() {
                    let value =
                        crate::numeric::FixedValue::from_integer(kind, -i128::from(magnitude))
                            .ok_or_else(|| SparError::TypeError {
                                message: format!(
                                    "integer literal is out of range for {}",
                                    kind.name()
                                ),
                                hint: None,
                                span: span.clone(),
                            })?;
                    return Ok(CompiledExpression::Constant(
                        crate::ConfigValue::Fixed(value),
                        span,
                    ));
                }
            }
        }
        Ok(match expression {
            Expr::Scope {
                statements, tail, ..
            } => {
                let slot_start = self.locals.names.len();
                self.locals.scopes.push(HashMap::new());
                let lowered = (|| {
                    let statements = self.lower_statements(statements)?;
                    let tail = tail
                        .as_ref()
                        .map(|tail| self.lower_expression_expected(tail, expected).map(Box::new))
                        .transpose()?;
                    Ok::<_, SparError>(CompiledExpression::Scope {
                        statements,
                        tail,
                        slot_start,
                        slot_end: self.locals.names.len(),
                        span,
                    })
                })();
                self.locals.scopes.pop();
                lowered?
            }
            Expr::Literal(value) => CompiledExpression::Constant(
                match value {
                    Literal::Int(value) if expected == Some(&SparType::UInt) && *value >= 0 => {
                        crate::ConfigValue::UInt(*value as u64)
                    }
                    Literal::Int(value) if matches!(expected, Some(SparType::Fixed(kind)) if kind.is_integer()) =>
                    {
                        let Some(SparType::Fixed(kind)) = expected else {
                            unreachable!()
                        };
                        let fixed =
                            crate::numeric::FixedValue::from_integer(*kind, i128::from(*value))
                                .ok_or_else(|| SparError::TypeError {
                                    message: format!(
                                        "integer literal is out of range for {}",
                                        kind.name()
                                    ),
                                    hint: None,
                                    span: span.clone(),
                                })?;
                        crate::ConfigValue::Fixed(fixed)
                    }
                    Literal::Float(value)
                        if expected == Some(&SparType::Fixed(crate::numeric::FixedKind::F32)) =>
                    {
                        crate::ConfigValue::Fixed(crate::numeric::FixedValue::from_float(*value))
                    }
                    Literal::Int(value) => crate::ConfigValue::Int(*value),
                    Literal::UInt(value) => crate::ConfigValue::UInt(*value),
                    Literal::FixedInt(kind, value) => {
                        let fixed =
                            crate::numeric::FixedValue::from_integer(*kind, i128::from(*value))
                                .ok_or_else(|| SparError::TypeError {
                                    message: format!(
                                        "integer literal is out of range for {}",
                                        kind.name()
                                    ),
                                    hint: None,
                                    span: span.clone(),
                                })?;
                        crate::ConfigValue::Fixed(fixed)
                    }
                    Literal::FixedFloat(value) => {
                        crate::ConfigValue::Fixed(crate::numeric::FixedValue::F32(*value))
                    }
                    Literal::Float(value) => crate::ConfigValue::Float(*value),
                    Literal::Bool(value) => crate::ConfigValue::Bool(*value),
                },
                span,
            ),
            Expr::String(string) => CompiledExpression::Interpolation(
                string
                    .parts
                    .iter()
                    .map(|part| match part {
                        StringPart::Literal(value) => {
                            Ok(CompiledStringPart::Literal(value.clone()))
                        }
                        StringPart::Expr(value) => Ok(CompiledStringPart::Expression(
                            self.lower_expression(value)?,
                        )),
                    })
                    .collect::<Result<Vec<_>, SparError>>()?,
                string.span.clone(),
            ),
            Expr::NamespaceRef(reference) => {
                if reference.segments.len() == 1 {
                    if let Some(slot) = self.locals.lookup(&reference.segments[0]) {
                        match self.locals.const_values.get(&slot) {
                            Some(value) => {
                                CompiledExpression::Constant(value.clone(), reference.span.clone())
                            }
                            None => CompiledExpression::Local(slot, reference.span.clone()),
                        }
                    } else if let Some(value) = self.locals.const_lookup(&reference.segments[0]) {
                        CompiledExpression::Constant(value, reference.span.clone())
                    } else if self
                        .locals
                        .symbols
                        .lookup_struct(&reference.segments)
                        .is_some()
                    {
                        CompiledExpression::ImportedValue {
                            module: self.context.module,
                            path: reference.segments.clone(),
                            span: reference.span.clone(),
                        }
                    } else {
                        let key = FunctionKey {
                            module: self.context.module,
                            group: None,
                            name: reference.segments[0].clone(),
                        };
                        if let Some(function) = self.context.functions.get(&key).copied() {
                            CompiledExpression::FunctionRef {
                                function,
                                span: reference.span.clone(),
                            }
                        } else {
                            CompiledExpression::Global(
                                reference.segments[0].clone(),
                                reference.span.clone(),
                            )
                        }
                    }
                } else if let Some(value) = self.locals.const_lookup(&reference.segments.join("::"))
                {
                    CompiledExpression::Constant(value, reference.span.clone())
                } else if reference.segments.len() == 2
                    && self
                        .locals
                        .symbols
                        .enums
                        .contains_key(&reference.segments[0])
                {
                    CompiledExpression::UnitVariant {
                        enum_name: reference.segments[0].clone(),
                        variant: reference.segments[1].clone(),
                        span: reference.span.clone(),
                    }
                } else if let Some(module) = self.context.imports.get(&reference.segments[0]) {
                    CompiledExpression::ImportedValue {
                        module: *module,
                        path: reference.segments[1..].to_vec(),
                        span: reference.span.clone(),
                    }
                } else {
                    CompiledExpression::Global(
                        reference.segments.join("::"),
                        reference.span.clone(),
                    )
                }
            }
            Expr::Closure {
                params,
                return_type,
                body,
                span,
            } => self.lower_closure(params, return_type.as_ref(), body, span, expected)?,
            Expr::Call {
                name, args, span, ..
            } if self.locals.symbols.enum_constructor(name).is_some() => {
                let (enum_name, variant, declared) = self
                    .locals
                    .symbols
                    .enum_constructor(name)
                    .expect("guarded by is_some");
                let mut fields = Vec::with_capacity(declared.len());
                for (field, ty) in &declared {
                    let Some(argument) = args.iter().find(|argument| argument.param_name == *field)
                    else {
                        return Err(internal_lowering("missing checked variant field", span));
                    };
                    fields.push((
                        field.clone(),
                        self.lower_expression_expected(&argument.value, Some(ty))?,
                    ));
                }
                CompiledExpression::Variant {
                    enum_name,
                    variant,
                    fields,
                    span: span.clone(),
                }
            }
            Expr::Call {
                name,
                type_arguments,
                args,
                span,
                ..
            } => {
                let return_type = self
                    .locals
                    .expression_type(expression)
                    .or_else(|| expected.cloned());
                self.lower_call(name, type_arguments, args, span, return_type)?
            }
            Expr::FnCall(call) if self.locals.symbols.enum_constructor(&call.name).is_some() => {
                let (enum_name, variant, declared) = self
                    .locals
                    .symbols
                    .enum_constructor(&call.name)
                    .expect("guarded by is_some");
                let mut fields = Vec::with_capacity(declared.len());
                for (name, ty) in &declared {
                    let argument = call
                        .args
                        .iter()
                        .find(|argument| argument.param_name == *name);
                    let Some(argument) = argument else {
                        return Err(internal_lowering(
                            "missing checked variant field",
                            &call.span,
                        ));
                    };
                    fields.push((
                        name.clone(),
                        self.lower_expression_expected(&argument.value, Some(ty))?,
                    ));
                }
                CompiledExpression::Variant {
                    enum_name,
                    variant,
                    fields,
                    span: call.span.clone(),
                }
            }
            Expr::FnCall(call) => {
                let return_type = self
                    .locals
                    .expression_type(expression)
                    .or_else(|| expected.cloned());
                self.lower_call(&call.name, &[], &call.args, &call.span, return_type)?
            }
            Expr::StructuredPipe { input, stage, span } => {
                match stage.as_ref() {
                    Expr::FnCall(call) => {
                        let mut arguments = Vec::with_capacity(call.args.len() + 1);
                        arguments.push(self.lower_expression(input)?);
                        // Closures with untyped parameters get them from the
                        // stage signature instantiated for the piped input.
                        let inferred = if call
                            .args
                            .iter()
                            .any(|argument| is_untyped_closure(&argument.value))
                        {
                            crate::typechecker::pipe_stage_parameters_with_locals(
                                input,
                                stage,
                                self.locals.symbols,
                                &self.locals.visible_types(),
                            )
                        } else {
                            None
                        };
                        for (index, argument) in call.args.iter().enumerate() {
                            let expected = inferred
                                .as_ref()
                                .and_then(|parameters| parameters.get(index + 1))
                                .map(|(_, ty)| ty);
                            arguments
                                .push(self.lower_expression_expected(&argument.value, expected)?);
                        }
                        let callee = if let Some(slot) = self.locals.lookup(&call.name) {
                            CompiledExpression::Local(slot, call.span.clone())
                        } else {
                            let key = FunctionKey {
                                module: self.context.module,
                                group: None,
                                name: call.name.clone(),
                            };
                            if let Some(function) = self.context.functions.get(&key).copied() {
                                CompiledExpression::FunctionRef {
                                    function,
                                    span: call.span.clone(),
                                }
                            } else if matches!(
                                self.locals.symbols.lookup_global(&call.name),
                                Some(crate::resolver::GlobalEntry::Var {
                                    ty: SparType::Function { .. },
                                    ..
                                })
                            ) {
                                CompiledExpression::Global(call.name.clone(), call.span.clone())
                            } else {
                                return Err(internal_lowering(
                                    "structured pipe stage is not a checked callable",
                                    span,
                                ));
                            }
                        };
                        CompiledExpression::Invoke {
                            callee: Box::new(callee),
                            arguments,
                            pipeline: true,
                            span: span.clone(),
                        }
                    }
                    Expr::Call {
                        name,
                        type_arguments,
                        args,
                        span: call_span,
                        ..
                    } => {
                        let visible_types = self.locals.visible_types();
                        let parameters = if let Some(parameters) =
                            crate::typechecker::pipe_stage_parameters_with_locals(
                                input,
                                stage,
                                self.locals.symbols,
                                &visible_types,
                            ) {
                            parameters
                        } else if let Some((_, SparType::Function { params, .. })) =
                            self.locals.lookup_typed(name)
                        {
                            params
                                .into_iter()
                                .map(|parameter| (parameter.name, parameter.ty))
                                .collect()
                        } else if let Some(crate::resolver::GlobalEntry::Var {
                            ty: SparType::Function { params, .. },
                            ..
                        }) = self.locals.symbols.lookup_global(name)
                        {
                            params
                                .iter()
                                .map(|parameter| (parameter.name.clone(), parameter.ty.clone()))
                                .collect()
                        } else {
                            return Err(internal_lowering(
                                "structured pipe named stage has no checked callable signature",
                                span,
                            ));
                        };
                        let implicit = parameters.first().ok_or_else(|| {
                            internal_lowering("pipeline stage has no checked input parameter", span)
                        })?;
                        let mut injected = Vec::with_capacity(args.len() + 1);
                        injected.push(crate::ast::CallArg {
                            param_name: implicit.0.clone(),
                            param_name_span: span.clone(),
                            value: input.as_ref().clone(),
                            span: span.clone(),
                        });
                        injected.extend(args.iter().cloned());
                        if args.iter().any(|arg| is_untyped_closure(&arg.value)) {
                            for arg in injected.iter_mut() {
                                if is_untyped_closure(&arg.value) {
                                    if let Some((_, SparType::Function { params, .. })) = parameters
                                        .iter()
                                        .find(|(parameter, _)| parameter == &arg.param_name)
                                    {
                                        annotate_closure_parameters(&mut arg.value, params);
                                    }
                                }
                            }
                        }
                        let return_type = self.locals.expression_type(expression);
                        let mut lowered = self.lower_call(
                            name,
                            type_arguments,
                            &injected,
                            call_span,
                            return_type,
                        )?;
                        if let CompiledExpression::Invoke { pipeline, .. } = &mut lowered {
                            *pipeline = true;
                        }
                        lowered
                    }
                    Expr::NamespaceRef(reference)
                        if (self
                            .locals
                            .symbols
                            .overloads
                            .contains_key(&reference.segments.join("::"))
                            || self
                                .locals
                                .symbols
                                .imported_functions
                                .contains_key(&reference.segments.join("::"))
                            || matches!(reference.segments.as_slice(), [group, function]
                                if self.locals.symbols.function_groups.get(group)
                                    .is_some_and(|entry| entry.functions.contains_key(function))))
                            && (reference.segments.len() != 1
                                || self.locals.lookup(&reference.segments[0]).is_none()) =>
                    {
                        let name = reference.segments.join("::");
                        let parameters = crate::typechecker::pipe_stage_parameters_with_locals(
                            input,
                            stage,
                            self.locals.symbols,
                            &self.locals.visible_types(),
                        )
                        .ok_or_else(|| {
                            internal_lowering("named pipe stage has no selected signature", span)
                        })?;
                        let first = parameters.first().ok_or_else(|| {
                            internal_lowering("pipeline stage has no checked input parameter", span)
                        })?;
                        let injected = [crate::ast::CallArg {
                            param_name: first.0.clone(),
                            param_name_span: span.clone(),
                            value: input.as_ref().clone(),
                            span: span.clone(),
                        }];
                        self.lower_call(
                            &name,
                            &[],
                            &injected,
                            &reference.span,
                            self.locals.expression_type(expression),
                        )?
                    }
                    _ => CompiledExpression::Invoke {
                        callee: Box::new(self.lower_expression(stage)?),
                        arguments: vec![self.lower_expression(input)?],
                        pipeline: true,
                        span: span.clone(),
                    },
                }
            }
            Expr::BinaryOp(binary) => {
                let left_type = self.locals.expression_type(&binary.lhs).ok_or_else(|| {
                    internal_lowering("missing checked operand type", &binary.span)
                })?;
                let is_dynamic =
                    |ty: &SparType| matches!(ty, SparType::Named(name) if name == "Record");
                let dynamic_equality = matches!(
                    binary.op,
                    BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Gt | BinOp::LtEq | BinOp::GtEq
                ) && (is_dynamic(&left_type)
                    || self
                        .locals
                        .expression_type(&binary.rhs)
                        .is_some_and(|ty| is_dynamic(&ty)));
                let structural_equality = matches!(binary.op, BinOp::Eq | BinOp::NotEq)
                    && !matches!(
                        left_type,
                        SparType::Int
                            | SparType::UInt
                            | SparType::Fixed(_)
                            | SparType::Float
                            | SparType::Str
                            | SparType::Bool
                    );
                CompiledExpression::Operation {
                    operation: if dynamic_equality || structural_equality {
                        match binary.op {
                            BinOp::Eq => TypedOperation::DynamicEq,
                            BinOp::NotEq => TypedOperation::DynamicNotEq,
                            BinOp::Lt => TypedOperation::DynamicLt,
                            BinOp::Gt => TypedOperation::DynamicGt,
                            BinOp::LtEq => TypedOperation::DynamicLtEq,
                            _ => TypedOperation::DynamicGtEq,
                        }
                    } else {
                        typed_binary(&binary.op, &left_type).ok_or_else(|| {
                            internal_lowering("unsupported checked operation", &binary.span)
                        })?
                    },
                    operands: vec![
                        self.lower_expression(&binary.lhs)?,
                        self.lower_expression(&binary.rhs)?,
                    ],
                    span: binary.span.clone(),
                }
            }
            Expr::Unary { op, operand, span } => {
                let operand_type = self
                    .locals
                    .expression_type(operand)
                    .ok_or_else(|| internal_lowering("missing checked operand type", span))?;
                CompiledExpression::Operation {
                    operation: typed_unary(op, &operand_type)
                        .ok_or_else(|| internal_lowering("unsupported checked operation", span))?,
                    operands: vec![self.lower_expression(operand)?],
                    span: span.clone(),
                }
            }
            Expr::Await { value, span } => CompiledExpression::Await {
                promise: Box::new(self.lower_expression(value)?),
                span: span.clone(),
            },
            Expr::Cast {
                value,
                target,
                fallible,
                span,
            } => CompiledExpression::CheckedCast {
                target: target.clone(),
                fallible: *fallible,
                value: Box::new(self.lower_expression(value)?),
                span: span.clone(),
            },
            Expr::List(items, span) => {
                let element_type = match expected {
                    Some(SparType::List(element) | SparType::FixedList { element, .. }) => {
                        Some(element.as_ref())
                    }
                    _ => None,
                };
                CompiledExpression::List(
                    items
                        .iter()
                        .map(|item| self.lower_expression_expected(item, element_type))
                        .collect::<Result<Vec<_>, _>>()?,
                    span.clone(),
                )
            }
            Expr::Tuple(items, span) => {
                let expected_items = match expected {
                    Some(SparType::Tuple(items)) => Some(items),
                    _ => None,
                };
                CompiledExpression::List(
                    items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| {
                            self.lower_expression_expected(
                                item,
                                expected_items.and_then(|items| items.get(index)),
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    span.clone(),
                )
            }
            Expr::Grouped(inner, _) => self.lower_expression_expected(inner, expected)?,
            Expr::TupleField {
                base, index, span, ..
            } => CompiledExpression::Index {
                source: Box::new(self.lower_expression(base)?),
                index: Box::new(CompiledExpression::Constant(
                    crate::ConfigValue::Int(*index as i64),
                    span.clone(),
                )),
                span: span.clone(),
            },
            Expr::Index {
                source,
                index,
                span,
            } => CompiledExpression::Index {
                source: Box::new(self.lower_expression(source)?),
                index: Box::new(self.lower_expression(index)?),
                span: span.clone(),
            },
            Expr::MethodCall {
                receiver,
                method,
                type_arguments,
                args,
                span,
                ..
            } => {
                let (owner, is_static) = if let Expr::NamespaceRef(reference) = receiver.as_ref() {
                    if reference.segments.len() == 1
                        && self
                            .locals
                            .symbols
                            .lookup_struct(&reference.segments)
                            .is_some()
                    {
                        (reference.segments[0].clone(), true)
                    } else {
                        let ty = self.locals.expression_type(receiver).ok_or_else(|| {
                            internal_lowering("missing checked method receiver type", span)
                        })?;
                        (
                            method_owner_name(&ty).ok_or_else(|| {
                                internal_lowering("unsupported method receiver type", span)
                            })?,
                            false,
                        )
                    }
                } else {
                    let ty = self.locals.expression_type(receiver).ok_or_else(|| {
                        internal_lowering("missing checked method receiver type", span)
                    })?;
                    (
                        method_owner_name(&ty).ok_or_else(|| {
                            internal_lowering("unsupported method receiver type", span)
                        })?,
                        false,
                    )
                };
                let bound = if self
                    .generic_parameters
                    .iter()
                    .any(|parameter| parameter.name == owner)
                {
                    crate::typechecker::bound_method_entry(
                        self.locals.symbols,
                        &self.generic_parameters,
                        &owner,
                        method,
                        span,
                    )?
                } else {
                    None
                };
                let entry = bound
                    .as_ref()
                    .map(|(_, entry)| entry)
                    .or_else(|| self.locals.symbols.lookup_method(&owner, method))
                    .ok_or_else(|| internal_lowering("missing checked method metadata", span))?;
                if is_static == entry.has_receiver {
                    return Err(internal_lowering(
                        "checked method receiver/static mismatch",
                        span,
                    ));
                }
                let target = if let Some((trait_name, _)) = &bound {
                    CompiledMethodTarget::Bound {
                        parameter: owner.clone(),
                        trait_name: trait_name.clone(),
                        method: method.clone(),
                    }
                } else if let Some(native_method) = entry.native_method {
                    CompiledMethodTarget::Native(native_method)
                } else {
                    let imported = self
                        .locals
                        .symbols
                        .imported_method_targets
                        .get(&format!("{owner}::{method}"));
                    let (module, compiled_owner) = if let Some((alias, provider_owner)) = imported {
                        (
                            *self.context.imports.get(alias).ok_or_else(|| {
                                internal_lowering("missing imported method module", span)
                            })?,
                            provider_owner.as_str(),
                        )
                    } else {
                        (self.context.module, owner.as_str())
                    };
                    let key = FunctionKey {
                        module,
                        group: Some(format!("impl:{compiled_owner}")),
                        name: method.clone(),
                    };
                    let function = self.context.functions.get(&key).copied().ok_or_else(|| {
                        internal_lowering("missing compiled method function", span)
                    })?;
                    CompiledMethodTarget::Function(function)
                };
                let parameter_types = if entry.has_receiver {
                    &entry.function.params[1..]
                } else {
                    &entry.function.params[..]
                };
                let mut substitution = TypeSubstitution::new();
                if entry.has_receiver {
                    let receiver_type = self.locals.expression_type(receiver).ok_or_else(|| {
                        internal_lowering("missing checked method receiver type", span)
                    })?;
                    let (_, expected_receiver) =
                        entry.function.params.first().ok_or_else(|| {
                            internal_lowering("method receiver metadata is missing", span)
                        })?;
                    let receiver_type = match receiver_type {
                        SparType::FixedList { element, .. } => SparType::List(element),
                        other => other,
                    };
                    unify_generic(expected_receiver, &receiver_type, &mut substitution, span)?;
                }
                let mut arguments = Vec::with_capacity(parameter_types.len());
                for (parameter_name, expected) in parameter_types {
                    if let Some(argument) = args
                        .iter()
                        .find(|argument| &argument.param_name == parameter_name)
                    {
                        let expected = substitute_type(expected, &substitution);
                        arguments.push(
                            self.lower_expression_expected(&argument.value, Some(&expected))?,
                        );
                    } else {
                        arguments.push(CompiledExpression::DefaultArgument(span.clone()));
                    }
                }
                let (receiver_expr, receiver_lvalue) = if entry.has_receiver {
                    let lvalue = if entry.receiver_mutable {
                        Some(self.mutable_receiver_target(receiver).ok_or_else(|| {
                            internal_lowering(
                                "mutable method receiver must be a mutable binding or field path",
                                span,
                            )
                        })?)
                    } else {
                        None
                    };
                    (Some(Box::new(self.lower_expression(receiver)?)), lvalue)
                } else {
                    (None, None)
                };
                CompiledExpression::MethodCall {
                    target,
                    receiver: receiver_expr,
                    receiver_lvalue,
                    arguments,
                    evaluation_order: (0..usize::from(entry.has_receiver))
                        .chain(args.iter().filter_map(|argument| {
                            parameter_types
                                .iter()
                                .position(|(name, _)| name == &argument.param_name)
                                .map(|index| index + usize::from(entry.has_receiver))
                        }))
                        .collect(),
                    mutates_receiver: entry.receiver_mutable,
                    return_type: if entry.owner == "Any" && method == "is" {
                        type_arguments.first().cloned()
                    } else {
                        self.locals
                            .expression_type(expression)
                            .or_else(|| expected.cloned())
                    },
                    span: span.clone(),
                }
            }
            Expr::FieldAccess {
                base, field, span, ..
            } => CompiledExpression::Field {
                base: Box::new(self.lower_expression(base)?),
                field: field.clone(),
                span: span.clone(),
            },
            Expr::Comprehension {
                var_name,
                source,
                body,
                span,
                ..
            } => {
                let source_type = self.locals.expression_type(source);
                let Some(
                    SparType::List(element_type)
                    | SparType::FixedList {
                        element: element_type,
                        ..
                    },
                ) = source_type
                else {
                    return Err(internal_lowering(
                        "missing checked comprehension type",
                        span,
                    ));
                };
                let source = Box::new(self.lower_expression(source)?);
                self.locals.scopes.push(HashMap::new());
                let binding = self.locals.allocate(var_name.clone(), *element_type);
                let body_expected = match expected {
                    Some(SparType::List(element)) => Some(element.as_ref()),
                    _ => None,
                };
                let body = self.lower_expression_expected(body, body_expected);
                self.locals.scopes.pop();
                CompiledExpression::Comprehension {
                    binding,
                    source,
                    body: Box::new(body?),
                    span: span.clone(),
                }
            }
            Expr::Match {
                scrutinee,
                arms,
                span,
            } => {
                let scrutinee_type = self.locals.expression_type(scrutinee);
                let scrutinee = Box::new(self.lower_expression(scrutinee)?);
                let mut compiled_arms = Vec::new();
                for arm in arms {
                    self.locals.scopes.push(HashMap::new());
                    let pattern = self.lower_match_pattern(&arm.pattern, scrutinee_type.as_ref());
                    let guard = arm
                        .guard
                        .as_ref()
                        .map(|guard| self.lower_expression(guard))
                        .transpose()?;
                    let body = self.lower_expression_expected(&arm.body, expected);
                    self.locals.scopes.pop();
                    compiled_arms.push(CompiledMatchArm {
                        pattern,
                        guard,
                        body: body?,
                    });
                }
                CompiledExpression::Match {
                    scrutinee,
                    arms: compiled_arms,
                    span: span.clone(),
                }
            }
            Expr::Object(items, span) => match expected {
                Some(SparType::Applied { name, arguments })
                    if name == "Map" && arguments.len() == 2 =>
                {
                    CompiledExpression::Map(
                        self.lower_object_items(items, Some(&arguments[0]), Some(&arguments[1]))?,
                        span.clone(),
                    )
                }
                _ => CompiledExpression::Object(
                    self.lower_object_items(items, None, None)?,
                    span.clone(),
                ),
            },
            Expr::Shell(shell)
                if shell.statements.is_empty()
                    && !shell
                        .steps
                        .iter()
                        .any(|(_, step)| matches!(step, ShellStep::MixedPipeline(_))) =>
            {
                CompiledExpression::Shell(self.lower_shell(shell)?)
            }
            Expr::Shell(shell) if shell.statements.is_empty() => {
                CompiledExpression::MixedShell(self.lower_shell(shell)?)
            }
            Expr::Shell(shell) => CompiledExpression::ShellProgram {
                body: self.lower_block(&shell.statements)?,
                span: shell.span.clone(),
            },
            Expr::ExecShell(shell) => CompiledExpression::ExecShell(self.lower_shell(shell)?),
            Expr::CommandSubstitution(shell) => {
                CompiledExpression::CommandSubstitution(self.lower_shell(shell)?)
            }
        })
    }

    fn lower_shell(&mut self, shell: &ShellExpr) -> Result<CompiledShellExpr, SparError> {
        Ok(CompiledShellExpr {
            run_now: shell.run_now,
            steps: shell
                .steps
                .iter()
                .map(|(join, step)| {
                    Ok((
                        join.clone(),
                        match step {
                            ShellStep::Command(command) => CompiledShellStep::Command(Box::new(
                                self.lower_shell_command(command)?,
                            )),
                            ShellStep::Pipeline(commands) => CompiledShellStep::Pipeline(
                                commands
                                    .iter()
                                    .map(|command| self.lower_shell_command(command))
                                    .collect::<Result<Vec<_>, SparError>>()?,
                            ),
                            ShellStep::MixedPipeline(pipeline) => CompiledShellStep::MixedPipeline(
                                Box::new(self.lower_mixed_shell_pipeline(pipeline)?),
                            ),
                        },
                    ))
                })
                .collect::<Result<Vec<_>, SparError>>()?,
            span: shell.span.clone(),
        })
    }

    fn lower_mixed_shell_pipeline(
        &mut self,
        pipeline: &crate::ast::ShellMixedPipeline,
    ) -> Result<CompiledShellMixedPipeline, SparError> {
        let input = pipeline
            .input
            .iter()
            .map(|command| self.lower_shell_command(command))
            .collect::<Result<Vec<_>, _>>()?;
        let output = pipeline
            .output
            .iter()
            .map(|command| self.lower_shell_command(command))
            .collect::<Result<Vec<_>, _>>()?;

        let mut current_type = mixed_decoder_stream_type(&pipeline.decoder);
        let mut stages = Vec::with_capacity(pipeline.stages.len());
        for (index, stage) in pipeline.stages.iter().enumerate() {
            self.locals.scopes.push(HashMap::new());
            let temp_name = format!("__sparMixedInput{index}");
            let input_slot = self
                .locals
                .allocate(temp_name.clone(), current_type.clone());
            let input_expr = Expr::NamespaceRef(crate::ast::NamespaceRef {
                segments: vec![temp_name],
                span: pipeline.decoder.span.clone(),
            });
            let expression = Expr::StructuredPipe {
                input: Box::new(input_expr),
                stage: Box::new(stage.clone()),
                span: stage
                    .span()
                    .cloned()
                    .unwrap_or_else(|| pipeline.span.clone()),
            };
            let next_type = self.locals.expression_type(&expression).ok_or_else(|| {
                internal_lowering(
                    "missing checked type for mixed structured pipeline stage",
                    &pipeline.span,
                )
            })?;
            let compiled = self.lower_expression(&expression);
            self.locals.scopes.pop();
            stages.push(CompiledShellStructuredStage {
                input_slot,
                expression: compiled?,
                span: stage
                    .span()
                    .cloned()
                    .unwrap_or_else(|| pipeline.span.clone()),
            });
            current_type = next_type;
        }

        let decoder = CompiledShellDecodeStage {
            namespace: pipeline.decoder.decoder.namespace,
            name: pipeline.decoder.decoder.name.clone(),
            args: pipeline
                .decoder
                .args
                .iter()
                .map(|arg| {
                    Ok(CompiledDecoderArg {
                        name: arg.name.clone(),
                        value: self.lower_expression(&arg.value)?,
                        span: arg.span.clone(),
                    })
                })
                .collect::<Result<Vec<_>, SparError>>()?,
            span: pipeline.decoder.span.clone(),
        };

        Ok(CompiledShellMixedPipeline {
            input,
            decoder,
            stages,
            encoder_format: pipeline
                .encoder
                .as_ref()
                .map(|encoder| encoder.format.clone()),
            encoder_span: pipeline.encoder.as_ref().map_or_else(
                || pipeline.decoder.span.clone(),
                |encoder| encoder.span.clone(),
            ),
            encoder_redirect: pipeline
                .encoder_redirect
                .as_ref()
                .map(|redirect| self.lower_shell_redirect(redirect))
                .transpose()?,
            output,
            span: pipeline.span.clone(),
        })
    }

    fn lower_shell_command(
        &mut self,
        command: &ShellCommandExpr,
    ) -> Result<CompiledShellCommand, SparError> {
        Ok(CompiledShellCommand {
            environment: command
                .environment
                .iter()
                .map(|entry| Ok((entry.name.clone(), self.lower_shell_word(&entry.value)?)))
                .collect::<Result<Vec<_>, SparError>>()?,
            program: self.lower_shell_word(&command.program)?,
            args: command
                .args
                .iter()
                .map(|word| self.lower_shell_word(word))
                .collect::<Result<Vec<_>, SparError>>()?,
            stdin: command
                .stdin
                .as_ref()
                .map(|redirect| self.lower_shell_redirect(redirect))
                .transpose()?,
            stdout: command
                .stdout
                .as_ref()
                .map(|redirect| self.lower_shell_redirect(redirect))
                .transpose()?,
            stderr: command
                .stderr
                .as_ref()
                .map(|redirect| self.lower_shell_redirect(redirect))
                .transpose()?,
            redirections: command
                .redirections
                .iter()
                .map(|redirect| {
                    Ok(crate::compiled::CompiledShellFdRedirect {
                        fd: redirect.fd,
                        target: match &redirect.target {
                            ShellFdRedirectTarget::File(file) => {
                                crate::compiled::CompiledShellFdRedirectTarget::File(
                                    self.lower_shell_redirect(file)?,
                                )
                            }
                            ShellFdRedirectTarget::Duplicate(fd) => {
                                crate::compiled::CompiledShellFdRedirectTarget::Duplicate(*fd)
                            }
                        },
                    })
                })
                .collect::<Result<Vec<_>, SparError>>()?,
            background: command.background,
        })
    }

    fn lower_shell_redirect(
        &mut self,
        redirect: &ShellRedirect,
    ) -> Result<CompiledShellRedirect, SparError> {
        Ok(CompiledShellRedirect {
            target: self.lower_shell_word(&redirect.target)?,
            mode: redirect.mode.clone(),
        })
    }

    fn lower_shell_word(&mut self, word: &ShellWord) -> Result<CompiledShellWord, SparError> {
        Ok(CompiledShellWord {
            parts: word
                .parts
                .iter()
                .map(|part| match part {
                    ShellWordPart::Literal(value) => {
                        Ok(CompiledShellWordPart::Literal(value.clone()))
                    }
                    ShellWordPart::Expr(expression) => Ok(CompiledShellWordPart::Expression(
                        self.lower_expression(expression)?,
                    )),
                    ShellWordPart::Environment(name) => {
                        Ok(CompiledShellWordPart::Environment(name.clone()))
                    }
                    ShellWordPart::CommandSubstitution(shell) => Ok(
                        CompiledShellWordPart::CommandSubstitution(self.lower_shell(shell)?),
                    ),
                })
                .collect::<Result<Vec<_>, SparError>>()?,
            span: word.span.clone(),
            glob: word.glob,
        })
    }

    fn lower_closure(
        &mut self,
        params: &[crate::ast::ClosureParam],
        explicit_return: Option<&SparType>,
        body: &crate::ast::ClosureBody,
        span: &Span,
        expected: Option<&SparType>,
    ) -> Result<CompiledExpression, SparError> {
        let expected_signature = match expected {
            Some(SparType::Function {
                params,
                return_type,
            }) => Some((params.as_slice(), return_type.as_ref())),
            _ => None,
        };
        let captures = self.locals.visible_bindings();
        let mut nested = FunctionLowerer {
            constructor_stack: self.constructor_stack.clone(),
            locals: LocalAllocator::new_with_parameters(
                self.locals.symbols,
                &self.generic_parameters,
            ),
            context: self.context,
            generic_parameters: self.generic_parameters.clone(),
            return_type: explicit_return
                .cloned()
                .or_else(|| expected_signature.map(|(_, ret)| ret.clone()))
                .unwrap_or(SparType::Void),
        };
        nested.locals.self_type = self.locals.self_type.clone();
        let mut compiled_captures = Vec::with_capacity(captures.len());
        for (name, source_slot, ty) in captures {
            let target_slot = nested.locals.allocate(name, ty);
            compiled_captures.push((
                target_slot,
                CompiledExpression::Local(source_slot, span.clone()),
            ));
        }
        let mut parameter_slots = Vec::with_capacity(params.len());
        for (index, param) in params.iter().enumerate() {
            let ty = param
                .ty
                .clone()
                .or_else(|| {
                    expected_signature
                        .and_then(|(types, _)| types.get(index).map(|param| param.ty.clone()))
                })
                .ok_or_else(|| {
                    internal_lowering("missing checked closure parameter type", &param.span)
                })?;
            parameter_slots.push(nested.locals.allocate(param.name.clone(), ty));
        }
        let compiled_body = match body {
            crate::ast::ClosureBody::Expr(value) => {
                let expected_return = nested.return_type.clone();
                vec![CompiledStatement::Return(
                    Some(nested.lower_expression_expected(value, Some(&expected_return))?),
                    span.clone(),
                )]
            }
            crate::ast::ClosureBody::Block(body) => nested.lower_statements(&body.stmts)?,
        };
        Ok(CompiledExpression::Closure {
            captures: compiled_captures,
            parameter_slots,
            slot_count: nested.locals.names.len(),
            body: compiled_body,
            module: self.context.module,
            span: span.clone(),
        })
    }

    fn mutable_receiver_target(&self, receiver: &Expr) -> Option<CompiledLValue> {
        match receiver {
            Expr::NamespaceRef(reference) if reference.segments.len() == 1 => {
                let name = &reference.segments[0];
                if let Some(slot) = self.locals.lookup(name) {
                    Some(CompiledLValue::Local(slot))
                } else {
                    Some(CompiledLValue::Global(name.clone()))
                }
            }
            Expr::FieldAccess { base, field, .. } => Some(CompiledLValue::Field {
                base: Box::new(self.mutable_receiver_target(base)?),
                field: field.clone(),
            }),
            _ => None,
        }
    }

    fn lower_call(
        &mut self,
        name: &str,
        type_arguments: &[SparType],
        arguments: &[crate::ast::CallArg],
        span: &Span,
        return_type: Option<SparType>,
    ) -> Result<CompiledExpression, SparError> {
        let bound_name = if name == "Self" || name.starts_with("Self::") {
            let owner = self
                .context
                .self_type
                .ok_or_else(|| internal_lowering("Self call has no checked impl target", span))?;
            let owner_name = method_owner_name(owner)
                .ok_or_else(|| internal_lowering("Self requires nominal impl target", span))?;
            Some(name.strip_prefix("Self::").map_or_else(
                || owner_name.clone(),
                |method| format!("{owner_name}::{method}"),
            ))
        } else {
            None
        };
        let bound_type_arguments = if name == "Self" && type_arguments.is_empty() {
            match self.context.self_type {
                Some(SparType::Applied { arguments, .. }) => Some(arguments.clone()),
                _ => None,
            }
        } else {
            None
        };
        let name = bound_name.as_deref().unwrap_or(name);
        let type_arguments = bound_type_arguments.as_deref().unwrap_or(type_arguments);
        let return_type = return_type.map(|ty| {
            self.context.self_type.map_or_else(
                || ty.clone(),
                |owner| crate::typechecker::replace_trait_self(&ty, owner),
            )
        });
        if !name.contains("::") {
            if let Some((slot, SparType::Function { params, .. })) = self.locals.lookup_typed(name)
            {
                let mut ordered = Vec::with_capacity(params.len());
                for (index, parameter) in params.iter().enumerate() {
                    let argument = arguments
                        .iter()
                        .find(|argument| argument.param_name == parameter.name)
                        .or_else(|| {
                            (parameter.name == format!("arg{index}"))
                                .then(|| arguments.get(index))
                                .flatten()
                        })
                        .ok_or_else(|| {
                            internal_lowering(
                                &format!(
                                    "callable '{name}' is missing checked argument '{}'",
                                    parameter.name
                                ),
                                span,
                            )
                        })?;
                    ordered.push(
                        self.lower_expression_expected(&argument.value, Some(&parameter.ty))?,
                    );
                }
                return Ok(CompiledExpression::Invoke {
                    callee: Box::new(CompiledExpression::Local(slot, span.clone())),
                    arguments: ordered,
                    pipeline: false,
                    span: span.clone(),
                });
            }
            if let Some(crate::resolver::GlobalEntry::Var {
                ty: SparType::Function { params, .. },
                ..
            }) = self.locals.symbols.lookup_global(name)
            {
                let mut ordered = Vec::with_capacity(params.len());
                for (index, parameter) in params.iter().enumerate() {
                    let argument = arguments
                        .iter()
                        .find(|argument| argument.param_name == parameter.name)
                        .or_else(|| {
                            (parameter.name == format!("arg{index}"))
                                .then(|| arguments.get(index))
                                .flatten()
                        })
                        .ok_or_else(|| {
                            internal_lowering(
                                &format!(
                                    "callable '{name}' is missing checked argument '{}'",
                                    parameter.name
                                ),
                                span,
                            )
                        })?;
                    ordered.push(
                        self.lower_expression_expected(&argument.value, Some(&parameter.ty))?,
                    );
                }
                return Ok(CompiledExpression::Invoke {
                    callee: Box::new(CompiledExpression::Global(name.to_string(), span.clone())),
                    arguments: ordered,
                    pipeline: false,
                    span: span.clone(),
                });
            }
        }
        {
            let path = vec![name.to_string()];
            if self.locals.symbols.lookup_struct(&path).is_some() {
                let owner = return_type
                    .clone()
                    .unwrap_or_else(|| SparType::Named(name.to_string()));
                let (_, fields) =
                    crate::typechecker::TypeChecker::fields_for_type(&owner, self.locals.symbols)
                        .ok_or_else(|| internal_lowering("missing struct fields", span))?;
                if let Some((method_name, constructor)) = self.locals.symbols.constructor_for(name)
                {
                    let key = if let Some((alias, original_owner)) = self
                        .locals
                        .symbols
                        .imported_method_targets
                        .get(&format!("{name}::{method_name}"))
                    {
                        FunctionKey {
                            module: *self.context.imports.get(alias).ok_or_else(|| {
                                internal_lowering("missing constructor import module", span)
                            })?,
                            group: Some(format!("impl:{original_owner}")),
                            name: method_name.to_string(),
                        }
                    } else {
                        FunctionKey {
                            module: self.context.module,
                            group: Some(format!("impl:{name}")),
                            name: method_name.to_string(),
                        }
                    };
                    let function = *self.context.functions.get(&key).ok_or_else(|| {
                        internal_lowering("missing compiled constructor method", span)
                    })?;
                    let parameters = constructor
                        .function
                        .params
                        .iter()
                        .skip(1)
                        .collect::<Vec<_>>();
                    let mut compiled_arguments = Vec::with_capacity(parameters.len());
                    for (parameter, ty) in &parameters {
                        compiled_arguments.push(
                            if let Some(argument) = arguments
                                .iter()
                                .find(|argument| argument.param_name == *parameter)
                            {
                                self.lower_expression_expected(&argument.value, Some(ty))?
                            } else {
                                CompiledExpression::DefaultArgument(span.clone())
                            },
                        );
                    }
                    let evaluation_order = arguments
                        .iter()
                        .filter_map(|argument| {
                            parameters
                                .iter()
                                .position(|(parameter, _)| *parameter == argument.param_name)
                        })
                        .collect();
                    let mut defaults = Vec::new();
                    let mut required_fields = Vec::new();
                    for field in fields {
                        if let Some(default) = &field.default {
                            let expected = crate::typechecker::TypeChecker::field_type(
                                &owner,
                                &field.name,
                                self.locals.symbols,
                            );
                            let mut default_lowerer = FunctionLowerer {
                                constructor_stack: self.constructor_stack.clone(),
                                locals: LocalAllocator::new_with_parameters(
                                    self.locals.symbols,
                                    &self.generic_parameters,
                                ),
                                context: LoweringContext {
                                    module: key.module,
                                    ..self.context
                                },
                                return_type: SparType::Void,
                                generic_parameters: self.generic_parameters.clone(),
                            };
                            default_lowerer.locals.names = self.locals.names.clone();
                            default_lowerer.locals.types = self.locals.types.clone();
                            let value = default_lowerer
                                .lower_expression_expected(default, expected.as_ref())?;
                            self.locals.names = default_lowerer.locals.names;
                            self.locals.types = default_lowerer.locals.types;
                            defaults.push((field.name, value));
                        } else {
                            required_fields.push(field.name);
                        }
                    }
                    return Ok(CompiledExpression::ConstructorCall {
                        name: name.to_string(),
                        type_arguments: match &owner {
                            SparType::Applied { arguments, .. } => arguments.clone(),
                            _ => type_arguments.to_vec(),
                        },
                        function,
                        arguments: compiled_arguments,
                        evaluation_order,
                        defaults_module: key.module,
                        defaults,
                        required_fields,
                        span: span.clone(),
                    });
                }
                let mut values = Vec::new();
                for field in fields {
                    let expected = crate::typechecker::TypeChecker::field_type(
                        &owner,
                        &field.name,
                        self.locals.symbols,
                    );
                    let value = if let Some(argument) = arguments
                        .iter()
                        .find(|argument| argument.param_name == field.name)
                    {
                        self.lower_expression_expected(&argument.value, expected.as_ref())?
                    } else if let Some(default) = &field.default {
                        // Defaults resolve in module scope, never the constructor caller's locals.
                        if self.constructor_stack.iter().any(|owner| owner == name) {
                            return Err(internal_lowering(
                                "recursive struct defaults require an explicit optional boundary",
                                span,
                            ));
                        }
                        let mut stack = self.constructor_stack.clone();
                        stack.push(name.to_string());
                        let mut defaults = FunctionLowerer {
                            constructor_stack: stack,
                            locals: LocalAllocator::new_with_parameters(
                                self.locals.symbols,
                                &self.generic_parameters,
                            ),
                            context: self.context,
                            return_type: SparType::Void,
                            generic_parameters: self.generic_parameters.clone(),
                        };
                        // Share the frame's allocation range, but not its lexical names.
                        defaults.locals.names = self.locals.names.clone();
                        defaults.locals.types = self.locals.types.clone();
                        let expression =
                            defaults.lower_expression_expected(default, expected.as_ref())?;
                        self.locals.names = defaults.locals.names;
                        self.locals.types = defaults.locals.types;
                        expression
                    } else {
                        return Err(internal_lowering(
                            "missing required constructor argument",
                            span,
                        ));
                    };
                    values.push(CompiledObjectItem::Field {
                        name: field.name,
                        value,
                    });
                }
                return Ok(CompiledExpression::StructLiteral {
                    name: name.to_string(),
                    type_arguments: match &owner {
                        SparType::Applied { arguments, .. } => arguments.clone(),
                        _ => type_arguments.to_vec(),
                    },
                    fields: values,
                    span: span.clone(),
                });
            }
        }
        if matches!(name, "str" | "int" | "float" | "bool" | "u64")
            || crate::numeric::FixedKind::from_name(name).is_some()
        {
            let argument = arguments
                .iter()
                .find(|argument| argument.param_name == "value")
                .ok_or_else(|| {
                    internal_lowering("conversion value argument is unavailable", span)
                })?;
            return Ok(CompiledExpression::Convert {
                kind: name.to_string(),
                value: Box::new(self.lower_expression(&argument.value)?),
                span: span.clone(),
            });
        }
        if name == "panic" {
            let message = arguments
                .iter()
                .find(|argument| argument.param_name == "message")
                .ok_or_else(|| internal_lowering("panic message argument is unavailable", span))?;
            return Ok(CompiledExpression::Panic {
                message: Box::new(self.lower_expression(&message.value)?),
                span: span.clone(),
            });
        }
        let segments: Vec<&str> = name.split("::").collect();
        if let [owner, method] = segments.as_slice() {
            if let Some(declaration) = self.locals.symbols.traits.get(*owner) {
                let requirement = declaration
                    .methods
                    .iter()
                    .find(|candidate| candidate.function.name == *method)
                    .ok_or_else(|| internal_lowering("missing checked trait method", span))?;
                let receiver = arguments
                    .iter()
                    .find(|argument| argument.param_name == "self")
                    .ok_or_else(|| internal_lowering("missing checked trait receiver", span))?;
                let receiver_type =
                    self.locals
                        .expression_type(&receiver.value)
                        .ok_or_else(|| {
                            internal_lowering("missing checked trait receiver type", span)
                        })?;
                let target_owner = method_owner_name(&receiver_type)
                    .ok_or_else(|| internal_lowering("unsupported trait receiver type", span))?;
                let target = if self
                    .generic_parameters
                    .iter()
                    .any(|parameter| parameter.name == target_owner)
                {
                    CompiledMethodTarget::Bound {
                        parameter: target_owner,
                        trait_name: (*owner).to_string(),
                        method: (*method).to_string(),
                    }
                } else {
                    let key = FunctionKey {
                        module: self.context.module,
                        group: Some(format!("impl:{target_owner}")),
                        name: (*method).to_string(),
                    };
                    CompiledMethodTarget::Function(*self.context.functions.get(&key).ok_or_else(
                        || internal_lowering("missing compiled trait implementation", span),
                    )?)
                };
                let mut ordered = Vec::new();
                for parameter in requirement.function.params.iter().skip(1) {
                    let argument = arguments
                        .iter()
                        .find(|argument| argument.param_name == parameter.name)
                        .ok_or_else(|| internal_lowering("missing checked trait argument", span))?;
                    let expected =
                        crate::typechecker::replace_trait_self(&parameter.ty, &receiver_type);
                    ordered.push(self.lower_expression_expected(&argument.value, Some(&expected))?);
                }
                let mutable = requirement
                    .receiver
                    .as_ref()
                    .is_some_and(|receiver| receiver.mutable);
                let receiver_lvalue = if mutable {
                    Some(self.mutable_receiver_target(&receiver.value)
                        .ok_or_else(|| internal_lowering("mutable trait receiver must be a mutable binding or field path", span))?)
                } else {
                    None
                };
                return Ok(CompiledExpression::MethodCall {
                    target,
                    receiver: Some(Box::new(self.lower_expression(&receiver.value)?)),
                    receiver_lvalue,
                    arguments: ordered,
                    evaluation_order: arguments
                        .iter()
                        .filter_map(|argument| {
                            (argument.param_name == "self").then_some(0).or_else(|| {
                                requirement
                                    .function
                                    .params
                                    .iter()
                                    .skip(1)
                                    .position(|parameter| parameter.name == argument.param_name)
                                    .map(|index| index + 1)
                            })
                        })
                        .collect(),
                    mutates_receiver: mutable,
                    return_type,
                    span: span.clone(),
                });
            }
            if let Some((trait_name, entry)) = crate::typechecker::bound_method_entry(
                self.locals.symbols,
                &self.generic_parameters,
                owner,
                method,
                span,
            )? {
                if entry.has_receiver {
                    return Err(internal_lowering("bound method requires a receiver", span));
                }
                let mut ordered = Vec::with_capacity(entry.function.params.len());
                for (parameter, ty) in &entry.function.params {
                    if let Some(argument) = arguments
                        .iter()
                        .find(|argument| argument.param_name == *parameter)
                    {
                        ordered.push(self.lower_expression_expected(&argument.value, Some(ty))?);
                    } else {
                        ordered.push(CompiledExpression::DefaultArgument(span.clone()));
                    }
                }
                return Ok(CompiledExpression::MethodCall {
                    target: CompiledMethodTarget::Bound {
                        parameter: (*owner).to_string(),
                        trait_name,
                        method: (*method).to_string(),
                    },
                    receiver: None,
                    receiver_lvalue: None,
                    arguments: ordered,
                    evaluation_order: arguments
                        .iter()
                        .filter_map(|argument| {
                            entry
                                .function
                                .params
                                .iter()
                                .position(|(name, _)| name == &argument.param_name)
                        })
                        .collect(),
                    mutates_receiver: false,
                    return_type,
                    span: span.clone(),
                });
            }
        }
        let mut key = match segments.as_slice() {
            [function] => Some(FunctionKey {
                module: self.context.module,
                group: None,
                name: (*function).to_string(),
            }),
            [namespace, function] => {
                let static_method = FunctionKey {
                    module: self.context.module,
                    group: Some(format!("impl:{namespace}")),
                    name: (*function).to_string(),
                };
                let local_group = FunctionKey {
                    module: self.context.module,
                    group: Some((*namespace).to_string()),
                    name: (*function).to_string(),
                };
                if self.context.functions.contains_key(&static_method) {
                    Some(static_method)
                } else if self.context.functions.contains_key(&local_group)
                    || (self.locals.symbols.overloads.contains_key(name)
                        && self.locals.symbols.function_groups.contains_key(*namespace))
                {
                    Some(local_group)
                } else {
                    self.context
                        .imports
                        .get(*namespace)
                        .map(|module| FunctionKey {
                            module: *module,
                            group: None,
                            name: (*function).to_string(),
                        })
                }
            }
            [alias, group, function] => {
                let imported_method = self.locals.symbols.imported_method_targets.get(name);
                self.context.imports.get(*alias).map(|module| FunctionKey {
                    module: *module,
                    group: Some(imported_method.map_or_else(
                        || (*group).to_string(),
                        |(_, owner)| format!("impl:{owner}"),
                    )),
                    name: (*function).to_string(),
                })
            }
            _ => None,
        };
        let selected_overload = if self.locals.symbols.overloads.contains_key(name) {
            Some(
                self.locals
                    .symbols
                    .overload_selections
                    .lock()
                    .expect("selection lock")
                    .iter()
                    .find(|((file, start, _), _)| *file == span.file && *start == span.start)
                    .map(|(_, declaration)| declaration.clone())
                    .ok_or_else(|| internal_lowering("missing checked overload selection", span))?,
            )
        } else {
            None
        };
        if let Some(selected) = &selected_overload {
            if let Some(key) = key.as_mut() {
                key.name = crate::compiled::overload_key_name(&key.name, selected);
            }
        }
        if let Some(function) = key.and_then(|key| self.context.functions.get(&key).copied()) {
            let parameters =
                self.context.parameters.get(&function).ok_or_else(|| {
                    internal_lowering("direct call target has no signature", span)
                })?;
            let mut ordered = Vec::with_capacity(parameters.len());
            let mut substitutions = TypeSubstitution::new();
            let generic_parameters = match segments.as_slice() {
                [function] => self.locals.symbols.lookup_function(function),
                [group, function] => self
                    .locals
                    .symbols
                    .lookup_function_group(group)
                    .and_then(|group| group.functions.get(*function))
                    .or_else(|| self.locals.symbols.imported_functions.get(name)),
                [_alias, _group, _function] => self.locals.symbols.imported_functions.get(name),
                _ => None,
            };
            let generic_parameters = selected_overload
                .as_ref()
                .and_then(|selected| {
                    generic_parameters
                        .filter(|entry| &entry.span == selected)
                        .or_else(|| {
                            self.locals.symbols.overloads.get(name).and_then(|entries| {
                                entries.iter().find(|entry| &entry.span == selected)
                            })
                        })
                })
                .or(generic_parameters);
            if let Some(entry) = generic_parameters {
                for (parameter, argument) in entry.type_parameters.iter().zip(type_arguments) {
                    substitutions.insert(parameter.name.clone(), argument.clone());
                }
            }
            for (parameter_name, parameter_type) in parameters {
                if let Some(argument) = arguments
                    .iter()
                    .find(|argument| &argument.param_name == parameter_name)
                {
                    if crate::typechecker::mentions_type_parameter(parameter_type) {
                        if let Some(actual) = self.locals.expression_type(&argument.value) {
                            unify_generic(parameter_type, &actual, &mut substitutions, span)?;
                        }
                    }
                }
            }
            if let (Some(declared), Some(expected)) =
                (self.context.returns.get(&function), return_type.as_ref())
            {
                let mut trial = substitutions.clone();
                if unify_generic(declared, expected, &mut trial, span).is_ok() {
                    substitutions = trial;
                }
            }
            for (parameter_name, parameter_type) in parameters {
                if let Some(argument) = arguments
                    .iter()
                    .find(|argument| &argument.param_name == parameter_name)
                {
                    let expected = substitute_type(parameter_type, &substitutions);
                    ordered.push(self.lower_expression_expected(&argument.value, Some(&expected))?);
                } else {
                    ordered.push(CompiledExpression::DefaultArgument(span.clone()));
                }
            }
            let mut type_bindings: Vec<_> = substitutions.into_iter().collect();
            type_bindings.sort_by(|left, right| left.0.cmp(&right.0));
            let evaluation_order = arguments
                .iter()
                .filter_map(|argument| {
                    parameters
                        .iter()
                        .position(|(name, _)| name == &argument.param_name)
                })
                .collect();
            return Ok(CompiledExpression::DirectCall {
                function,
                arguments: ordered,
                evaluation_order,
                type_bindings,
                return_type: return_type.clone(),
                span: span.clone(),
            });
        }
        if let [namespace, function_name] = segments.as_slice() {
            if let (Some(module), Some(signature)) = (
                self.context.imports.get(*namespace),
                self.locals.symbols.imported_functions.get(name),
            ) {
                // A decorated export is a module callable global rather than
                // a direct function ID after declaration-time wrapping.
                let mut ordered = Vec::with_capacity(signature.params.len());
                for (parameter_name, parameter_type) in &signature.params {
                    let argument = arguments
                        .iter()
                        .find(|argument| &argument.param_name == parameter_name)
                        .ok_or_else(|| {
                            internal_lowering(
                                "imported callable is missing a checked argument",
                                span,
                            )
                        })?;
                    ordered.push(
                        self.lower_expression_expected(&argument.value, Some(parameter_type))?,
                    );
                }
                return Ok(CompiledExpression::Invoke {
                    callee: Box::new(CompiledExpression::ImportedValue {
                        module: *module,
                        path: vec![(*function_name).to_string()],
                        span: span.clone(),
                    }),
                    arguments: ordered,
                    pipeline: false,
                    span: span.clone(),
                });
            }
        }
        if let [namespace, function_name] = segments.as_slice() {
            if let Some(signature) = self
                .locals
                .symbols
                .natives
                .get(&(namespace.to_string(), function_name.to_string()))
                .cloned()
            {
                let mut ordered = Vec::with_capacity(signature.params.len());
                for (parameter_name, parameter_type) in &signature.params {
                    let argument = arguments
                        .iter()
                        .find(|argument| &argument.param_name == parameter_name)
                        .ok_or_else(|| {
                            internal_lowering(
                                &format!(
                                    "native call '{}::{}' is missing checked argument '{}'",
                                    namespace, function_name, parameter_name
                                ),
                                span,
                            )
                        })?;
                    ordered.push(
                        self.lower_expression_expected(&argument.value, Some(parameter_type))?,
                    );
                }
                return Ok(CompiledExpression::NativeCall {
                    function: signature.id,
                    arguments: ordered,
                    return_type,
                    span: span.clone(),
                });
            }
        }
        let (namespace, function_name) = segments.split_at(segments.len().saturating_sub(1));
        let host_namespace = namespace.join("::");
        let host_name = function_name.first().copied().unwrap_or(name).to_string();
        let host_signature = self
            .locals
            .symbols
            .hosts
            .get(&(host_namespace.clone(), host_name.clone()))
            .cloned();
        let lowered_arguments = if let Some(signature) = host_signature {
            let mut lowered = Vec::with_capacity(signature.params.len());
            for (parameter_name, parameter_type) in &signature.params {
                let argument = arguments
                    .iter()
                    .find(|argument| &argument.param_name == parameter_name)
                    .ok_or_else(|| {
                        internal_lowering(
                            &format!(
                                "host call '{}::{}' is missing checked argument '{}'",
                                host_namespace, host_name, parameter_name
                            ),
                            span,
                        )
                    })?;
                lowered
                    .push(self.lower_expression_expected(&argument.value, Some(parameter_type))?);
            }
            lowered
        } else {
            arguments
                .iter()
                .map(|argument| self.lower_expression(&argument.value))
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(CompiledExpression::HostCall {
            namespace: host_namespace,
            name: host_name,
            arguments: lowered_arguments,
            span: span.clone(),
        })
    }

    fn lower_object_items(
        &mut self,
        items: &[ObjectItem],
        key_type: Option<&SparType>,
        value_type: Option<&SparType>,
    ) -> Result<Vec<CompiledObjectItem>, SparError> {
        items
            .iter()
            .map(|item| match item {
                ObjectItem::Spread(spread) => Ok(CompiledObjectItem::Spread(
                    self.lower_expression(&spread.expr)?,
                )),
                ObjectItem::MapEntry { key, value, .. } => Ok(CompiledObjectItem::MapEntry {
                    key: self.lower_expression_expected(key, key_type)?,
                    value: self.lower_expression_expected(value, value_type)?,
                }),
                ObjectItem::Field(field) => {
                    let value = match &field.value {
                        Some(FieldValue::Expr(value)) => {
                            self.lower_expression_expected(value, value_type)?
                        }
                        Some(FieldValue::Object(items)) => match value_type {
                            Some(SparType::Applied { name, arguments })
                                if name == "Map" && arguments.len() == 2 =>
                            {
                                CompiledExpression::Map(
                                    self.lower_object_items(
                                        items,
                                        Some(&arguments[0]),
                                        Some(&arguments[1]),
                                    )?,
                                    field.span.clone(),
                                )
                            }
                            _ => CompiledExpression::Object(
                                self.lower_object_items(items, None, None)?,
                                field.span.clone(),
                            ),
                        },
                        None => {
                            return Err(internal_lowering(
                                "checked object field has no value",
                                &field.span,
                            ))
                        }
                    };
                    Ok(CompiledObjectItem::Field {
                        name: field.name.clone(),
                        value,
                    })
                }
            })
            .collect()
    }
}

fn is_untyped_closure(expression: &Expr) -> bool {
    matches!(expression, Expr::Closure { params, .. } if params.iter().any(|param| param.ty.is_none()))
}

/// Fills in untyped closure parameters from an inferred parameter list.
fn annotate_closure_parameters(expression: &mut Expr, types: &[crate::ast::CallableParamType]) {
    if let Expr::Closure { params, .. } = expression {
        for (param, ty) in params.iter_mut().zip(types) {
            if param.ty.is_none() {
                param.ty = Some(ty.ty.clone());
            }
        }
    }
}

fn typed_binary(operation: &BinOp, operand: &SparType) -> Option<TypedOperation> {
    Some(match (operation, operand) {
        (
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::Eq
            | BinOp::NotEq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::LtEq
            | BinOp::GtEq,
            SparType::UInt,
        ) => TypedOperation::UInt(*operation),
        (
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::Rem
            | BinOp::Eq
            | BinOp::NotEq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::LtEq
            | BinOp::GtEq,
            SparType::Fixed(kind),
        ) => TypedOperation::Fixed(*kind, *operation),
        (BinOp::Add, SparType::Int) => TypedOperation::IntAdd,
        (BinOp::Add, SparType::Float) => TypedOperation::FloatAdd,
        (BinOp::Add, SparType::Str) => TypedOperation::StringConcat,
        (BinOp::Add, SparType::Shell) => TypedOperation::ShellConcat,
        (BinOp::Sub, SparType::Int) => TypedOperation::IntSub,
        (BinOp::Sub, SparType::Float) => TypedOperation::FloatSub,
        (BinOp::Mul, SparType::Int) => TypedOperation::IntMul,
        (BinOp::Mul, SparType::Float) => TypedOperation::FloatMul,
        (BinOp::Div, SparType::Int) => TypedOperation::IntDiv,
        (BinOp::Div, SparType::Float) => TypedOperation::FloatDiv,
        (BinOp::Rem, SparType::Int) => TypedOperation::IntRem,
        (BinOp::Rem, SparType::Float) => TypedOperation::FloatRem,
        (BinOp::Eq, SparType::Int) => TypedOperation::IntEq,
        (BinOp::Eq, SparType::Float) => TypedOperation::FloatEq,
        (BinOp::Eq, SparType::Str) => TypedOperation::StringEq,
        (BinOp::Eq, SparType::Bool) => TypedOperation::BoolEq,
        (BinOp::NotEq, SparType::Int) => TypedOperation::IntNotEq,
        (BinOp::NotEq, SparType::Float) => TypedOperation::FloatNotEq,
        (BinOp::NotEq, SparType::Str) => TypedOperation::StringNotEq,
        (BinOp::NotEq, SparType::Bool) => TypedOperation::BoolNotEq,
        (BinOp::Lt, SparType::Int) => TypedOperation::IntLt,
        (BinOp::Lt, SparType::Float) => TypedOperation::FloatLt,
        (BinOp::Gt, SparType::Int) => TypedOperation::IntGt,
        (BinOp::Gt, SparType::Float) => TypedOperation::FloatGt,
        (BinOp::LtEq, SparType::Int) => TypedOperation::IntLtEq,
        (BinOp::LtEq, SparType::Float) => TypedOperation::FloatLtEq,
        (BinOp::GtEq, SparType::Int) => TypedOperation::IntGtEq,
        (BinOp::GtEq, SparType::Float) => TypedOperation::FloatGtEq,
        (BinOp::And, SparType::Bool) => TypedOperation::BoolAnd,
        (BinOp::Or, SparType::Bool) => TypedOperation::BoolOr,
        (BinOp::Fallback, _) => TypedOperation::Fallback,
        _ => return None,
    })
}

fn typed_unary(operation: &UnOp, operand: &SparType) -> Option<TypedOperation> {
    match (operation, operand) {
        (UnOp::Not, SparType::Bool) => Some(TypedOperation::BoolNot),
        (UnOp::Neg, SparType::Int) => Some(TypedOperation::IntNeg),
        (UnOp::Neg, SparType::Float) => Some(TypedOperation::FloatNeg),
        (UnOp::Neg, SparType::Fixed(kind)) if kind.permits_negation() => {
            Some(TypedOperation::FixedNeg(*kind))
        }
        _ => None,
    }
}

fn expression_span(expression: &Expr) -> Span {
    match expression {
        Expr::Literal(_) => Span::dummy(),
        Expr::String(value) => value.span.clone(),
        Expr::NamespaceRef(value) => value.span.clone(),
        Expr::FnCall(value) => value.span.clone(),
        Expr::BinaryOp(value) => value.span.clone(),
        Expr::List(_, span)
        | Expr::Tuple(_, span)
        | Expr::TupleField { span, .. }
        | Expr::Grouped(_, span)
        | Expr::Call { span, .. }
        | Expr::Closure { span, .. }
        | Expr::Match { span, .. }
        | Expr::Unary { span, .. }
        | Expr::Await { span, .. }
        | Expr::Cast { span, .. }
        | Expr::Comprehension { span, .. }
        | Expr::Index { span, .. }
        | Expr::FieldAccess { span, .. }
        | Expr::MethodCall { span, .. }
        | Expr::StructuredPipe { span, .. }
        | Expr::Scope { span, .. }
        | Expr::Object(_, span) => span.clone(),
        Expr::Shell(value) | Expr::ExecShell(value) | Expr::CommandSubstitution(value) => {
            value.span.clone()
        }
    }
}

fn internal_lowering(message: &str, span: &Span) -> SparError {
    SparError::EvalError {
        message: format!("internal lowering error: {message}"),
        span: span.clone(),
    }
}
