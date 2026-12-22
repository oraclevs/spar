//! Keep selectively imported implementation details in their declaring scope.
use crate::ast::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;

type AliasMap = HashMap<String, (Vec<TypeParameter>, SparType, crate::error::Span)>;

#[derive(Default)]
struct Remapping {
    identifiers: HashMap<String, String>,
    types: HashMap<String, SparType>,
    aliases: AliasMap,
    fixed_length_constants: Option<HashMap<String, crate::ConfigValue>>,
    const_program: Option<Program>,
    fixed_length_errors: RefCell<Vec<crate::error::SparError>>,
}

pub(crate) fn normalize_fixed_list_lengths(
    program: &mut Program,
    constants: HashMap<String, crate::ConfigValue>,
) -> Result<(), Vec<crate::error::SparError>> {
    let mapping = Remapping {
        fixed_length_constants: Some(constants),
        const_program: Some(program.clone()),
        ..Default::default()
    };
    for item in &mut program.items {
        visit_item(item, &mapping, &mut HashSet::new());
    }
    let errors = mapping.fixed_length_errors.into_inner();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn normalize_fixed_length_type(
    ty: &mut SparType,
    constants: &HashMap<String, crate::ConfigValue>,
    program: Option<&Program>,
    errors: &mut Vec<crate::error::SparError>,
) {
    match ty {
        SparType::FixedList { element, length } => {
            normalize_fixed_length_type(element, constants, program, errors);
            normalize_const_length(length, constants, program, errors);
        }
        SparType::ConstLength(length) => normalize_const_length(length, constants, program, errors),
        SparType::List(element) => normalize_fixed_length_type(element, constants, program, errors),
        SparType::Tuple(items) | SparType::Union(items) => {
            for item in items {
                normalize_fixed_length_type(item, constants, program, errors);
            }
        }
        SparType::Applied { arguments, .. } => {
            for argument in arguments {
                normalize_named_const_argument(argument, constants);
                normalize_fixed_length_type(argument, constants, program, errors);
            }
        }
        SparType::Function {
            params,
            return_type,
        } => {
            for param in params {
                normalize_fixed_length_type(&mut param.ty, constants, program, errors);
            }
            normalize_fixed_length_type(return_type, constants, program, errors);
        }
        _ => {}
    }
}

fn normalize_named_const_argument(
    argument: &mut SparType,
    constants: &HashMap<String, crate::ConfigValue>,
) {
    let SparType::Named(name) = argument else {
        return;
    };
    let value = match constants.get(name) {
        Some(crate::ConfigValue::Int(value)) if *value >= 0 => usize::try_from(*value).ok(),
        Some(crate::ConfigValue::UInt(value)) => usize::try_from(*value).ok(),
        _ => None,
    };
    if let Some(value) = value {
        *argument = SparType::ConstLength(Box::new(FixedListLength::Resolved(value)));
    }
}

fn normalize_const_length(
    length: &mut FixedListLength,
    constants: &HashMap<String, crate::ConfigValue>,
    program: Option<&Program>,
    errors: &mut Vec<crate::error::SparError>,
) {
    let FixedListLength::Expression { source, span } = length else {
        return;
    };
    let result = crate::lexer::Lexer::new(source)
        .tokenize()
        .and_then(crate::parser::parse_expression_tokens)
        .map_err(|error| error.to_string())
        .and_then(|expr| {
            crate::constants::eval_with_program(
                &expr,
                &|name| constants.get(name).cloned(),
                span,
                program,
            )
            .map_err(|error| error.message)
        });
    let value = match result {
        Ok(crate::ConfigValue::Int(value)) if value >= 0 => usize::try_from(value).ok(),
        Ok(crate::ConfigValue::UInt(value)) => usize::try_from(value).ok(),
        Ok(_) => None,
        Err(message) => {
            errors.push(crate::error::SparError::ResolveError {
                message: format!("FixedList length is not a compile-time integer: {message}"),
                hint: None,
                span: span.clone(),
            });
            return;
        }
    };
    match value {
        Some(value) => *length = FixedListLength::Resolved(value),
        None => errors.push(crate::error::SparError::ResolveError {
            message: "FixedList length must be a nonnegative compile-time integer".into(),
            hint: None,
            span: span.clone(),
        }),
    }
}

pub(crate) fn expand_aliases(program: &mut Program) -> Result<(), Vec<crate::error::SparError>> {
    let aliases: AliasMap = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Type(decl) => decl.alias.as_ref().map(|alias| {
                (
                    decl.name.clone(),
                    (
                        decl.type_parameters.clone(),
                        alias.clone(),
                        decl.name_span.clone(),
                    ),
                )
            }),
            _ => None,
        })
        .collect();
    if aliases.is_empty() {
        return Ok(());
    }
    let mut errors = Vec::new();
    for (name, (_, target, _)) in &aliases {
        if let Err(error) = expand_alias_type(target, &aliases, &mut vec![name.clone()]) {
            if !errors
                .iter()
                .any(|existing: &crate::error::SparError| existing.to_string() == error.to_string())
            {
                errors.push(error);
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let mapping = Remapping {
        aliases,
        ..Default::default()
    };
    for item in &mut program.items {
        visit_item(item, &mapping, &mut HashSet::new());
    }
    Ok(())
}

fn expand_alias_type(
    value: &SparType,
    aliases: &AliasMap,
    stack: &mut Vec<String>,
) -> Result<SparType, crate::error::SparError> {
    let (name, arguments) = match value {
        SparType::Named(name) => (name, &[][..]),
        SparType::Applied { name, arguments } => (name, arguments.as_slice()),
        _ => {
            return Ok(match value {
                SparType::List(inner) => {
                    SparType::List(Box::new(expand_alias_type(inner, aliases, stack)?))
                }
                SparType::FixedList { element, length } => SparType::FixedList {
                    element: Box::new(expand_alias_type(element, aliases, stack)?),
                    length: length.clone(),
                },
                SparType::Tuple(items) => SparType::Tuple(
                    items
                        .iter()
                        .map(|item| expand_alias_type(item, aliases, stack))
                        .collect::<Result<_, _>>()?,
                ),
                SparType::Union(items) => SparType::union(
                    items
                        .iter()
                        .map(|item| expand_alias_type(item, aliases, stack))
                        .collect::<Result<_, _>>()?,
                ),
                SparType::Function {
                    params,
                    return_type,
                } => SparType::Function {
                    params: params
                        .iter()
                        .map(|param| {
                            Ok(CallableParamType {
                                name: param.name.clone(),
                                ty: expand_alias_type(&param.ty, aliases, stack)?,
                            })
                        })
                        .collect::<Result<_, crate::error::SparError>>()?,
                    return_type: Box::new(expand_alias_type(return_type, aliases, stack)?),
                },
                other => other.clone(),
            });
        }
    };
    let expanded_arguments = arguments
        .iter()
        .map(|argument| expand_alias_type(argument, aliases, stack))
        .collect::<Result<Vec<_>, _>>()?;
    let Some((parameters, target, span)) = aliases.get(name) else {
        return Ok(match value {
            SparType::Applied { .. } => SparType::Applied {
                name: name.clone(),
                arguments: expanded_arguments,
            },
            _ => value.clone(),
        });
    };
    if parameters.len() != expanded_arguments.len() {
        return Ok(match value {
            SparType::Applied { .. } => SparType::Applied {
                name: name.clone(),
                arguments: expanded_arguments,
            },
            _ => value.clone(),
        });
    }
    if stack.contains(name) {
        let mut path = stack.clone();
        path.push(name.clone());
        return Err(crate::error::SparError::ResolveError {
            message: format!("recursive typeDef: {}", path.join(" -> ")),
            hint: None,
            span: span.clone(),
        });
    }
    stack.push(name.clone());
    let substitution = parameters
        .iter()
        .zip(expanded_arguments)
        .map(|(parameter, argument)| (parameter.name.clone(), argument))
        .collect();
    let target = crate::typechecker::substitute_type(target, &substitution);
    let expanded = expand_alias_type(&target, aliases, stack);
    stack.pop();
    expanded
}

pub(super) fn isolate(
    program: &mut Program,
    requested: &[ImportItem],
    path: &Path,
    package_import: bool,
) {
    for item in &mut program.items {
        match item {
            TopLevelItem::Struct(decl) => {
                decl.origin_package |= package_import;
                if decl.origin.is_none() {
                    decl.origin_private = decl.private;
                }
                decl.origin
                    .get_or_insert_with(|| (path.to_path_buf(), decl.name.clone()));
            }
            TopLevelItem::Enum(decl) => {
                decl.origin
                    .get_or_insert_with(|| (path.to_path_buf(), decl.name.clone()));
            }
            TopLevelItem::Trait(decl) => {
                decl.origin_package |= package_import;
                decl.origin.get_or_insert_with(|| path.to_path_buf());
                decl.origin_name.get_or_insert_with(|| decl.name.clone());
            }
            TopLevelItem::Impl(decl) => {
                decl.origin.get_or_insert_with(|| path.to_path_buf());
            }
            TopLevelItem::Task(decl) => {
                decl.origin
                    .get_or_insert_with(|| (path.to_path_buf(), decl.name.clone()));
            }
            _ => {}
        }
    }
    let public: HashSet<_> = requested.iter().map(|item| item.name.as_str()).collect();
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hash);
    let prefix = format!("sparModule{:x}", hash.finish());
    let names = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Var(decl) => Some(decl.name.clone()),
            TopLevelItem::Function(decl) => Some(decl.name.clone()),
            TopLevelItem::Struct(decl) => Some(decl.name.clone()),
            TopLevelItem::Type(decl) => Some(decl.name.clone()),
            TopLevelItem::Trait(decl) => Some(decl.name.clone()),
            TopLevelItem::Enum(decl) => Some(decl.name.clone()),
            TopLevelItem::Task(decl) => Some(decl.name.clone()),
            _ => None,
        })
        .filter(|name| !public.contains(name.as_str()))
        .map(|name| {
            let prefix = if name.starts_with(char::is_uppercase) {
                format!("S{}", &prefix[1..])
            } else {
                prefix.clone()
            };
            let replacement = format!("{prefix}{}{}", name[..1].to_uppercase(), &name[1..]);
            (name, replacement)
        })
        .collect::<HashMap<_, _>>();
    let names = Remapping {
        identifiers: names,
        ..Default::default()
    };
    for item in &mut program.items {
        visit_item(item, &names, &mut HashSet::new());
        match item {
            TopLevelItem::Var(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Function(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Struct(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Type(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Trait(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Enum(decl) => rename(&mut decl.name, &names),
            TopLevelItem::Task(decl) => rename(&mut decl.name, &names),
            _ => {}
        }
    }
}

pub(super) fn dependencies(item: &TopLevelItem) -> HashSet<String> {
    let mut result = HashSet::new();
    visit_item(&mut item.clone(), &Remapping::default(), &mut result);
    result
}

pub(super) fn remap_references(item: &mut TopLevelItem, names: &HashMap<String, String>) {
    let mapping = Remapping {
        identifiers: names.clone(),
        ..Default::default()
    };
    visit_item(item, &mapping, &mut HashSet::new());
}

pub(crate) fn substitute_default(value: &Expr, substitution: &HashMap<String, SparType>) -> Expr {
    let mut value = value.clone();
    let mapping = Remapping {
        types: substitution.clone(),
        ..Default::default()
    };
    expr(&mut value, &HashSet::new(), &mapping, &mut HashSet::new());
    value
}

fn ty(value: &mut SparType, names: &Remapping, out: &mut HashSet<String>) {
    if let Some(constants) = &names.fixed_length_constants {
        normalize_fixed_length_type(
            value,
            constants,
            names.const_program.as_ref(),
            &mut names.fixed_length_errors.borrow_mut(),
        );
    }
    let mut refs = Vec::new();
    super::collect_spar_type_refs(value, &mut refs);
    out.extend(refs);
    *value = crate::typechecker::substitute_type(value, &names.types);
    for (from, to) in &names.identifiers {
        super::rename_spar_type(value, from, to);
    }
    if !names.aliases.is_empty() {
        *value = expand_alias_type(value, &names.aliases, &mut Vec::new())
            .expect("alias cycles are checked before type annotations are expanded");
    }
}

fn rename(name: &mut String, names: &Remapping) {
    if let Some(replacement) = names.identifiers.get(name) {
        *name = replacement.clone();
    }
}

fn reference(
    name: &mut String,
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    if !locals.contains(name) {
        rename(name, names);
        out.insert(name.clone());
    }
}

fn call_reference(
    name: &mut String,
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    if let Some((namespace, suffix)) = name.split_once("::") {
        let (mut namespace, suffix) = (namespace.to_string(), suffix.to_string());
        reference(&mut namespace, &HashSet::new(), names, out);
        *name = format!("{namespace}::{suffix}");
    } else {
        reference(name, locals, names, out);
    }
}

fn function(function: &mut FunctionDecl, names: &Remapping, out: &mut HashSet<String>) {
    attributes(&mut function.attributes, names, out);
    parameter_bounds(&mut function.type_parameters, names, out);
    ty(&mut function.ret, names, out);
    let mut locals = HashSet::new();
    for parameter in &mut function.params {
        ty(&mut parameter.ty, names, out);
        if let Some(default) = &mut parameter.default {
            expr(default, &locals, names, out);
        }
        locals.insert(parameter.name.clone());
    }
    statements(&mut function.body.stmts, &locals, names, out);
}

fn attributes(attributes: &mut [Attribute], names: &Remapping, out: &mut HashSet<String>) {
    for attribute in attributes {
        if !matches!(
            attribute.name.as_str(),
            "cfg" | "derive" | "decorator" | "attribute"
        ) {
            reference(&mut attribute.name, &HashSet::new(), names, out);
        }
        for argument in &mut attribute.args {
            expr(&mut argument.value, &HashSet::new(), names, out);
        }
        for value in &mut attribute.positional {
            expr(value, &HashSet::new(), names, out);
        }
    }
}

fn parameter_bounds(
    parameters: &mut [TypeParameter],
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    for parameter in parameters {
        for bound in &mut parameter.bounds {
            rename(bound, names);
            out.insert(bound.clone());
        }
    }
}

fn visit_item(item: &mut TopLevelItem, names: &Remapping, out: &mut HashSet<String>) {
    let locals = HashSet::new();
    match item {
        TopLevelItem::Var(decl) => {
            attributes(&mut decl.attributes, names, out);
            if let Some(declared) = &mut decl.ty {
                ty(declared, names, out);
            }
            if let Some(value) = &mut decl.value {
                expr(value, &locals, names, out);
            }
        }
        TopLevelItem::Struct(decl) => {
            attributes(&mut decl.attributes, names, out);
            parameter_bounds(&mut decl.type_parameters, names, out);
            items(&mut decl.items, &locals, names, out)
        }
        TopLevelItem::Type(decl) => {
            if let Some(alias) = &mut decl.alias {
                ty(alias, names, out);
            }
            for field in &mut decl.fields {
                match &mut field.shape {
                    TypeFieldShape::Primitive(value) => ty(value, names, out),
                    TypeFieldShape::Named(name) => {
                        let mut value = SparType::Named(name.clone());
                        ty(&mut value, names, out);
                        field.shape = TypeFieldShape::Primitive(value);
                    }
                    TypeFieldShape::Applied { name, arguments } => {
                        let mut value = SparType::Applied {
                            name: name.clone(),
                            arguments: arguments.clone(),
                        };
                        ty(&mut value, names, out);
                        field.shape = TypeFieldShape::Primitive(value);
                    }
                    TypeFieldShape::TypeParameter(_) | TypeFieldShape::InlineRecord(_) => {}
                }
            }
        }
        TopLevelItem::Enum(decl) => {
            attributes(&mut decl.attributes, names, out);
            for variant in &mut decl.variants {
                attributes(&mut variant.attributes, names, out);
                for (_, field_type) in &mut variant.fields {
                    ty(field_type, names, out);
                }
            }
        }
        TopLevelItem::Trait(decl) => {
            for method in &mut decl.methods {
                function(&mut method.function, names, out);
            }
        }
        TopLevelItem::Function(decl) => function(decl, names, out),
        TopLevelItem::Impl(decl) => {
            parameter_bounds(&mut decl.type_parameters, names, out);
            ty(&mut decl.target, names, out);
            if let Some(trait_name) = &mut decl.trait_name {
                rename(trait_name, names);
                out.insert(trait_name.clone());
            }
            for method in &mut decl.methods {
                function(&mut method.function, names, out);
            }
        }
        TopLevelItem::FunctionGroup(group) => {
            for decl in &mut group.functions {
                function(decl, names, out);
            }
        }
        TopLevelItem::Task(decl) => {
            let locals: HashSet<String> =
                decl.params.iter().map(|param| param.name.clone()).collect();
            for dependency in &mut decl.depends_on {
                reference(&mut dependency.name, &HashSet::new(), names, out);
                for argument in &mut dependency.args {
                    expr(&mut argument.value, &locals, names, out);
                }
            }
            for param in &mut decl.params {
                ty(&mut param.ty, names, out);
                if let Some(default) = &mut param.default {
                    expr(default, &HashSet::new(), names, out);
                }
            }
            for value in [
                &mut decl.description,
                &mut decl.default,
                &mut decl.quiet,
                &mut decl.private,
                &mut decl.group,
                &mut decl.confirm,
                &mut decl.cwd,
            ]
            .into_iter()
            .flatten()
            {
                expr(value, &HashSet::new(), names, out);
            }
            for (_, value) in &mut decl.env {
                expr(value, &HashSet::new(), names, out);
            }
            for block in &mut decl.run_blocks {
                match &mut block.body {
                    RunBody::Native(value) => shell(value, &locals, names, out),
                    RunBody::Bash(commands) => {
                        for command in commands {
                            for part in &mut command.parts {
                                if let ShellTemplatePart::Expr(value) = part {
                                    expr(value, &locals, names, out);
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn statements(
    body: &mut [Statement],
    outer: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    let mut locals = outer.clone();
    for statement in body {
        match statement {
            Statement::TupleBinding {
                names: bindings,
                ty: declared,
                value,
                ..
            } => {
                if let Some(declared) = declared {
                    ty(declared, names, out);
                }
                expr(value, &locals, names, out);
                for (name, _) in bindings {
                    locals.insert(name.clone());
                }
            }
            Statement::LocalVar(decl) => {
                if let Some(value) = &mut decl.ty {
                    ty(value, names, out);
                }
                expr(&mut decl.value, &locals, names, out);
                locals.insert(decl.name.clone());
            }
            Statement::Assignment { name, value, .. } => {
                reference(name, &locals, names, out);
                expr(value, &locals, names, out);
            }
            Statement::FieldAssignment { base, value, .. } => {
                reference(base, &locals, names, out);
                expr(value, &locals, names, out);
            }
            Statement::Expression(value, _) | Statement::Return(ReturnValue::Expr(value), _) => {
                expr(value, &locals, names, out)
            }
            Statement::If(branch) => {
                expr(&mut branch.condition, &locals, names, out);
                statements(&mut branch.then_stmts, &locals, names, out);
                statements(&mut branch.else_stmts, &locals, names, out);
            }
            Statement::For(looped) => {
                expr(&mut looped.iterable, &locals, names, out);
                let mut nested = locals.clone();
                match &looped.binding {
                    ForBinding::Value { name, .. } => {
                        nested.insert(name.clone());
                    }
                    ForBinding::Indexed {
                        index_name,
                        value_name,
                        ..
                    } => {
                        nested.insert(index_name.clone());
                        nested.insert(value_name.clone());
                    }
                }
                statements(&mut looped.body, &nested, names, out);
            }
            Statement::While(looped) => {
                if let Some(condition) = &mut looped.condition {
                    expr(condition, &locals, names, out);
                }
                statements(&mut looped.body, &locals, names, out);
            }
            Statement::Try(attempt) => {
                statements(&mut attempt.body, &locals, names, out);
                let mut nested = locals.clone();
                if let Some(name) = &attempt.catch_name {
                    nested.insert(name.clone());
                }
                statements(&mut attempt.handler, &nested, names, out);
            }
            Statement::Break(_)
            | Statement::Continue(_)
            | Statement::Return(ReturnValue::Void, _) => {}
        }
    }
}

fn items(
    body: &mut [ObjectItem],
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    for item in body {
        match item {
            ObjectItem::Field(field) => {
                attributes(&mut field.attributes, names, out);
                if let Some(value) = &mut field.ty {
                    ty(value, names, out);
                }
                match &mut field.value {
                    Some(FieldValue::Expr(value)) => expr(value, locals, names, out),
                    Some(FieldValue::Object(body)) => items(body, locals, names, out),
                    None => {}
                }
            }
            ObjectItem::Spread(spread) => expr(&mut spread.expr, locals, names, out),
            ObjectItem::MapEntry { key, value, .. } => {
                expr(key, locals, names, out);
                expr(value, locals, names, out);
            }
        }
    }
}

fn expr(value: &mut Expr, locals: &HashSet<String>, names: &Remapping, out: &mut HashSet<String>) {
    match value {
        Expr::Scope {
            statements: body,
            tail,
            ..
        } => {
            statements(body, locals, names, out);
            let mut inner = locals.clone();
            for statement in body {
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
                expr(tail, &inner, names, out);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            expr(scrutinee, locals, names, out);
            for arm in arms {
                let mut inner = locals.clone();
                match &mut arm.pattern {
                    Pattern::Variant {
                        enum_name,
                        bindings,
                        ..
                    } => {
                        reference(enum_name, &HashSet::new(), names, out);
                        inner.extend(bindings.iter().map(|binding| binding.local.clone()));
                    }
                    Pattern::Struct {
                        type_name,
                        bindings,
                        ..
                    } => {
                        reference(type_name, &HashSet::new(), names, out);
                        inner.extend(bindings.iter().map(|binding| binding.local.clone()));
                    }
                    Pattern::Type {
                        ty: target,
                        binding,
                        ..
                    } => {
                        ty(target, names, out);
                        if let Some(binding) = binding {
                            inner.insert(binding.clone());
                        }
                    }
                    Pattern::OptionSome { binding, .. }
                    | Pattern::ResultOk { binding, .. }
                    | Pattern::ResultErr { binding, .. } => {
                        if let Some(binding) = binding {
                            inner.insert(binding.clone());
                        }
                    }
                    Pattern::Wildcard(_) | Pattern::Literal(_, _) | Pattern::OptionNone(_) => {}
                }
                if let Some(guard) = &mut arm.guard {
                    expr(guard, &inner, names, out);
                }
                expr(&mut arm.body, &inner, names, out);
            }
        }
        Expr::NamespaceRef(reference_value) => {
            if reference_value.segments.len() == 1 {
                reference(&mut reference_value.segments[0], locals, names, out);
            } else if reference_value.segments.len() == 2 && reference_value.segments[0] == "global"
            {
                reference(
                    &mut reference_value.segments[1],
                    &HashSet::new(),
                    names,
                    out,
                );
            } else if let Some(first) = reference_value.segments.first_mut() {
                reference(first, locals, names, out);
            }
        }
        Expr::Call {
            name,
            type_arguments,
            args,
            ..
        } => {
            call_reference(name, locals, names, out);
            for argument in type_arguments {
                if let Some(constants) = &names.fixed_length_constants {
                    normalize_named_const_argument(argument, constants);
                }
                ty(argument, names, out);
            }
            for arg in args {
                expr(&mut arg.value, locals, names, out);
            }
        }
        Expr::FnCall(call) => {
            call_reference(&mut call.name, locals, names, out);
            for arg in &mut call.args {
                expr(&mut arg.value, locals, names, out);
            }
        }
        Expr::Closure {
            params,
            return_type,
            body,
            ..
        } => {
            for parameter in params.iter_mut() {
                if let Some(value) = &mut parameter.ty {
                    ty(value, names, out);
                }
            }
            if let Some(value) = return_type {
                ty(value, names, out);
            }
            let mut nested = locals.clone();
            nested.extend(params.iter().map(|param| param.name.clone()));
            match body {
                ClosureBody::Expr(value) => expr(value, &nested, names, out),
                ClosureBody::Block(body) => statements(&mut body.stmts, &nested, names, out),
            }
        }
        Expr::BinaryOp(operation) => {
            expr(&mut operation.lhs, locals, names, out);
            expr(&mut operation.rhs, locals, names, out);
        }
        Expr::Unary { operand: value, .. }
        | Expr::Grouped(value, _)
        | Expr::TupleField { base: value, .. }
        | Expr::Await { value, .. } => expr(value, locals, names, out),
        Expr::Cast { value, target, .. } => {
            expr(value, locals, names, out);
            ty(target, names, out);
        }
        Expr::FieldAccess { base, field, .. } => {
            if matches!(base.as_ref(), Expr::NamespaceRef(reference) if reference.segments == ["global"])
            {
                reference(field, &HashSet::new(), names, out);
            } else {
                expr(base, locals, names, out);
            }
        }
        Expr::MethodCall {
            receiver,
            type_arguments,
            args,
            ..
        } => {
            expr(receiver, locals, names, out);
            for argument in type_arguments {
                ty(argument, names, out);
            }
            for arg in args {
                expr(&mut arg.value, locals, names, out);
            }
        }
        Expr::StructuredPipe { input, stage, .. } => {
            expr(input, locals, names, out);
            expr(stage, locals, names, out);
        }
        Expr::List(values, _) | Expr::Tuple(values, _) => {
            for value in values {
                expr(value, locals, names, out);
            }
        }
        Expr::Index { source, index, .. } => {
            expr(source, locals, names, out);
            expr(index, locals, names, out);
        }
        Expr::Comprehension {
            var_name,
            source,
            body,
            ..
        } => {
            expr(source, locals, names, out);
            let mut nested = locals.clone();
            nested.insert(var_name.clone());
            expr(body, &nested, names, out);
        }
        Expr::Object(body, _) => items(body, locals, names, out),
        Expr::String(string) => {
            for part in &mut string.parts {
                if let StringPart::Expr(value) = part {
                    expr(value, locals, names, out);
                }
            }
        }
        Expr::Shell(value) | Expr::ExecShell(value) | Expr::CommandSubstitution(value) => {
            shell(value, locals, names, out)
        }
        Expr::Literal(_) => {}
    }
}

fn shell(
    value: &mut ShellExpr,
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    statements(&mut value.statements, locals, names, out);
    for (_, step) in &mut value.steps {
        match step {
            ShellStep::Command(value) => command(value, locals, names, out),
            ShellStep::Pipeline(values) => {
                for value in values {
                    command(value, locals, names, out);
                }
            }
            ShellStep::MixedPipeline(value) => {
                for command_value in value.input.iter_mut().chain(value.output.iter_mut()) {
                    command(command_value, locals, names, out);
                }
                for arg in &mut value.decoder.args {
                    expr(&mut arg.value, locals, names, out);
                }
                for stage in &mut value.stages {
                    expr(stage, locals, names, out);
                }
                if let Some(redirect) = &mut value.encoder_redirect {
                    word(&mut redirect.target, locals, names, out);
                }
            }
        }
    }
}

fn command(
    value: &mut ShellCommandExpr,
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    word(&mut value.program, locals, names, out);
    for environment in &mut value.environment {
        word(&mut environment.value, locals, names, out);
    }
    for argument in &mut value.args {
        word(argument, locals, names, out);
    }
    for redirect in [&mut value.stdin, &mut value.stdout, &mut value.stderr]
        .into_iter()
        .flatten()
    {
        word(&mut redirect.target, locals, names, out);
    }
    for redirect in &mut value.redirections {
        if let ShellFdRedirectTarget::File(file) = &mut redirect.target {
            word(&mut file.target, locals, names, out);
        }
    }
}

fn word(
    value: &mut ShellWord,
    locals: &HashSet<String>,
    names: &Remapping,
    out: &mut HashSet<String>,
) {
    for part in &mut value.parts {
        match part {
            ShellWordPart::Expr(value) => expr(value, locals, names, out),
            ShellWordPart::CommandSubstitution(value) => shell(value, locals, names, out),
            _ => {}
        }
    }
}
