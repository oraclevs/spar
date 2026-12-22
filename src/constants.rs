//! `const` declarations: compile-time evaluation and validation.
//!
//! A `const` initializer may use pure expressions and deterministic struct constructors.
//! Runtime calls, closures, shell operations, and other effects are rejected.
//! Overflow and division by zero are compile-time errors rather than runtime ones.
//!
//! [`check_program`] validates every top-level and function-local `const` and returns the
//! values of the top-level ones so the resolver can publish them; the lowerer folds reads of
//! a constant into literal values using [`eval`].

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::error::{Span, SparError};
use crate::ConfigValue;

const CONST_PROVIDER_KEY: &str = "\0const_provider";
const MAX_CONST_DEPTH: usize = 32;

/// Why an expression is not a valid constant.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstError {
    pub message: String,
    pub span: Span,
}

fn err<T>(message: impl Into<String>, span: &Span) -> Result<T, ConstError> {
    Err(ConstError {
        message: message.into(),
        span: span.clone(),
    })
}

/// Evaluates `expr` as a constant. `lookup` resolves a bare name to a constant value, or
/// `None` when the name is not a constant. `fallback` is used for error spans on literals.
pub fn eval(
    expr: &Expr,
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    fallback: &Span,
) -> Result<ConfigValue, ConstError> {
    eval_with_program(expr, lookup, fallback, None)
}

pub(crate) fn eval_with_program(
    expr: &Expr,
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    fallback: &Span,
    program: Option<&Program>,
) -> Result<ConfigValue, ConstError> {
    let mut steps = 10_000;
    eval_inner(expr, lookup, fallback, program, 0, &mut steps)
}

fn eval_inner(
    expr: &Expr,
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    fallback: &Span,
    program: Option<&Program>,
    depth: usize,
    steps: &mut usize,
) -> Result<ConfigValue, ConstError> {
    if depth >= MAX_CONST_DEPTH || *steps == 0 {
        return err(
            "constant evaluation limit exceeded",
            expr.span().unwrap_or(fallback),
        );
    }
    *steps -= 1;
    match expr {
        Expr::Scope {
            statements,
            tail,
            span,
        } => {
            let Some(tail) = tail else {
                return err("a const scope needs a trailing value expression", span);
            };
            let empty = Program {
                is_schema_file: false,
                load_env: None,
                no_env: false,
                items: Vec::new(),
                shebang: None,
            };
            let program = program.unwrap_or(&empty);
            let mut scopes = vec![HashMap::new()];
            match run_const_statements(
                statements,
                &mut scopes,
                lookup,
                program,
                depth + 1,
                steps,
                span,
            )? {
                ConstControl::Next => {}
                _ => return err("control flow cannot leave a const scope expression", span),
            }
            eval_inner(
                tail,
                &|name| scoped_value(name, &scopes, lookup),
                span,
                Some(program),
                depth + 1,
                steps,
            )
        }
        Expr::Literal(Literal::Int(v)) => Ok(ConfigValue::Int(*v)),
        Expr::Literal(Literal::UInt(v)) => Ok(ConfigValue::UInt(*v)),
        Expr::Literal(Literal::FixedInt(kind, value)) => {
            crate::numeric::FixedValue::from_integer(*kind, i128::from(*value))
                .map(ConfigValue::Fixed)
                .ok_or_else(|| ConstError {
                    message: format!("integer literal is out of range for {}", kind.name()),
                    span: fallback.clone(),
                })
        }
        Expr::Literal(Literal::FixedFloat(value)) => {
            Ok(ConfigValue::Fixed(crate::numeric::FixedValue::F32(*value)))
        }
        Expr::Literal(Literal::Float(v)) => Ok(ConfigValue::Float(*v)),
        Expr::Literal(Literal::Bool(v)) => Ok(ConfigValue::Bool(*v)),
        Expr::String(text) => {
            let mut out = String::new();
            for part in &text.parts {
                match part {
                    StringPart::Literal(s) => out.push_str(s),
                    StringPart::Expr(expr) => out.push_str(
                        &eval_inner(expr, lookup, &text.span, program, depth + 1, steps)?
                            .coerce_to_str(),
                    ),
                }
            }
            Ok(ConfigValue::Str(out))
        }
        Expr::Grouped(inner, span) => eval_inner(inner, lookup, span, program, depth + 1, steps),
        Expr::Match {
            scrutinee,
            arms,
            span,
        } if program.is_some() => {
            let value = eval_inner(scrutinee, lookup, span, program, depth + 1, steps)?;
            let program = program.unwrap();
            let source_path = crate::source_map::lookup(span.file)
                .map(|source| std::path::PathBuf::from(source.path))
                .unwrap_or_else(|| std::path::PathBuf::from("<source>"));
            for arm in arms {
                if *steps == 0 {
                    return err("constant evaluation limit exceeded", &arm.span);
                }
                *steps -= 1;
                let mut bindings = HashMap::new();
                if !const_pattern_matches(
                    &value,
                    &arm.pattern,
                    &mut bindings,
                    program,
                    &source_path,
                ) {
                    continue;
                }
                let local = |name: &str| bindings.get(name).cloned().or_else(|| lookup(name));
                if let Some(guard) = &arm.guard {
                    match eval_inner(guard, &local, &arm.span, Some(program), depth + 1, steps)? {
                        ConfigValue::Bool(false) => continue,
                        ConfigValue::Bool(true) => {}
                        _ => return err("const match guard must be bool", &arm.span),
                    }
                }
                return eval_inner(
                    &arm.body,
                    &local,
                    &arm.span,
                    Some(program),
                    depth + 1,
                    steps,
                );
            }
            err("non-exhaustive const match", span)
        }
        Expr::Comprehension {
            var_name,
            source,
            body,
            span,
            ..
        } if program.is_some() => {
            let source = eval_inner(source, lookup, span, program, depth + 1, steps)?;
            let ConfigValue::List(items) = source else {
                return err("const comprehension requires a list", span);
            };
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(eval_inner(
                    body,
                    &|name| {
                        if name == var_name {
                            Some(item.clone())
                        } else {
                            lookup(name)
                        }
                    },
                    span,
                    program,
                    depth + 1,
                    steps,
                )?);
            }
            Ok(ConfigValue::List(values))
        }
        Expr::Cast {
            value,
            target,
            fallible,
            span,
        } if program.is_some() => {
            let value = eval_inner(value, lookup, span, program, depth + 1, steps)?;
            let source_path = crate::source_map::lookup(span.file)
                .map(|source| std::path::PathBuf::from(source.path))
                .unwrap_or_else(|| std::path::PathBuf::from("<source>"));
            match crate::runtime::checked_cast(
                crate::runtime::Value::from_config(value),
                target,
                span,
                None,
                Some((program.unwrap(), &source_path)),
            ) {
                Ok(value) => {
                    let value = value.try_into_config(span).map_err(|error| ConstError {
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
                Err(error) => err(error.to_string(), span),
            }
        }
        Expr::TupleField {
            base, index, span, ..
        } if program.is_some() => {
            let ConfigValue::List(items) =
                eval_inner(base, lookup, span, program, depth + 1, steps)?
            else {
                return err("tuple field requires a tuple", span);
            };
            items.get(*index).cloned().ok_or_else(|| ConstError {
                message: format!("tuple index {index} out of bounds"),
                span: span.clone(),
            })
        }
        Expr::Index {
            source,
            index,
            span,
        } if program.is_some() => {
            let source = eval_inner(source, lookup, span, program, depth + 1, steps)?;
            let index = eval_inner(index, lookup, span, program, depth + 1, steps)?;
            let ConfigValue::Int(index) = index else {
                return err("constant list index must be int", span);
            };
            let values = match source {
                ConfigValue::List(values) => values,
                ConfigValue::Object(mut fields) => match fields.shift_remove("values") {
                    Some(ConfigValue::List(values)) => values,
                    _ => return err("constant indexing requires a list or Bytes", span),
                },
                _ => return err("constant indexing requires a list or Bytes", span),
            };
            if index < 0 || index as usize >= values.len() {
                return err(
                    format!(
                        "index {index} out of bounds for list of length {}",
                        values.len()
                    ),
                    span,
                );
            }
            Ok(values[index as usize].clone())
        }
        Expr::NamespaceRef(reference) => {
            let name = reference.segments.join("::");
            if let Some(value) = lookup(&name) {
                return Ok(value);
            }
            err(
                format!("'{name}' is not a constant, so it cannot be used in a const initializer"),
                &reference.span,
            )
        }
        Expr::Unary { op, operand, span } => {
            if let (UnOp::Neg, Expr::Literal(Literal::FixedInt(kind, value))) =
                (op, operand.as_ref())
            {
                return crate::numeric::FixedValue::from_integer(*kind, -i128::from(*value))
                    .map(ConfigValue::Fixed)
                    .ok_or_else(|| overflow("negation", span));
            }
            if matches!((op, operand.as_ref()), (UnOp::Neg, Expr::Literal(Literal::UInt(value))) if *value == (1u64 << 63))
            {
                return Ok(ConfigValue::Int(i64::MIN));
            }
            let value = eval_inner(operand, lookup, span, program, depth + 1, steps)?;
            match (op, value) {
                (UnOp::Neg, ConfigValue::Int(v)) => v
                    .checked_neg()
                    .map(ConfigValue::Int)
                    .ok_or_else(|| overflow("negation", span)),
                (UnOp::Neg, ConfigValue::Float(v)) => Ok(ConfigValue::Float(-v)),
                (UnOp::Neg, ConfigValue::Fixed(value)) => value
                    .checked_neg()
                    .map(ConfigValue::Fixed)
                    .ok_or_else(|| overflow("negation", span)),
                (UnOp::Not, ConfigValue::Bool(v)) => Ok(ConfigValue::Bool(!v)),
                _ => err(
                    "this unary operator does not apply to that constant's type",
                    span,
                ),
            }
        }
        Expr::BinaryOp(op) => {
            if op.op == BinOp::Fallback {
                return eval_inner(&op.lhs, lookup, &op.span, program, depth + 1, steps)
                    .or_else(|_| eval_inner(&op.rhs, lookup, &op.span, program, depth + 1, steps));
            }
            let lhs = eval_inner(&op.lhs, lookup, &op.span, program, depth + 1, steps)?;
            if matches!((&op.op, &lhs), (BinOp::And, ConfigValue::Bool(false))) {
                return Ok(ConfigValue::Bool(false));
            }
            if matches!((&op.op, &lhs), (BinOp::Or, ConfigValue::Bool(true))) {
                return Ok(ConfigValue::Bool(true));
            }
            let rhs = eval_inner(&op.rhs, lookup, &op.span, program, depth + 1, steps)?;
            binary(&op.op, lhs, rhs, &op.span)
        }
        Expr::List(items, span) | Expr::Tuple(items, span) if program.is_some() => items
            .iter()
            .map(|item| eval_inner(item, lookup, span, program, depth + 1, steps))
            .collect::<Result<Vec<_>, _>>()
            .map(ConfigValue::List),
        Expr::Object(items, _) if program.is_some() => {
            eval_const_object(items, lookup, program, depth, steps)
        }
        Expr::StructuredPipe { input, stage, span } if program.is_some() => {
            eval_const_pipe(input, stage, span, lookup, program, depth, steps)
        }
        Expr::FieldAccess {
            base, field, span, ..
        } => {
            let base = eval_inner(base, lookup, span, program, depth + 1, steps)?;
            let fields = match base {
                ConfigValue::Object(fields) => fields,
                ConfigValue::Nominal(nominal) => match nominal.value {
                    ConfigValue::Object(fields) => fields,
                    _ => return err("constant has no fields", span),
                },
                _ => return err("constant has no fields", span),
            };
            fields.get(field).cloned().ok_or_else(|| ConstError {
                message: format!("constant has no field '{field}'"),
                span: span.clone(),
            })
        }
        Expr::Call {
            name,
            type_arguments,
            args,
            span,
            ..
        } if program.is_some() => {
            let program = program.unwrap();
            let decl = program.items.iter().find_map(|item| match item {
                TopLevelItem::Struct(decl) if decl.name == *name => Some(decl),
                _ => None,
            });
            let Some(decl) = decl else {
                let provider_name = match lookup(CONST_PROVIDER_KEY) {
                    Some(ConfigValue::Str(namespace)) if !name.contains("::") => {
                        Some(format!("{namespace}::{name}"))
                    }
                    _ => None,
                };
                let resolved_name = provider_name.as_deref().unwrap_or(name);
                let candidates: Vec<_> = program
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        TopLevelItem::Function(function) if function.name == resolved_name => {
                            Some(function)
                        }
                        _ => None,
                    })
                    .collect();
                let Some(first) = candidates.first() else {
                    return err(
                        "function calls are not allowed in a const initializer",
                        span,
                    );
                };
                let supplied = if candidates.len() > 1 {
                    Some(eval_const_arguments(
                        args,
                        lookup,
                        program,
                        depth + 1,
                        steps,
                    )?)
                } else {
                    None
                };
                let function = if let Some(supplied) = &supplied {
                    let matching: Vec<_> = candidates
                        .iter()
                        .copied()
                        .filter(|function| {
                            const_overload_matches(function, type_arguments, supplied)
                        })
                        .collect();
                    if matching.len() != 1 {
                        return err(
                            format!("{} matching const overloads for '{name}'", matching.len()),
                            span,
                        );
                    }
                    matching[0]
                } else {
                    first
                };
                if !function.is_const {
                    return err(
                        "runtime function calls are not allowed in a const initializer",
                        span,
                    );
                }
                return invoke_const_function(
                    function,
                    args,
                    None,
                    lookup,
                    program,
                    depth + 1,
                    steps,
                    span,
                    supplied,
                )?
                .0
                .ok_or_else(|| ConstError {
                    message: format!("const fn '{name}' did not return a value"),
                    span: span.clone(),
                });
            };
            let constructor = find_const_constructor(program, name);
            if constructor.is_some_and(|constructor| !constructor.is_const) {
                return err(
                    "runtime constructor cannot be used in a const initializer",
                    span,
                );
            }
            let mut supplied = HashMap::new();
            for arg in args {
                if supplied.contains_key(arg.param_name.as_str()) {
                    return err(
                        if constructor.is_some() {
                            format!("duplicate argument '{}'", arg.param_name)
                        } else {
                            format!("duplicate constructor field '{}'", arg.param_name)
                        },
                        &arg.span,
                    );
                }
                if constructor.is_none() && !decl.items.iter().any(
                    |item| matches!(item, ObjectItem::Field(field) if field.name == arg.param_name),
                ) {
                    return err(
                        format!("struct '{name}' has no field '{}'", arg.param_name),
                        &arg.span,
                    );
                }
                supplied.insert(
                    arg.param_name.clone(),
                    eval_inner(
                        &arg.value,
                        lookup,
                        &arg.span,
                        Some(program),
                        depth + if constructor.is_some() { 2 } else { 1 },
                        steps,
                    )?,
                );
            }
            build_const_struct(
                decl,
                type_arguments,
                args,
                span,
                lookup,
                program,
                depth,
                steps,
                constructor,
                supplied,
            )
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
            span,
            ..
        } if program.is_some() => {
            let program = program.unwrap();
            let receiver = eval_inner(receiver, lookup, span, Some(program), depth + 1, steps)?;
            let function = find_const_method(&receiver, method, span, program)?;
            invoke_const_function(
                function,
                args,
                Some(receiver),
                lookup,
                program,
                depth + 1,
                steps,
                span,
                None,
            )?
            .0
            .ok_or_else(|| ConstError {
                message: format!("const method '{method}' did not return a value"),
                span: span.clone(),
            })
        }
        Expr::FnCall(call) => err(
            "function calls are not allowed in a const initializer",
            &call.span,
        ),
        Expr::Call { span, .. } | Expr::MethodCall { span, .. } => err(
            "function and method calls are not allowed in a const initializer",
            span,
        ),
        other => err(
            "this expression is not a compile-time constant",
            other.span().unwrap_or(fallback),
        ),
    }
}

fn eval_const_object(
    items: &[ObjectItem],
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    program: Option<&Program>,
    depth: usize,
    steps: &mut usize,
) -> Result<ConfigValue, ConstError> {
    if items
        .iter()
        .any(|item| matches!(item, ObjectItem::MapEntry { .. }))
    {
        let mut values = Vec::new();
        for item in items {
            let (key, value) = match item {
                ObjectItem::MapEntry { key, value, span } => (
                    eval_inner(key, lookup, span, program, depth + 1, steps)?,
                    eval_inner(value, lookup, span, program, depth + 1, steps)?,
                ),
                ObjectItem::Field(field) => {
                    let Some(FieldValue::Expr(value)) = &field.value else {
                        return err("Map field needs a constant value", &field.span);
                    };
                    (
                        ConfigValue::Str(field.name.clone()),
                        eval_inner(value, lookup, &field.span, program, depth + 1, steps)?,
                    )
                }
                ObjectItem::Spread(spread) => {
                    let ConfigValue::Map(entries) = eval_inner(
                        &spread.expr,
                        lookup,
                        &spread.span,
                        program,
                        depth + 1,
                        steps,
                    )?
                    else {
                        return err("Map spread requires a Map", &spread.span);
                    };
                    for (key, value) in entries {
                        if let Some((_, old)) =
                            values.iter_mut().find(|(old_key, _)| *old_key == key)
                        {
                            *old = value;
                        } else {
                            values.push((key, value));
                        }
                    }
                    continue;
                }
            };
            if let Some((_, old)) = values.iter_mut().find(|(old_key, _)| *old_key == key) {
                *old = value;
            } else {
                values.push((key, value));
            }
        }
        return Ok(ConfigValue::Map(values));
    }
    let mut values = indexmap::IndexMap::new();
    for item in items {
        match item {
            ObjectItem::Field(field) => {
                let Some(FieldValue::Expr(value)) = &field.value else {
                    return err("object field needs a constant value", &field.span);
                };
                values.insert(
                    field.name.clone(),
                    eval_inner(value, lookup, &field.span, program, depth + 1, steps)?,
                );
            }
            ObjectItem::Spread(spread) => {
                let value = eval_inner(
                    &spread.expr,
                    lookup,
                    &spread.span,
                    program,
                    depth + 1,
                    steps,
                )?;
                let fields = match value {
                    ConfigValue::Object(fields) => fields,
                    ConfigValue::Nominal(nominal) => match nominal.value {
                        ConfigValue::Object(fields) => fields,
                        _ => return err("const spread requires a Record or struct", &spread.span),
                    },
                    _ => return err("const spread requires a Record or struct", &spread.span),
                };
                for (name, value) in fields {
                    values.entry(name).or_insert(value);
                }
            }
            ObjectItem::MapEntry { .. } => unreachable!("Map entries rejected above"),
        }
    }
    Ok(ConfigValue::Object(values))
}

fn eval_const_pipe(
    input: &Expr,
    stage: &Expr,
    span: &Span,
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    program: Option<&Program>,
    depth: usize,
    steps: &mut usize,
) -> Result<ConfigValue, ConstError> {
    let input_value = eval_inner(input, lookup, span, program, depth + 1, steps)?;
    let mut stage = stage;
    while let Expr::Grouped(inner, _) = stage {
        stage = inner;
    }
    let (name, type_arguments, explicit) = match stage {
        Expr::Call {
            name,
            type_arguments,
            args,
            ..
        } => (name.clone(), type_arguments.clone(), args.as_slice()),
        Expr::FnCall(call) => (call.name.clone(), Vec::new(), call.args.as_slice()),
        Expr::NamespaceRef(reference) => (reference.segments.join("::"), Vec::new(), &[][..]),
        _ => return err("const pipeline stage must name a const fn", span),
    };
    let Some(first) = program.unwrap().items.iter().find_map(|item| match item {
        TopLevelItem::Function(function) if function.name == name => function.params.first(),
        _ => None,
    }) else {
        return err(
            format!("pipeline stage '{name}' has no const input parameter"),
            span,
        );
    };
    let input_name = "\0spar_const_pipe_input";
    let mut args = Vec::with_capacity(explicit.len() + 1);
    args.push(CallArg {
        param_name: first.name.clone(),
        param_name_span: span.clone(),
        value: Expr::NamespaceRef(NamespaceRef {
            segments: vec![input_name.to_string()],
            span: span.clone(),
        }),
        span: span.clone(),
    });
    args.extend_from_slice(explicit);
    eval_inner(
        &Expr::Call {
            name,
            name_span: span.clone(),
            type_arguments,
            args,
            span: span.clone(),
        },
        &|key| {
            if key == input_name {
                Some(input_value.clone())
            } else {
                lookup(key)
            }
        },
        span,
        program,
        depth + 1,
        steps,
    )
}

enum ConstControl {
    Next,
    Return(Option<ConfigValue>),
    Break,
    Continue,
}

fn const_pattern_matches(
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
                PatternLiteral::Int(value) => ConfigValue::Int(*value),
                PatternLiteral::UInt(value) => ConfigValue::UInt(*value),
                PatternLiteral::FixedInt(kind, value) => {
                    let Some(value) =
                        crate::numeric::FixedValue::from_integer(*kind, i128::from(*value))
                    else {
                        return false;
                    };
                    ConfigValue::Fixed(value)
                }
                PatternLiteral::FixedFloat(value) => {
                    ConfigValue::Fixed(crate::numeric::FixedValue::F32(*value))
                }
                PatternLiteral::Float(value) => ConfigValue::Float(*value),
                PatternLiteral::Bool(value) => ConfigValue::Bool(*value),
                PatternLiteral::Str(value) => ConfigValue::Str(value.clone()),
            };
            value == &expected
        }
        Pattern::OptionSome { binding, .. } => match value {
            ConfigValue::Option(Some(inner)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**inner).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::OptionNone(_) => matches!(value, ConfigValue::Option(None)),
        Pattern::ResultOk { binding, .. } => match value {
            ConfigValue::Result(Ok(inner)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**inner).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::ResultErr { binding, .. } => match value {
            ConfigValue::Result(Err(inner)) => {
                if let Some(name) = binding {
                    bindings.insert(name.clone(), (**inner).clone());
                }
                true
            }
            _ => false,
        },
        Pattern::Type { ty, binding, .. } => {
            if !const_value_matches_type(value, ty) {
                return false;
            }
            if let Some(name) = binding {
                bindings.insert(name.clone(), value.clone());
            }
            true
        }
        Pattern::Variant {
            enum_name,
            bindings: fields,
            ..
        }
        | Pattern::Struct {
            type_name: enum_name,
            bindings: fields,
            ..
        } => {
            let ConfigValue::Nominal(nominal) = value else {
                return false;
            };
            if nominal.identity != crate::evaluator::nominal_id(program, module, enum_name) {
                return false;
            }
            let kind_matches = match pattern {
                Pattern::Variant { variant, .. } => {
                    nominal.kind == crate::evaluator::NominalKind::Enum(variant.clone())
                }
                _ => nominal.kind == crate::evaluator::NominalKind::Struct,
            };
            if !kind_matches {
                return false;
            }
            let ConfigValue::Object(record) = &nominal.value else {
                return false;
            };
            fields.iter().all(|field| {
                if let Some(value) = record.get(&field.field) {
                    bindings.insert(field.local.clone(), value.clone());
                    true
                } else {
                    false
                }
            })
        }
    }
}

fn find_const_constructor<'a>(program: &'a Program, name: &str) -> Option<&'a FunctionDecl> {
    program.items.iter().find_map(|item| match item {
        TopLevelItem::Impl(block)
            if matches!(&block.target, SparType::Named(target) if target == name)
                || matches!(&block.target, SparType::Applied { name: target, .. } if target == name) =>
        {
            block.methods.iter().find(|entry| {
                entry.function.attributes.iter().any(|attribute| attribute.name == "constructor")
            }).map(|entry| &entry.function)
        }
        _ => None,
    })
}

#[allow(clippy::too_many_arguments)] // The evaluator context is borrowed through recursive calls.
fn build_const_struct(
    decl: &StructDecl,
    type_arguments: &[SparType],
    args: &[CallArg],
    span: &Span,
    lookup: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
    constructor: Option<&FunctionDecl>,
    mut supplied: HashMap<String, ConfigValue>,
) -> Result<ConfigValue, ConstError> {
    let owner_lookup = |field_name: &str| {
        decl.name
            .rsplit_once("::")
            .and_then(|(alias, _)| lookup(&format!("{alias}::{field_name}")))
            .or_else(|| lookup(field_name))
    };
    if let Some(constructor) = constructor {
        let mut fields = indexmap::IndexMap::new();
        for field in decl.type_decl().fields {
            if let Some(default) = field.default {
                fields.insert(
                    field.name,
                    eval_inner(
                        &default,
                        &owner_lookup,
                        &field.span,
                        Some(program),
                        depth + 1,
                        steps,
                    )?,
                );
            }
        }
        let receiver = const_nominal(program, decl, type_arguments, fields);
        let (_, receiver) = invoke_const_function(
            constructor,
            args,
            Some(receiver),
            lookup,
            program,
            depth + 1,
            steps,
            span,
            Some(supplied),
        )?;
        let Some(ConfigValue::Nominal(value)) = receiver else {
            return err("const constructor did not initialize self", span);
        };
        let ConfigValue::Object(ref initialized) = value.value else {
            return err("const constructor produced an invalid struct", span);
        };
        for field in decl.type_decl().fields {
            if !initialized.contains_key(&field.name) {
                return err(
                    format!("constructor did not initialize field '{}'", field.name),
                    span,
                );
            }
        }
        return Ok(ConfigValue::Nominal(value));
    }
    let mut fields = indexmap::IndexMap::new();
    for field in decl.type_decl().fields {
        let value = if let Some(value) = supplied.remove(field.name.as_str()) {
            value
        } else if let Some(default) = field.default {
            eval_inner(
                &default,
                &owner_lookup,
                &field.span,
                Some(program),
                depth + 1,
                steps,
            )?
        } else {
            return err(
                format!(
                    "struct '{}' is missing required field '{}'",
                    decl.name, field.name
                ),
                span,
            );
        };
        fields.insert(field.name, value);
    }
    Ok(const_nominal(program, decl, type_arguments, fields))
}

fn find_const_method<'a>(
    receiver: &ConfigValue,
    method: &str,
    span: &Span,
    program: &'a Program,
) -> Result<&'a FunctionDecl, ConstError> {
    let ConfigValue::Nominal(nominal) = receiver else {
        return err("const method receiver must be a struct", span);
    };
    let function = program.items.iter().find_map(|item| match item {
        TopLevelItem::Impl(block) if const_impl_matches_nominal(block, nominal, program) => block
            .methods
            .iter()
            .find(|entry| entry.function.name.rsplit("::").next() == Some(method))
            .map(|entry| &entry.function),
        _ => None,
    });
    let Some(function) = function else {
        return err(format!("unknown const method '{method}'"), span);
    };
    if !function.is_const {
        return err(
            "runtime method calls are not allowed in a const initializer",
            span,
        );
    }
    Ok(function)
}

fn const_nominal(
    program: &Program,
    decl: &StructDecl,
    type_arguments: &[SparType],
    fields: indexmap::IndexMap<String, ConfigValue>,
) -> ConfigValue {
    let module = decl
        .origin
        .as_ref()
        .map(|(path, _)| path.clone())
        .or_else(|| {
            crate::source_map::lookup(decl.span.file)
                .map(|source| std::path::PathBuf::from(source.path))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("<source>"));
    ConfigValue::Nominal(Box::new(crate::evaluator::ConfigNominal {
        identity: crate::evaluator::nominal_id(program, &module, &decl.name),
        kind: crate::evaluator::NominalKind::Struct,
        type_arguments: type_arguments.to_vec(),
        private_fields: crate::evaluator::private_fields_for(program, &decl.name),
        private_owner_file: decl.span.file,
        value: ConfigValue::Object(fields),
    }))
}

fn const_impl_matches_nominal(
    implementation: &ImplDecl,
    nominal: &crate::evaluator::ConfigNominal,
    program: &Program,
) -> bool {
    let name = match &implementation.target {
        SparType::Named(name) | SparType::Applied { name, .. } => name,
        _ => return false,
    };
    if name == &nominal.identity.name {
        return implementation
            .origin
            .as_ref()
            .is_none_or(|origin| origin == &nominal.identity.module);
    }
    program.items.iter().any(|item| match item {
        TopLevelItem::Struct(decl) if &decl.name == name => {
            decl.origin.as_ref().is_some_and(|origin| {
                origin.0 == nominal.identity.module && origin.1 == nominal.identity.name
            })
        }
        _ => false,
    })
}

fn set_const_field(
    base: &mut ConfigValue,
    fields: &[String],
    value: ConfigValue,
    span: &Span,
) -> Result<(), ConstError> {
    let object = match base {
        ConfigValue::Nominal(nominal) => &mut nominal.value,
        other => other,
    };
    let ConfigValue::Object(object) = object else {
        return err("const field assignment requires a struct or Record", span);
    };
    let Some((first, rest)) = fields.split_first() else {
        return err("const field assignment needs a field", span);
    };
    if rest.is_empty() {
        object.insert(first.clone(), value);
        return Ok(());
    }
    let Some(nested) = object.get_mut(first) else {
        return err(format!("unknown field '{first}' in const assignment"), span);
    };
    set_const_field(nested, rest, value, span)
}

fn scoped_value(
    name: &str,
    scopes: &[HashMap<String, ConfigValue>],
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
) -> Option<ConfigValue> {
    scopes
        .iter()
        .rev()
        .find_map(|scope| scope.get(name).cloned())
        .or_else(|| outer(name))
}

fn const_overload_matches(
    function: &FunctionDecl,
    type_arguments: &[SparType],
    supplied: &HashMap<String, ConfigValue>,
) -> bool {
    type_arguments.len() <= function.type_parameters.len()
        && supplied
            .keys()
            .all(|name| function.params.iter().any(|param| &param.name == name))
        && function.params.iter().all(|param| {
            supplied
                .get(&param.name)
                .is_some_and(|value| const_value_matches_type(value, &param.ty))
                || (param.default.is_some() && !supplied.contains_key(&param.name))
        })
}

fn const_value_matches_type(value: &ConfigValue, ty: &SparType) -> bool {
    match (value, ty) {
        (_, SparType::Any | SparType::TypeParameter(_)) => true,
        (ConfigValue::Str(_), SparType::Str) => true,
        (ConfigValue::Int(_), SparType::Int) => true,
        (ConfigValue::UInt(_), SparType::UInt) => true,
        (ConfigValue::Fixed(value), SparType::Fixed(kind)) => value.kind() == *kind,
        (ConfigValue::Float(_), SparType::Float) => true,
        (ConfigValue::Bool(_), SparType::Bool) => true,
        (ConfigValue::Object(_), SparType::InlineRecord) => true,
        (ConfigValue::Nominal(value), SparType::Named(name)) => value.identity.name == *name,
        (ConfigValue::Nominal(value), SparType::Applied { name, .. }) => {
            value.identity.name == *name
        }
        (ConfigValue::List(values), SparType::List(element)) => values
            .iter()
            .all(|value| const_value_matches_type(value, element)),
        (value, SparType::Union(members)) => members
            .iter()
            .any(|member| const_value_matches_type(value, member)),
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)] // The evaluator context is borrowed through recursive calls.
fn invoke_const_function(
    function: &FunctionDecl,
    args: &[CallArg],
    receiver: Option<ConfigValue>,
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
    span: &Span,
    supplied: Option<HashMap<String, ConfigValue>>,
) -> Result<(Option<ConfigValue>, Option<ConfigValue>), ConstError> {
    let mut supplied = match supplied {
        Some(supplied) => supplied,
        None => eval_const_arguments(args, outer, program, depth + 1, steps)?,
    };
    let provider = function
        .name
        .rsplit_once("::")
        .map(|(namespace, _)| namespace);
    let provider_outer = |name: &str| {
        if name == CONST_PROVIDER_KEY {
            return provider.map(|namespace| ConfigValue::Str(namespace.to_string()));
        }
        provider
            .and_then(|namespace| outer(&format!("{namespace}::{name}")))
            .or_else(|| outer(name))
    };
    let mut params = HashMap::new();
    if let Some(receiver) = receiver {
        params.insert("self".to_string(), receiver);
    }
    for param in &function.params {
        if param.name == "self" && params.contains_key("self") {
            continue;
        }
        let value = if let Some(value) = supplied.remove(&param.name) {
            value
        } else if let Some(default) = &param.default {
            eval_inner(
                default,
                &|name| params.get(name).cloned().or_else(|| provider_outer(name)),
                &param.span,
                Some(program),
                depth + 1,
                steps,
            )?
        } else {
            return err(format!("missing argument '{}'", param.name), span);
        };
        params.insert(param.name.clone(), value);
    }
    if let Some(name) = supplied.keys().next() {
        return err(format!("unknown argument '{name}'"), span);
    }
    let mut scopes = vec![params];
    let returned = match eval_const_statements(
        &function.body.stmts,
        &mut scopes,
        &provider_outer,
        program,
        depth + 1,
        steps,
        span,
    )? {
        ConstControl::Return(value) => value,
        ConstControl::Next => None,
        ConstControl::Break | ConstControl::Continue => {
            return err("loop control escaped const fn body", span);
        }
    };
    Ok((returned, scopes[0].get("self").cloned()))
}

fn eval_const_arguments(
    args: &[CallArg],
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
) -> Result<HashMap<String, ConfigValue>, ConstError> {
    let mut supplied = HashMap::new();
    for arg in args {
        if supplied.contains_key(&arg.param_name) {
            return err(
                format!("duplicate argument '{}'", arg.param_name),
                &arg.span,
            );
        }
        supplied.insert(
            arg.param_name.clone(),
            eval_inner(
                &arg.value,
                outer,
                &arg.span,
                Some(program),
                depth + 1,
                steps,
            )?,
        );
    }
    Ok(supplied)
}

fn eval_const_statements(
    statements: &[Statement],
    scopes: &mut Vec<HashMap<String, ConfigValue>>,
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
    span: &Span,
) -> Result<ConstControl, ConstError> {
    scopes.push(HashMap::new());
    let result = run_const_statements(statements, scopes, outer, program, depth, steps, span);
    scopes.pop();
    result
}

fn eval_const_expr_scoped(
    expr: &Expr,
    scopes: &mut Vec<HashMap<String, ConfigValue>>,
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
    span: &Span,
) -> Result<ConfigValue, ConstError> {
    match expr {
        Expr::Scope {
            statements,
            tail,
            span,
        } => {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", span);
            }
            *steps -= 1;
            let Some(tail) = tail else {
                return err("a const scope needs a trailing value expression", span);
            };
            scopes.push(HashMap::new());
            let result = (|| {
                match run_const_statements(
                    statements,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    span,
                )? {
                    ConstControl::Next => {}
                    _ => return err("control flow cannot leave a const scope expression", span),
                }
                eval_const_expr_scoped(tail, scopes, outer, program, depth + 1, steps, span)
            })();
            scopes.pop();
            result
        }
        Expr::Grouped(inner, _) => {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", span);
            }
            *steps -= 1;
            eval_const_expr_scoped(inner, scopes, outer, program, depth + 1, steps, span)
        }
        Expr::BinaryOp(op) => {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", &op.span);
            }
            *steps -= 1;
            if op.op == BinOp::Fallback {
                return eval_const_expr_scoped(
                    &op.lhs,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &op.span,
                )
                .or_else(|_| {
                    eval_const_expr_scoped(
                        &op.rhs,
                        scopes,
                        outer,
                        program,
                        depth + 1,
                        steps,
                        &op.span,
                    )
                });
            }
            let lhs = eval_const_expr_scoped(
                &op.lhs,
                scopes,
                outer,
                program,
                depth + 1,
                steps,
                &op.span,
            )?;
            if matches!((&op.op, &lhs), (BinOp::And, ConfigValue::Bool(false))) {
                return Ok(ConfigValue::Bool(false));
            }
            if matches!((&op.op, &lhs), (BinOp::Or, ConfigValue::Bool(true))) {
                return Ok(ConfigValue::Bool(true));
            }
            let rhs = eval_const_expr_scoped(
                &op.rhs,
                scopes,
                outer,
                program,
                depth + 1,
                steps,
                &op.span,
            )?;
            binary(&op.op, lhs, rhs, &op.span)
        }
        Expr::Call {
            name,
            type_arguments,
            args,
            span,
            ..
        } if program
            .items
            .iter()
            .any(|item| matches!(item, TopLevelItem::Struct(decl) if decl.name == *name)) =>
        {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", span);
            }
            *steps -= 1;
            let decl = program
                .items
                .iter()
                .find_map(|item| match item {
                    TopLevelItem::Struct(decl) if decl.name == *name => Some(decl),
                    _ => None,
                })
                .expect("guard found struct");
            let constructor = find_const_constructor(program, name);
            if constructor.is_some_and(|constructor| !constructor.is_const) {
                return err(
                    "runtime constructor cannot be used in a const initializer",
                    span,
                );
            }
            let mut supplied = HashMap::new();
            for arg in args {
                if supplied.contains_key(&arg.param_name) {
                    return err(
                        if constructor.is_some() {
                            format!("duplicate argument '{}'", arg.param_name)
                        } else {
                            format!("duplicate constructor field '{}'", arg.param_name)
                        },
                        &arg.span,
                    );
                }
                if constructor.is_none() && !decl.items.iter().any(
                    |item| matches!(item, ObjectItem::Field(field) if field.name == arg.param_name),
                ) {
                    return err(format!("struct '{name}' has no field '{}'", arg.param_name), &arg.span);
                }
                let value = eval_const_expr_scoped(
                    &arg.value,
                    scopes,
                    outer,
                    program,
                    depth + if constructor.is_some() { 2 } else { 1 },
                    steps,
                    &arg.span,
                )?;
                supplied.insert(arg.param_name.clone(), value);
            }
            build_const_struct(
                decl,
                type_arguments,
                args,
                span,
                &|name| scoped_value(name, scopes, outer),
                program,
                depth,
                steps,
                constructor,
                supplied,
            )
        }
        Expr::MethodCall {
            receiver,
            method,
            args,
            span,
            ..
        } => {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", span);
            }
            *steps -= 1;
            let receiver =
                eval_const_expr_scoped(receiver, scopes, outer, program, depth + 1, steps, span)?;
            let function = find_const_method(&receiver, method, span, program)?;
            let mut supplied = HashMap::new();
            for arg in args {
                if supplied.contains_key(&arg.param_name) {
                    return err(
                        format!("duplicate argument '{}'", arg.param_name),
                        &arg.span,
                    );
                }
                let value = eval_const_expr_scoped(
                    &arg.value,
                    scopes,
                    outer,
                    program,
                    depth + 3,
                    steps,
                    &arg.span,
                )?;
                supplied.insert(arg.param_name.clone(), value);
            }
            invoke_const_function(
                function,
                args,
                Some(receiver),
                &|name| scoped_value(name, scopes, outer),
                program,
                depth + 1,
                steps,
                span,
                Some(supplied),
            )?
            .0
            .ok_or_else(|| ConstError {
                message: format!("const method '{method}' did not return a value"),
                span: span.clone(),
            })
        }
        Expr::Call {
            name,
            type_arguments,
            args,
            span,
            ..
        } if !program
            .items
            .iter()
            .any(|item| matches!(item, TopLevelItem::Struct(decl) if decl.name == *name)) =>
        {
            if depth >= MAX_CONST_DEPTH || *steps == 0 {
                return err("constant evaluation limit exceeded", span);
            }
            *steps -= 1;
            let provider_name = match scoped_value(CONST_PROVIDER_KEY, scopes, outer) {
                Some(ConfigValue::Str(namespace)) if !name.contains("::") => {
                    Some(format!("{namespace}::{name}"))
                }
                _ => None,
            };
            let resolved_name = provider_name.as_deref().unwrap_or(name);
            let candidates: Vec<_> = program
                .items
                .iter()
                .filter_map(|item| match item {
                    TopLevelItem::Function(function) if function.name == resolved_name => {
                        Some(function)
                    }
                    _ => None,
                })
                .collect();
            let Some(first) = candidates.first() else {
                return err(
                    "function calls are not allowed in a const initializer",
                    span,
                );
            };
            if candidates.len() == 1 && !first.is_const {
                return err(
                    "runtime function calls are not allowed in a const initializer",
                    span,
                );
            }
            // Match eval_inner's argument depth in both overload and direct-call paths.
            let arg_depth = depth + if candidates.len() > 1 { 2 } else { 3 };
            let mut supplied = HashMap::new();
            for arg in args {
                if supplied.contains_key(&arg.param_name) {
                    return err(
                        format!("duplicate argument '{}'", arg.param_name),
                        &arg.span,
                    );
                }
                let value = eval_const_expr_scoped(
                    &arg.value, scopes, outer, program, arg_depth, steps, &arg.span,
                )?;
                supplied.insert(arg.param_name.clone(), value);
            }
            let function = if candidates.len() > 1 {
                let matching: Vec<_> = candidates
                    .iter()
                    .copied()
                    .filter(|function| const_overload_matches(function, type_arguments, &supplied))
                    .collect();
                if matching.len() != 1 {
                    return err(
                        format!("{} matching const overloads for '{name}'", matching.len()),
                        span,
                    );
                }
                matching[0]
            } else {
                first
            };
            if !function.is_const {
                return err(
                    "runtime function calls are not allowed in a const initializer",
                    span,
                );
            }
            invoke_const_function(
                function,
                args,
                None,
                &|name| scoped_value(name, scopes, outer),
                program,
                depth + 1,
                steps,
                span,
                Some(supplied),
            )?
            .0
            .ok_or_else(|| ConstError {
                message: format!("const fn '{name}' did not return a value"),
                span: span.clone(),
            })
        }
        _ => eval_inner(
            expr,
            &|name| scoped_value(name, scopes, outer),
            span,
            Some(program),
            depth,
            steps,
        ),
    }
}

fn run_const_statements(
    statements: &[Statement],
    scopes: &mut Vec<HashMap<String, ConfigValue>>,
    outer: &dyn Fn(&str) -> Option<ConfigValue>,
    program: &Program,
    depth: usize,
    steps: &mut usize,
    span: &Span,
) -> Result<ConstControl, ConstError> {
    for statement in statements {
        if *steps == 0 || depth >= MAX_CONST_DEPTH {
            return err("constant evaluation limit exceeded", span);
        }
        *steps -= 1;
        match statement {
            Statement::LocalVar(local) => {
                let value = eval_const_expr_scoped(
                    &local.value,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &local.span,
                )?;
                scopes.last_mut().unwrap().insert(local.name.clone(), value);
            }
            Statement::Assignment { name, value, span } => {
                let value =
                    eval_const_expr_scoped(value, scopes, outer, program, depth + 1, steps, span)?;
                let Some(scope) = scopes
                    .iter_mut()
                    .rev()
                    .find(|scope| scope.contains_key(name))
                else {
                    return err(format!("unknown local '{name}' in const fn"), span);
                };
                scope.insert(name.clone(), value);
            }
            Statement::FieldAssignment {
                base,
                fields,
                value,
                span,
            } => {
                let value =
                    eval_const_expr_scoped(value, scopes, outer, program, depth + 1, steps, span)?;
                let Some(target) = scopes
                    .iter_mut()
                    .rev()
                    .find_map(|scope| scope.get_mut(base))
                else {
                    return err(format!("unknown local '{base}' in const fn"), span);
                };
                set_const_field(target, fields, value, span)?;
            }
            Statement::Expression(expr, span) => {
                eval_const_expr_scoped(expr, scopes, outer, program, depth + 1, steps, span)?;
            }
            Statement::If(branch) => {
                let condition = eval_const_expr_scoped(
                    &branch.condition,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &branch.span,
                )?;
                let body = match condition {
                    ConfigValue::Bool(true) => &branch.then_stmts,
                    ConfigValue::Bool(false) => &branch.else_stmts,
                    _ => return err("const fn condition must be bool", &branch.span),
                };
                match eval_const_statements(
                    body,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &branch.span,
                )? {
                    ConstControl::Next => {}
                    flow => return Ok(flow),
                }
            }
            Statement::Return(ReturnValue::Expr(expr), span) => {
                let value =
                    eval_const_expr_scoped(expr, scopes, outer, program, depth + 1, steps, span)?;
                return Ok(ConstControl::Return(Some(value)));
            }
            Statement::Return(ReturnValue::Void, _) => {
                return Ok(ConstControl::Return(None));
            }
            Statement::While(looped) => loop {
                if *steps == 0 {
                    return err("constant evaluation limit exceeded", &looped.span);
                }
                *steps -= 1;
                if let Some(condition) = &looped.condition {
                    match eval_const_expr_scoped(
                        condition,
                        scopes,
                        outer,
                        program,
                        depth + 1,
                        steps,
                        &looped.span,
                    )? {
                        ConfigValue::Bool(true) => {}
                        ConfigValue::Bool(false) => break,
                        _ => return err("const fn condition must be bool", &looped.span),
                    }
                }
                match eval_const_statements(
                    &looped.body,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &looped.span,
                )? {
                    ConstControl::Next | ConstControl::Continue => {}
                    ConstControl::Break => break,
                    flow => return Ok(flow),
                }
            },
            Statement::For(looped) => {
                let items = eval_const_expr_scoped(
                    &looped.iterable,
                    scopes,
                    outer,
                    program,
                    depth + 1,
                    steps,
                    &looped.span,
                )?;
                let ConfigValue::List(items) = items else {
                    return err("const fn for loop needs a constant list", &looped.span);
                };
                for (index, item) in items.into_iter().enumerate() {
                    let mut binding = HashMap::new();
                    match &looped.binding {
                        ForBinding::Value { name, .. } => {
                            binding.insert(name.clone(), item);
                        }
                        ForBinding::Indexed {
                            index_name,
                            value_name,
                            ..
                        } => {
                            binding.insert(index_name.clone(), ConfigValue::Int(index as i64));
                            binding.insert(value_name.clone(), item);
                        }
                    }
                    scopes.push(binding);
                    let flow = eval_const_statements(
                        &looped.body,
                        scopes,
                        outer,
                        program,
                        depth + 1,
                        steps,
                        &looped.span,
                    );
                    scopes.pop();
                    match flow? {
                        ConstControl::Next | ConstControl::Continue => {}
                        ConstControl::Break => break,
                        flow => return Ok(flow),
                    }
                }
            }
            Statement::Break(_) => return Ok(ConstControl::Break),
            Statement::Continue(_) => return Ok(ConstControl::Continue),
            _ => return err("this statement cannot run in a const fn", span),
        }
    }
    Ok(ConstControl::Next)
}

fn overflow(what: &str, span: &Span) -> ConstError {
    ConstError {
        message: format!("integer overflow in constant {what}"),
        span: span.clone(),
    }
}

fn binary(
    op: &BinOp,
    lhs: ConfigValue,
    rhs: ConfigValue,
    span: &Span,
) -> Result<ConfigValue, ConstError> {
    use ConfigValue as V;
    let zero = || -> Result<V, ConstError> { err("division by zero in constant expression", span) };
    if let (V::Fixed(left), V::Fixed(right)) = (&lhs, &rhs) {
        if matches!(op, BinOp::Div | BinOp::Rem) && right.integer() == Some(0) {
            return zero();
        }
        return match left.checked_binary(*op, *right) {
            Some(crate::numeric::FixedOutcome::Number(value)) => Ok(V::Fixed(value)),
            Some(crate::numeric::FixedOutcome::Bool(value)) => Ok(V::Bool(value)),
            None => err(
                "integer overflow or invalid fixed-width operands in constant expression",
                span,
            ),
        };
    }
    Ok(match (op, lhs, rhs) {
        (BinOp::Add, V::Int(a), V::Int(b)) => {
            V::Int(a.checked_add(b).ok_or_else(|| overflow("addition", span))?)
        }
        (BinOp::Sub, V::Int(a), V::Int(b)) => V::Int(
            a.checked_sub(b)
                .ok_or_else(|| overflow("subtraction", span))?,
        ),
        (BinOp::Mul, V::Int(a), V::Int(b)) => V::Int(
            a.checked_mul(b)
                .ok_or_else(|| overflow("multiplication", span))?,
        ),
        (BinOp::Div, V::Int(_), V::Int(0)) | (BinOp::Rem, V::Int(_), V::Int(0)) => return zero(),
        (BinOp::Div, V::Int(a), V::Int(b)) => {
            V::Int(a.checked_div(b).ok_or_else(|| overflow("division", span))?)
        }
        (BinOp::Rem, V::Int(a), V::Int(b)) => V::Int(
            a.checked_rem(b)
                .ok_or_else(|| overflow("remainder", span))?,
        ),
        (BinOp::Add, V::UInt(a), V::UInt(b)) => {
            V::UInt(a.checked_add(b).ok_or_else(|| overflow("addition", span))?)
        }
        (BinOp::Sub, V::UInt(a), V::UInt(b)) => V::UInt(
            a.checked_sub(b)
                .ok_or_else(|| overflow("subtraction", span))?,
        ),
        (BinOp::Mul, V::UInt(a), V::UInt(b)) => V::UInt(
            a.checked_mul(b)
                .ok_or_else(|| overflow("multiplication", span))?,
        ),
        (BinOp::Div | BinOp::Rem, V::UInt(_), V::UInt(0)) => return zero(),
        (BinOp::Div, V::UInt(a), V::UInt(b)) => {
            V::UInt(a.checked_div(b).ok_or_else(|| overflow("division", span))?)
        }
        (BinOp::Rem, V::UInt(a), V::UInt(b)) => V::UInt(
            a.checked_rem(b)
                .ok_or_else(|| overflow("remainder", span))?,
        ),
        (BinOp::Add, V::Float(a), V::Float(b)) => V::Float(a + b),
        (BinOp::Sub, V::Float(a), V::Float(b)) => V::Float(a - b),
        (BinOp::Mul, V::Float(a), V::Float(b)) => V::Float(a * b),
        (BinOp::Div, V::Float(_), V::Float(b)) | (BinOp::Rem, V::Float(_), V::Float(b))
            if b == 0.0 =>
        {
            return zero()
        }
        (BinOp::Div, V::Float(a), V::Float(b)) => V::Float(a / b),
        (BinOp::Rem, V::Float(a), V::Float(b)) => V::Float(a % b),
        (BinOp::Add, V::Str(a), V::Str(b)) => V::Str(a + &b),
        (BinOp::And, V::Bool(a), V::Bool(b)) => V::Bool(a && b),
        (BinOp::Or, V::Bool(a), V::Bool(b)) => V::Bool(a || b),
        (BinOp::Eq, a, b) => V::Bool(compare(&a, &b, span)? == std::cmp::Ordering::Equal),
        (BinOp::NotEq, a, b) => V::Bool(compare(&a, &b, span)? != std::cmp::Ordering::Equal),
        (BinOp::Lt, a, b) => V::Bool(compare(&a, &b, span)? == std::cmp::Ordering::Less),
        (BinOp::Gt, a, b) => V::Bool(compare(&a, &b, span)? == std::cmp::Ordering::Greater),
        (BinOp::LtEq, a, b) => V::Bool(compare(&a, &b, span)? != std::cmp::Ordering::Greater),
        (BinOp::GtEq, a, b) => V::Bool(compare(&a, &b, span)? != std::cmp::Ordering::Less),
        (BinOp::Fallback, ..) => return err("`??` is not allowed in a const initializer", span),
        _ => {
            return err(
                "operand types do not match for this constant expression",
                span,
            )
        }
    })
}

fn compare(
    a: &ConfigValue,
    b: &ConfigValue,
    span: &Span,
) -> Result<std::cmp::Ordering, ConstError> {
    use ConfigValue as V;
    match (a, b) {
        (V::Int(a), V::Int(b)) => Ok(a.cmp(b)),
        (V::UInt(a), V::UInt(b)) => Ok(a.cmp(b)),
        (V::Fixed(a), V::Fixed(b)) if a.kind() == b.kind() => {
            if let (Some(left), Some(right)) = (a.integer(), b.integer()) {
                Ok(left.cmp(&right))
            } else if let (
                crate::numeric::FixedValue::F32(left),
                crate::numeric::FixedValue::F32(right),
            ) = (a, b)
            {
                left.partial_cmp(right)
                    .map_or_else(|| err("cannot compare NaN in a constant", span), Ok)
            } else {
                unreachable!()
            }
        }
        (V::Float(a), V::Float(b)) => a
            .partial_cmp(b)
            .map_or_else(|| err("cannot compare NaN in a constant", span), Ok),
        (V::Str(a), V::Str(b)) => Ok(a.cmp(b)),
        (V::Bool(a), V::Bool(b)) => Ok(a.cmp(b)),
        _ => err(
            "operand types do not match for this constant comparison",
            span,
        ),
    }
}

// ── program-level checking ───────────────────────────────────────────────────

/// Validates every `const` in `program`. Returns the values of the top-level constants.
pub fn check_program(program: &Program) -> (HashMap<String, ConfigValue>, Vec<SparError>) {
    check_program_with_imports(program, &HashMap::new())
}

pub(crate) fn check_program_with_imports(
    program: &Program,
    imports: &HashMap<String, crate::loader::LoadedImport>,
) -> (HashMap<String, ConfigValue>, Vec<SparError>) {
    let mut eval_program = Cow::Borrowed(program);
    for (alias, imported) in imports {
        for (name, structure) in &imported.structs {
            let mut structure = structure.clone();
            structure.name = format!("{alias}::{name}");
            let owner = structure.name.clone();
            let origin = structure.origin.as_ref().map(|(path, _)| path.clone());
            eval_program
                .to_mut()
                .items
                .push(TopLevelItem::Struct(structure));
            let methods: Vec<_> = imported
                .methods
                .get(name)
                .into_iter()
                .flatten()
                .filter(|method| method.declaration.function.is_const)
                .map(|method| {
                    let mut declaration = method.declaration.clone();
                    declaration.function.name = format!("{alias}::{}", declaration.function.name);
                    declaration
                })
                .collect();
            if !methods.is_empty() {
                eval_program
                    .to_mut()
                    .items
                    .push(TopLevelItem::Impl(ImplDecl {
                        origin,
                        trait_name: None,
                        target: SparType::Named(owner),
                        type_parameters: Vec::new(),
                        methods,
                        span: imported.structs[name].span.clone(),
                        end_line: 0,
                    }));
            }
        }
        for (name, function) in &imported.functions {
            if function.is_const && imported.exports.contains(name) {
                let mut function = function.clone();
                function.name = format!("{alias}::{name}");
                eval_program
                    .to_mut()
                    .items
                    .push(TopLevelItem::Function(function));
            }
        }
        for function in &imported.private_const_functions {
            let mut function = function.clone();
            function.name = format!("{alias}::{}", function.name);
            eval_program
                .to_mut()
                .items
                .push(TopLevelItem::Function(function));
        }
    }
    let imported_values = imports
        .iter()
        .flat_map(|(alias, import)| {
            import
                .constants
                .iter()
                .map(move |(name, value)| (format!("{alias}::{name}"), value.clone()))
        })
        .collect();
    let private_import_values = imports
        .iter()
        .flat_map(|(alias, import)| {
            import
                .const_values
                .iter()
                .map(move |(name, value)| (format!("{alias}::{name}"), value.clone()))
        })
        .collect();
    let mut checker = Checker {
        program: &eval_program,
        decls: HashMap::new(),
        values: imported_values,
        private_import_values,
        visiting: HashSet::new(),
        errors: Vec::new(),
    };
    for item in &program.items {
        if let TopLevelItem::Var(decl) = item {
            if decl.is_const {
                checker.decls.insert(decl.name.clone(), decl);
            }
        }
    }
    let mut names: Vec<&String> = checker.decls.keys().collect();
    names.sort();
    for name in names.into_iter().cloned().collect::<Vec<_>>() {
        checker.global(&name);
    }
    for item in &program.items {
        match item {
            TopLevelItem::Function(f) => checker.function(&f.params, &f.body.stmts),
            TopLevelItem::Impl(block) => {
                for method in &block.methods {
                    checker.function(&method.function.params, &method.function.body.stmts);
                }
            }
            TopLevelItem::Statement(stmt) => {
                let mut scopes = vec![HashMap::new()];
                checker.statement(stmt, &mut scopes);
            }
            _ => {}
        }
    }
    (checker.values, checker.errors)
}

struct Checker<'a> {
    program: &'a Program,
    decls: HashMap<String, &'a VarDecl>,
    values: HashMap<String, ConfigValue>,
    private_import_values: HashMap<String, ConfigValue>,
    visiting: HashSet<String>,
    errors: Vec<SparError>,
}

type Scopes = Vec<HashMap<String, Option<ConfigValue>>>;

impl<'a> Checker<'a> {
    fn push_error(&mut self, error: ConstError) {
        self.errors.push(SparError::ResolveError {
            message: error.message,
            hint: None,
            span: error.span,
        });
    }

    /// Value of top-level const `name`, evaluating it (once) on first use.
    fn global(&mut self, name: &str) -> Option<ConfigValue> {
        if let Some(value) = self.values.get(name) {
            return Some(value.clone());
        }
        let decl = *self.decls.get(name)?;
        if self.visiting.len() >= MAX_CONST_DEPTH {
            self.push_error(ConstError {
                message: "constant evaluation limit exceeded".into(),
                span: decl.span.clone(),
            });
            return None;
        }
        if !self.visiting.insert(name.to_string()) {
            self.errors.push(SparError::ResolveError {
                message: format!("const '{name}' depends on itself"),
                hint: None,
                span: decl.span.clone(),
            });
            return None;
        }
        let result = match &decl.value {
            None => Err(ConstError {
                message: format!("const '{name}' needs an initializer"),
                span: decl.span.clone(),
            }),
            Some(expr) => {
                let deps = referenced_names(expr, self.program);
                let mut resolved = HashMap::new();
                for dep in deps {
                    if let Some(v) = self.global(&dep) {
                        resolved.insert(dep, v);
                    }
                }
                eval_with_program(
                    expr,
                    &|n| {
                        resolved
                            .get(n)
                            .cloned()
                            .or_else(|| self.private_import_values.get(n).cloned())
                    },
                    &decl.span,
                    Some(self.program),
                )
            }
        };
        self.visiting.remove(name);
        match result {
            Ok(value) => {
                self.values.insert(name.to_string(), value.clone());
                Some(value)
            }
            Err(error) => {
                self.push_error(error);
                None
            }
        }
    }

    fn lookup(&mut self, name: &str, scopes: &Scopes) -> Option<ConfigValue> {
        for scope in scopes.iter().rev() {
            if let Some(entry) = scope.get(name) {
                return entry.clone();
            }
        }
        self.global(name)
    }

    fn function(&mut self, params: &[Param], body: &[FuncStmt]) {
        let mut scope = HashMap::new();
        for param in params {
            scope.insert(param.name.clone(), None);
        }
        let mut scopes = vec![scope];
        self.block(body, &mut scopes);
    }

    fn block(&mut self, body: &[FuncStmt], scopes: &mut Scopes) {
        scopes.push(HashMap::new());
        for stmt in body {
            self.statement(stmt, scopes);
        }
        scopes.pop();
    }

    fn statement(&mut self, stmt: &FuncStmt, scopes: &mut Scopes) {
        match stmt {
            FuncStmt::LocalVar(local) => {
                let entry = if local.is_const {
                    let mut resolved = HashMap::new();
                    for dep in referenced_names(&local.value, self.program) {
                        if let Some(v) = self.lookup(&dep, scopes) {
                            resolved.insert(dep, v);
                        }
                    }
                    match eval_with_program(
                        &local.value,
                        &|n| {
                            resolved
                                .get(n)
                                .cloned()
                                .or_else(|| self.private_import_values.get(n).cloned())
                        },
                        &local.span,
                        Some(self.program),
                    ) {
                        Ok(value) => Some(value),
                        Err(error) => {
                            self.push_error(error);
                            None
                        }
                    }
                } else {
                    None
                };
                if let Some(scope) = scopes.last_mut() {
                    scope.insert(local.name.clone(), entry);
                }
            }
            FuncStmt::If(branch) => {
                self.block(&branch.then_stmts, scopes);
                self.block(&branch.else_stmts, scopes);
            }
            FuncStmt::For(looped) => {
                let mut scope = HashMap::new();
                match &looped.binding {
                    ForBinding::Value { name, .. } => {
                        scope.insert(name.clone(), None);
                    }
                    ForBinding::Indexed {
                        index_name,
                        value_name,
                        ..
                    } => {
                        scope.insert(index_name.clone(), None);
                        scope.insert(value_name.clone(), None);
                    }
                }
                scopes.push(scope);
                self.block(&looped.body, scopes);
                scopes.pop();
            }
            FuncStmt::While(looped) => self.block(&looped.body, scopes),
            FuncStmt::Try(attempt) => {
                self.block(&attempt.body, scopes);
                let mut scope = HashMap::new();
                if let Some(name) = &attempt.catch_name {
                    scope.insert(name.clone(), None);
                }
                scopes.push(scope);
                self.block(&attempt.handler, scopes);
                scopes.pop();
            }
            _ => {}
        }
    }
}

/// Bare names an initializer mentions (used to pre-resolve constants it depends on).
fn referenced_names(expr: &Expr, program: &Program) -> Vec<String> {
    let mut out = Vec::new();
    collect(expr, program, &mut HashSet::new(), &mut out);
    out
}

fn collect(
    expr: &Expr,
    program: &Program,
    constructing: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    match expr {
        Expr::Scope {
            statements, tail, ..
        } => {
            let mut local = HashSet::new();
            for statement in statements {
                let mut names = Vec::new();
                collect_statements(
                    std::slice::from_ref(statement),
                    program,
                    constructing,
                    &mut names,
                );
                out.extend(names.into_iter().filter(|name| !local.contains(name)));
                if let Statement::LocalVar(decl) = statement {
                    local.insert(decl.name.clone());
                }
            }
            if let Some(tail) = tail {
                let mut names = Vec::new();
                collect(tail, program, constructing, &mut names);
                out.extend(names.into_iter().filter(|name| !local.contains(name)));
            }
        }
        Expr::NamespaceRef(reference) => {
            out.push(reference.segments.join("::"));
        }
        Expr::Grouped(inner, _) => collect(inner, program, constructing, out),
        Expr::String(text) => {
            for part in &text.parts {
                if let StringPart::Expr(value) = part {
                    collect(value, program, constructing, out);
                }
            }
        }
        Expr::Cast { value, .. } | Expr::TupleField { base: value, .. } => {
            collect(value, program, constructing, out)
        }
        Expr::Index { source, index, .. } => {
            collect(source, program, constructing, out);
            collect(index, program, constructing, out);
        }
        Expr::Comprehension {
            var_name,
            source,
            body,
            ..
        } => {
            collect(source, program, constructing, out);
            let mut names = Vec::new();
            collect(body, program, constructing, &mut names);
            out.extend(names.into_iter().filter(|name| name != var_name));
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect(scrutinee, program, constructing, out);
            for arm in arms {
                let mut names = Vec::new();
                if let Some(guard) = &arm.guard {
                    collect(guard, program, constructing, &mut names);
                }
                collect(&arm.body, program, constructing, &mut names);
                let bound = match &arm.pattern {
                    Pattern::Variant { bindings, .. } | Pattern::Struct { bindings, .. } => {
                        bindings
                            .iter()
                            .map(|binding| binding.local.as_str())
                            .collect::<Vec<_>>()
                    }
                    Pattern::OptionSome { binding, .. }
                    | Pattern::ResultOk { binding, .. }
                    | Pattern::ResultErr { binding, .. }
                    | Pattern::Type { binding, .. } => binding.iter().map(String::as_str).collect(),
                    _ => Vec::new(),
                };
                out.extend(
                    names
                        .into_iter()
                        .filter(|name| !bound.contains(&name.as_str())),
                );
            }
        }
        Expr::Unary { operand, .. } => collect(operand, program, constructing, out),
        Expr::BinaryOp(op) => {
            collect(&op.lhs, program, constructing, out);
            collect(&op.rhs, program, constructing, out);
        }
        Expr::List(items, _) | Expr::Tuple(items, _) => {
            for item in items {
                collect(item, program, constructing, out);
            }
        }
        Expr::FieldAccess { base, .. } => collect(base, program, constructing, out),
        Expr::Object(items, _) => {
            for item in items {
                match item {
                    ObjectItem::Field(field) => {
                        if let Some(FieldValue::Expr(value)) = &field.value {
                            collect(value, program, constructing, out);
                        }
                    }
                    ObjectItem::Spread(spread) => collect(&spread.expr, program, constructing, out),
                    ObjectItem::MapEntry { key, value, .. } => {
                        collect(key, program, constructing, out);
                        collect(value, program, constructing, out);
                    }
                }
            }
        }
        Expr::Call { name, args, .. } => {
            for arg in args {
                collect(&arg.value, program, constructing, out);
            }
            if !constructing.insert(name.clone()) {
                return;
            }
            if let Some(decl) = program.items.iter().find_map(|item| match item {
                TopLevelItem::Struct(decl) if decl.name == *name => Some(decl),
                _ => None,
            }) {
                for field in decl.type_decl().fields {
                    if !args.iter().any(|arg| arg.param_name == field.name) {
                        if let Some(default) = field.default {
                            collect(&default, program, constructing, out);
                        }
                    }
                }
            } else if let Some(function) = program.items.iter().find_map(|item| match item {
                TopLevelItem::Function(function) if function.name == *name && function.is_const => {
                    Some(function)
                }
                _ => None,
            }) {
                for param in &function.params {
                    if !args.iter().any(|arg| arg.param_name == param.name) {
                        if let Some(default) = &param.default {
                            collect(default, program, constructing, out);
                        }
                    }
                }
                collect_statements(&function.body.stmts, program, constructing, out);
            }
            constructing.remove(name);
        }
        Expr::MethodCall { receiver, args, .. } => {
            collect(receiver, program, constructing, out);
            for arg in args {
                collect(&arg.value, program, constructing, out);
            }
        }
        Expr::StructuredPipe { input, stage, .. } => {
            collect(input, program, constructing, out);
            collect(stage, program, constructing, out);
        }
        _ => {}
    }
}

fn collect_statements(
    statements: &[Statement],
    program: &Program,
    constructing: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    for statement in statements {
        match statement {
            Statement::LocalVar(local) => collect(&local.value, program, constructing, out),
            Statement::Assignment { value, .. }
            | Statement::FieldAssignment { value, .. }
            | Statement::Expression(value, _)
            | Statement::Return(ReturnValue::Expr(value), _) => {
                collect(value, program, constructing, out)
            }
            Statement::If(branch) => {
                collect(&branch.condition, program, constructing, out);
                collect_statements(&branch.then_stmts, program, constructing, out);
                collect_statements(&branch.else_stmts, program, constructing, out);
            }
            Statement::While(looped) => {
                if let Some(condition) = &looped.condition {
                    collect(condition, program, constructing, out);
                }
                collect_statements(&looped.body, program, constructing, out);
            }
            Statement::For(looped) => {
                collect(&looped.iterable, program, constructing, out);
                collect_statements(&looped.body, program, constructing, out);
            }
            _ => {}
        }
    }
}
