use std::collections::{HashMap, HashSet};

use crate::ast::{
    Attribute, CallArg, CallableParamType, ClosureBody, ClosureParam, Expr, FieldValue,
    FunctionBody, Literal, LocalVarDecl, NamespaceRef, ObjectItem, Program, ReturnValue, SparType,
    Statement, StringPart, TopLevelItem, VarDecl,
};
use crate::error::SparError;
use crate::resolver::SymbolTable;

/// Compiler-owned metadata. Tooling can read this without evaluating source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributePhase {
    EarlyCompiler,
    Metadata,
    RuntimeInitializer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeRetention {
    Compiler,
    Runtime,
}

/// A checked scalar option retained for framework discovery. Enum values keep
/// their declared variant identity rather than being converted to strings.
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeAttributeValue {
    String(String),
    Int(i64),
    UInt(u64),
    Fixed(crate::numeric::FixedValue),
    Float(f64),
    Bool(bool),
    EnumVariant { type_name: String, variant: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeAttributeOption {
    pub name: String,
    pub value: RuntimeAttributeValue,
    /// True when the value came from the attribute schema's default.
    pub defaulted: bool,
    pub span: crate::Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeAttribute {
    /// Definition identity, not the potentially aliased name at the use site.
    pub identity: String,
    pub name: String,
    pub options: Vec<RuntimeAttributeOption>,
    pub span: crate::Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallableVisibility {
    Public,
    Private,
}

/// Metadata for a callable in one checked module of a compiled program.
/// `module` and `name` identify the declaration within that program. They are
/// discovery keys, not detached runtime handles or permission to invoke a
/// private declaration from another module.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeCallableMetadata {
    pub module: std::path::PathBuf,
    pub name: String,
    pub visibility: CallableVisibility,
    pub signature: SparType,
    pub type_parameters: Vec<crate::ast::TypeParameter>,
    /// Async declarations yield a promise when called.
    pub is_async: bool,
    /// A decorated callable keeps its source identity; generic targets use a
    /// factory for each concrete type while concrete targets use a global.
    pub decorated: bool,
    pub attributes: Vec<RuntimeAttribute>,
    pub span: crate::Span,
}

pub struct BuiltinAttributeSpec {
    pub identity: &'static str,
    pub name: &'static str,
    pub targets: &'static [&'static str],
    pub options: &'static [(&'static str, &'static str, &'static str)],
    pub documentation: &'static str,
    pub phase: AttributePhase,
}

pub const BUILTIN_ATTRIBUTE_SPECS: &[BuiltinAttributeSpec] = &[
    BuiltinAttributeSpec {
        identity: "builtin::cfg",
        name: "cfg",
        targets: &["function", "struct", "var"],
        options: &[("os", "OsTypes", "required")],
        documentation: "Include a declaration only when the selected compilation target matches the OS predicate.",
        phase: AttributePhase::EarlyCompiler,
    },
    BuiltinAttributeSpec {
        identity: "builtin::attribute",
        name: "attribute",
        targets: &["struct"],
        options: &[
            ("target", "AttributeTarget", "required"),
            ("retention", "AttributeRetention", "Compiler"),
        ],
        documentation: "Declare a typed metadata attribute from a struct's fields.",
        phase: AttributePhase::Metadata,
    },
    BuiltinAttributeSpec {
        identity: "builtin::derive",
        name: "derive",
        targets: &["struct"],
        options: &[],
        documentation: "Generate checked implementations of Debug, Clone, PartialEq, Eq, Hash or Default for a struct.",
        phase: AttributePhase::EarlyCompiler,
    },
    BuiltinAttributeSpec {
        identity: "builtin::decorator",
        name: "decorator",
        targets: &["function"],
        options: &[],
        documentation: "Declare a typed callable transformer or apply one to a function. The `next` callable is supplied by the compiler.",
        phase: AttributePhase::EarlyCompiler,
    },
    BuiltinAttributeSpec {
        identity: "builtin::constructor",
        name: "constructor",
        targets: &["method"],
        options: &[],
        documentation: "Designate the method that initializes a struct instance.",
        phase: AttributePhase::EarlyCompiler,
    },
    BuiltinAttributeSpec {
        identity: "builtin::deprecated",
        name: "deprecated",
        targets: &["function", "method", "struct", "field"],
        options: &[],
        documentation: "Mark an API as deprecated so its checked uses receive a lint diagnostic.",
        phase: AttributePhase::Metadata,
    },
];

pub const DERIVABLE_TRAITS: &[&str] = &["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"];
pub const ATTRIBUTE_TARGETS: &[&str] = &[
    "Function", "Struct", "Var", "Enum", "Variant", "Field", "Method",
];

fn decorator_option_is_constant(value: &Expr, span: &crate::Span) -> bool {
    matches!(value, Expr::NamespaceRef(reference) if reference.segments.len() == 2)
        || crate::constants::eval(value, &|_| None, span).is_ok()
}

/// Replace a decorated function with a checked wrapper around its private body.
/// Concrete wrappers initialize at startup; generic wrappers initialize for
/// each concrete type when first called.
pub(crate) fn expand_decorators(
    program: &mut Program,
    imports: &HashMap<String, crate::loader::LoadedImport>,
) -> Result<(), Vec<SparError>> {
    let mut errors = Vec::new();
    let mut decorators: HashMap<_, _> = program
        .items
        .iter()
        .filter_map(|item| {
            let TopLevelItem::Function(function) = item else {
                return None;
            };
            function
                .attributes
                .iter()
                .any(|attribute| attribute.name == "decorator" && attribute.positional.is_empty())
                .then(|| (function.name.clone(), function.clone()))
        })
        .collect();
    for (alias, imported) in imports {
        for function in imported.functions.values() {
            if function
                .attributes
                .iter()
                .any(|attribute| attribute.name == "decorator" && attribute.positional.is_empty())
            {
                decorators.insert(format!("{alias}::{}", function.name), function.clone());
            }
        }
    }
    for decorator in decorators.values() {
        let attribute = decorator
            .attributes
            .iter()
            .find(|attribute| attribute.name == "decorator")
            .unwrap();
        let Some(next) = decorator
            .params
            .last()
            .filter(|parameter| parameter.name == "next")
        else {
            errors.push(error(
                "decorator declaration requires a final injected `next` parameter",
                attribute,
            ));
            continue;
        };
        if !matches!(next.ty, SparType::Function { .. })
            || !crate::typechecker::is_assignable(&next.ty, &decorator.ret)
            || !crate::typechecker::is_assignable(&decorator.ret, &next.ty)
        {
            errors.push(error(
                "decorator must return the same callable type accepted by `next`",
                attribute,
            ));
        }
        if decorator.is_async {
            errors.push(error(
                "async decorator declarations are not supported in Core V1",
                attribute,
            ));
        }
        for option in decorator.params.iter().take(decorator.params.len() - 1) {
            if option.name == "next" {
                errors.push(error(
                    "`next` is reserved for the injected callable",
                    attribute,
                ));
            }
            if let Some(default) = &option.default {
                if !decorator_option_is_constant(default, &option.span) {
                    errors.push(error(
                        format!(
                            "decorator option `{}` default must be a compile-time constant",
                            option.name
                        ),
                        attribute,
                    ));
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut names: HashSet<String> = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Function(function) => Some(function.name.clone()),
            TopLevelItem::Var(variable) => Some(variable.name.clone()),
            _ => None,
        })
        .collect();
    let mut rewritten = Vec::new();
    for item in std::mem::take(&mut program.items) {
        let TopLevelItem::Function(mut function) = item else {
            rewritten.push(item);
            continue;
        };
        let applications: Vec<_> = function
            .attributes
            .iter()
            .filter(|attribute| attribute.name == "decorator" && !attribute.positional.is_empty())
            .cloned()
            .collect();
        if applications.is_empty() {
            rewritten.push(TopLevelItem::Function(function));
            continue;
        }
        if function
            .attributes
            .iter()
            .any(|attribute| attribute.name == "decorator" && attribute.positional.is_empty())
        {
            errors.push(error(
                "a decorator declaration cannot also apply a decorator",
                &applications[0],
            ));
            rewritten.push(TopLevelItem::Function(function));
            continue;
        }
        if function.is_async {
            errors.push(error(
                "async decorated functions are not supported in Core V1",
                &applications[0],
            ));
            rewritten.push(TopLevelItem::Function(function));
            continue;
        }
        let signature = SparType::Function {
            params: function
                .params
                .iter()
                .map(|parameter| CallableParamType {
                    name: parameter.name.clone(),
                    ty: parameter.ty.clone(),
                })
                .collect(),
            return_type: Box::new(function.ret.clone()),
        };
        let mut index = rewritten.len();
        let body_name = loop {
            let candidate = format!("sparDecoratorBody{index}");
            if names.insert(candidate.clone()) {
                break candidate;
            }
            index += 1;
        };
        let original_name = std::mem::replace(&mut function.name, body_name.clone());
        let exported = !function.is_private;
        function.is_private = true;
        let metadata_attributes: Vec<_> = function
            .attributes
            .iter()
            .filter(|attribute| !crate::ast::KNOWN_ATTRIBUTES.contains(&attribute.name.as_str()))
            .cloned()
            .collect();
        function.attributes.retain(|attribute| {
            attribute.name != "decorator"
                && crate::ast::KNOWN_ATTRIBUTES.contains(&attribute.name.as_str())
        });
        let generic = !function.type_parameters.is_empty();
        let mut value = if generic {
            let span = function.name_span.clone();
            Expr::Closure {
                params: function
                    .params
                    .iter()
                    .map(|parameter| ClosureParam {
                        name: parameter.name.clone(),
                        ty: Some(parameter.ty.clone()),
                        span: span.clone(),
                    })
                    .collect(),
                return_type: Some(function.ret.clone()),
                body: ClosureBody::Expr(Box::new(Expr::Call {
                    name: body_name,
                    name_span: span.clone(),
                    type_arguments: function
                        .type_parameters
                        .iter()
                        .map(|parameter| SparType::TypeParameter(parameter.name.clone()))
                        .collect(),
                    args: function
                        .params
                        .iter()
                        .map(|parameter| CallArg {
                            param_name: parameter.name.clone(),
                            param_name_span: span.clone(),
                            value: Expr::NamespaceRef(NamespaceRef {
                                segments: vec![parameter.name.clone()],
                                span: span.clone(),
                            }),
                            span: span.clone(),
                        })
                        .collect(),
                    span: span.clone(),
                })),
                span,
            }
        } else {
            Expr::NamespaceRef(NamespaceRef {
                segments: vec![body_name],
                span: function.name_span.clone(),
            })
        };
        for application in applications.iter().rev() {
            let [entry] = application.positional.as_slice() else {
                errors.push(error(
                    "#[decorator(...)] requires exactly one decorator call",
                    application,
                ));
                continue;
            };
            let (name, supplied) = match entry {
                Expr::NamespaceRef(reference) if !reference.segments.is_empty() => {
                    (reference.segments.join("::"), Vec::new())
                }
                Expr::Call {
                    name,
                    args,
                    type_arguments,
                    ..
                } if type_arguments.is_empty() => (name.clone(), args.clone()),
                _ => {
                    errors.push(error(
                        "decorator application must name a decorator function",
                        application,
                    ));
                    continue;
                }
            };
            let Some(decorator) = decorators.get(&name) else {
                errors.push(error(format!("unknown decorator `{name}`"), application));
                continue;
            };
            let next = decorator.params.last().unwrap();
            let mut substitutions = crate::typechecker::TypeSubstitution::new();
            if crate::typechecker::unify_generic(
                &next.ty,
                &signature,
                &mut substitutions,
                &application.span,
            )
            .is_err()
                || !crate::typechecker::is_assignable(
                    &signature,
                    &crate::typechecker::substitute_type(&decorator.ret, &substitutions),
                )
            {
                errors.push(error(
                    format!(
                        "decorator `{name}` callable signature does not match `{original_name}`"
                    ),
                    application,
                ));
                continue;
            }
            let type_arguments = decorator
                .type_parameters
                .iter()
                .map(|parameter| substitutions.get(&parameter.name).cloned())
                .collect::<Option<Vec<_>>>();
            let Some(type_arguments) = type_arguments else {
                errors.push(error(
                    format!(
                        "decorator `{name}` has type parameters that cannot be inferred from `{original_name}`"
                    ),
                    application,
                ));
                continue;
            };
            let mut seen = HashSet::new();
            for argument in &supplied {
                if argument.param_name == "next" {
                    errors.push(error(
                        "`next` is injected and cannot be supplied as a decorator option",
                        application,
                    ));
                } else if !seen.insert(argument.param_name.as_str()) {
                    errors.push(error(
                        format!("duplicate decorator option `{}`", argument.param_name),
                        application,
                    ));
                } else if !decorator.params[..decorator.params.len() - 1]
                    .iter()
                    .any(|parameter| parameter.name == argument.param_name)
                {
                    errors.push(error(
                        format!("unknown decorator option `{}`", argument.param_name),
                        application,
                    ));
                } else if !decorator_option_is_constant(&argument.value, &argument.span) {
                    errors.push(error(
                        format!(
                            "decorator option `{}` must be a compile-time constant",
                            argument.param_name
                        ),
                        application,
                    ));
                }
            }
            let mut args = supplied;
            args.push(CallArg {
                param_name: "next".into(),
                param_name_span: application.span.clone(),
                value,
                span: application.span.clone(),
            });
            value = Expr::Call {
                name,
                name_span: application.span.clone(),
                type_arguments,
                args,
                span: application.span.clone(),
            };
        }
        rewritten.push(TopLevelItem::Function(function.clone()));
        if generic {
            let factory_name = loop {
                let candidate = format!("sparDecoratorFactory{index}");
                if names.insert(candidate.clone()) {
                    break candidate;
                }
                index += 1;
            };
            let span = function.name_span.clone();
            let type_arguments = function
                .type_parameters
                .iter()
                .map(|parameter| SparType::TypeParameter(parameter.name.clone()))
                .collect();
            let mut factory = function.clone();
            factory.name = factory_name.clone();
            factory.params.clear();
            factory.ret = signature.clone();
            factory.body = FunctionBody {
                stmts: vec![Statement::Return(ReturnValue::Expr(value), span.clone())],
                span: span.clone(),
            };
            factory.attributes.clear();
            factory.decorator_factory = true;
            let mut wrapper = function;
            wrapper.name = original_name;
            wrapper.is_private = !exported;
            wrapper.attributes = metadata_attributes;
            let callable_name = (0..)
                .map(|suffix| format!("sparDecoratedCallable{suffix}"))
                .find(|name| {
                    wrapper
                        .params
                        .iter()
                        .all(|parameter| parameter.name != *name)
                })
                .expect("a generated local name is always available");
            let mut statements = vec![Statement::LocalVar(LocalVarDecl {
                name: callable_name.clone(),
                mutable: false,
                is_const: false,
                ty: Some(signature),
                value: Expr::Call {
                    name: factory_name,
                    name_span: span.clone(),
                    type_arguments,
                    args: Vec::new(),
                    span: span.clone(),
                },
                span: span.clone(),
            })];
            let call = Expr::FnCall(crate::ast::FnCall {
                name: callable_name,
                args: wrapper
                    .params
                    .iter()
                    .map(|parameter| CallArg {
                        param_name: parameter.name.clone(),
                        param_name_span: span.clone(),
                        value: Expr::NamespaceRef(NamespaceRef {
                            segments: vec![parameter.name.clone()],
                            span: span.clone(),
                        }),
                        span: span.clone(),
                    })
                    .collect(),
                span: span.clone(),
            });
            if wrapper.ret == SparType::Void {
                statements.push(Statement::Expression(call, span.clone()));
                statements.push(Statement::Return(ReturnValue::Void, span.clone()));
            } else {
                statements.push(Statement::Return(ReturnValue::Expr(call), span.clone()));
            }
            wrapper.body = FunctionBody {
                stmts: statements,
                span,
            };
            rewritten.push(TopLevelItem::Function(factory));
            rewritten.push(TopLevelItem::Function(wrapper));
        } else {
            rewritten.push(TopLevelItem::Var(VarDecl {
                exported,
                mutable: false,
                is_const: false,
                name: original_name,
                ty: Some(signature),
                value: Some(value),
                span: function.span,
                attributes: metadata_attributes,
            }));
        }
    }
    program.items = rewritten;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Expand built-in derives into ordinary trait implementations before resolution.
/// The generated methods pass through the same resolver, type checker and lowerer
/// as handwritten implementations.
pub(crate) fn expand_derives(program: &mut Program) -> Result<(), Vec<SparError>> {
    const CORE_TRAITS: &str = "trait Debug { fn debug(self) -> string; };\n\
        trait Clone { fn clone(self) -> Self; };\n\
        trait PartialEq { fn eq(self, other: Self) -> bool; };\n\
        trait Eq {}; trait Hash {};\n\
        trait Default { fn default() -> Self; };";
    let mut generated = String::new();
    let mut errors = Vec::new();
    let mut has_derives = false;
    for item in &program.items {
        let TopLevelItem::Struct(decl) = item else {
            continue;
        };
        for attribute in decl
            .attributes
            .iter()
            .filter(|attribute| attribute.name == "derive")
        {
            has_derives = true;
            let mut names = HashSet::new();
            if attribute.positional.is_empty() {
                errors.push(error("#[derive] requires at least one trait", attribute));
            }
            for requested in &attribute.positional {
                let Expr::NamespaceRef(reference) = requested else {
                    errors.push(error("derive entries must be trait names", attribute));
                    continue;
                };
                let [trait_name] = reference.segments.as_slice() else {
                    errors.push(error(
                        "derive entries must be unqualified core trait names",
                        attribute,
                    ));
                    continue;
                };
                if !DERIVABLE_TRAITS.contains(&trait_name.as_str()) {
                    match program.items.iter().find_map(|item| match item {
                        TopLevelItem::Trait(decl) if decl.name == *trait_name => Some(decl),
                        _ => None,
                    }) {
                        Some(trait_decl) => {
                            if let Some(required) =
                                trait_decl.methods.iter().find(|method| !method.has_body)
                            {
                                errors.push(error(
                                    format!(
                                        "cannot derive `{trait_name}`: required method `{}` has no default implementation",
                                        required.function.name
                                    ),
                                    attribute,
                                ));
                                continue;
                            }
                        }
                        None => {
                            errors.push(error(format!("unknown derive `{trait_name}`"), attribute));
                            continue;
                        }
                    }
                }
                if !names.insert(trait_name.as_str()) {
                    errors.push(error(format!("duplicate derive `{trait_name}`"), attribute));
                    continue;
                }
            }
            if names.contains("Eq") && !names.contains("PartialEq") {
                errors.push(error("deriving Eq requires PartialEq", attribute));
            }
            if names.contains("Hash") && !names.contains("Eq") {
                errors.push(error("deriving Hash requires Eq", attribute));
            }
            if !errors.is_empty() {
                continue;
            }
            let type_params = if decl.type_parameters.is_empty() {
                String::new()
            } else {
                format!(
                    "<{}>",
                    decl.type_parameters
                        .iter()
                        .map(|p| {
                            if p.bounds.is_empty() {
                                p.name.clone()
                            } else {
                                format!("{}: {}", p.name, p.bounds.join(" + "))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let target = format!(
                "{}{}",
                decl.name,
                if decl.type_parameters.is_empty() {
                    String::new()
                } else {
                    format!(
                        "<{}>",
                        decl.type_parameters
                            .iter()
                            .map(|p| p.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            );
            for trait_name in ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"]
                .into_iter()
                .filter(|name| names.contains(name))
            {
                if trait_name != "Default" {
                    for item in &decl.items {
                        let ObjectItem::Field(field) = item else {
                            continue;
                        };
                        if !field.ty.as_ref().is_some_and(|ty| {
                            supports_derived_field(program, decl, ty, trait_name)
                                && (trait_name != "Hash"
                                    || supports_derived_field(program, decl, ty, "Eq"))
                        }) {
                            errors.push(error(
                                format!(
                                    "field `{}` does not support derived {trait_name}",
                                    field.name
                                ),
                                attribute,
                            ));
                        }
                    }
                }
                let body = match trait_name {
                    "Clone" => format!("fn clone(self) -> {target} {{ return self; }};"),
                    "PartialEq" => {
                        format!("fn eq(self, other: {target}) -> bool {{ return self == other; }};")
                    }
                    "Debug" => {
                        let fields = decl
                            .items
                            .iter()
                            .filter_map(|item| match item {
                                ObjectItem::Field(field) => {
                                    Some(format!("{}: ${{self.{}}}", field.name, field.name))
                                }
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "fn debug(self) -> string {{ return \"{}({fields})\"; }};",
                            decl.name
                        )
                    }
                    "Default" => {
                        let mut fields = Vec::new();
                        for item in &decl.items {
                            let ObjectItem::Field(field) = item else {
                                continue;
                            };
                            let default = match &field.value {
                                Some(FieldValue::Expr(expr)) => {
                                    Some(crate::formatter::format_expression(expr))
                                }
                                _ => field
                                    .ty
                                    .as_ref()
                                    .and_then(|ty| default_for_type(ty, program, decl)),
                            };
                            match default {
                                Some(value) => fields.push(format!("{}: {value}", field.name)),
                                None => errors.push(error(
                                    format!(
                                        "field `{}` has no supported Default value",
                                        field.name
                                    ),
                                    attribute,
                                )),
                            }
                        }
                        format!(
                            "fn default() -> {target} {{ return {target}({}); }};",
                            fields.join(", ")
                        )
                    }
                    "Eq" | "Hash" => String::new(),
                    _ => unreachable!(),
                };
                generated.push_str(&format!(
                    "impl{type_params} {trait_name} for {target} {{ {body} }};\n"
                ));
            }
            let mut custom_traits = names
                .iter()
                .filter(|name| !DERIVABLE_TRAITS.contains(name))
                .collect::<Vec<_>>();
            custom_traits.sort_unstable();
            for trait_name in custom_traits {
                generated.push_str(&format!(
                    "impl{type_params} {trait_name} for {target} {{}};\n"
                ));
            }
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let uses_core_trait = program.items.iter().any(|item| match item {
        TopLevelItem::Impl(decl) => decl.trait_name.as_deref().is_some_and(|name| {
            ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name)
        }),
        TopLevelItem::Struct(decl) => decl.type_parameters.iter().any(|parameter| {
            parameter.bounds.iter().any(|name| {
                ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name.as_str())
            })
        }),
        TopLevelItem::Function(decl) => decl.type_parameters.iter().any(|parameter| {
            parameter.bounds.iter().any(|name| {
                ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name.as_str())
            })
        }),
        _ => false,
    });
    if !has_derives && !uses_core_trait {
        return Ok(());
    }
    if program.items.iter().any(|item| matches!(item, TopLevelItem::Trait(decl) if ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&decl.name.as_str()))) {
        return Err(vec![SparError::ResolveError { message: "core derive trait name conflicts with a user trait".into(), hint: None, span: crate::Span::dummy() }]);
    }
    let source = format!("{CORE_TRAITS}\n{generated}");
    let tokens = crate::Lexer::new(&source)
        .tokenize()
        .map_err(|error| vec![error])?;
    let mut parsed = crate::Parser::new(tokens)
        .parse()
        .map_err(|error| vec![error])?;
    for item in &mut parsed.items {
        if let TopLevelItem::Trait(decl) = item {
            decl.origin = Some(std::path::PathBuf::from("builtin"));
        }
    }
    program.items.append(&mut parsed.items);
    Ok(())
}

fn default_for_type(
    ty: &SparType,
    program: &Program,
    owner: &crate::ast::StructDecl,
) -> Option<String> {
    match ty {
        SparType::Str => Some("\"\"".into()),
        SparType::Bool => Some("false".into()),
        SparType::Int => Some("0".into()),
        SparType::UInt => Some("0u64".into()),
        SparType::Float => Some("0.0".into()),
        SparType::Fixed(kind) => Some(format!("0{}", kind.name())),
        SparType::TypeParameter(name)
            if owner.type_parameters.iter().any(|parameter| {
                parameter.name == *name && parameter.bounds.iter().any(|bound| bound == "Default")
            }) =>
        {
            Some(format!("{name}::default()"))
        }
        SparType::Named(name) | SparType::Applied { name, .. }
            if supports_derived_field(program, owner, ty, "Default") =>
        {
            Some(match ty {
                SparType::Applied { arguments, .. } => format!(
                    "{name}::default<{}>()",
                    arguments
                        .iter()
                        .map(crate::typechecker::display_type)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => format!("{name}::default()"),
            })
        }
        _ => None,
    }
}

fn supports_derived_field(
    program: &Program,
    owner: &crate::ast::StructDecl,
    ty: &SparType,
    trait_name: &str,
) -> bool {
    match ty {
        SparType::Str | SparType::Int | SparType::UInt | SparType::Bool => true,
        SparType::Float => !matches!(trait_name, "Eq" | "Hash"),
        SparType::Fixed(kind) => kind.is_integer() || !matches!(trait_name, "Eq" | "Hash"),
        SparType::TypeParameter(name) => owner.type_parameters.iter().any(|parameter| &parameter.name == name && parameter.bounds.iter().any(|bound| bound == trait_name)),
        SparType::List(item) => trait_name != "Hash" && supports_derived_field(program, owner, item, trait_name),
        SparType::Applied { name, arguments } => program.items.iter().any(|item| match item {
            TopLevelItem::Struct(decl) if &decl.name == name => {
                decl.attributes.iter().any(|attribute| attribute.name == "derive" && attribute.positional.iter().any(|entry| matches!(entry, Expr::NamespaceRef(reference) if reference.segments.as_slice() == [trait_name])))
                    && decl.type_parameters.len() == arguments.len()
                    && decl.type_parameters.iter().zip(arguments).all(|(parameter, argument)| {
                        parameter.bounds.iter().all(|bound| supports_derived_field(program, owner, argument, bound))
                    })
            }
            TopLevelItem::Impl(decl) if decl.trait_name.as_deref() == Some(trait_name) => {
                let SparType::Applied { name: target, arguments: expected } = &decl.target else { return false; };
                target == name && expected.len() == arguments.len() && expected.iter().zip(arguments).all(|(expected, actual)| match expected {
                    SparType::TypeParameter(parameter) => decl.type_parameters.iter().find(|entry| entry.name == *parameter).is_some_and(|entry| entry.bounds.iter().all(|bound| supports_derived_field(program, owner, actual, bound))),
                    other => other == actual,
                })
            }
            _ => false,
        }),
        SparType::Named(name) => program.items.iter().any(|item| match item {
            TopLevelItem::Struct(decl) if &decl.name == name => decl.attributes.iter().any(|attribute| attribute.name == "derive" && attribute.positional.iter().any(|entry| matches!(entry, Expr::NamespaceRef(reference) if reference.segments.as_slice() == [trait_name]))),
            TopLevelItem::Enum(decl) if &decl.name == name => decl.variants.iter().all(|variant| variant.fields.iter().all(|(_, field_type)| supports_derived_field(program, owner, field_type, trait_name))),
            TopLevelItem::Impl(decl) if decl.trait_name.as_deref() == Some(trait_name) => matches!(&decl.target, SparType::Named(target) if target == name),
            _ => false,
        }),
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub struct AttributeOptionSpec {
    pub name: String,
    pub ty: SparType,
    pub default: Option<Expr>,
    pub span: crate::Span,
}

#[derive(Debug, Clone)]
pub struct AttributeSpec {
    pub identity: String,
    pub name: String,
    pub target: String,
    pub options: Vec<AttributeOptionSpec>,
    pub declaration_span: crate::Span,
    pub origin: Option<std::path::PathBuf>,
    pub exported: bool,
    pub repeatable: bool,
    pub phase: AttributePhase,
    pub retention: AttributeRetention,
    pub documentation: String,
}

#[derive(Debug, Default, Clone)]
pub struct AttributeRegistry {
    pub custom: HashMap<String, AttributeSpec>,
    pub decorators: HashMap<String, AttributeSpec>,
}

impl AttributeRegistry {
    pub fn collect(program: &Program) -> (Self, Vec<SparError>) {
        Self::collect_with_source(program, None)
    }

    pub fn collect_with_imports(
        program: &Program,
        imports: &HashMap<String, crate::loader::LoadedImport>,
        source: Option<&str>,
    ) -> (Self, Vec<SparError>) {
        let (mut registry, mut errors) = Self::collect_with_source(program, source);
        for (alias, imported) in imports {
            for (name, declaration) in &imported.structs {
                if !declaration
                    .attributes
                    .iter()
                    .any(|attribute| attribute.name == "attribute")
                {
                    continue;
                }
                let isolated = Program {
                    is_schema_file: false,
                    load_env: None,
                    no_env: false,
                    shebang: None,
                    items: vec![TopLevelItem::Struct(declaration.clone())],
                };
                let (found, mut declaration_errors) = Self::collect_with_source(&isolated, None);
                errors.append(&mut declaration_errors);
                if let Some(mut spec) = found.custom.get(&declaration.name).cloned() {
                    spec.name = format!("{alias}::{name}");
                    spec.identity = format!("{}::{name}", imported.resolved_path.display());
                    spec.origin = Some(imported.resolved_path.clone());
                    registry.custom.insert(spec.name.clone(), spec);
                }
            }
            for (name, declaration) in &imported.functions {
                if !declaration.attributes.iter().any(|attribute| {
                    attribute.name == "decorator" && attribute.positional.is_empty()
                }) {
                    continue;
                }
                let isolated = Program {
                    is_schema_file: false,
                    load_env: None,
                    no_env: false,
                    shebang: None,
                    items: vec![TopLevelItem::Function(declaration.clone())],
                };
                let (found, mut declaration_errors) = Self::collect_with_source(&isolated, None);
                errors.append(&mut declaration_errors);
                if let Some(mut spec) = found.decorators.get(&declaration.name).cloned() {
                    spec.name = format!("{alias}::{name}");
                    spec.identity = format!("{}::{name}", imported.resolved_path.display());
                    spec.origin = Some(imported.resolved_path.clone());
                    registry.decorators.insert(spec.name.clone(), spec);
                }
            }
        }
        (registry, errors)
    }

    pub fn collect_with_source(program: &Program, source: Option<&str>) -> (Self, Vec<SparError>) {
        let mut registry = Self::default();
        let mut errors = Vec::new();
        for item in &program.items {
            let TopLevelItem::Struct(declaration) = item else {
                continue;
            };
            let definitions: Vec<_> = declaration
                .attributes
                .iter()
                .filter(|attribute| attribute.name == "attribute")
                .collect();
            if definitions.is_empty() {
                continue;
            }
            if definitions.len() != 1 {
                errors.push(error("duplicate #[attribute] declaration", definitions[1]));
                continue;
            }
            let definition = definitions[0];
            let mut target_option = None;
            let mut retention = AttributeRetention::Compiler;
            let mut seen = HashSet::new();
            for arg in &definition.args {
                if !seen.insert(arg.param_name.as_str()) {
                    errors.push(error(
                        format!("duplicate `{}` option for #[attribute]", arg.param_name),
                        definition,
                    ));
                    continue;
                }
                match arg.param_name.as_str() {
                    "target" => target_option = Some(&arg.value),
                    "retention" => match &arg.value {
                        Expr::NamespaceRef(reference)
                            if reference.segments.as_slice()
                                == ["AttributeRetention", "Compiler"] => {}
                        Expr::NamespaceRef(reference)
                            if reference.segments.as_slice()
                                == ["AttributeRetention", "Runtime"] => {
                            retention = AttributeRetention::Runtime;
                        }
                        _ => errors.push(error(
                            "attribute retention must be AttributeRetention::Compiler or AttributeRetention::Runtime",
                            definition,
                        )),
                    },
                    _ => errors.push(error(
                        format!("unknown option `{}` for #[attribute]", arg.param_name),
                        definition,
                    )),
                }
            }
            let Some(target_option) = target_option else {
                errors.push(error("#[attribute] requires a `target` option", definition));
                continue;
            };
            let Expr::NamespaceRef(reference) = target_option else {
                errors.push(error(
                    "attribute target must be an AttributeTarget variant",
                    definition,
                ));
                continue;
            };
            let [namespace, target] = reference.segments.as_slice() else {
                errors.push(error(
                    "attribute target must be an AttributeTarget variant",
                    definition,
                ));
                continue;
            };
            if namespace != "AttributeTarget" || !ATTRIBUTE_TARGETS.contains(&target.as_str()) {
                errors.push(error(
                    "attribute target must be a supported AttributeTarget variant",
                    definition,
                ));
                continue;
            }
            if BUILTIN_ATTRIBUTE_SPECS
                .iter()
                .any(|built_in| built_in.name == declaration.name)
            {
                errors.push(error(
                    format!(
                        "attribute `{}` conflicts with a compiler attribute",
                        declaration.name
                    ),
                    definition,
                ));
                continue;
            }
            let options = declaration
                .items
                .iter()
                .filter_map(|item| match item {
                    ObjectItem::Field(field) => Some(AttributeOptionSpec {
                        name: field.name.clone(),
                        ty: field.ty.clone().unwrap_or(SparType::Any),
                        default: match &field.value {
                            Some(FieldValue::Expr(expr)) => Some(expr.clone()),
                            _ => None,
                        },
                        span: field.span.clone(),
                    }),
                    _ => None,
                })
                .collect();
            if registry
                .custom
                .insert(
                    declaration.name.clone(),
                    AttributeSpec {
                        identity: declaration.origin.as_ref().map_or_else(
                            || format!("local::{}", declaration.name),
                            |(path, original)| format!("{}::{original}", path.display()),
                        ),
                        name: declaration.name.clone(),
                        target: target.clone(),
                        options,
                        declaration_span: declaration.span.clone(),
                        origin: declaration.origin.as_ref().map(|(path, _)| path.clone()),
                        exported: declaration.exported,
                        repeatable: false,
                        phase: AttributePhase::Metadata,
                        retention,
                        documentation: attribute_documentation(definition, source),
                    },
                )
                .is_some()
            {
                errors.push(error(
                    format!(
                        "attribute `{}` is declared more than once",
                        declaration.name
                    ),
                    definition,
                ));
            }
        }
        for item in &program.items {
            let TopLevelItem::Function(declaration) = item else {
                continue;
            };
            let Some(marker) = declaration
                .attributes
                .iter()
                .find(|attribute| attribute.name == "decorator" && attribute.positional.is_empty())
            else {
                continue;
            };
            let origin = crate::source_map::lookup(marker.span.file)
                .map(|file| std::path::PathBuf::from(file.path));
            let options = declaration
                .params
                .iter()
                .filter(|parameter| parameter.name != "next")
                .map(|parameter| AttributeOptionSpec {
                    name: parameter.name.clone(),
                    ty: parameter.ty.clone(),
                    default: parameter.default.clone(),
                    span: parameter.span.clone(),
                })
                .collect();
            registry.decorators.insert(
                declaration.name.clone(),
                AttributeSpec {
                    identity: origin.as_ref().map_or_else(
                        || format!("local::{}", declaration.name),
                        |path| format!("{}::{}", path.display(), declaration.name),
                    ),
                    name: declaration.name.clone(),
                    target: "Function".into(),
                    options,
                    declaration_span: declaration.name_span.clone(),
                    origin,
                    exported: !declaration.is_private,
                    repeatable: true,
                    phase: AttributePhase::RuntimeInitializer,
                    retention: AttributeRetention::Runtime,
                    documentation: attribute_documentation(marker, source),
                },
            );
        }
        (registry, errors)
    }

    pub fn validate(&self, program: &Program, symbols: &SymbolTable) -> Vec<SparError> {
        let mut errors = Vec::new();
        let decorated_spans: Vec<_> = program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Function(decl) if decl.name.starts_with("sparDecoratorBody") => {
                    Some(&decl.span)
                }
                _ => None,
            })
            .collect();
        for spec in self.custom.values() {
            for option in &spec.options {
                let Some(default) = &option.default else {
                    continue;
                };
                let valid = constant_type(default, symbols)
                    .is_ok_and(|actual| crate::typechecker::is_assignable(&option.ty, &actual));
                if !valid {
                    errors.push(SparError::TypeError {
                        message: format!(
                            "attribute option `{}` default must be a compile-time {} constant",
                            option.name,
                            crate::formatter::format_type(&option.ty)
                        ),
                        hint: None,
                        span: option.span.clone(),
                    });
                }
            }
        }
        let mut sites: Vec<(&[Attribute], &str)> = Vec::new();
        for item in &program.items {
            match item {
                TopLevelItem::Function(decl) => sites.push((&decl.attributes, "Function")),
                TopLevelItem::Struct(decl) => {
                    sites.push((&decl.attributes, "Struct"));
                    for item in &decl.items {
                        if let ObjectItem::Field(field) = item {
                            sites.push((&field.attributes, "Field"));
                        }
                    }
                }
                TopLevelItem::Var(decl) => sites.push((
                    &decl.attributes,
                    if decorated_spans.contains(&&decl.span) {
                        "Function"
                    } else {
                        "Var"
                    },
                )),
                TopLevelItem::Enum(decl) => {
                    sites.push((&decl.attributes, "Enum"));
                    for variant in &decl.variants {
                        sites.push((&variant.attributes, "Variant"));
                    }
                }
                TopLevelItem::Trait(decl) => {
                    for method in &decl.methods {
                        sites.push((&method.function.attributes, "Method"));
                    }
                }
                TopLevelItem::Impl(decl) => {
                    for method in &decl.methods {
                        sites.push((&method.function.attributes, "Method"));
                    }
                }
                _ => {}
            }
        }
        for (attributes, target) in sites {
            let mut used = HashSet::new();
            for attribute in attributes {
                if !used.insert(&attribute.name) {
                    errors.push(error(
                        format!("duplicate attribute `#[{}]`", attribute.name),
                        attribute,
                    ));
                    continue;
                }
                if attribute.name == "cfg" {
                    if !["Function", "Struct", "Var"].contains(&target) {
                        errors.push(error(
                            "#[cfg] is only valid on functions, structs and vars",
                            attribute,
                        ));
                    }
                    continue;
                }
                if attribute.name == "derive" {
                    if target != "Struct" {
                        errors.push(error("#[derive] is only valid on structs", attribute));
                    }
                    continue;
                }
                if attribute.name == "decorator" {
                    if target != "Function" {
                        errors.push(error("#[decorator] is only valid on functions", attribute));
                    }
                    continue;
                }
                if attribute.name == "attribute" {
                    if target != "Struct" {
                        errors.push(error("#[attribute] is only valid on structs", attribute));
                    }
                    continue;
                }
                if matches!(
                    attribute.name.as_str(),
                    "allow" | "expect" | "warn" | "deny" | "forbid"
                ) {
                    if !matches!(target, "Function" | "Method" | "Struct" | "Field" | "Var") {
                        errors.push(error(
                            "lint level attributes are not valid on this declaration",
                            attribute,
                        ));
                    }
                    if !attribute.args.is_empty() || attribute.positional.is_empty() {
                        errors.push(error("lint level attributes require rule names", attribute));
                    }
                    for entry in &attribute.positional {
                        let Expr::NamespaceRef(reference) = entry else {
                            errors.push(error("lint rule must be a rule or group name", attribute));
                            continue;
                        };
                        let name = reference.segments.join("::");
                        if crate::lints::rule(&name).is_none()
                            && crate::lints::group(&name).is_none()
                        {
                            errors.push(error(
                                format!("unknown lint rule or group `{name}`"),
                                attribute,
                            ));
                        }
                    }
                    continue;
                }
                if attribute.name == "mustUse" {
                    if !matches!(target, "Function" | "Method" | "Struct") {
                        errors.push(error(
                            "#[mustUse] is only valid on functions and structs",
                            attribute,
                        ));
                    }
                    if !attribute.args.is_empty() || !attribute.positional.is_empty() {
                        errors.push(error("#[mustUse] takes no arguments", attribute));
                    }
                    continue;
                }
                if attribute.name == "deprecated" {
                    if !matches!(target, "Function" | "Method" | "Struct" | "Field") {
                        errors.push(error(
                            "#[deprecated] is only valid on functions, methods, structs and fields",
                            attribute,
                        ));
                    }
                    if !attribute.args.is_empty() || !attribute.positional.is_empty() {
                        errors.push(error("#[deprecated] takes no arguments", attribute));
                    }
                    continue;
                }
                if attribute.name == "constructor" {
                    if !attribute.args.is_empty() || !attribute.positional.is_empty() {
                        errors.push(error("#[constructor] takes no arguments", attribute));
                    }
                    continue;
                }
                let Some(spec) = self.custom.get(&attribute.name) else {
                    errors.push(error(
                        format!("unknown attribute `#[{}]`", attribute.name),
                        attribute,
                    ));
                    continue;
                };
                if target != spec.target {
                    errors.push(error(
                        format!(
                            "attribute `#[{}]` is not valid on {}",
                            attribute.name,
                            target.to_ascii_lowercase()
                        ),
                        attribute,
                    ));
                    continue;
                }
                let mut supplied = HashSet::new();
                for arg in &attribute.args {
                    if !supplied.insert(&arg.param_name) {
                        errors.push(error(
                            format!(
                                "duplicate option `{}` for #[{}]",
                                arg.param_name, attribute.name
                            ),
                            attribute,
                        ));
                        continue;
                    }
                    let Some(option) = spec
                        .options
                        .iter()
                        .find(|option| option.name == arg.param_name)
                    else {
                        errors.push(error(
                            format!(
                                "unknown option `{}` for #[{}]",
                                arg.param_name, attribute.name
                            ),
                            attribute,
                        ));
                        continue;
                    };
                    match constant_type(&arg.value, symbols) {
                        Ok(actual) if crate::typechecker::is_assignable(&option.ty, &actual) => {}
                        Ok(_) => errors.push(error(
                            format!(
                                "option `{}` expected {}",
                                option.name,
                                crate::formatter::format_type(&option.ty)
                            ),
                            attribute,
                        )),
                        Err(message) => errors.push(error(
                            format!("option `{}` {message}", option.name),
                            attribute,
                        )),
                    }
                }
                for option in &spec.options {
                    if option.default.is_none() && !supplied.contains(&option.name) {
                        errors.push(error(
                            format!(
                                "missing required option `{}` for #[{}]",
                                option.name, attribute.name
                            ),
                            attribute,
                        ));
                    }
                }
            }
        }
        errors
    }
}

fn runtime_attribute_value(value: &Expr, span: &crate::Span) -> Option<RuntimeAttributeValue> {
    if let Expr::NamespaceRef(reference) = value {
        if let [type_name, variant] = reference.segments.as_slice() {
            return Some(RuntimeAttributeValue::EnumVariant {
                type_name: type_name.clone(),
                variant: variant.clone(),
            });
        }
    }
    match crate::constants::eval(value, &|_| None, span).ok()? {
        crate::ConfigValue::Str(value) => Some(RuntimeAttributeValue::String(value)),
        crate::ConfigValue::Int(value) => Some(RuntimeAttributeValue::Int(value)),
        crate::ConfigValue::UInt(value) => Some(RuntimeAttributeValue::UInt(value)),
        crate::ConfigValue::Fixed(value) => Some(RuntimeAttributeValue::Fixed(value)),
        crate::ConfigValue::Float(value) => Some(RuntimeAttributeValue::Float(value)),
        crate::ConfigValue::Bool(value) => Some(RuntimeAttributeValue::Bool(value)),
        _ => None,
    }
}

fn retained_attributes(
    attributes: &[Attribute],
    registry: &AttributeRegistry,
) -> Vec<RuntimeAttribute> {
    attributes
        .iter()
        .filter_map(|attribute| {
            let spec = registry.custom.get(&attribute.name)?;
            if spec.retention != AttributeRetention::Runtime {
                return None;
            }
            let options = spec
                .options
                .iter()
                .map(|option| {
                    let supplied = attribute
                        .args
                        .iter()
                        .find(|argument| argument.param_name == option.name);
                    let (value, span, defaulted) = match supplied {
                        Some(argument) => (&argument.value, &argument.span, false),
                        None => (option.default.as_ref()?, &option.span, true),
                    };
                    Some(RuntimeAttributeOption {
                        name: option.name.clone(),
                        value: runtime_attribute_value(value, span)?,
                        defaulted,
                        span: span.clone(),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(RuntimeAttribute {
                identity: spec.identity.clone(),
                name: attribute.name.clone(),
                options,
                span: attribute.span.clone(),
            })
        })
        .collect()
}

/// Extracts runtime-retained metadata from the checked source module. This
/// runs no module initializer or decorated function. Callers must compile and
/// type-check before using the result, as `CompiledProgram` does.
pub(crate) fn runtime_callable_metadata(
    program: &Program,
    registry: &AttributeRegistry,
    module: &std::path::Path,
) -> Vec<RuntimeCallableMetadata> {
    let decorated_bodies: Vec<_> = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Function(function) if function.name.starts_with("sparDecoratorBody") => {
                Some(&function.span)
            }
            _ => None,
        })
        .collect();
    program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Function(function) if !function.trusted_native => {
                let attributes = retained_attributes(&function.attributes, registry);
                if attributes.is_empty() {
                    return None;
                }
                Some(RuntimeCallableMetadata {
                    module: module.to_path_buf(),
                    name: function.name.clone(),
                    visibility: if function.is_private {
                        CallableVisibility::Private
                    } else {
                        CallableVisibility::Public
                    },
                    signature: SparType::Function {
                        params: function
                            .params
                            .iter()
                            .map(|parameter| CallableParamType {
                                name: parameter.name.clone(),
                                ty: parameter.ty.clone(),
                            })
                            .collect(),
                        return_type: Box::new(function.ret.clone()),
                    },
                    type_parameters: function.type_parameters.clone(),
                    is_async: function.is_async,
                    decorated: decorated_bodies.contains(&&function.span)
                        && !function.name.starts_with("sparDecoratorBody")
                        && !function.decorator_factory,
                    attributes,
                    span: function.span.clone(),
                })
            }
            TopLevelItem::Var(variable)
                if decorated_bodies.contains(&&variable.span)
                    && matches!(variable.ty, Some(SparType::Function { .. })) =>
            {
                let attributes = retained_attributes(&variable.attributes, registry);
                if attributes.is_empty() {
                    return None;
                }
                Some(RuntimeCallableMetadata {
                    module: module.to_path_buf(),
                    name: variable.name.clone(),
                    visibility: if variable.exported {
                        CallableVisibility::Public
                    } else {
                        CallableVisibility::Private
                    },
                    signature: variable
                        .ty
                        .clone()
                        .expect("decorated callable has signature"),
                    type_parameters: Vec::new(),
                    is_async: false,
                    decorated: true,
                    attributes,
                    span: variable.span.clone(),
                })
            }
            _ => None,
        })
        .collect()
}

fn attribute_documentation(definition: &Attribute, source: Option<&str>) -> String {
    let imported = crate::source_map::lookup(definition.span.file);
    let text = imported
        .as_ref()
        .map_or_else(|| source.unwrap_or(""), |file| file.text.as_ref());
    let lines: Vec<_> = text.lines().collect();
    let mut preceding = Vec::new();
    let line = definition.span.line.saturating_sub(1) as usize;
    for source_line in lines.iter().take(line).rev() {
        let trimmed = source_line.trim();
        let Some(comment) = trimmed.strip_prefix("///") else {
            break;
        };
        preceding.push(comment.trim());
    }
    preceding.reverse();
    preceding.join("\n")
}

fn constant_type(expr: &Expr, symbols: &SymbolTable) -> Result<SparType, String> {
    match expr {
        Expr::Literal(Literal::Int(_)) => Ok(SparType::Int),
        Expr::Literal(Literal::UInt(_)) => Ok(SparType::UInt),
        Expr::Literal(Literal::FixedInt(kind, _)) => Ok(SparType::Fixed(*kind)),
        Expr::Literal(Literal::FixedFloat(_)) => {
            Ok(SparType::Fixed(crate::numeric::FixedKind::F32))
        }
        Expr::Literal(Literal::Float(_)) => Ok(SparType::Float),
        Expr::Literal(Literal::Bool(_)) => Ok(SparType::Bool),
        Expr::String(value)
            if value
                .parts
                .iter()
                .all(|part| matches!(part, StringPart::Literal(_))) =>
        {
            Ok(SparType::Str)
        }
        Expr::NamespaceRef(reference) if reference.segments.len() == 2 => {
            let name = &reference.segments[0];
            let variant = &reference.segments[1];
            if symbols.enums.get(name).is_some_and(|entry| {
                entry.variants.contains(variant)
                    && entry.variant_fields.get(variant).is_none_or(Vec::is_empty)
            }) {
                Ok(SparType::Named(name.clone()))
            } else {
                Err(format!(
                    "must name an existing unit enum variant (`{name}::{variant}` is unavailable)"
                ))
            }
        }
        _ => Err("must be a compile-time scalar constant".into()),
    }
}

pub const OS_TYPES: &[&str] = &["Macos", "Linux", "Windows", "Android", "Unix"];

fn error(message: impl Into<String>, attribute: &Attribute) -> SparError {
    SparError::TypeError {
        message: message.into(),
        hint: None,
        span: attribute.span.clone(),
    }
}

fn target_os(target: &str) -> Option<&'static str> {
    let target = target.to_ascii_lowercase();
    if target.contains("android") {
        Some("Android")
    } else if target.contains("windows") {
        Some("Windows")
    } else if target.contains("darwin") || target.contains("macos") {
        Some("Macos")
    } else if target.contains("linux") {
        Some("Linux")
    } else if [
        "freebsd",
        "openbsd",
        "netbsd",
        "dragonfly",
        "solaris",
        "illumos",
    ]
    .iter()
    .any(|name| target.contains(name))
    {
        Some("Unix")
    } else {
        None
    }
}

fn enabled(attribute: &Attribute, target: &str) -> Result<bool, SparError> {
    if attribute.args.len() != 1 {
        let duplicate = attribute
            .args
            .iter()
            .filter(|arg| arg.param_name == "os")
            .count()
            > 1;
        return Err(error(
            if duplicate {
                "duplicate `os` option for #[cfg]"
            } else {
                "#[cfg] requires exactly one `os` option"
            },
            attribute,
        ));
    }
    let arg = &attribute.args[0];
    if arg.param_name != "os" {
        return Err(error("#[cfg] accepts only the `os` option", attribute));
    }
    let Expr::NamespaceRef(reference) = &arg.value else {
        return Err(error("#[cfg] `os` must be an OsTypes variant", attribute));
    };
    let [namespace, variant] = reference.segments.as_slice() else {
        return Err(error("#[cfg] `os` must be an OsTypes variant", attribute));
    };
    if namespace != "OsTypes" {
        return Err(error("#[cfg] `os` must be an OsTypes variant", attribute));
    }
    if !OS_TYPES.contains(&variant.as_str()) {
        return Err(error(
            format!("unknown OS variant `OsTypes::{variant}`"),
            attribute,
        ));
    }
    let actual = target_os(target).ok_or_else(|| {
        error(
            format!("unsupported compilation target `{target}` for #[cfg]"),
            attribute,
        )
    })?;
    Ok(variant == actual
        || variant == "Unix" && matches!(actual, "Linux" | "Macos" | "Android" | "Unix"))
}

/// Runs before import expansion, resolution and type checking. Disabled items
/// cannot create symbols or cause module imports and evaluation effects.
pub fn filter_cfg(
    program: &mut Program,
    target_triple: Option<&str>,
) -> Result<(), Vec<SparError>> {
    let target = target_triple.unwrap_or(std::env::consts::OS);
    let mut errors = Vec::new();
    program.items.retain(|item| {
        let attributes = match item {
            TopLevelItem::Var(decl) => &decl.attributes,
            TopLevelItem::Struct(decl) => &decl.attributes,
            TopLevelItem::Function(decl) => &decl.attributes,
            _ => return true,
        };
        let mut keep = true;
        let mut seen = false;
        for attribute in attributes
            .iter()
            .filter(|attribute| attribute.name == "cfg")
        {
            if seen {
                errors.push(error("duplicate #[cfg] attribute", attribute));
            }
            seen = true;
            match enabled(attribute, target) {
                Ok(matches) => keep &= matches,
                Err(err) => errors.push(err),
            }
        }
        keep
    });
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}
