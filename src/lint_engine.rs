//! Compiler-backed semantic lint analysis.

use crate::ast::{
    Attribute, ClosureBody, Expr, FixedListLength, ForBinding, FunctionDecl, ImportKind,
    ObjectItem, Pattern, Program, ReturnValue, SparType, Statement, StringPart, TopLevelItem,
};
use crate::lints::{rule, LintDiagnostic, LintFix, LintLevel, LintPolicy};
use crate::resolver::SymbolTable;
use crate::Span;
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
struct Binding {
    name: String,
    span: Span,
    parameter: bool,
    mutable: bool,
    reads: usize,
    writes: usize,
    pending_write: Option<Span>,
    ty: Option<SparType>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum DeclKey {
    Function(String),
    Method(String, String),
}

struct Analyzer<'a> {
    policy: LintPolicy,
    source: &'a str,
    symbols: &'a SymbolTable,
    must_use_functions: HashSet<String>,
    must_use_methods: HashSet<(String, String)>,
    must_use_structs: HashSet<String>,
    deprecated_functions: HashSet<String>,
    deprecated_methods: HashSet<(String, String)>,
    deprecated_structs: HashSet<String>,
    deprecated_fields: HashSet<(String, String)>,
    current_owner: Option<String>,
    import_uses: HashSet<String>,
    symbol_uses: HashSet<String>,
    expected: Vec<(String, Span)>,
    triggered: HashSet<String>,
    bindings: Vec<Binding>,
    scopes: Vec<HashMap<String, usize>>,
    diagnostics: Vec<LintDiagnostic>,
    uncertain_reads: bool,
    local_functions: HashSet<String>,
    local_methods: HashMap<String, HashSet<DeclKey>>,
    current_decl: Option<DeclKey>,
    references: HashMap<DeclKey, HashSet<DeclKey>>,
    root_references: HashSet<DeclKey>,
    field_reads: HashSet<String>,
    uncertain_fields: bool,
    uncertain_declarations: bool,
}

pub fn analyze<'a>(
    program: &Program,
    symbols: &'a SymbolTable,
    source: &'a str,
    policy: &LintPolicy,
    schema_import_spans: &HashSet<(u32, usize, usize)>,
) -> Vec<LintDiagnostic> {
    let must_use_functions = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Function(function)
                if function
                    .attributes
                    .iter()
                    .any(|attr| attr.name == "mustUse") =>
            {
                Some(function.name.clone())
            }
            _ => None,
        })
        .collect();
    let mut must_use_methods = HashSet::new();
    let mut must_use_structs = HashSet::new();
    let mut deprecated_functions = HashSet::new();
    let mut deprecated_methods = HashSet::new();
    let mut deprecated_structs = HashSet::new();
    let mut deprecated_fields = HashSet::new();
    for item in &program.items {
        match item {
            TopLevelItem::Function(function) if marked(&function.attributes, "deprecated") => {
                deprecated_functions.insert(function.name.clone());
            }
            TopLevelItem::Impl(implementation) => {
                let owner = match &implementation.target {
                    SparType::Named(name) | SparType::Applied { name, .. } => name,
                    _ => continue,
                };
                for method in &implementation.methods {
                    if marked(&method.function.attributes, "deprecated") {
                        deprecated_methods.insert((owner.clone(), method.function.name.clone()));
                    }
                    if method
                        .function
                        .attributes
                        .iter()
                        .any(|attr| attr.name == "mustUse")
                    {
                        must_use_methods.insert((owner.clone(), method.function.name.clone()));
                    }
                }
            }
            TopLevelItem::Struct(decl) => {
                if marked(&decl.attributes, "mustUse") {
                    must_use_structs.insert(decl.name.clone());
                }
                if marked(&decl.attributes, "deprecated") {
                    deprecated_structs.insert(decl.name.clone());
                }
                for item in &decl.items {
                    if let ObjectItem::Field(field) = item {
                        if marked(&field.attributes, "deprecated") {
                            deprecated_fields.insert((decl.name.clone(), field.name.clone()));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let local_functions: HashSet<String> = program
        .items
        .iter()
        .filter_map(|item| {
            if let TopLevelItem::Function(function) = item {
                Some(function.name.clone())
            } else {
                None
            }
        })
        .collect();
    let mut local_methods: HashMap<String, HashSet<DeclKey>> = HashMap::new();
    for item in &program.items {
        let TopLevelItem::Impl(implementation) = item else {
            continue;
        };
        let Some(owner) = type_name(&implementation.target) else {
            continue;
        };
        for method in &implementation.methods {
            local_methods
                .entry(method.function.name.clone())
                .or_default()
                .insert(DeclKey::Method(
                    owner.to_owned(),
                    method.function.name.clone(),
                ));
        }
    }
    let mut pass = Analyzer {
        policy: policy.clone(),
        source,
        symbols,
        must_use_functions,
        must_use_methods,
        must_use_structs,
        deprecated_functions,
        deprecated_methods,
        deprecated_structs,
        deprecated_fields,
        current_owner: None,
        import_uses: HashSet::new(),
        symbol_uses: HashSet::new(),
        expected: Vec::new(),
        triggered: HashSet::new(),
        bindings: Vec::new(),
        scopes: Vec::new(),
        diagnostics: Vec::new(),
        uncertain_reads: false,
        local_functions,
        local_methods,
        current_decl: None,
        references: HashMap::new(),
        root_references: HashSet::new(),
        field_reads: HashSet::new(),
        uncertain_fields: false,
        uncertain_declarations: false,
    };
    for item in &program.items {
        match item {
            TopLevelItem::Function(function) => {
                pass.function(function, Some(DeclKey::Function(function.name.clone())))
            }
            TopLevelItem::FunctionGroup(group) => {
                for function in &group.functions {
                    pass.function(function, None);
                }
            }
            TopLevelItem::Impl(implementation) => {
                if let Some(trait_name) = &implementation.trait_name {
                    pass.qualified_use(trait_name);
                }
                pass.ty(&implementation.target);
                for parameter in &implementation.type_parameters {
                    for bound in &parameter.bounds {
                        pass.qualified_use(bound);
                    }
                }
                let old_owner = std::mem::replace(
                    &mut pass.current_owner,
                    type_name(&implementation.target).map(str::to_owned),
                );
                for method in &implementation.methods {
                    let owner = type_name(&implementation.target);
                    pass.function(
                        &method.function,
                        owner.map(|owner| {
                            DeclKey::Method(owner.to_owned(), method.function.name.clone())
                        }),
                    );
                }
                pass.current_owner = old_owner;
            }
            TopLevelItem::Trait(decl) => {
                for method in &decl.methods {
                    if method.has_body {
                        pass.function(&method.function, None);
                    }
                }
            }
            TopLevelItem::Var(var) => {
                pass.attribute_uses(&var.attributes);
                if let Some(ty) = &var.ty {
                    pass.ty(ty);
                }
                if let Some(value) = &var.value {
                    pass.expr(value);
                }
            }
            TopLevelItem::Struct(decl) => {
                pass.attribute_uses(&decl.attributes);
                for parameter in &decl.type_parameters {
                    for bound in &parameter.bounds {
                        pass.qualified_use(bound);
                    }
                }
                for item in &decl.items {
                    if let ObjectItem::Field(field) = item {
                        pass.attribute_uses(&field.attributes);
                        if let Some(ty) = &field.ty {
                            pass.ty(ty);
                        }
                        if let Some(value) = &field.value {
                            pass.field_value(value);
                        }
                    } else {
                        pass.object_item(item);
                    }
                }
            }
            _ => {}
        }
    }
    pass.declaration_lints(program);
    let import_analysis_complete = program.items.iter().all(|item| {
        matches!(
            item,
            TopLevelItem::Import(_)
                | TopLevelItem::Function(_)
                | TopLevelItem::FunctionGroup(_)
                | TopLevelItem::Var(_)
                | TopLevelItem::Struct(_)
                | TopLevelItem::Impl(_)
                | TopLevelItem::Trait(_)
        )
    });
    if import_analysis_complete {
        for item in &program.items {
            let TopLevelItem::Import(import) = item else {
                continue;
            };
            if schema_import_spans.contains(&(import.span.file, import.span.start, import.span.end))
            {
                continue;
            }
            match &import.kind {
                ImportKind::Aliased(alias) | ImportKind::Bare(alias) => {
                    let derived = import
                        .path
                        .rsplit(['/', ':'])
                        .next()
                        .unwrap_or(&import.path)
                        .trim_end_matches(".spar");
                    let name = alias.as_deref().unwrap_or(derived);
                    let used = pass.import_uses.contains(name) || pass.symbol_uses.contains(name);
                    if !used && import.span.end > import.span.start {
                        pass.emit(
                            "unusedImport",
                            format!("import `{name}` is never used"),
                            import.span.clone(),
                            "remove the import or use its imported name",
                            None,
                        );
                    }
                }
                ImportKind::Selective(items) | ImportKind::TypeSelective(items) => {
                    for imported in items {
                        let name = imported.alias.as_deref().unwrap_or(&imported.name);
                        if !pass.symbol_uses.contains(name) && !pass.import_uses.contains(name) {
                            pass.emit(
                                "unusedImport",
                                format!("imported symbol `{name}` is never used"),
                                imported.span.clone(),
                                "remove this imported symbol",
                                None,
                            );
                        }
                    }
                }
                ImportKind::Schema | ImportKind::Wildcard => {}
            }
        }
    }
    pass.diagnostics
        .sort_by_key(|diagnostic| (diagnostic.span.file, diagnostic.span.start, diagnostic.code));
    pass.diagnostics
}

impl Analyzer<'_> {
    fn owner_for_expr(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::NamespaceRef(reference) if reference.segments.len() == 1 => {
                let name = &reference.segments[0];
                if name == "self" {
                    self.current_owner.clone()
                } else {
                    self.lookup(name)
                        .and_then(|index| self.bindings[index].ty.as_ref())
                        .and_then(type_name)
                        .map(str::to_owned)
                }
            }
            Expr::Call { name, .. } | Expr::FnCall(crate::ast::FnCall { name, .. })
                if self.symbols.structs.contains_key(&vec![name.clone()]) =>
            {
                Some(name.clone())
            }
            Expr::Grouped(inner, _) => self.owner_for_expr(inner),
            _ => None,
        }
    }

    fn deprecated_name(&mut self, name: &str, span: &Span) {
        let deprecated = (self.deprecated_functions.contains(name) && self.lookup(name).is_none())
            || self.deprecated_structs.contains(name)
            || name.split_once("::").is_some_and(|(owner, method)| {
                self.deprecated_methods
                    .contains(&(owner.to_owned(), method.to_owned()))
            });
        if deprecated {
            self.emit(
                "deprecatedApi",
                format!("`{name}` is deprecated"),
                span.clone(),
                "use a supported API",
                None,
            );
        }
    }

    fn attribute_uses(&mut self, attributes: &[Attribute]) {
        for attribute in attributes {
            self.qualified_use(&attribute.name);
            for value in &attribute.positional {
                self.expr(value);
            }
            for argument in &attribute.args {
                self.expr(&argument.value);
            }
        }
    }
    fn declaration_lints(&mut self, program: &Program) {
        // Task run blocks, schemas, and other executable top-level forms are
        // not visited below. They may call a private declaration by name.
        if self.uncertain_declarations
            || program.items.iter().any(|item| {
                !matches!(
                    item,
                    TopLevelItem::Import(_)
                        | TopLevelItem::Function(_)
                        | TopLevelItem::FunctionGroup(_)
                        | TopLevelItem::Var(_)
                        | TopLevelItem::Struct(_)
                        | TopLevelItem::Impl(_)
                        | TopLevelItem::Trait(_)
                )
            })
        {
            return;
        }
        let mut declarations: Vec<(DeclKey, Span, Vec<Attribute>, &'static str)> = Vec::new();
        let mut non_candidates: Vec<Vec<Attribute>> = Vec::new();
        let mut roots = self.root_references.clone();
        for item in &program.items {
            match item {
                TopLevelItem::Function(function) => {
                    let key = DeclKey::Function(function.name.clone());
                    if !function.is_private
                        || function.name == "main"
                        || has_runtime_attribute(&function.attributes)
                    {
                        roots.insert(key.clone());
                    }
                    // Overloaded declarations cannot yet be matched to the
                    // typechecker's selected call-site identity here.
                    if function.is_private
                        && function.name != "main"
                        && !self.symbols.overloads.contains_key(&function.name)
                        && !has_runtime_attribute(&function.attributes)
                    {
                        declarations.push((
                            key,
                            function.name_span.clone(),
                            function.attributes.clone(),
                            "function",
                        ));
                    } else {
                        non_candidates.push(function.attributes.clone());
                    }
                }
                TopLevelItem::Impl(implementation) => {
                    let Some(owner) = type_name(&implementation.target) else {
                        continue;
                    };
                    for method in &implementation.methods {
                        let function = &method.function;
                        let key = DeclKey::Method(owner.to_owned(), function.name.clone());
                        let constructor = function
                            .attributes
                            .iter()
                            .any(|attr| attr.name == "constructor")
                            || self
                                .symbols
                                .constructor_for(owner)
                                .is_some_and(|(name, _)| name == function.name);
                        if !function.is_private
                            || constructor
                            || implementation.trait_name.is_some()
                            || has_runtime_attribute(&function.attributes)
                        {
                            roots.insert(key.clone());
                        }
                        if function.is_private
                            && !constructor
                            && implementation.trait_name.is_none()
                            && !has_runtime_attribute(&function.attributes)
                        {
                            declarations.push((
                                key,
                                function.name_span.clone(),
                                function.attributes.clone(),
                                "method",
                            ));
                        } else {
                            non_candidates.push(function.attributes.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        let referenced: HashSet<DeclKey> = self
            .references
            .values()
            .flat_map(|targets| targets.iter().cloned())
            .chain(self.root_references.iter().cloned())
            .collect();
        let mut reachable = roots.clone();
        let mut stack: Vec<_> = roots.into_iter().collect();
        while let Some(key) = stack.pop() {
            if let Some(targets) = self.references.get(&key) {
                for target in targets {
                    if reachable.insert(target.clone()) {
                        stack.push(target.clone());
                    }
                }
            }
        }
        for (key, span, attributes, kind) in declarations {
            let name = match &key {
                DeclKey::Function(name) => name,
                DeclKey::Method(_, name) => name,
            };
            let finding = if !referenced.contains(&key) {
                let lint = if kind == "function" {
                    "unusedFunction"
                } else {
                    "unusedMethod"
                };
                Some((
                    lint,
                    format!("private {kind} `{name}` has no callers"),
                    span,
                    "remove it or call it from reachable code",
                ))
            } else if !reachable.contains(&key) {
                Some((
                    "deadCode",
                    format!("private {kind} `{name}` is unreachable"),
                    span,
                    "remove the unreachable declaration or call it from an entry point",
                ))
            } else {
                None
            };
            self.emit_scoped(finding, &attributes);
        }
        for attributes in non_candidates {
            self.emit_scoped(None, &attributes);
        }
        if !self.uncertain_fields {
            for item in &program.items {
                let TopLevelItem::Struct(decl) = item else {
                    continue;
                };
                for object_item in &decl.items {
                    let ObjectItem::Field(field) = object_item else {
                        continue;
                    };
                    let finding = if field.is_private
                        && !self.field_reads.contains(&field.name)
                        && !has_runtime_attribute(&field.attributes)
                    {
                        Some((
                            "unusedStructField",
                            format!("private field `{}.{}` is never read", decl.name, field.name),
                            field.span.clone(),
                            "remove the field or read it from the defining module",
                        ))
                    } else {
                        None
                    };
                    self.emit_scoped(finding, &field.attributes);
                }
            }
        }
    }

    fn emit_scoped(
        &mut self,
        finding: Option<(&str, String, Span, &str)>,
        attributes: &[Attribute],
    ) {
        let old_policy = self.policy.clone();
        let old_expected = std::mem::take(&mut self.expected);
        let old_triggered = std::mem::take(&mut self.triggered);
        self.apply_attributes(attributes);
        if let Some((name, message, span, help)) = finding {
            self.emit(name, message, span, help, None);
        }
        for (expected, at) in std::mem::take(&mut self.expected) {
            if !matches!(
                expected.as_str(),
                "unusedFunction" | "unusedMethod" | "unusedStructField" | "deadCode"
            ) {
                continue;
            }
            if !self.triggered.contains(&expected) {
                if let Some(meta) = rule(&expected) {
                    self.diagnostics.push(LintDiagnostic {
                        rule: expected.clone(),
                        code: meta.code,
                        level: LintLevel::Warn,
                        message: format!("expected lint `{expected}` did not occur"),
                        span: at,
                        related: Vec::new(),
                        explanation: meta.explanation,
                        help: "remove the stale #[expect] attribute".into(),
                        fix: None,
                    });
                }
            }
        }
        self.policy = old_policy;
        self.expected = old_expected;
        self.triggered = old_triggered;
    }

    fn emit(&mut self, name: &str, message: String, span: Span, help: &str, fix: Option<LintFix>) {
        let (Some(meta), Some(level)) = (rule(name), self.policy.level(name)) else {
            return;
        };
        if level == LintLevel::Expect {
            self.triggered.insert(name.to_owned());
            return;
        }
        if level == LintLevel::Allow {
            return;
        }
        self.diagnostics.push(LintDiagnostic {
            rule: name.into(),
            code: meta.code,
            level,
            message,
            span,
            related: Vec::new(),
            explanation: meta.explanation,
            help: help.into(),
            fix,
        });
    }

    fn function(&mut self, function: &FunctionDecl, declaration: Option<DeclKey>) {
        let previous_decl = std::mem::replace(&mut self.current_decl, declaration);
        self.attribute_uses(&function.attributes);
        for parameter in &function.type_parameters {
            for bound in &parameter.bounds {
                self.qualified_use(bound);
            }
        }
        let parent_policy = self.policy.clone();
        self.expected.clear();
        self.triggered.clear();
        self.apply_attributes(&function.attributes);
        let start = self.bindings.len();
        self.uncertain_reads = false;
        self.scopes.push(HashMap::new());
        for parameter in &function.params {
            self.ty(&parameter.ty);
            if let Some(default) = &parameter.default {
                self.expr(default);
            }
            self.bind(&parameter.name, parameter.span.clone(), true, false);
            if let Some(index) = self.lookup(&parameter.name) {
                self.bindings[index].ty = Some(parameter.ty.clone());
            }
        }
        self.ty(&function.ret);
        self.block(&function.body.stmts);
        self.scopes.pop();
        if !self.uncertain_reads {
            for index in start..self.bindings.len() {
                let binding = self.bindings[index].clone();
                if binding.name.starts_with('_') {
                    continue;
                }
                if binding.reads == 0 {
                    let name = if binding.parameter {
                        "unusedParameter"
                    } else {
                        "unusedVariable"
                    };
                    self.emit(
                        name,
                        format!(
                            "{} `{}` is never read",
                            if binding.parameter {
                                "parameter"
                            } else {
                                "binding"
                            },
                            binding.name
                        ),
                        binding.span.clone(),
                        "remove it or read its value",
                        None,
                    );
                }
                if binding.mutable && binding.writes == 0 {
                    let fix = self.mut_fix(&binding.span);
                    self.emit(
                        "unusedMut",
                        format!("binding `{}` does not need `mut`", binding.name),
                        binding.span,
                        "remove `mut`",
                        fix,
                    );
                }
            }
        }
        for (name, span) in std::mem::take(&mut self.expected) {
            if matches!(
                name.as_str(),
                "unusedFunction" | "unusedMethod" | "deadCode"
            ) {
                // These findings depend on whole-module reachability and are
                // checked after every function body has been visited.
                continue;
            }
            if !self.triggered.contains(&name) {
                if let Some(meta) = rule(&name) {
                    self.diagnostics.push(LintDiagnostic {
                        rule: name.clone(),
                        code: meta.code,
                        level: LintLevel::Warn,
                        message: format!("expected lint `{name}` did not occur"),
                        span,
                        related: Vec::new(),
                        explanation: meta.explanation,
                        help: "remove the stale #[expect] attribute".into(),
                        fix: None,
                    });
                }
            }
        }
        self.policy = parent_policy;
        self.current_decl = previous_decl;
    }

    fn reference(&mut self, key: DeclKey) {
        if let Some(from) = &self.current_decl {
            self.references.entry(from.clone()).or_default().insert(key);
        } else {
            self.root_references.insert(key);
        }
    }

    fn reference_method_name(&mut self, name: &str) {
        if let Some(candidates) = self.local_methods.get(name).cloned() {
            // Without a checked receiver type, all same-name methods remain
            // possible targets. This prevents a wrong unused diagnostic.
            for candidate in candidates {
                self.reference(candidate);
            }
        }
    }

    fn qualified_use(&mut self, name: &str) {
        if let Some((alias, _)) = name.split_once("::") {
            self.import_uses.insert(alias.to_owned());
        } else {
            self.symbol_uses.insert(name.to_owned());
        }
    }

    fn ty(&mut self, ty: &SparType) {
        match ty {
            SparType::Named(name) => self.qualified_use(name),
            SparType::Applied { name, arguments } => {
                self.qualified_use(name);
                for argument in arguments {
                    self.ty(argument);
                }
            }
            SparType::List(inner) => self.ty(inner),
            SparType::FixedList { element, length } => {
                self.ty(element);
                self.const_length(length);
            }
            SparType::ConstLength(length) => self.const_length(length),
            SparType::Tuple(items) | SparType::Union(items) => {
                for item in items {
                    self.ty(item);
                }
            }
            SparType::Function {
                params,
                return_type,
            } => {
                for param in params {
                    self.ty(&param.ty);
                }
                self.ty(return_type);
            }
            _ => {}
        }
    }

    fn const_length(&mut self, length: &FixedListLength) {
        match length {
            FixedListLength::Resolved(_) => {}
            FixedListLength::Parameter(name) => self.qualified_use(name),
            FixedListLength::Expression { source, .. } => {
                if let Ok(tokens) = crate::lexer::Lexer::new(source).tokenize() {
                    if let Ok(expr) = crate::parser::parse_expression_tokens(tokens) {
                        self.expr(&expr);
                    }
                }
            }
        }
    }

    fn apply_attributes(&mut self, attributes: &[Attribute]) {
        for attribute in attributes {
            let level = match attribute.name.as_str() {
                "allow" => LintLevel::Allow,
                "expect" => LintLevel::Expect,
                "warn" => LintLevel::Warn,
                "deny" => LintLevel::Deny,
                "forbid" => LintLevel::Forbid,
                _ => continue,
            };
            for entry in &attribute.positional {
                let Expr::NamespaceRef(reference) = entry else {
                    continue;
                };
                let name = reference.segments.join("::");
                let names: Vec<_> = crate::lints::group(&name)
                    .map(|group| group.into_iter().map(|rule| rule.name).collect())
                    .unwrap_or_else(|| vec![name.as_str()]);
                for name in names {
                    if self.policy.set(name, level).is_err() {
                        if let Some(meta) = rule(name) {
                            self.diagnostics.push(LintDiagnostic {
                                rule: name.into(),
                                code: meta.code,
                                level: LintLevel::Forbid,
                                message: format!("forbidden lint `{name}` cannot be downgraded"),
                                span: attribute.span.clone(),
                                related: Vec::new(),
                                explanation: meta.explanation,
                                help: "remove this lint-level override".into(),
                                fix: None,
                            });
                        }
                    } else if level == LintLevel::Expect {
                        self.expected.push((name.into(), attribute.span.clone()));
                    }
                }
            }
        }
    }

    fn mut_fix(&self, span: &Span) -> Option<LintFix> {
        let tokens = crate::Lexer::new(self.source).tokenize().ok()?;
        let mut iter = tokens
            .iter()
            .skip_while(|token| token.span.start < span.start);
        let first = iter.next()?;
        let second = iter.next()?;
        if first.token != crate::token::Token::Var || second.token != crate::token::Token::KwMut {
            return None;
        }
        let end = second.span.end
            + usize::from(self.source.as_bytes().get(second.span.end) == Some(&b' '));
        Some(LintFix {
            span: Span {
                end,
                ..second.span.clone()
            },
            replacement: String::new(),
        })
    }

    fn bind(&mut self, name: &str, span: Span, parameter: bool, mutable: bool) {
        let index = self.bindings.len();
        self.bindings.push(Binding {
            name: name.into(),
            span: span.clone(),
            parameter,
            mutable,
            reads: 0,
            writes: 0,
            pending_write: if parameter { None } else { Some(span) },
            ty: None,
        });
        self.scopes
            .last_mut()
            .expect("binding scope")
            .insert(name.into(), index);
    }
    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }
    fn read(&mut self, name: &str) {
        if let Some(index) = self.lookup(name) {
            self.bindings[index].reads += 1;
            self.bindings[index].pending_write = None;
        } else {
            self.symbol_uses.insert(name.to_owned());
            if self.local_functions.contains(name) {
                self.reference(DeclKey::Function(name.to_owned()));
            }
            if let Some((owner, method)) = name.split_once("::") {
                let key = DeclKey::Method(owner.to_owned(), method.to_owned());
                if self
                    .local_methods
                    .get(method)
                    .is_some_and(|keys| keys.contains(&key))
                {
                    self.reference(key);
                }
            }
        }
    }
    fn mutate(&mut self, name: &str) {
        if let Some(index) = self.lookup(name) {
            self.bindings[index].reads += 1;
            self.bindings[index].writes += 1;
            self.bindings[index].pending_write = None;
        }
    }
    fn write(&mut self, name: &str, span: &Span) {
        if let Some(index) = self.lookup(name) {
            let prior = self.bindings[index].pending_write.replace(span.clone());
            self.bindings[index].writes += 1;
            if let Some(prior) = prior {
                self.emit(
                    "unusedAssignment",
                    format!("value assigned to `{name}` is overwritten before it is read"),
                    prior,
                    "remove the overwritten assignment if its value has no side effects",
                    None,
                );
            }
        }
    }
    fn clear_pending(&mut self) {
        for binding in &mut self.bindings {
            binding.pending_write = None;
        }
    }
    fn scoped_block(&mut self, stmts: &[Statement]) -> bool {
        self.scopes.push(HashMap::new());
        let exits = self.block(stmts);
        self.scopes.pop();
        exits
    }

    /// True only when all paths through a statement list exit.
    fn block(&mut self, stmts: &[Statement]) -> bool {
        let mut exited = false;
        for stmt in stmts {
            if exited {
                self.emit(
                    "unreachableCode",
                    "unreachable statement".into(),
                    statement_span(stmt),
                    "remove the statement or move it before the exit",
                    None,
                );
            } else {
                exited = self.statement(stmt);
            }
        }
        exited
    }
    fn statement(&mut self, stmt: &Statement) -> bool {
        match stmt {
            Statement::LocalVar(local) => {
                if let Some(ty) = &local.ty {
                    self.ty(ty);
                }
                self.expr(&local.value);
                self.bind(&local.name, local.span.clone(), false, local.mutable);
                if let Some(index) = self.lookup(&local.name) {
                    self.bindings[index].ty = local.ty.clone().or_else(|| match &local.value {
                        Expr::Call { name, .. } | Expr::FnCall(crate::ast::FnCall { name, .. })
                            if self.symbols.structs.contains_key(&vec![name.clone()]) =>
                        {
                            Some(SparType::Named(name.clone()))
                        }
                        _ => None,
                    });
                }
                false
            }
            Statement::TupleBinding { names, value, .. } => {
                self.expr(value);
                for (name, span) in names {
                    self.bind(name, span.clone(), false, false);
                }
                false
            }
            Statement::Assignment { name, value, span } => {
                self.expr(value);
                self.write(name, span);
                false
            }
            Statement::FieldAssignment { base, value, .. } => {
                self.mutate(base);
                self.expr(value);
                false
            }
            Statement::Expression(expr, span) => {
                self.expr(expr);
                self.must_use(expr, span);
                false
            }
            Statement::If(branch) => {
                self.expr(&branch.condition);
                self.clear_pending();
                let yes = self.scoped_block(&branch.then_stmts);
                self.clear_pending();
                let no = !branch.else_stmts.is_empty() && self.scoped_block(&branch.else_stmts);
                self.clear_pending();
                yes && no
            }
            Statement::Return(value, _) => {
                if let ReturnValue::Expr(expr) = value {
                    self.expr(expr);
                }
                true
            }
            Statement::Break(_) | Statement::Continue(_) => true,
            Statement::For(loop_) => {
                self.expr(&loop_.iterable);
                self.clear_pending();
                self.scopes.push(HashMap::new());
                match &loop_.binding {
                    ForBinding::Value { name, span } => self.bind(name, span.clone(), false, false),
                    ForBinding::Indexed {
                        index_name,
                        index_span,
                        value_name,
                        value_span,
                    } => {
                        self.bind(index_name, index_span.clone(), false, false);
                        self.bind(value_name, value_span.clone(), false, false);
                    }
                }
                self.block(&loop_.body);
                self.scopes.pop();
                self.clear_pending();
                false
            }
            Statement::While(loop_) => {
                if let Some(condition) = &loop_.condition {
                    self.expr(condition);
                }
                self.clear_pending();
                self.scoped_block(&loop_.body);
                self.clear_pending();
                false
            }
            Statement::Try(try_) => {
                self.clear_pending();
                let yes = self.scoped_block(&try_.body);
                self.clear_pending();
                self.scopes.push(HashMap::new());
                if let Some(name) = &try_.catch_name {
                    self.bind(name, try_.catch_span.clone(), false, false);
                }
                let no = self.block(&try_.handler);
                self.scopes.pop();
                self.clear_pending();
                yes && no
            }
        }
    }

    fn must_use(&mut self, expr: &Expr, span: &Span) {
        if let Expr::MethodCall { method, .. } = expr {
            let candidates: Vec<_> = self
                .symbols
                .methods
                .iter()
                .filter_map(|(owner, methods)| methods.get(method).map(|entry| (owner, entry)))
                .collect();
            if candidates.len() == 1 {
                let (owner, entry) = candidates[0];
                let returns_result = matches!(&entry.function.ret, SparType::Applied { name, .. } if name == "Result");
                if returns_result
                    || self
                        .must_use_methods
                        .contains(&(owner.clone(), method.clone()))
                {
                    self.emit(
                        "unusedMustUse",
                        format!("result of method `{method}` is discarded"),
                        span.clone(),
                        "handle the result or bind it to `_` explicitly",
                        None,
                    );
                }
            }
            return;
        }
        let name = match expr {
            Expr::Call { name, .. } => name.as_str(),
            Expr::FnCall(call) => call.name.as_str(),
            _ => return,
        };
        // Overload selection needs the typechecker's call-site identity. Until
        // it is threaded here, ambiguous overloaded calls are deliberately skipped.
        if self.symbols.overloads.contains_key(name) {
            return;
        }
        let result_type = self
            .symbols
            .functions
            .get(name)
            .or_else(|| self.symbols.imported_functions.get(name))
            .map(|function| &function.ret);
        let result_type = result_type
            .is_some_and(|ty| matches!(ty, SparType::Applied { name, .. } if name == "Result"));
        if result_type
            || self.must_use_functions.contains(name)
            || self.must_use_structs.contains(name)
        {
            self.emit(
                "unusedMustUse",
                format!("result of `{name}` is discarded"),
                span.clone(),
                "handle the result or bind it to `_` to discard it explicitly",
                None,
            );
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Literal(_) => {}
            Expr::String(value) => {
                for part in &value.parts {
                    if let StringPart::Expr(expr) = part {
                        self.expr(expr);
                    }
                }
            }
            Expr::NamespaceRef(reference) => {
                if let Some(first) = reference.segments.first() {
                    if reference.segments.len() > 1 {
                        self.import_uses.insert(first.clone());
                    }
                    self.read(first);
                }
                self.deprecated_name(&reference.segments.join("::"), &reference.span);
            }
            Expr::FnCall(call) => {
                self.qualified_use(&call.name);
                self.read(&call.name);
                self.deprecated_name(&call.name, &call.span);
                for arg in &call.args {
                    self.expr(&arg.value);
                }
            }
            Expr::Call {
                name,
                type_arguments,
                args,
                span,
                ..
            } => {
                self.qualified_use(name);
                self.read(name);
                self.deprecated_name(name, span);
                for argument in type_arguments {
                    self.ty(argument);
                }
                for arg in args {
                    self.expr(&arg.value);
                }
            }
            Expr::BinaryOp(op) => {
                self.expr(&op.lhs);
                self.expr(&op.rhs);
            }
            Expr::List(items, _) | Expr::Tuple(items, _) => {
                for item in items {
                    self.expr(item);
                }
            }
            Expr::Grouped(inner, _) => self.expr(inner),
            Expr::TupleField { base, .. } => self.expr(base),
            Expr::FieldAccess {
                base,
                field,
                field_span,
                ..
            } => {
                let owner = self.owner_for_expr(base);
                self.expr(base);
                self.field_reads.insert(field.clone());
                if let Some(owner) = owner {
                    if self
                        .deprecated_fields
                        .contains(&(owner.clone(), field.clone()))
                    {
                        self.emit(
                            "deprecatedApi",
                            format!("field `{owner}.{field}` is deprecated"),
                            field_span.clone(),
                            "use a supported field",
                            None,
                        );
                    }
                }
            }
            Expr::Match {
                scrutinee, arms, ..
            } => {
                self.clear_pending();
                self.expr(scrutinee);
                let mut covered = HashSet::new();
                let mut wildcard = false;
                for arm in arms {
                    if wildcard {
                        self.emit(
                            "unreachablePattern",
                            "match arm is unreachable after `_`".into(),
                            arm.span.clone(),
                            "remove this arm or move it before the wildcard",
                            None,
                        );
                    } else if let Some(key) = pattern_key(&arm.pattern) {
                        if covered.contains(&key) {
                            self.emit(
                                "unreachablePattern",
                                format!("match arm for `{key}` is covered by an earlier arm"),
                                arm.span.clone(),
                                "remove this arm or change its pattern",
                                None,
                            );
                        }
                        if arm.guard.is_none() {
                            covered.insert(key);
                        }
                    } else if matches!(arm.pattern, Pattern::Wildcard(_)) && arm.guard.is_none() {
                        wildcard = true;
                    }
                    self.scopes.push(HashMap::new());
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                    }
                    self.expr(&arm.body);
                    self.scopes.pop();
                }
                self.uncertain_reads = true;
                self.clear_pending();
            }
            Expr::Closure { params, body, .. } => {
                self.clear_pending();
                self.scopes.push(HashMap::new());
                for param in params {
                    self.bind(&param.name, param.span.clone(), true, false);
                }
                match body {
                    ClosureBody::Expr(body) => self.expr(body),
                    ClosureBody::Block(body) => {
                        self.block(&body.stmts);
                    }
                }
                self.scopes.pop();
                self.clear_pending();
            }
            Expr::Unary { operand, .. }
            | Expr::Cast { value: operand, .. }
            | Expr::Await { value: operand, .. } => self.expr(operand),
            Expr::Comprehension {
                var_name,
                var_name_span,
                source,
                body,
                ..
            } => {
                self.expr(source);
                self.scopes.push(HashMap::new());
                self.bind(var_name, var_name_span.clone(), false, false);
                self.expr(body);
                self.scopes.pop();
            }
            Expr::Index { source, index, .. } => {
                self.expr(source);
                self.expr(index);
            }
            Expr::MethodCall {
                receiver,
                method,
                method_span,
                type_arguments,
                args,
                ..
            } => {
                let owner = self.owner_for_expr(receiver);
                self.expr(receiver);
                self.reference_method_name(method);
                if let Some(owner) = owner {
                    if self
                        .deprecated_methods
                        .contains(&(owner.clone(), method.clone()))
                    {
                        self.emit(
                            "deprecatedApi",
                            format!("method `{owner}.{method}` is deprecated"),
                            method_span.clone(),
                            "use a supported method",
                            None,
                        );
                    }
                }
                for argument in type_arguments {
                    self.ty(argument);
                }
                for arg in args {
                    self.expr(&arg.value);
                }
            }
            Expr::StructuredPipe { input, stage, .. } => {
                self.expr(input);
                self.expr(stage);
            }
            Expr::Scope {
                statements, tail, ..
            } => {
                self.clear_pending();
                self.scopes.push(HashMap::new());
                self.block(statements);
                if let Some(tail) = tail {
                    self.expr(tail);
                }
                self.scopes.pop();
                self.clear_pending();
            }
            Expr::Object(items, _) => {
                for item in items {
                    self.object_item(item);
                }
            }
            Expr::Shell(shell) | Expr::ExecShell(shell) | Expr::CommandSubstitution(shell) => {
                self.uncertain_reads = true;
                self.uncertain_declarations = true;
                self.shell(shell);
                self.clear_pending();
            }
        }
    }

    fn shell(&mut self, shell: &crate::ast::ShellExpr) {
        for statement in &shell.statements {
            self.statement(statement);
        }
        for (_, step) in &shell.steps {
            match step {
                crate::ast::ShellStep::Command(command) => self.shell_command(command),
                crate::ast::ShellStep::Pipeline(commands) => {
                    for command in commands {
                        self.shell_command(command);
                    }
                }
                crate::ast::ShellStep::MixedPipeline(pipeline) => {
                    for command in &pipeline.input {
                        self.shell_command(command);
                    }
                    for arg in &pipeline.decoder.args {
                        self.expr(&arg.value);
                    }
                    for stage in &pipeline.stages {
                        self.expr(stage);
                    }
                    for command in &pipeline.output {
                        self.shell_command(command);
                    }
                    if let Some(redirect) = &pipeline.encoder_redirect {
                        self.shell_word(&redirect.target);
                    }
                }
            }
        }
    }

    fn shell_command(&mut self, command: &crate::ast::ShellCommandExpr) {
        for entry in &command.environment {
            self.shell_word(&entry.value);
        }
        self.shell_word(&command.program);
        for arg in &command.args {
            self.shell_word(arg);
        }
        for redirect in [&command.stdin, &command.stdout, &command.stderr]
            .into_iter()
            .flatten()
        {
            self.shell_word(&redirect.target);
        }
        for redirect in &command.redirections {
            if let crate::ast::ShellFdRedirectTarget::File(file) = &redirect.target {
                self.shell_word(&file.target);
            }
        }
    }

    fn shell_word(&mut self, word: &crate::ast::ShellWord) {
        for part in &word.parts {
            match part {
                crate::ast::ShellWordPart::Expr(expr) => self.expr(expr),
                crate::ast::ShellWordPart::CommandSubstitution(shell) => self.shell(shell),
                _ => {}
            }
        }
    }

    fn object_item(&mut self, item: &ObjectItem) {
        match item {
            ObjectItem::Field(field) => {
                if let Some(value) = &field.value {
                    self.field_value(value);
                }
            }
            ObjectItem::MapEntry { key, value, .. } => {
                self.expr(key);
                self.expr(value);
            }
            ObjectItem::Spread(spread) => {
                self.uncertain_fields = true;
                self.expr(&spread.expr);
            }
        }
    }
    fn field_value(&mut self, value: &crate::ast::FieldValue) {
        match value {
            crate::ast::FieldValue::Expr(expr) => self.expr(expr),
            crate::ast::FieldValue::Object(items) => {
                for item in items {
                    self.object_item(item);
                }
            }
        }
    }
}

fn statement_span(stmt: &Statement) -> Span {
    match stmt {
        Statement::LocalVar(local) => local.span.clone(),
        Statement::TupleBinding { span, .. }
        | Statement::Assignment { span, .. }
        | Statement::FieldAssignment { span, .. }
        | Statement::Expression(_, span)
        | Statement::Return(_, span)
        | Statement::Break(span)
        | Statement::Continue(span) => span.clone(),
        Statement::If(branch) => branch.span.clone(),
        Statement::For(loop_) => loop_.span.clone(),
        Statement::While(loop_) => loop_.span.clone(),
        Statement::Try(try_) => try_.span.clone(),
    }
}

fn type_name(ty: &SparType) -> Option<&str> {
    match ty {
        SparType::Named(name) | SparType::Applied { name, .. } => Some(name),
        _ => None,
    }
}

fn pattern_key(pattern: &Pattern) -> Option<String> {
    match pattern {
        Pattern::Literal(value, _) => Some(format!("literal:{value:?}")),
        Pattern::Variant {
            enum_name, variant, ..
        } => Some(format!("{enum_name}::{variant}")),
        Pattern::OptionSome { .. } => Some("Option:Some".into()),
        Pattern::OptionNone(_) => Some("Option:None".into()),
        Pattern::ResultOk { .. } => Some("Result:Ok".into()),
        Pattern::ResultErr { .. } => Some("Result:Err".into()),
        Pattern::Type { ty, .. } => Some(format!("type:{}", crate::typechecker::display_type(ty))),
        Pattern::Struct { type_name, .. } => Some(format!("struct:{type_name}")),
        Pattern::Wildcard(_) => None,
    }
}

fn has_runtime_attribute(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        !matches!(
            attribute.name.as_str(),
            "allow"
                | "expect"
                | "warn"
                | "deny"
                | "forbid"
                | "mustUse"
                | "constructor"
                | "deprecated"
                | "cfg"
        )
    })
}

fn marked(attributes: &[Attribute], name: &str) -> bool {
    attributes.iter().any(|attribute| attribute.name == name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn schema_import_is_used_by_validation() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("schema.spar"),
            "schema Server { host: string; };",
        )
        .unwrap();
        let source = "use mod schema; struct Server { host: string = \"a\"; }; var sparOutput: Record = { Server: Server(); };";
        crate::Engine::default()
            .with_base_dir(root.path())
            .check_source(source)
            .unwrap();
    }
}
