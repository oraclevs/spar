use std::collections::{HashMap, HashSet};

use crate::ast::{
    Attribute, Expr, FieldValue, Literal, ObjectItem, Program, SparType, StringPart, TopLevelItem,
};
use crate::error::SparError;
use crate::resolver::SymbolTable;

/// Compiler-owned metadata. Tooling can read this without evaluating source code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributePhase {
    EarlyCompiler,
    Metadata,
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
        options: &[("target", "AttributeTarget", "required")],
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
];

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
        let TopLevelItem::Struct(decl) = item else { continue };
        for attribute in decl.attributes.iter().filter(|attribute| attribute.name == "derive") {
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
                    errors.push(error("derive entries must be unqualified core trait names", attribute));
                    continue;
                };
                if !["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&trait_name.as_str()) {
                    errors.push(error(format!("unknown derive `{trait_name}`"), attribute));
                    continue;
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
            if !errors.is_empty() { continue; }
            let type_params = if decl.type_parameters.is_empty() { String::new() } else {
                format!("<{}>", decl.type_parameters.iter().map(|p| {
                    if p.bounds.is_empty() { p.name.clone() } else { format!("{}: {}", p.name, p.bounds.join(" + ")) }
                }).collect::<Vec<_>>().join(", "))
            };
            let target = format!("{}{}", decl.name, if decl.type_parameters.is_empty() { String::new() } else {
                format!("<{}>", decl.type_parameters.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
            });
            for trait_name in ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].into_iter().filter(|name| names.contains(name)) {
                if trait_name != "Default" {
                    for item in &decl.items {
                        let ObjectItem::Field(field) = item else { continue };
                        if !field.ty.as_ref().is_some_and(|ty| supports_derived_field(program, decl, ty, trait_name)
                            && (trait_name != "Hash" || supports_derived_field(program, decl, ty, "Eq"))) {
                            errors.push(error(format!("field `{}` does not support derived {trait_name}", field.name), attribute));
                        }
                    }
                }
                let body = match trait_name {
                    "Clone" => format!("fn clone(self) -> {target} {{ return self; }};"),
                    "PartialEq" => format!("fn eq(self, other: {target}) -> bool {{ return self == other; }};"),
                    "Debug" => {
                        let fields = decl.items.iter().filter_map(|item| match item {
                            ObjectItem::Field(field) => Some(format!("{}: ${{self.{}}}", field.name, field.name)),
                            _ => None,
                        }).collect::<Vec<_>>().join(", ");
                        format!("fn debug(self) -> string {{ return \"{}({fields})\"; }};", decl.name)
                    }
                    "Default" => {
                        let mut fields = Vec::new();
                        for item in &decl.items {
                            let ObjectItem::Field(field) = item else { continue };
                            let default = match &field.value {
                                Some(FieldValue::Expr(expr)) => Some(crate::formatter::format_expression(expr)),
                                _ => field.ty.as_ref().and_then(default_for_type),
                            };
                            match default {
                                Some(value) => fields.push(format!("{}: {value}", field.name)),
                                None => errors.push(error(format!("field `{}` has no supported Default value", field.name), attribute)),
                            }
                        }
                        format!("fn default() -> {target} {{ return {target}({}); }};", fields.join(", "))
                    }
                    "Eq" | "Hash" => String::new(),
                    _ => unreachable!(),
                };
                generated.push_str(&format!("impl{type_params} {trait_name} for {target} {{ {body} }};\n"));
            }
        }
    }
    if !errors.is_empty() { return Err(errors); }
    let uses_core_trait = program.items.iter().any(|item| match item {
        TopLevelItem::Impl(decl) => decl.trait_name.as_deref().is_some_and(|name| ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name)),
        TopLevelItem::Struct(decl) => decl.type_parameters.iter().any(|parameter| parameter.bounds.iter().any(|name| ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name.as_str()))),
        TopLevelItem::Function(decl) => decl.type_parameters.iter().any(|parameter| parameter.bounds.iter().any(|name| ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&name.as_str()))),
        _ => false,
    });
    if !has_derives && !uses_core_trait { return Ok(()); }
    if program.items.iter().any(|item| matches!(item, TopLevelItem::Trait(decl) if ["Debug", "Clone", "PartialEq", "Eq", "Hash", "Default"].contains(&decl.name.as_str()))) {
        return Err(vec![SparError::ResolveError { message: "core derive trait name conflicts with a user trait".into(), hint: None, span: crate::Span::dummy() }]);
    }
    let source = format!("{CORE_TRAITS}\n{generated}");
    let tokens = crate::Lexer::new(&source).tokenize().map_err(|error| vec![error])?;
    let mut parsed = crate::Parser::new(tokens).parse().map_err(|error| vec![error])?;
    for item in &mut parsed.items {
        if let TopLevelItem::Trait(decl) = item {
            decl.origin = Some(std::path::PathBuf::from("builtin"));
        }
    }
    program.items.append(&mut parsed.items);
    Ok(())
}

fn default_for_type(ty: &SparType) -> Option<String> {
    match ty {
        SparType::Str => Some("\"\"".into()),
        SparType::Bool => Some("false".into()),
        SparType::Int => Some("0".into()),
        SparType::UInt => Some("0u64".into()),
        SparType::Float => Some("0.0".into()),
        SparType::Fixed(kind) => Some(format!("0{}", kind.name())),
        _ => None,
    }
}

fn supports_derived_field(program: &Program, owner: &crate::ast::StructDecl, ty: &SparType, trait_name: &str) -> bool {
    match ty {
        SparType::Str | SparType::Int | SparType::UInt | SparType::Bool => true,
        SparType::Float => !matches!(trait_name, "Eq" | "Hash"),
        SparType::Fixed(kind) => kind.is_integer() || !matches!(trait_name, "Eq" | "Hash"),
        SparType::TypeParameter(name) => owner.type_parameters.iter().any(|parameter| &parameter.name == name && parameter.bounds.iter().any(|bound| bound == trait_name)),
        SparType::List(item) => trait_name != "Hash" && supports_derived_field(program, owner, item, trait_name),
        SparType::Named(name) => program.items.iter().any(|item| match item {
            TopLevelItem::Struct(decl) if &decl.name == name => decl.attributes.iter().any(|attribute| attribute.name == "derive" && attribute.positional.iter().any(|entry| matches!(entry, Expr::NamespaceRef(reference) if reference.segments.as_slice() == [trait_name]))),
            TopLevelItem::Enum(decl) if &decl.name == name => decl.variants.iter().all(|variant| variant.fields.iter().all(|(_, field_type)| supports_derived_field(program, owner, field_type, trait_name))),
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
    pub documentation: String,
}

#[derive(Debug, Default, Clone)]
pub struct AttributeRegistry {
    pub custom: HashMap<String, AttributeSpec>,
}

impl AttributeRegistry {
    pub fn collect(program: &Program) -> (Self, Vec<SparError>) {
        Self::collect_with_source(program, None)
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
            let [arg] = definition.args.as_slice() else {
                errors.push(error(
                    "#[attribute] requires exactly one `target` option",
                    definition,
                ));
                continue;
            };
            if arg.param_name != "target" {
                errors.push(error(
                    "#[attribute] accepts only the `target` option",
                    definition,
                ));
                continue;
            }
            let Expr::NamespaceRef(reference) = &arg.value else {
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
            if namespace != "AttributeTarget"
                || !["Function", "Struct", "Var"].contains(&target.as_str())
            {
                errors.push(error(
                    "attribute target must be AttributeTarget::Function, Struct or Var",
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
        (registry, errors)
    }

    pub fn validate(&self, program: &Program, symbols: &SymbolTable) -> Vec<SparError> {
        let mut errors = Vec::new();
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
        for item in &program.items {
            let (attributes, target) = match item {
                TopLevelItem::Function(decl) => (&decl.attributes, "Function"),
                TopLevelItem::Struct(decl) => (&decl.attributes, "Struct"),
                TopLevelItem::Var(decl) => (&decl.attributes, "Var"),
                _ => continue,
            };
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
                    continue;
                }
                if attribute.name == "derive" {
                    if target != "Struct" {
                        errors.push(error("#[derive] is only valid on structs", attribute));
                    }
                    continue;
                }
                if attribute.name == "attribute" {
                    if target != "Struct" {
                        errors.push(error("#[attribute] is only valid on structs", attribute));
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
