use crate::ast::*;
use crate::error::{Span, SparError};
use crate::shell_lang::{
    parse_bare_command_statement, parse_command_expression, parse_command_substitution,
};
use crate::token::{SpannedToken, Token};
use std::collections::HashSet;

fn bare_import_names(tokens: &[SpannedToken]) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut i = 0;
    while i < tokens.len() {
        if !matches!(tokens[i].token, Token::Use) {
            i += 1;
            continue;
        }
        i += 1;
        if matches!(tokens.get(i).map(|t| &t.token), Some(Token::Ident(name)) if name == "pkg" || name == "mod")
        {
            i += 1;
        }
        let Some(Token::Ident(first)) = tokens.get(i).map(|t| &t.token) else {
            continue;
        };
        if matches!(first.as_str(), "schema" | "type" | "asPartOf") {
            continue;
        }
        let mut alias = first.clone();
        let mut segments = 1;
        i += 1;
        while matches!(
            tokens.get(i).map(|t| &t.token),
            Some(Token::Slash | Token::ColonColon)
        ) {
            i += 1;
            if let Some(Token::Ident(segment)) = tokens.get(i).map(|t| &t.token) {
                alias = segment.clone();
                segments += 1;
                i += 1;
            } else {
                break;
            }
        }
        let explicit_alias = matches!(tokens.get(i).map(|t| &t.token), Some(Token::As));
        if explicit_alias {
            i += 1;
            if let Some(Token::Ident(explicit)) = tokens.get(i).map(|t| &t.token) {
                alias = explicit.clone();
                i += 1;
            }
        }
        if (segments == 1 || explicit_alias)
            && matches!(tokens.get(i).map(|t| &t.token), Some(Token::Semicolon))
        {
            names.insert(alias);
        }
    }
    names
}

type RunHeader = (RunShell, Option<Span>, Option<String>, Option<Span>);

pub struct Parser {
    tokens: Vec<SpannedToken>,
    pos: usize,
    active_type_parameters: Vec<TypeParameter>,
    declared_const_names: HashSet<String>,
    whole_import_names: HashSet<String>,
    /// Interactive sessions accept a bare expression as a module-level
    /// statement, so `answer + 1` or `users | take(2)` can be previewed.
    interactive: bool,
    /// True while parsing an `if`/`while`/`for` head, where a following `{`
    /// opens the body and `shell` is an ordinary variable.
    in_block_head: bool,
    /// Only a decorator declaration may put its injected `next` after defaulted options.
    in_decorator_definition: bool,
    /// Byte range of each top-level item, in order, for callers that need to
    /// slice the original source per item.
    item_ranges: Vec<(usize, usize)>,
}

fn parse_error_start(error: &SparError) -> usize {
    match error {
        SparError::ParseError { span, .. } | SparError::LexError { span, .. } => span.start,
        _ => 0,
    }
}

fn statement_span(statement: &Statement) -> Span {
    match statement {
        Statement::LocalVar(declaration) => declaration.span.clone(),
        Statement::TupleBinding { span, .. } => span.clone(),
        Statement::Assignment { span, .. } | Statement::FieldAssignment { span, .. } => {
            span.clone()
        }
        Statement::Expression(_, span) | Statement::Return(_, span) => span.clone(),
        Statement::Break(span) | Statement::Continue(span) => span.clone(),
        Statement::If(statement) => statement.span.clone(),
        Statement::For(statement) => statement.span.clone(),
        Statement::While(statement) => statement.span.clone(),
        Statement::Try(statement) => statement.span.clone(),
    }
}

fn mark_type_parameters(ty: SparType, parameters: &[TypeParameter]) -> SparType {
    match ty {
        SparType::Named(name)
            if parameters
                .iter()
                .any(|parameter| parameter.name == name && !parameter.is_const) =>
        {
            SparType::TypeParameter(name)
        }
        SparType::List(inner) => SparType::List(Box::new(mark_type_parameters(*inner, parameters))),
        SparType::FixedList { element, length } => SparType::FixedList {
            element: Box::new(mark_type_parameters(*element, parameters)),
            length,
        },
        SparType::Union(members) => SparType::Union(
            members
                .into_iter()
                .map(|member| mark_type_parameters(member, parameters))
                .collect(),
        ),
        SparType::Applied { name, arguments } => SparType::Applied {
            name,
            arguments: arguments
                .into_iter()
                .map(|argument| mark_type_parameters(argument, parameters))
                .collect(),
        },
        other => other,
    }
}

/// Parses exactly one ordinary Spar expression from an already-tokenized
/// fragment. Native-shell mixed pipelines use this to turn the raw text after
/// a typed shell `|` back into the same expression AST used everywhere else.
pub(crate) fn parse_expression_tokens(tokens: Vec<SpannedToken>) -> Result<Expr, SparError> {
    let mut parser = Parser::new(tokens);
    let expression = parser.parse_expr()?;
    if !parser.at(&Token::Eof) {
        return Err(parser.error(format!(
            "unexpected {} after structured pipeline stage",
            parser.peek().human_name()
        )));
    }
    Ok(expression)
}

impl Parser {
    pub fn new(tokens: Vec<SpannedToken>) -> Self {
        let whole_import_names = bare_import_names(&tokens);
        let declared_const_names = tokens
            .windows(5)
            .filter_map(|window| {
                match (
                    &window[0].token,
                    &window[1].token,
                    &window[2].token,
                    &window[3].token,
                    &window[4].token,
                ) {
                    (
                        Token::KwConst,
                        Token::Ident(name),
                        Token::Colon,
                        Token::TypeInt,
                        Token::Eq,
                    ) => Some(name.clone()),
                    _ => None,
                }
            })
            .collect();
        Self {
            tokens,
            whole_import_names,
            pos: 0,
            active_type_parameters: Vec::new(),
            declared_const_names,
            interactive: false,
            in_block_head: false,
            in_decorator_definition: false,
            item_ranges: Vec::new(),
        }
    }

    /// Accept bare expression statements at module level (interactive only).
    pub(crate) fn interactive(mut self) -> Self {
        self.interactive = true;
        self
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .map(|st| &st.token)
            .unwrap_or(&Token::Eof)
    }

    /// Source line of the most recently consumed token.
    fn prev_line(&self) -> u32 {
        self.pos
            .checked_sub(1)
            .and_then(|index| self.tokens.get(index))
            .map(|st| st.span.line)
            .unwrap_or(0)
    }

    fn peek_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|st| st.span.clone())
            .unwrap_or_else(Span::dummy)
    }

    fn advance(&mut self) -> &SpannedToken {
        let st = &self.tokens[self.pos];
        self.pos += 1;
        st
    }

    fn expect(&mut self, expected: &Token) -> Result<SpannedToken, SparError> {
        if self.peek() == expected {
            Ok(self.advance().clone())
        } else {
            Err(SparError::ParseError {
                message: format!(
                    "expected {}, found {}",
                    expected.human_name(),
                    self.peek().human_name()
                ),
                span: self.peek_span(),
            })
        }
    }

    fn expect_ident(&mut self) -> Result<(String, Span), SparError> {
        let name = match self.peek() {
            Token::Ident(name) => Some(name.clone()),
            // Native-shell words are contextual keywords: outside their
            // construct positions they remain legal Spar names.
            Token::KwExec => Some("exec".to_string()),
            Token::TypeShell => Some("__shell".to_string()),
            _ => None,
        };
        if let Some(name) = name {
            let span = self.advance().span.clone();
            Ok((name, span))
        } else {
            Err(SparError::ParseError {
                message: format!("expected a name, found {}", self.peek().human_name()),
                span: self.peek_span(),
            })
        }
    }

    fn at(&self, tok: &Token) -> bool {
        self.peek() == tok
    }

    fn parse_block_head_expr(&mut self) -> Result<Expr, SparError> {
        let saved = std::mem::replace(&mut self.in_block_head, true);
        let result = self.parse_expr();
        self.in_block_head = saved;
        result
    }

    fn next_is(&self, tok: &Token) -> bool {
        self.tokens
            .get(self.pos + 1)
            .map(|spanned| &spanned.token == tok)
            .unwrap_or(false)
    }

    #[allow(dead_code)]
    fn at_ident(&self) -> bool {
        matches!(
            self.peek(),
            Token::Ident(_) | Token::KwExec | Token::TypeShell
        )
    }

    fn error(&self, msg: impl Into<String>) -> SparError {
        SparError::ParseError {
            message: msg.into(),
            span: self.peek_span(),
        }
    }

    pub fn parse(mut self) -> Result<Program, SparError> {
        self.parse_program()
    }

    /// Like `parse`, also returning the byte range of every
    /// top-level item in the source.
    pub fn parse_with_item_ranges(mut self) -> Result<(Program, Vec<(usize, usize)>), SparError> {
        let program = self.parse_program()?;
        Ok((program, self.item_ranges))
    }

    fn parse_program(&mut self) -> Result<Program, SparError> {
        if self.at(&Token::At) {
            self.advance(); // consume '@'
            let (name, name_span) = self.expect_ident()?;
            return Err(SparError::ParseError {
                message: match name.as_str() {
                    "SchemaFile" => {
                        "@SchemaFile was removed; declare `schema Name { ... };`".to_string()
                    }
                    "LoadEnv" => {
                        "@LoadEnv was removed; use `#![LoadEnv]` or `#![LoadEnv(path:\"file\")]`"
                            .to_string()
                    }
                    _ => format!(
                        "file pragma `@{name}` is unsupported; use `#![...]` file attributes"
                    ),
                },
                span: name_span,
            });
        }
        let mut load_env = None;
        let mut no_env = false;
        while self.at(&Token::HashBangBracket) {
            self.advance();
            let (name, span) = self.expect_ident()?;
            match name.as_str() {
                "no_env" => {
                    if no_env || load_env.is_some() {
                        return Err(SparError::ParseError {
                            message: "duplicate or conflicting environment file attributes".into(),
                            span,
                        });
                    }
                    no_env = true;
                }
                "LoadEnv" => {
                    if no_env || load_env.is_some() {
                        return Err(SparError::ParseError {
                            message: "duplicate or conflicting environment file attributes".into(),
                            span,
                        });
                    }
                    let path = if self.at(&Token::LParen) {
                        self.advance();
                        let (option, _) = self.expect_ident()?;
                        if option != "path" {
                            return Err(self.error("LoadEnv accepts only the `path` option"));
                        }
                        self.expect(&Token::Colon)?;
                        let path = self.parse_load_env_path()?;
                        self.expect(&Token::RParen)?;
                        path
                    } else {
                        ".env".to_string()
                    };
                    load_env = Some(path);
                }
                _ => {
                    return Err(SparError::ParseError {
                        message: format!("unknown file attribute `{name}`"),
                        span,
                    })
                }
            }
            self.expect(&Token::RBracket)?;
        }

        let mut items = Vec::new();
        loop {
            if self.at(&Token::Eof) {
                break;
            }
            let start = self.peek_span().start;
            items.push(self.parse_top_level_item_or_expression()?);
            let end = self
                .pos
                .checked_sub(1)
                .and_then(|index| self.tokens.get(index))
                .map_or(start, |token| token.span.end);
            self.item_ranges.push((start, end));
        }

        let is_schema_file = items
            .iter()
            .any(|item| matches!(item, TopLevelItem::Schema(_) | TopLevelItem::SchemaFrom(_)));

        // Validate schema-file exclusivity rules
        if is_schema_file {
            for item in &items {
                let allowed = matches!(item, TopLevelItem::Schema(_))
                    || matches!(item, TopLevelItem::SchemaFrom(_))
                    || matches!(item, TopLevelItem::Import(d) if matches!(d.kind, ImportKind::Selective(_)));
                if !allowed {
                    let item_span = match item {
                        TopLevelItem::Import(d) => d.span.clone(),
                        TopLevelItem::Var(d) => d.span.clone(),
                        TopLevelItem::Dynamic(d) => d.span.clone(),
                        TopLevelItem::Struct(d) => d.span.clone(),
                        TopLevelItem::Trait(d) => d.span.clone(),
                        TopLevelItem::Function(d) => d.span.clone(),
                        TopLevelItem::Type(d) => d.span.clone(),
                        TopLevelItem::Enum(d) => d.span.clone(),
                        TopLevelItem::FunctionGroup(d) => d.span.clone(),
                        TopLevelItem::Impl(d) => d.span.clone(),
                        TopLevelItem::SchemaFrom(d) => d.span.clone(),
                        TopLevelItem::Task(d) => d.span.clone(),
                        TopLevelItem::Statement(s) => statement_span(s),
                        TopLevelItem::Schema(_) => unreachable!(),
                    };
                    return Err(SparError::ParseError {
                        message:
                            "schema files may only contain `schema Name {...};` declarations, \
                                   `schema Name from Type;`, and `use mod path::Type;`"
                                .to_string(),
                        span: item_span,
                    });
                }
            }
        }

        Ok(Program {
            is_schema_file,
            load_env,
            no_env,
            items,
            shebang: None,
        })
    }

    fn parse_load_env_path(&mut self) -> Result<String, SparError> {
        self.expect(&Token::StringStart)?;

        let path = match self.peek() {
            Token::StringFragment(_) => {
                let st = self.advance().clone();
                let Token::StringFragment(path) = st.token else {
                    unreachable!()
                };
                path
            }
            Token::InterpolStart => {
                return Err(self.error("LoadEnv path cannot contain interpolation"));
            }
            Token::StringEnd => String::new(),
            _ => {
                return Err(self.error(format!(
                    "expected string content, found {}",
                    self.peek().human_name()
                )))
            }
        };

        if self.at(&Token::InterpolStart) {
            return Err(self.error("LoadEnv path cannot contain interpolation"));
        }

        self.expect(&Token::StringEnd)?;
        Ok(path)
    }

    fn parse_top_level_item_or_expression(&mut self) -> Result<TopLevelItem, SparError> {
        if !self.interactive {
            return self.parse_top_level_item();
        }
        let start = self.pos;
        let original = match self.parse_top_level_item() {
            Ok(item) => return Ok(item),
            Err(error) => error,
        };
        self.pos = start;
        let span = self.peek_span();
        let expression_error = match self.parse_expr() {
            Ok(expression) if self.at(&Token::Semicolon) => {
                self.advance();
                return Ok(TopLevelItem::Statement(Statement::Expression(
                    expression, span,
                )));
            }
            Ok(expression) if self.at(&Token::Eof) => {
                return Ok(TopLevelItem::Statement(Statement::Expression(
                    expression, span,
                )));
            }
            Ok(_) => self.error(format!(
                "unexpected {} after interactive expression",
                self.peek().human_name()
            )),
            Err(error) => error,
        };
        self.pos = start;
        if parse_error_start(&expression_error) > parse_error_start(&original) {
            Err(expression_error)
        } else {
            Err(original)
        }
    }

    fn parse_top_level_item(&mut self) -> Result<TopLevelItem, SparError> {
        if !self.at(&Token::HashBracket) {
            return self.parse_unattributed_top_level_item();
        }
        let attributes = self.parse_attributes()?;
        let placement_error = |attribute: &Attribute| SparError::ParseError {
            message: format!(
                "attribute `#[{}]` is only valid on functions, structs, enums and vars",
                attribute.name
            ),
            span: attribute.span.clone(),
        };
        if self.at(&Token::Eof) {
            return Err(placement_error(&attributes[0]));
        }
        let previous_decorator = self.in_decorator_definition;
        self.in_decorator_definition = attributes.iter().any(|attribute| {
            attribute.name == "decorator"
                && attribute.positional.is_empty()
                && attribute.args.is_empty()
        });
        let parsed = self.parse_unattributed_top_level_item();
        self.in_decorator_definition = previous_decorator;
        let mut item = parsed?;
        match &mut item {
            TopLevelItem::Var(declaration) => declaration.attributes = attributes,
            TopLevelItem::Struct(declaration) => declaration.attributes = attributes,
            TopLevelItem::Enum(declaration) => declaration.attributes = attributes,
            TopLevelItem::Function(declaration) => declaration.attributes = attributes,
            _ => return Err(placement_error(&attributes[0])),
        }
        Ok(item)
    }

    fn parse_attributes(&mut self) -> Result<Vec<Attribute>, SparError> {
        let mut attributes = Vec::new();
        while self.at(&Token::HashBracket) {
            let span = self.peek_span();
            self.advance();
            let (mut name, name_span) = self.expect_ident()?;
            while self.at(&Token::ColonColon) {
                self.advance();
                let (segment, _) = self.expect_ident()?;
                name.push_str("::");
                name.push_str(&segment);
            }
            if name == "emit" {
                return Err(SparError::ParseError {
                    message: "`#[emit]` was removed; declare `var sparOutput: Record = { ... };` as the explicit output root".into(),
                    span: name_span,
                });
            }
            let _ = name_span;
            let mut positional = Vec::new();
            let args = if self.at(&Token::LParen) {
                self.advance();
                let args = if matches!(
                    name.as_str(),
                    "derive" | "decorator" | "allow" | "expect" | "warn" | "deny" | "forbid"
                ) {
                    while !self.at(&Token::RParen) {
                        positional.push(self.parse_expr()?);
                        if !self.at(&Token::Comma) {
                            break;
                        }
                        self.advance();
                    }
                    Vec::new()
                } else {
                    self.parse_named_call_args()?
                };
                self.expect(&Token::RParen)?;
                args
            } else {
                Vec::new()
            };
            self.expect(&Token::RBracket)?;
            attributes.push(Attribute {
                name,
                args,
                positional,
                span,
            });
        }
        Ok(attributes)
    }

    fn parse_unattributed_top_level_item(&mut self) -> Result<TopLevelItem, SparError> {
        match self.peek() {
            Token::Import     => Err(self.error("`import` source syntax was removed; use `use mod path::Name;` or `use pkg path::Name;`")),
            Token::Use        => Ok(TopLevelItem::Import(self.parse_use_import()?)),
            Token::KwConst if self.next_is(&Token::KwFn) || self.next_is(&Token::KwFunction) => Ok(TopLevelItem::Function(
                self.parse_top_level_function_decl(true, false)?,
            )),
            Token::Var | Token::KwConst => Ok(TopLevelItem::Var(self.parse_var_decl(false)?)),
            Token::Dynamic    => Ok(TopLevelItem::Dynamic(self.parse_dynamic_decl()?)),
            Token::LBracket   => Err(self.error("legacy section declarations were removed; declare a `struct Name { ... };` instead")),
            Token::KwStruct   => self.parse_struct(false, false),
            Token::Ident(s) if s == "trait" => Ok(TopLevelItem::Trait(self.parse_trait_decl(false)?)),
            Token::KwImpl     => Ok(TopLevelItem::Impl(self.parse_impl_decl()?)),
            Token::KwFunction | Token::KwFn => Ok(TopLevelItem::Function(
                self.parse_top_level_function_decl(true, false)?,
            )),
            Token::KwAsync => Ok(TopLevelItem::Function(
                self.parse_top_level_function_decl(true, true)?,
            )),
            Token::Ident(s) if s == "type" && self.next_is(&Token::LBracket) => Err(self.error("legacy `type [Name]` syntax was removed; use `struct Name { field: Type; };`")),
            Token::Ident(s) if s == "type" => Err(self.error("`type` declarations were removed; use `struct Name { field: Type; };`")),
            Token::Ident(s) if s == "typeDef" => Ok(TopLevelItem::Type(self.parse_type_alias(false)?)),
            Token::Ident(s) if s == "enum" => Ok(TopLevelItem::Enum(self.parse_enum_decl(false)?)),
            Token::Ident(s) if s == "functionGroup" => Ok(TopLevelItem::FunctionGroup(self.parse_function_group_decl(false)?)),
            Token::Ident(s) if s == "Schema" && self.next_is(&Token::LBracket) => Err(self.error(
                "Schema [Name]{...} was replaced by `schema Name { ... };`",
            )),
            Token::Ident(s) if s == "SchemaFrom" && self.next_is(&Token::LBracket) => Err(self.error(
                "SchemaFrom [Name, Type]; was replaced by `schema Name from Type;`",
            )),
            Token::Ident(s) if s == "schema" && self.schema_declaration_follows() => {
                self.parse_schema_item()
            }
            Token::Ident(s) if s == "task" => Ok(TopLevelItem::Task(Box::new(self.parse_task_decl(false)?))),
            Token::KwIf
            | Token::KwFor
            | Token::KwWhile
            | Token::KwLoop
            | Token::KwBreak
            | Token::KwContinue => {
                Ok(TopLevelItem::Statement(self.parse_func_stmt()?))
            }
            Token::Ident(_)
            | Token::ShellMarker
            | Token::KwExec
            | Token::TypeShell
            | Token::TypeStr
            | Token::TypeInt
            | Token::TypeUInt
            | Token::TypeFixed(_)
            | Token::TypeFloat
            | Token::TypeBool => Ok(TopLevelItem::Statement(self.parse_func_stmt()?)),
            Token::Export => {
                self.advance();
                match self.peek() {
                    Token::KwConst if self.next_is(&Token::KwFn) || self.next_is(&Token::KwFunction) => Ok(TopLevelItem::Function(
                        self.parse_top_level_function_decl(false, false)?,
                    )),
                    Token::Var | Token::KwConst => Ok(TopLevelItem::Var(self.parse_var_decl(true)?)),
                    Token::LBracket => Err(self.error("legacy section declarations were removed; use `export struct Name { ... };`")),
                    Token::KwStruct => self.parse_struct(true, false),
                    Token::KwFunction | Token::KwFn => Ok(TopLevelItem::Function(
                        self.parse_top_level_function_decl(false, false)?,
                    )),
                    Token::KwAsync => Ok(TopLevelItem::Function(
                        self.parse_top_level_function_decl(false, true)?,
                    )),
                    Token::Ident(s) if s == "trait" => Ok(TopLevelItem::Trait(self.parse_trait_decl(true)?)),
                    Token::Ident(s) if s == "type" => Err(self.error("`type` declarations were removed; use `export struct Name { field: Type; };`")),
                    Token::Ident(s) if s == "typeDef" => Ok(TopLevelItem::Type(self.parse_type_alias(true)?)),
                    Token::Ident(s) if s == "enum" => Ok(TopLevelItem::Enum(self.parse_enum_decl(true)?)),
                    Token::Ident(s) if s == "task" => Ok(TopLevelItem::Task(Box::new(self.parse_task_decl(true)?))),
                    _ => Err(self.error(format!("expected 'var', 'struct', 'fn', 'trait', 'enum', or 'task' after 'export', found {}", self.peek().human_name()))),
                }
            }
            Token::Private => {
                self.advance(); // consume 'private'

                // Reject 'private var', 'private export', 'private dynamic'
                match self.peek() {
                    Token::Var | Token::Export | Token::Dynamic => {
                        Err(self.error(
                            "'private' cannot be used with variables — \
                             use 'var' for private variables (they are not emitted by default) \
                             or 'export var' to include them in output".to_string()
                        ))
                    }
                    Token::LBracket => Err(self.error(
                        "legacy section declarations were removed; use `private struct Name { ... };`",
                    )),
                    Token::KwStruct => self.parse_struct(false, true),
                    Token::KwFunction | Token::KwFn => {
                        Ok(TopLevelItem::Function(
                            self.parse_top_level_function_decl(true, false)?,
                        ))
                    }
                    Token::KwConst if self.next_is(&Token::KwFn) || self.next_is(&Token::KwFunction) => Ok(TopLevelItem::Function(
                        self.parse_top_level_function_decl(true, false)?,
                    )),
                    Token::KwAsync => Ok(TopLevelItem::Function(
                        self.parse_top_level_function_decl(true, true)?,
                    )),
                    Token::Ident(s) if s == "functionGroup" => {
                        Ok(TopLevelItem::FunctionGroup(self.parse_function_group_decl(true)?))
                    }
                    _ => {
                        Err(self.error(format!(
                            "'private' must be followed by 'function', 'functionGroup', or 'struct', found {}",
                            self.peek().human_name()
                        )))
                    }
                }
            }
            Token::At => Err(self.error("legacy `@` file pragmas were removed; use `#![...]` at the start of the file")),
            Token::HashBangBracket => Err(self.error("file attributes must appear before declarations")),
            _ => Err(self.error(format!(
                "unexpected {}: expected 'use', 'var', 'export', 'dynamic', 'private', 'function', 'functionGroup', 'type', 'schema', or 'task' to start a declaration",
                self.peek().human_name()
            ))),
        }
    }

    fn parse_use_import(&mut self) -> Result<ImportDecl, SparError> {
        let span = self.peek_span();
        self.expect(&Token::Use)?;
        let package = match self.peek() {
            Token::Ident(scope) if scope == "pkg" => true,
            Token::Ident(scope) if scope == "mod" => false,
            _ => return Err(self.error("expected `pkg` or `mod` immediately after `use`")),
        };
        self.advance();

        let first = self.expect_import_segment()?;
        let mut segments = vec![first];
        let mut kind = None;
        while self.at(&Token::ColonColon) {
            self.advance();
            if self.at(&Token::LBrace) {
                kind = Some(ImportKind::Selective(self.parse_import_items()?));
                break;
            }
            if self.at(&Token::Star) {
                self.advance();
                kind = Some(ImportKind::Wildcard);
                break;
            }
            let segment = self.expect_import_segment()?;
            segments.push(segment);
        }
        let alias = if self.at(&Token::As) {
            self.advance();
            Some(self.expect_ident()?.0)
        } else {
            None
        };
        if kind.is_some() && alias.is_some() {
            return Err(
                self.error("aliases for grouped or wildcard imports belong on individual items")
            );
        }
        self.expect(&Token::Semicolon)?;
        let rooted = !package
            && matches!(
                segments.first().map(String::as_str),
                Some("app" | "self" | "super")
            );
        let path_or_symbol =
            !package && !rooted && kind.is_none() && alias.is_none() && segments.len() > 1;
        let (path, kind) = if let Some(kind) = kind {
            (segments.join("/"), kind)
        } else if segments.len() == 1 || alias.is_some() || rooted {
            (segments.join("/"), ImportKind::Bare(alias))
        } else {
            let member = segments.pop().unwrap();
            let name_span = self.tokens[self.pos - 2].span.clone();
            (
                segments.join("/"),
                ImportKind::Selective(vec![ImportItem {
                    name: member,
                    name_span: name_span.clone(),
                    alias: None,
                    span: name_span,
                }]),
            )
        };
        Ok(ImportDecl {
            path,
            package,
            path_or_symbol,
            kind,
            span,
        })
    }

    fn expect_import_segment(&mut self) -> Result<String, SparError> {
        if self.at(&Token::KwAsync) {
            self.advance();
            Ok("async".into())
        } else {
            self.expect_ident().map(|(name, _)| name)
        }
    }

    fn parse_import_items(&mut self) -> Result<Vec<ImportItem>, SparError> {
        self.expect(&Token::LBrace)?;
        let mut items = Vec::new();
        loop {
            if self.at(&Token::RBrace) {
                break;
            }
            let item_span = self.peek_span();
            let (name, name_span) = self.expect_ident()?;
            let alias = if self.at(&Token::As) {
                self.advance();
                let (a, _) = self.expect_ident()?;
                Some(a)
            } else {
                None
            };
            items.push(ImportItem {
                name,
                name_span,
                alias,
                span: item_span,
            });
            if self.at(&Token::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(&Token::RBrace)?;
        if items.is_empty() {
            return Err(self.error(
                "selective import must name at least one item — \
                 use `use mod path as alias;` to import a whole file",
            ));
        }
        Ok(items)
    }

    fn parse_var_decl(&mut self, exported: bool) -> Result<VarDecl, SparError> {
        let span = self.peek_span();
        let is_const = self.at(&Token::KwConst);
        if is_const {
            self.advance();
        } else {
            self.expect(&Token::Var)?;
        }

        let mutable = if self.at(&Token::KwMut) {
            if is_const {
                return Err(self.error("`const` bindings cannot be `mut`"));
            }
            self.advance();
            true
        } else {
            false
        };

        let (name, _) = self.expect_ident()?;

        if self.at(&Token::Question) {
            return Err(self.error(
                "nullable `?` declarations were removed; use `Option<T>` and `none()` instead",
            ));
        }

        let ty = if self.at(&Token::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };

        let value = if self.at(&Token::Eq) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };

        if ty.is_none() && value.is_none() {
            return Err(self.error("an inferred variable needs an initializer"));
        }

        self.expect(&Token::Semicolon)?;
        Ok(VarDecl {
            exported,
            mutable,
            is_const,
            name,
            ty,
            value,
            span,
            attributes: Vec::new(),
        })
    }

    fn parse_dynamic_decl(&mut self) -> Result<DynamicDecl, SparError> {
        let span = self.peek_span();
        self.advance(); // consume `dynamic`
        self.expect(&Token::Var)?;

        let (name, _) = self.expect_ident()?;

        if self.at(&Token::Question) {
            return Err(self.error(
                "nullable `?` declarations were removed; use `Option<T>` and `none()` instead",
            ));
        }

        let value = if self.at(&Token::Eq) {
            self.advance();
            if !self.at(&Token::LBracket) {
                return Err(self.error("dynamic variables must be assigned a list literal `[...]`"));
            }
            Some(self.parse_list_literal()?)
        } else {
            None
        };

        self.expect(&Token::Semicolon)?;
        Ok(DynamicDecl { name, value, span })
    }

    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn parse_section_item(&mut self) -> Result<ObjectItem, SparError> {
        if self.at(&Token::HashBracket) {
            return Err(
                self.error("attribute `#[...]` is only valid on top-level structs and vars")
            );
        }
        if self.at(&Token::DotDotDot) {
            Ok(ObjectItem::Spread(self.parse_spread()?))
        } else if self.at_ident() {
            Ok(ObjectItem::Field(self.parse_field_decl()?))
        } else {
            Err(self.error("expected a field declaration or `...` spread"))
        }
    }

    /// Does a type follow at the current position? A dedicated type
    /// keyword (`str`/`int`/`float`/`bool`/`section`), or `[` immediately
    /// followed by one — used to disambiguate `name: type = value;` from
    /// the type-omitted `name: value;` form (see `parse_field_decl`).
    /// Safe because primitives are their own tokens, never `Token::Ident`
    /// — a value can never start with one of these.
    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn at_type_start(&self) -> bool {
        match self.peek() {
            Token::TypeStr
            | Token::TypeInt
            | Token::TypeUInt
            | Token::TypeFixed(_)
            | Token::TypeFloat
            | Token::TypeBool
            | Token::TypeSection
            | Token::TypeShell => true,
            // A bare Ident is only a type-start when immediately followed by
            // `=` — otherwise it's the type-omitted value form (`name: someVar;`).
            Token::Ident(_) | Token::KwExec => {
                if matches!(
                    self.tokens.get(self.pos + 1).map(|st| &st.token),
                    Some(Token::Eq)
                ) {
                    true
                } else if matches!(
                    self.tokens.get(self.pos + 1).map(|st| &st.token),
                    Some(Token::Lt)
                ) {
                    let mut depth = 0usize;
                    let mut index = self.pos + 1;
                    loop {
                        match self.tokens.get(index).map(|token| &token.token) {
                            Some(Token::Lt) => depth += 1,
                            Some(Token::Gt) => {
                                depth -= 1;
                                if depth == 0 {
                                    break matches!(
                                        self.tokens.get(index + 1).map(|token| &token.token),
                                        Some(Token::Eq) | Some(Token::Semicolon)
                                    );
                                }
                            }
                            Some(Token::Eof) | None => break false,
                            _ => {}
                        }
                        index += 1;
                    }
                } else {
                    false
                }
            }
            Token::LBracket => {
                matches!(
                    self.tokens.get(self.pos + 1).map(|st| &st.token),
                    Some(Token::TypeStr)
                        | Some(Token::TypeInt)
                        | Some(Token::TypeFloat)
                        | Some(Token::TypeBool)
                        | Some(Token::KwFn)
                ) || (
                    // `[Ident] =` — list of a named type, same `=`-disambiguation.
                    matches!(
                        self.tokens.get(self.pos + 1).map(|st| &st.token),
                        Some(Token::Ident(_)) | Some(Token::KwExec)
                    ) && matches!(
                        self.tokens.get(self.pos + 2).map(|st| &st.token),
                        Some(Token::RBracket)
                    ) && matches!(
                        self.tokens.get(self.pos + 3).map(|st| &st.token),
                        Some(Token::Eq)
                    )
                )
            }
            _ => false,
        }
    }

    fn schema_declaration_follows(&self) -> bool {
        matches!(
            self.tokens.get(self.pos + 1).map(|t| &t.token),
            Some(Token::Question) | Some(Token::Ident(_))
        )
    }

    /// `schema Name { fields };` or `schema Name from Type;`.
    fn parse_schema_item(&mut self) -> Result<TopLevelItem, SparError> {
        let span = self.peek_span();
        self.advance(); // consume `schema`
        if self.at(&Token::Question) {
            return Err(self.error(
                "schema `?` optionality was removed; use `Option<T>` for values that may be absent",
            ));
        }
        let (name, _) = self.expect_ident()?;
        if matches!(self.peek(), Token::Ident(word) if word == "from") {
            self.advance();
            let (source_type, source_type_span) = self.expect_ident()?;
            self.expect(&Token::Semicolon)?;
            return Ok(TopLevelItem::SchemaFrom(SchemaFromDecl {
                name,
                source_type,
                source_type_span,
                span,
            }));
        }

        self.expect(&Token::LBrace)?;
        let mut fields = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            fields.push(self.parse_schema_field()?);
        }
        self.expect(&Token::RBrace)?;
        self.expect(&Token::Semicolon)?;
        Ok(TopLevelItem::Schema(SchemaDecl { name, fields, span }))
    }

    /// Parse one schema field. Inline `section` shapes and `?` optionality
    /// were removed, so schema fields use ordinary Spar types only.
    fn parse_schema_field(&mut self) -> Result<SchemaField, SparError> {
        let span = self.peek_span();
        let (name, _) = self.expect_ident()?;
        if self.at(&Token::Question) {
            return Err(self.error(
                "schema field `?` optionality was removed; use `Option<T>` for values that may be absent",
            ));
        }

        self.expect(&Token::Colon)?;
        if self.at(&Token::TypeSection) {
            return Err(self.error(
                "the `section` type was removed; schema fields must use a named type, `Record`, or `Map<K, V>`",
            ));
        }
        let ty = self.parse_type()?;
        self.expect(&Token::Semicolon)?;
        Ok(SchemaField {
            name,
            shape: SchemaFieldShape::Type(ty),
            span,
        })
    }

    /// Parse a struct field. Two forms:
    /// - `name: type = value;` (or `name: type;` with no value).
    /// - `name = value;` / `name: value;` for a struct bound to a declared type,
    ///   where the field type is inferred from that binding.
    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn parse_field_decl(&mut self) -> Result<FieldDecl, SparError> {
        let span = self.peek_span();
        let (name, _) = self.expect_ident()?;

        if self.at(&Token::Question) {
            return Err(self
                .error("nullable `?` fields were removed; use `Option<T>` and `none()` instead"));
        }

        // A struct bound to a declared type may infer its field type from
        // that binding: `field = value;`.
        if self.at(&Token::Eq) {
            self.advance();
            let value = FieldValue::Expr(self.parse_expr()?);
            self.expect(&Token::Semicolon)?;
            return Ok(FieldDecl {
                name,
                is_private: false,
                attributes: Vec::new(),
                ty: None,
                value: Some(value),
                span,
                end_line: self.prev_line(),
            });
        }

        self.expect(&Token::Colon)?;
        if self.at_type_start() {
            let ty = self.parse_type()?;
            let value = if self.at(&Token::Eq) {
                self.advance();
                Some(FieldValue::Expr(self.parse_expr()?))
            } else {
                None
            };
            self.expect(&Token::Semicolon)?;
            Ok(FieldDecl {
                name,
                is_private: false,
                attributes: Vec::new(),
                ty: Some(ty),
                value,
                span,
                end_line: self.prev_line(),
            })
        } else {
            // Bound structs may also use `field: value;`. This remains an
            // ordinary expression; `{ ... }` therefore parses as Expr::Object.
            let value = Some(FieldValue::Expr(self.parse_expr()?));
            self.expect(&Token::Semicolon)?;
            Ok(FieldDecl {
                name,
                is_private: false,
                attributes: Vec::new(),
                ty: None,
                value,
                span,
                end_line: self.prev_line(),
            })
        }
    }

    /// `Name` or `Name(field: type, ...)`.
    fn parse_enum_variant(&mut self) -> Result<(EnumVariantDecl, Span), SparError> {
        let attributes = self.parse_attributes()?;
        let attribute_span = attributes.first().map(|attribute| attribute.span.clone());
        let (name, name_span) = self.expect_ident()?;
        let mut fields = Vec::new();
        if self.at(&Token::LParen) {
            self.advance();
            while !self.at(&Token::RParen) {
                let (field, _) = self.expect_ident()?;
                self.expect(&Token::Colon)?;
                let ty = self.parse_type()?;
                fields.push((field, ty));
                if !self.at(&Token::Comma) {
                    break;
                }
                self.advance();
            }
            self.expect(&Token::RParen)?;
        }
        Ok((
            EnumVariantDecl {
                name,
                fields,
                attributes,
            },
            attribute_span.unwrap_or(name_span),
        ))
    }

    /// `match scrutinee { pattern => expr, ... }`
    fn parse_match_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwMatch)?;
        let scrutinee = self.parse_block_head_expr()?;
        self.expect(&Token::LBrace)?;
        let mut arms = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            let arm_span = self.peek_span();
            let pattern = self.parse_pattern()?;
            let guard = if self.at(&Token::KwIf) {
                self.advance();
                Some(self.parse_expr()?)
            } else {
                None
            };
            self.expect(&Token::FatArrow)?;
            let body = self.parse_expr()?;
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: arm_span,
            });
            if !self.at(&Token::Comma) {
                break;
            }
            self.advance();
        }
        self.expect(&Token::RBrace)?;
        Ok(Expr::Match {
            scrutinee: Box::new(scrutinee),
            arms,
            span,
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, SparError> {
        let span = self.peek_span();
        let literal = match self.peek() {
            Token::True => Some(PatternLiteral::Bool(true)),
            Token::False => Some(PatternLiteral::Bool(false)),
            Token::IntLit(value) => Some(PatternLiteral::Int(*value)),
            Token::UIntLit(value) => Some(PatternLiteral::UInt(*value)),
            Token::FixedIntLit(kind, value) => Some(PatternLiteral::FixedInt(*kind, *value)),
            Token::FixedFloatLit(value) => Some(PatternLiteral::FixedFloat(*value)),
            Token::FloatLit(value) => Some(PatternLiteral::Float(*value)),
            _ => None,
        };
        if let Some(literal) = literal {
            self.advance();
            return Ok(Pattern::Literal(literal, span));
        }
        if self.at(&Token::Minus) {
            self.advance();
            return match self.peek().clone() {
                Token::IntLit(value) => {
                    self.advance();
                    value
                        .checked_neg()
                        .map(|value| Pattern::Literal(PatternLiteral::Int(value), span))
                        .ok_or_else(|| self.error("negative integer pattern is out of range"))
                }
                Token::FixedIntLit(kind, value) => {
                    self.advance();
                    value
                        .checked_neg()
                        .map(|value| Pattern::Literal(PatternLiteral::FixedInt(kind, value), span))
                        .ok_or_else(|| self.error("negative fixed-width pattern is out of range"))
                }
                Token::FloatLit(value) => {
                    self.advance();
                    Ok(Pattern::Literal(PatternLiteral::Float(-value), span))
                }
                Token::FixedFloatLit(value) => {
                    self.advance();
                    Ok(Pattern::Literal(PatternLiteral::FixedFloat(-value), span))
                }
                _ => Err(self.error("expected numeric literal after `-` in match pattern")),
            };
        }
        if self.at(&Token::StringStart) {
            let string = self.parse_interp_string()?;
            return match string.parts.as_slice() {
                [] => Ok(Pattern::Literal(PatternLiteral::Str(String::new()), span)),
                [StringPart::Literal(value)] => {
                    Ok(Pattern::Literal(PatternLiteral::Str(value.clone()), span))
                }
                _ => Err(self.error("string patterns must be literal strings")),
            };
        }
        if matches!(
            self.peek(),
            Token::TypeStr
                | Token::TypeInt
                | Token::TypeUInt
                | Token::TypeFixed(_)
                | Token::TypeFloat
                | Token::TypeBool
        ) {
            let ty = self.parse_type_atom()?;
            let binding = self.parse_pattern_single_binding()?;
            return Ok(Pattern::Type { ty, binding, span });
        }
        let (first, _) = self.expect_ident()?;
        if first == "_" {
            return Ok(Pattern::Wildcard(span));
        }
        if first == "None" {
            return Ok(Pattern::OptionNone(span));
        }
        if first == "Some" || first == "Ok" || first == "Err" {
            let binding = self.parse_pattern_single_binding()?;
            return Ok(match first.as_str() {
                "Some" => Pattern::OptionSome { binding, span },
                "Ok" => Pattern::ResultOk { binding, span },
                _ => Pattern::ResultErr { binding, span },
            });
        }
        if self.at(&Token::LBrace) {
            self.advance();
            let bindings = self.parse_pattern_field_bindings(&Token::RBrace)?;
            self.expect(&Token::RBrace)?;
            return Ok(Pattern::Struct {
                type_name: first,
                bindings,
                span,
            });
        }
        if self.at(&Token::LParen) {
            let binding = self.parse_pattern_single_binding()?;
            return Ok(Pattern::Type {
                ty: SparType::Named(first),
                binding,
                span,
            });
        }
        self.expect(&Token::ColonColon)?;
        let (variant, _) = self.expect_ident()?;
        let mut bindings = Vec::new();
        if self.at(&Token::LParen) {
            self.advance();
            bindings = self.parse_pattern_field_bindings(&Token::RParen)?;
            self.expect(&Token::RParen)?;
        }
        Ok(Pattern::Variant {
            enum_name: first,
            variant,
            bindings,
            span,
        })
    }

    fn parse_pattern_single_binding(&mut self) -> Result<Option<String>, SparError> {
        self.expect(&Token::LParen)?;
        let binding = if self.at(&Token::RParen) {
            None
        } else {
            let (name, _) = self.expect_ident()?;
            (name != "_").then_some(name)
        };
        self.expect(&Token::RParen)?;
        Ok(binding)
    }

    fn parse_pattern_field_bindings(
        &mut self,
        end: &Token,
    ) -> Result<Vec<PatternBinding>, SparError> {
        let mut bindings = Vec::new();
        while !self.at(end) {
            let (field, binding_span) = self.expect_ident()?;
            let local = if self.at(&Token::Colon) {
                self.advance();
                self.expect_ident()?.0
            } else {
                field.clone()
            };
            bindings.push(PatternBinding {
                field,
                local,
                span: binding_span,
            });
            if !self.at(&Token::Comma) {
                break;
            }
            self.advance();
        }
        Ok(bindings)
    }

    fn parse_enum_decl(&mut self, exported: bool) -> Result<EnumDecl, SparError> {
        let span = self.peek_span();
        self.advance(); // consume the 'enum' ident
        let (name, name_span) = self.expect_ident()?;
        self.expect(&Token::LBrace)?;
        let mut variants = Vec::new();
        let mut variant_lines = Vec::new();
        if !self.at(&Token::RBrace) {
            let (v, variant_span) = self.parse_enum_variant()?;
            variants.push(v);
            variant_lines.push(variant_span.line);
            while self.at(&Token::Comma) {
                self.advance();
                if self.at(&Token::RBrace) {
                    break; // trailing comma
                }
                let (v, variant_span) = self.parse_enum_variant()?;
                variants.push(v);
                variant_lines.push(variant_span.line);
            }
        }
        self.expect(&Token::RBrace)?;
        let end_line = self.prev_line();
        self.expect(&Token::Semicolon)?;
        Ok(EnumDecl {
            origin: None,
            name,
            name_span,
            exported,
            attributes: Vec::new(),
            variants,
            span,
            variant_lines,
            end_line,
        })
    }

    fn parse_spread(&mut self) -> Result<SpreadStmt, SparError> {
        let span = self.peek_span();
        self.expect(&Token::DotDotDot)?;
        let expr = self.parse_expr()?;
        self.expect(&Token::Semicolon)?;
        Ok(SpreadStmt { expr, span })
    }

    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn parse_type_decl(&mut self, exported: bool) -> Result<TypeDecl, SparError> {
        let span = self.peek_span();
        self.advance(); // consume the 'type' ident
        if self.at(&Token::LBracket) {
            return Err(
                self.error("legacy `type [Name]` syntax was removed; write `type Name { ... };`")
            );
        }
        let (name, name_span) = self.expect_ident()?;
        let type_parameters = self.parse_type_parameters()?;
        self.expect(&Token::LBrace)?;
        let mut fields = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            fields.push(self.parse_type_field(&type_parameters)?);
        }
        self.expect(&Token::RBrace)?;
        let end_line = self.prev_line();
        self.expect(&Token::Semicolon)?;
        Ok(TypeDecl {
            name,
            name_span,
            type_parameters,
            exported,
            alias: None,
            fields,
            span,
            end_line,
        })
    }

    fn parse_type_alias(&mut self, exported: bool) -> Result<TypeDecl, SparError> {
        let span = self.advance().span.clone(); // typeDef
        let (name, name_span) = self.expect_ident()?;
        let type_parameters = self.parse_type_parameters()?;
        let previous_type_parameters =
            std::mem::replace(&mut self.active_type_parameters, type_parameters.clone());
        self.expect(&Token::Eq)?;
        let alias = mark_type_parameters(self.parse_type()?, &type_parameters);
        self.expect(&Token::Semicolon)?;
        self.active_type_parameters = previous_type_parameters;
        Ok(TypeDecl {
            name,
            name_span,
            type_parameters,
            exported,
            alias: Some(alias),
            fields: Vec::new(),
            span,
            end_line: 0,
        })
    }

    /// Parse a single type field: `name: Type;` or `name: OtherDeclaredType;`.
    /// Nullable `?` fields and inline section fields are migration errors.
    fn parse_type_field(
        &mut self,
        type_parameters: &[TypeParameter],
    ) -> Result<TypeField, SparError> {
        let span = self.peek_span();
        let (name, _) = self.expect_ident()?;

        if self.at(&Token::Question) {
            return Err(self
                .error("nullable `?` type fields were removed; use `Option<T> = none()` instead"));
        }

        self.expect(&Token::Colon)?;
        let shape = self.parse_type_field_shape(type_parameters)?;
        let default = if self.at(&Token::Eq) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect(&Token::Semicolon)?;
        Ok(TypeField {
            name,
            shape,
            default,
            span,
        })
    }

    fn parse_type_field_shape(
        &mut self,
        type_parameters: &[TypeParameter],
    ) -> Result<TypeFieldShape, SparError> {
        if self.at(&Token::TypeSection) {
            Err(self.error(
                "the `section` type was removed; declare a named `type` and use that type here",
            ))
        } else {
            let ty = mark_type_parameters(self.parse_type()?, type_parameters);
            Ok(match ty {
                SparType::Named(name) => TypeFieldShape::Named(name),
                SparType::TypeParameter(name) => TypeFieldShape::TypeParameter(name),
                SparType::Applied { name, arguments } => {
                    TypeFieldShape::Applied { name, arguments }
                }
                primitive => TypeFieldShape::Primitive(primitive),
            })
        }
    }

    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn parse_section(
        &mut self,
        _exported: bool,
        _private: bool,
    ) -> Result<TopLevelItem, SparError> {
        Err(self
            .error("legacy section declarations were removed; declare a named `struct` instead"))
    }

    fn parse_trait_decl(&mut self, exported: bool) -> Result<TraitDecl, SparError> {
        let span = self.peek_span();
        let (keyword, _) = self.expect_ident()?;
        debug_assert_eq!(keyword, "trait");
        let (name, name_span) = self.expect_ident()?;
        if self.at(&Token::Lt) {
            return Err(self.error(
                "generic trait declarations require trait bounds and are not supported yet",
            ));
        }
        self.expect(&Token::LBrace)?;
        let mut methods = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            if self.at(&Token::Private) {
                return Err(self.error("trait requirements cannot be private"));
            }
            let attributes = self.parse_attributes()?;
            let mut method = self.parse_impl_method(SparType::Named("Self".into()), false, true)?;
            method.function.attributes = attributes;
            methods.push(method);
            self.expect(&Token::Semicolon)?;
        }
        let end_line = self.peek_span().line;
        self.expect(&Token::RBrace)?;
        self.expect(&Token::Semicolon)?;
        Ok(TraitDecl {
            origin: None,
            origin_name: None,
            origin_package: false,
            name,
            name_span,
            exported,
            methods,
            span,
            end_line,
        })
    }

    fn parse_impl_decl(&mut self) -> Result<ImplDecl, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwImpl)?;
        let type_parameters = self.parse_type_parameters()?;
        let previous_type_parameters =
            std::mem::replace(&mut self.active_type_parameters, type_parameters.clone());
        let first_type = mark_type_parameters(self.parse_type()?, &type_parameters);
        let (trait_name, target) = if self.at(&Token::KwFor) {
            self.advance();
            let SparType::Named(name) = first_type else {
                return Err(self.error("trait impl requires a named trait before `for`"));
            };
            (
                Some(name),
                mark_type_parameters(self.parse_type()?, &type_parameters),
            )
        } else {
            (None, first_type)
        };
        self.expect(&Token::LBrace)?;
        let mut methods = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            let attributes = self.parse_attributes()?;
            let is_private = if self.at(&Token::Private) {
                self.advance();
                true
            } else if self.at(&Token::Export) {
                self.advance();
                false
            } else {
                trait_name.is_none()
            };
            let mut method = self.parse_impl_method(target.clone(), is_private, false)?;
            method.function.attributes = attributes;
            methods.push(method);
            self.expect(&Token::Semicolon)?;
        }
        let end_line = self.peek_span().line;
        self.expect(&Token::RBrace)?;
        self.expect(&Token::Semicolon)?;
        self.active_type_parameters = previous_type_parameters;
        Ok(ImplDecl {
            origin: None,
            trait_name,
            target,
            type_parameters,
            methods,
            span,
            end_line,
        })
    }

    fn parse_impl_method(
        &mut self,
        target: SparType,
        is_private: bool,
        signature_only: bool,
    ) -> Result<ImplMethodDecl, SparError> {
        let span = self.peek_span();
        let is_const = if self.at(&Token::KwConst) {
            self.advance();
            true
        } else {
            false
        };
        let is_async = if self.at(&Token::KwAsync) {
            self.advance();
            true
        } else {
            false
        };
        self.expect_function_keyword()?;
        let (name, name_span) = self.expect_ident()?;
        let mut type_parameters = self.active_type_parameters.clone();
        type_parameters.extend(self.parse_type_parameters()?);
        let previous_type_parameters =
            std::mem::replace(&mut self.active_type_parameters, type_parameters.clone());
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        let mut receiver = None;
        let mut saw_default = false;
        let mut first = true;
        while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
            let param_span = self.peek_span();
            if first && self.at(&Token::KwMut) {
                self.advance();
                let (name, _) = self.expect_ident()?;
                if name != "self" {
                    return Err(self.error("`mut` in a method receiver must be followed by `self`"));
                }
                receiver = Some(MethodReceiver {
                    mutable: true,
                    span: param_span.clone(),
                });
                params.push(Param {
                    name,
                    ty: target.clone(),
                    default: None,
                    span: param_span,
                });
            } else if first && matches!(self.peek(), Token::Ident(name) if name == "self") {
                let (name, _) = self.expect_ident()?;
                receiver = Some(MethodReceiver {
                    mutable: false,
                    span: param_span.clone(),
                });
                params.push(Param {
                    name,
                    ty: target.clone(),
                    default: None,
                    span: param_span,
                });
            } else {
                let (param_name, _) = self.expect_ident()?;
                if param_name == "self" {
                    return Err(self.error("`self` must be the first method parameter"));
                }
                self.expect(&Token::Colon)?;
                let ty = mark_type_parameters(self.parse_type()?, &type_parameters);
                let default = if self.at(&Token::Eq) {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                if default.is_none() && saw_default {
                    return Err(self.error(
                        "a required function parameter cannot follow a parameter with a default",
                    ));
                }
                saw_default |= default.is_some();
                params.push(Param {
                    name: param_name,
                    ty,
                    default,
                    span: param_span,
                });
            }
            first = false;
            if self.at(&Token::Comma) {
                self.advance();
            }
        }
        self.expect(&Token::RParen)?;
        self.expect(&Token::Arrow)?;
        let ret_span = self.peek_span();
        let ret = mark_type_parameters(self.parse_function_return_type()?, &type_parameters);
        let has_body = !signature_only || self.at(&Token::LBrace);
        let body = if !has_body {
            FunctionBody {
                stmts: Vec::new(),
                span: ret_span.clone(),
            }
        } else {
            self.expect(&Token::LBrace)?;
            let mut stmts = Vec::new();
            while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                stmts.push(self.parse_func_stmt()?);
            }
            let body_span = self.peek_span();
            self.expect(&Token::RBrace)?;
            FunctionBody {
                stmts,
                span: body_span,
            }
        };
        self.active_type_parameters = previous_type_parameters;
        Ok(ImplMethodDecl {
            function: FunctionDecl {
                name,
                name_span,
                attributes: Vec::new(),
                type_parameters,
                params,
                ret,
                ret_span,
                body,
                is_async,
                is_const,
                is_private,
                decorator_factory: false,
                trusted_native: false,
                span,
            },
            receiver,
            has_body,
        })
    }

    fn parse_struct(&mut self, exported: bool, private: bool) -> Result<TopLevelItem, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwStruct)?;
        let (name, _) = self.expect_ident()?;
        let type_parameters = self.parse_type_parameters()?;
        if self.at(&Token::Colon) {
            return Err(self.error("struct type bindings were removed; declare typed fields and construct a value with `Name(field: value)`"));
        }
        let previous_type_parameters =
            std::mem::replace(&mut self.active_type_parameters, type_parameters.clone());
        let mut items = Vec::new();
        if self.at(&Token::LBrace) {
            self.advance();
            while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                let attributes = self.parse_attributes()?;
                let is_private = if self.at(&Token::Private) {
                    self.advance();
                    true
                } else {
                    false
                };
                let field = self.parse_type_field(&type_parameters)?;
                let ty = match field.shape {
                    TypeFieldShape::Primitive(ty) => ty,
                    TypeFieldShape::Named(name) => SparType::Named(name),
                    TypeFieldShape::TypeParameter(name) => SparType::TypeParameter(name),
                    TypeFieldShape::Applied { name, arguments } => {
                        SparType::Applied { name, arguments }
                    }
                    TypeFieldShape::InlineRecord(_) => {
                        unreachable!("source struct fields have explicit types")
                    }
                };
                items.push(ObjectItem::Field(FieldDecl {
                    name: field.name,
                    is_private,
                    attributes,
                    ty: Some(ty),
                    value: field.default.map(FieldValue::Expr),
                    end_line: self.prev_line(),
                    span: field.span,
                }));
            }
            self.expect(&Token::RBrace)?;
        } else if !self.at(&Token::Semicolon) {
            return Err(self.error("expected `{` or `;` after struct name"));
        }
        let end_line = self.prev_line();
        self.expect(&Token::Semicolon)?;
        self.active_type_parameters = previous_type_parameters;
        let type_binding = None;
        Ok(TopLevelItem::Struct(StructDecl {
            origin_private: false,
            origin: None,
            origin_package: false,
            type_parameters,
            exported,
            private,
            name,
            items,
            type_binding,
            span,
            end_line,
            attributes: Vec::new(),
        }))
    }

    /// Try to consume `-> TypeName` after a section name. Returns `None` if
    /// there's no `->` at all (leaves the token stream unchanged) — matches
    /// the arrow already used for function return types.
    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn try_parse_type_binding(&mut self) -> Result<Option<TypeBinding>, SparError> {
        if !self.at(&Token::Arrow) {
            return Ok(None);
        }
        self.advance(); // consume '->'
        let name_span = self.peek_span();
        let ty = self.parse_type()?;
        Ok(Some(TypeBinding {
            ty,
            span: name_span,
        }))
    }

    /// Parse a regular section body: `{ ...fields/spreads... };`, including
    /// the trailing `;`.
    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn parse_regular_section_items(&mut self) -> Result<(Vec<ObjectItem>, u32), SparError> {
        self.expect(&Token::LBrace)?;
        let mut items = Vec::new();
        loop {
            match self.peek() {
                Token::RBrace => break,
                Token::Eof => return Err(self.error("unclosed section body — expected '}'")),
                _ => items.push(self.parse_section_item()?),
            }
        }
        self.expect(&Token::RBrace)?;
        let end_line = self.prev_line();
        self.expect(&Token::Semicolon)?;
        Ok((items, end_line))
    }

    /// A function's `-> ...` type. Identical to `parse_type` except it also
    /// accepts `void`, which is only legal here — no other type position
    /// recognizes the `void` keyword, so a var/param/field/list-element
    /// type of `void` is rejected by `parse_type`'s ordinary "expected a
    /// type" error rather than needing a dedicated semantic check.
    fn parse_function_return_type(&mut self) -> Result<SparType, SparError> {
        if self.at(&Token::TypeVoid) {
            self.advance();
            return Ok(SparType::Void);
        }
        self.parse_type()
    }

    fn parse_type_parameters(&mut self) -> Result<Vec<TypeParameter>, SparError> {
        if !self.at(&Token::Lt) {
            return Ok(Vec::new());
        }
        self.advance();
        if self.at(&Token::Gt) {
            return Err(self.error("generic parameter list cannot be empty"));
        }
        let mut parameters = Vec::new();
        loop {
            let span = self.peek_span();
            let is_const = if self.at(&Token::KwConst) {
                self.advance();
                true
            } else {
                false
            };
            let (name, _) = self.expect_ident()?;
            let mut bounds = Vec::new();
            if self.at(&Token::Colon) {
                self.advance();
                if is_const {
                    self.expect(&Token::TypeInt)?;
                } else {
                    loop {
                        let (mut bound, _) = self.expect_ident()?;
                        while self.at(&Token::ColonColon) {
                            self.advance();
                            bound.push_str("::");
                            bound.push_str(&self.expect_ident()?.0);
                        }
                        bounds.push(bound);
                        if !self.at(&Token::Plus) {
                            break;
                        }
                        self.advance();
                    }
                }
            } else if is_const {
                return Err(self.error("const parameter requires `: int`"));
            }
            parameters.push(TypeParameter {
                name,
                bounds,
                is_const,
                span,
            });
            if !self.at(&Token::Comma) {
                break;
            }
            self.advance();
            if self.at(&Token::Gt) {
                break;
            }
        }
        self.expect(&Token::Gt)?;
        Ok(parameters)
    }

    fn parse_type_arguments_required(&mut self) -> Result<Vec<SparType>, SparError> {
        self.expect(&Token::Lt)?;
        if self.at(&Token::Gt) {
            return Err(self.error("generic argument list cannot be empty"));
        }
        let mut arguments = Vec::new();
        loop {
            let parenthesized_const = self.starts_parenthesized_const_argument();
            let argument = if parenthesized_const
                || matches!(
                    self.peek(),
                    Token::IntLit(_) | Token::UIntLit(_) | Token::Minus
                ) {
                SparType::ConstLength(Box::new(self.parse_const_length_until(true)?))
            } else if let Token::Ident(name) = self.peek() {
                if self.declared_const_names.contains(name)
                    || self
                        .active_type_parameters
                        .iter()
                        .any(|parameter| parameter.is_const && parameter.name == *name)
                    || self.tokens.get(self.pos + 1).is_some_and(|token| {
                        matches!(
                            token.token,
                            Token::Plus
                                | Token::Minus
                                | Token::Star
                                | Token::Slash
                                | Token::Percent
                        )
                    })
                {
                    SparType::ConstLength(Box::new(self.parse_const_length_until(true)?))
                } else {
                    self.parse_type()?
                }
            } else {
                self.parse_type()?
            };
            arguments.push(mark_type_parameters(argument, &self.active_type_parameters));
            if !self.at(&Token::Comma) {
                break;
            }
            self.advance();
            if self.at(&Token::Gt) {
                break;
            }
        }
        self.expect(&Token::Gt)?;
        Ok(arguments)
    }

    fn starts_parenthesized_const_argument(&self) -> bool {
        if !self.at(&Token::LParen) {
            return false;
        }
        let mut depth = 0usize;
        for token in &self.tokens[self.pos..] {
            match token.token {
                Token::LParen => depth += 1,
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return true;
                    }
                }
                Token::Comma if depth == 1 => return false,
                Token::Eof => return false,
                _ => {}
            }
        }
        false
    }

    fn try_parse_call_type_arguments(&mut self) -> Result<Option<Vec<SparType>>, SparError> {
        if !self.at(&Token::Lt) {
            return Ok(None);
        }
        if self.tokens.get(self.pos + 1).map(|token| &token.token) == Some(&Token::Gt) {
            return Err(self.error("generic argument list cannot be empty"));
        }
        let checkpoint = self.pos;
        match self.parse_type_arguments_required() {
            Ok(arguments) if self.at(&Token::LParen) => Ok(Some(arguments)),
            Ok(_) | Err(_) => {
                self.pos = checkpoint;
                Ok(None)
            }
        }
    }

    /// Parses a native ABI descriptor type, which retains `str` for existing
    /// version-1 modules even though Spar source requires `string`.
    pub(crate) fn parse_type_text(text: &str) -> Result<SparType, SparError> {
        let mut tokens = crate::Lexer::new(text).tokenize()?;
        for token in &mut tokens {
            if matches!(&token.token, Token::Ident(name) if name == "str") {
                token.token = Token::TypeStr;
            }
        }
        let mut parser = Parser::new(tokens);
        let ty = parser.parse_type()?;
        if !parser.at(&Token::Eof) {
            return Err(parser.error(format!(
                "unexpected {} after type",
                parser.peek().human_name()
            )));
        }
        Ok(ty)
    }

    fn parse_type(&mut self) -> Result<SparType, SparError> {
        let first = self.parse_type_atom()?;
        let mut members = vec![first];
        while self.at(&Token::Pipe) {
            self.advance();
            members.push(self.parse_type_atom()?);
        }
        Ok(SparType::union(members))
    }

    fn parse_type_atom(&mut self) -> Result<SparType, SparError> {
        if self.at(&Token::KwFn) {
            return self.parse_callable_type();
        }
        if self.at(&Token::LBracket) {
            self.advance();
            let inner = self.parse_type()?;
            self.expect(&Token::RBracket)?;
            return Ok(SparType::List(Box::new(inner)));
        }
        if self.at(&Token::LParen) {
            return self.parse_tuple_type();
        }
        self.parse_scalar_type()
    }

    /// `(int, str)` — two or more element types.
    fn parse_tuple_type(&mut self) -> Result<SparType, SparError> {
        self.expect(&Token::LParen)?;
        let mut elements = vec![self.parse_type()?];
        while self.at(&Token::Comma) {
            self.advance();
            if self.at(&Token::RParen) {
                break;
            }
            elements.push(self.parse_type()?);
        }
        self.expect(&Token::RParen)?;
        if elements.len() < 2 {
            return Err(
                self.error("a tuple type needs at least two element types, e.g. `(int, str)`")
            );
        }
        Ok(SparType::Tuple(elements))
    }

    fn parse_callable_type(&mut self) -> Result<SparType, SparError> {
        self.expect(&Token::KwFn)?;
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
            let index = params.len();
            let (name, ty) = if matches!(self.peek(), Token::Ident(_))
                && self.tokens.get(self.pos + 1).map(|token| &token.token) == Some(&Token::Colon)
            {
                let (name, _) = self.expect_ident()?;
                self.expect(&Token::Colon)?;
                (name, self.parse_type()?)
            } else {
                // Compatibility window for the historical `fn(int) -> int`
                // spelling. The canonical formatter always emits a name.
                (format!("arg{index}"), self.parse_type()?)
            };
            params.push(CallableParamType { name, ty });
            if self.at(&Token::Comma) {
                self.advance();
                if self.at(&Token::RParen) {
                    break;
                }
            } else if !self.at(&Token::RParen) {
                return Err(self.error(format!(
                    "expected ',' or ')', found {}",
                    self.peek().human_name()
                )));
            }
        }
        self.expect(&Token::RParen)?;
        self.expect(&Token::Arrow)?;
        let return_type = self.parse_function_return_type()?;
        Ok(SparType::Function {
            params,
            return_type: Box::new(return_type),
        })
    }

    fn parse_scalar_type(&mut self) -> Result<SparType, SparError> {
        if matches!(self.peek(), Token::Ident(_) | Token::KwExec) {
            // Native-shell words are contextual here too: a user-declared
            // type named `command` or `exec` remains referenceable outside
            // the actual native-shell construct positions.
            let (mut name, _) = self.expect_ident()?;
            while self.at(&Token::ColonColon) {
                self.advance();
                name.push_str("::");
                name.push_str(&self.expect_ident()?.0);
            }
            if name == "shell" {
                return Err(self.error(
                    "the `shell` type is internal; use `ShellResult<T, E>` for functions that run commands, or prefix a single command with `~`",
                ));
            }
            if name == "str" {
                return Err(self.error("`str` is no longer a source type; use `string`"));
            }
            if matches!(name.as_str(), "Any" | "Dynamic") {
                if self.at(&Token::Lt) {
                    return Err(self.error("Dynamic does not accept type arguments"));
                }
                return Ok(SparType::Any);
            }
            if name == "FixedList" {
                return self.parse_fixed_list_type();
            }
            if self.at(&Token::Lt) {
                let arguments = self.parse_type_arguments_required()?;
                if name == "List" {
                    let [inner] = arguments.as_slice() else {
                        return Err(self.error("List expects exactly one type argument"));
                    };
                    return Ok(SparType::List(Box::new(inner.clone())));
                }
                return Ok(SparType::Applied { name, arguments });
            }
            if self
                .active_type_parameters
                .iter()
                .any(|parameter| parameter.name == name && !parameter.is_const)
            {
                return Ok(SparType::TypeParameter(name));
            }
            return Ok(SparType::Named(name));
        }
        let ty = match self.peek() {
            Token::TypeStr     => SparType::Str,
            Token::TypeInt     => SparType::Int,
            Token::TypeUInt    => SparType::UInt,
            Token::TypeFixed(kind) => SparType::Fixed(*kind),
            Token::TypeFloat   => SparType::Float,
            Token::TypeBool    => SparType::Bool,
            Token::TypeSection => {
                return Err(self.error(
                    "the `section` type was removed; use a named type, `Record`, or `Map<K, V>`",
                ));
            }
            Token::TypeShell   => SparType::Shell,
            _ => return Err(self.error(format!("expected a type ('string', 'int', 'float', 'bool', 'shell', or a declared type name), found {}", self.peek().human_name()))),
        };
        self.advance();
        Ok(ty)
    }

    fn parse_fixed_list_type(&mut self) -> Result<SparType, SparError> {
        self.expect(&Token::Lt)?;
        let element = self.parse_type()?;
        self.expect(&Token::Comma)?;
        let length = self.parse_const_length_until(false)?;
        self.expect(&Token::Gt)?;
        Ok(SparType::FixedList {
            element: Box::new(element),
            length: Box::new(length),
        })
    }

    fn parse_const_length_until(
        &mut self,
        stop_at_comma: bool,
    ) -> Result<FixedListLength, SparError> {
        let span = self.peek_span();
        let mut expression_tokens = Vec::new();
        let mut parentheses = 0usize;
        while !self.at(&Token::Eof) {
            match self.peek() {
                Token::Gt if parentheses == 0 => break,
                Token::Comma if stop_at_comma && parentheses == 0 => break,
                Token::LParen => parentheses += 1,
                Token::RParen => parentheses = parentheses.saturating_sub(1),
                _ => {}
            }
            expression_tokens.push(self.advance().clone());
        }
        if expression_tokens.is_empty() {
            return Err(self.error("FixedList length needs a compile-time integer expression"));
        }
        expression_tokens.push(SpannedToken::new(Token::Eof, self.peek_span()));
        let expression = parse_expression_tokens(expression_tokens)?;
        if let Expr::NamespaceRef(reference) = &expression {
            if let [name] = reference.segments.as_slice() {
                if self
                    .active_type_parameters
                    .iter()
                    .any(|parameter| parameter.is_const && parameter.name == *name)
                {
                    return Ok(FixedListLength::Parameter(name.clone()));
                }
            }
        }
        Ok(FixedListLength::Expression {
            source: crate::formatter::format_expression(&expression),
            span,
        })
    }

    fn parse_expr(&mut self) -> Result<Expr, SparError> {
        self.parse_structured_pipe_expr()
    }

    fn parse_structured_pipe_expr(&mut self) -> Result<Expr, SparError> {
        let mut input = self.parse_fallback_expr()?;
        while self.at(&Token::Pipe) || self.at(&Token::StructuredPipe) {
            let span = self.peek_span();
            if self.at(&Token::StructuredPipe) {
                return Err(SparError::ParseError {
                    message: "`|>` was removed from value expressions; use `|`".into(),
                    span,
                });
            }
            self.advance();
            let stage = self.parse_fallback_expr()?;
            input = Expr::StructuredPipe {
                input: Box::new(input),
                stage: Box::new(stage),
                span,
            };
        }
        Ok(input)
    }

    fn parse_fallback_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let lhs = self.parse_or()?;
        if self.at(&Token::QuestionQuestion) {
            self.advance();
            let rhs = self.parse_fallback_expr()?;
            return Ok(Expr::BinaryOp(BinaryOp {
                op: BinOp::Fallback,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span,
            }));
        }
        Ok(lhs)
    }

    fn parse_or(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut lhs = self.parse_and()?;
        while self.at(&Token::OrOr) {
            self.advance();
            let rhs = self.parse_and()?;
            lhs = Expr::BinaryOp(BinaryOp {
                op: BinOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: span.clone(),
            });
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut lhs = self.parse_comparison()?;
        while self.at(&Token::AndAnd) {
            self.advance();
            let rhs = self.parse_comparison()?;
            lhs = Expr::BinaryOp(BinaryOp {
                op: BinOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: span.clone(),
            });
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut lhs = self.parse_additive_expr()?;
        loop {
            let op = match self.peek() {
                Token::EqEq => BinOp::Eq,
                Token::NotEq => BinOp::NotEq,
                Token::Lt => BinOp::Lt,
                Token::Gt => BinOp::Gt,
                Token::LtEq => BinOp::LtEq,
                Token::GtEq => BinOp::GtEq,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_additive_expr()?;
            lhs = Expr::BinaryOp(BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: span.clone(),
            });
        }
        Ok(lhs)
    }

    fn parse_additive_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut lhs = self.parse_mult_expr()?;
        loop {
            let op = match self.peek() {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_mult_expr()?;
            lhs = Expr::BinaryOp(BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: span.clone(),
            });
        }
        Ok(lhs)
    }

    fn parse_mult_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut lhs = self.parse_cast_expr()?;
        loop {
            let op = match self.peek() {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::Percent => BinOp::Rem,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_cast_expr()?;
            lhs = Expr::BinaryOp(BinaryOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
                span: span.clone(),
            });
        }
        Ok(lhs)
    }

    fn parse_cast_expr(&mut self) -> Result<Expr, SparError> {
        let mut value = self.parse_unary()?;
        while self.at(&Token::As) {
            let span = self.peek_span();
            self.advance();
            let fallible = self.at(&Token::Question);
            if fallible {
                self.advance();
            }
            let target = self.parse_type()?;
            value = Expr::Cast {
                value: Box::new(value),
                target,
                fallible,
                span,
            };
        }
        Ok(value)
    }

    fn parse_unary(&mut self) -> Result<Expr, SparError> {
        if self.at(&Token::KwAwait) {
            let span = self.peek_span();
            self.advance();
            let value = self.parse_unary()?;
            return Ok(Expr::Await {
                value: Box::new(value),
                span,
            });
        }
        if self.at(&Token::Bang) {
            let span = self.peek_span();
            self.advance();
            let operand = self.parse_unary()?;
            return Ok(Expr::Unary {
                op: UnOp::Not,
                operand: Box::new(operand),
                span,
            });
        }
        if self.at(&Token::Minus) {
            let span = self.peek_span();
            self.advance();
            if self.at(&Token::I64MinMagnitude) {
                self.advance();
                return Ok(Expr::Literal(Literal::Int(i64::MIN)));
            }
            let operand = self.parse_unary()?;
            return Ok(Expr::Unary {
                op: UnOp::Neg,
                operand: Box::new(operand),
                span,
            });
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, SparError> {
        let mut expr = match self.peek() {
            Token::IntLit(_) => {
                let st = self.advance().clone();
                if let Token::IntLit(n) = st.token {
                    Ok(Expr::Literal(Literal::Int(n)))
                } else {
                    unreachable!()
                }
            }
            Token::I64MinMagnitude => {
                Err(self
                    .error("positive i64 literal is out of range; use a leading `-` for i64::MIN"))
            }
            Token::UIntLit(_) => {
                let st = self.advance().clone();
                if let Token::UIntLit(n) = st.token {
                    Ok(Expr::Literal(Literal::UInt(n)))
                } else {
                    unreachable!()
                }
            }
            Token::FixedIntLit(_, _) => {
                let st = self.advance().clone();
                if let Token::FixedIntLit(kind, value) = st.token {
                    Ok(Expr::Literal(Literal::FixedInt(kind, value)))
                } else {
                    unreachable!()
                }
            }
            Token::FixedFloatLit(_) => {
                let st = self.advance().clone();
                if let Token::FixedFloatLit(value) = st.token {
                    Ok(Expr::Literal(Literal::FixedFloat(value)))
                } else {
                    unreachable!()
                }
            }
            Token::FloatLit(_) => {
                let st = self.advance().clone();
                if let Token::FloatLit(f) = st.token {
                    Ok(Expr::Literal(Literal::Float(f)))
                } else {
                    unreachable!()
                }
            }
            Token::True => {
                self.advance();
                Ok(Expr::Literal(Literal::Bool(true)))
            }
            Token::False => {
                self.advance();
                Ok(Expr::Literal(Literal::Bool(false)))
            }
            Token::StringStart => {
                let s = self.parse_interp_string()?;
                Ok(Expr::String(s))
            }
            Token::Pipe | Token::OrOr => self.parse_pipe_closure_expr(),
            Token::KwFn => self.parse_legacy_closure_expr(),
            Token::KwMatch => self.parse_match_expr(),
            Token::LBracket => self.parse_list_literal(),
            Token::LBrace => self.parse_object_literal(),
            Token::LParen => {
                let span = self.peek_span();
                self.advance();
                let inner = self.parse_expr()?;
                if self.at(&Token::Comma) {
                    let mut elements = vec![inner];
                    while self.at(&Token::Comma) {
                        self.advance();
                        if self.at(&Token::RParen) {
                            break;
                        }
                        elements.push(self.parse_expr()?);
                    }
                    self.expect(&Token::RParen)?;
                    if elements.len() < 2 {
                        return Err(SparError::ParseError {
                            message:
                                "single-element tuples are not supported; use the value itself"
                                    .into(),
                            span,
                        });
                    }
                    Ok(Expr::Tuple(elements, span))
                } else {
                    self.expect(&Token::RParen)?;
                    Ok(Expr::Grouped(Box::new(inner), span))
                }
            }
            Token::Ident(name) if name == "scope" && self.next_is(&Token::LBrace) => {
                self.parse_scope_expr()
            }
            Token::Ident(_) | Token::TypeShell => self.parse_namespace_ref_or_fn_call(),
            Token::TypeStr => {
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call("str".to_string(), span)
            }
            Token::TypeInt => {
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call("int".to_string(), span)
            }
            Token::TypeUInt => {
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call("u64".to_string(), span)
            }
            Token::TypeFixed(kind) => {
                let name = kind.name().to_string();
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call(name, span)
            }
            Token::TypeFloat => {
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call("float".to_string(), span)
            }
            Token::TypeBool => {
                let span = self.peek_span();
                self.advance();
                self.parse_fn_call("bool".to_string(), span)
            }
            Token::ShellBlockStart | Token::ShellForeignBlockStart(_) => {
                self.parse_mixed_shell_block()
            }
            Token::ShellMarker
                if matches!(
                    self.tokens.get(self.pos + 1).map(|token| &token.token),
                    Some(Token::ShellWord(_)) | Some(Token::ShellLiteralWord(_))
                ) =>
            {
                let (shell, consumed) = parse_command_expression(&self.tokens[self.pos..])?;
                // The command expression's terminating semicolon is also the
                // containing Spar statement's semicolon, so leave it for the
                // caller's ordinary statement parser to consume.
                self.pos += consumed - 1;
                Ok(Expr::Shell(shell))
            }
            Token::KwExec if self.next_is(&Token::ShellBlockStart) => {
                let exec_span = self.peek_span();
                self.advance();
                let Expr::Shell(shell) = self.parse_mixed_shell_block()? else {
                    unreachable!("mixed shell parser always returns Expr::Shell")
                };
                if !shell.statements.is_empty() || shell.steps.len() != 1 {
                    return Err(SparError::ParseError {
                        message: "'exec { ... }' must contain exactly one command or pipeline"
                            .into(),
                        span: exec_span,
                    });
                }
                Ok(Expr::ExecShell(shell))
            }
            Token::KwExec => {
                if matches!(self.tokens.get(self.pos + 1).map(|t| &t.token), Some(Token::Ident(n)) if n == "shell")
                {
                    return Err(self.error(
                        "the `shell` type is internal; use `ShellResult<T, E>` for functions that run commands, or prefix a single command with `~`",
                    ));
                }
                self.parse_namespace_ref_or_fn_call()
            }
            Token::CommandSubStart => {
                let (shell, consumed) = parse_command_substitution(&self.tokens[self.pos..])?;
                self.pos += consumed;
                Ok(Expr::CommandSubstitution(shell))
            }
            Token::KwFor => self.parse_comprehension(),
            _ => Err(self.error(format!(
                "expected an expression, found {}",
                self.peek().human_name()
            ))),
        }?;

        // Postfix indexing/field-access: expr[index], expr.field — one
        // loop so both compose freely in any order (a.b[0], a[0].b, a.b.c).
        while self.at(&Token::LBracket) || self.at(&Token::Dot) {
            if self.at(&Token::LBracket) {
                let span = self.peek_span();
                self.advance();
                let index = self.parse_expr()?;
                self.expect(&Token::RBracket)?;
                expr = Expr::Index {
                    source: Box::new(expr),
                    index: Box::new(index),
                    span,
                };
            } else {
                let span = self.peek_span();
                self.advance(); // consume '.'
                if let Token::IntLit(index) = self.peek().clone() {
                    let index_span = self.peek_span();
                    self.advance();
                    expr = Expr::TupleField {
                        base: Box::new(expr),
                        index: index as usize,
                        index_span,
                        span,
                    };
                    continue;
                }
                if matches!(self.peek(), Token::FloatLit(_)) {
                    return Err(self.error(
                        "nested tuple access like `t.0.1` lexes as a float; write `(t.0).1`",
                    ));
                }
                let (field, field_span) = self.expect_ident()?;
                let type_arguments = self.try_parse_call_type_arguments()?.unwrap_or_default();
                if self.at(&Token::LParen) {
                    self.advance();
                    let args = self.parse_named_call_args()?;
                    self.expect(&Token::RParen)?;
                    let mut span = span;
                    span.end = self.tokens[self.pos - 1].span.end;
                    if let Expr::NamespaceRef(reference) = &expr {
                        if reference.segments.len() == 1
                            && self.whole_import_names.contains(&reference.segments[0])
                        {
                            expr = Expr::Call {
                                name: format!("{}::{field}", reference.segments[0]),
                                name_span: field_span,
                                type_arguments,
                                args,
                                span,
                            };
                            continue;
                        }
                    }
                    expr = Expr::MethodCall {
                        receiver: Box::new(expr),
                        method: field,
                        method_span: field_span,
                        type_arguments,
                        args,
                        span,
                    };
                } else {
                    expr = Expr::FieldAccess {
                        base: Box::new(expr),
                        field,
                        field_span,
                        span,
                    };
                }
            }
        }

        Ok(expr)
    }

    fn parse_pipe_closure_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let mut params = Vec::new();

        if self.at(&Token::OrOr) {
            self.advance();
        } else {
            self.expect(&Token::Pipe)?;
            while !self.at(&Token::Pipe) && !self.at(&Token::Eof) {
                let param_span = self.peek_span();
                let (name, _) = self.expect_ident()?;
                let ty = if self.at(&Token::Colon) {
                    self.advance();
                    Some(self.parse_closure_param_type()?)
                } else {
                    None
                };
                params.push(ClosureParam {
                    name,
                    ty,
                    span: param_span,
                });
                if self.at(&Token::Comma) {
                    self.advance();
                } else if !self.at(&Token::Pipe) {
                    return Err(self.error(format!(
                        "expected ',' or '|' in closure parameter list, found {}",
                        self.peek().human_name()
                    )));
                }
            }
            self.expect(&Token::Pipe)?;
        }

        let return_type = if self.at(&Token::Arrow) {
            self.advance();
            Some(self.parse_function_return_type()?)
        } else {
            None
        };

        let body = if self.at(&Token::LBrace) {
            self.advance();
            let mut stmts = Vec::new();
            while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                stmts.push(self.parse_func_stmt()?);
            }
            let body_span = self.peek_span();
            self.expect(&Token::RBrace)?;
            ClosureBody::Block(FunctionBody {
                stmts,
                span: body_span,
            })
        } else {
            ClosureBody::Expr(Box::new(self.parse_fallback_expr()?))
        };

        Ok(Expr::Closure {
            params,
            return_type,
            body,
            span,
        })
    }

    fn parse_closure_param_type(&mut self) -> Result<SparType, SparError> {
        let mut members = vec![self.parse_type_atom()?];
        while self.at(&Token::Pipe) {
            let saved = self.pos;
            self.advance();
            let Ok(member) = self.parse_type_atom() else {
                self.pos = saved;
                break;
            };
            if !self.at(&Token::Pipe) {
                self.pos = saved;
                break;
            }
            members.push(member);
        }
        Ok(SparType::union(members))
    }

    fn parse_legacy_closure_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwFn)?;
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
            let param_span = self.peek_span();
            let (name, _) = self.expect_ident()?;
            let ty = if self.at(&Token::Colon) {
                self.advance();
                Some(self.parse_type()?)
            } else {
                None
            };
            params.push(ClosureParam {
                name,
                ty,
                span: param_span,
            });
            if self.at(&Token::Comma) {
                self.advance();
                if self.at(&Token::RParen) {
                    break;
                }
            } else if !self.at(&Token::RParen) {
                return Err(self.error(format!(
                    "expected ',' or ')' in closure parameter list, found {}",
                    self.peek().human_name()
                )));
            }
        }
        self.expect(&Token::RParen)?;

        let return_type = if self.at(&Token::Arrow) {
            self.advance();
            Some(self.parse_function_return_type()?)
        } else {
            None
        };

        let body = if self.at(&Token::FatArrow) {
            self.advance();
            ClosureBody::Expr(Box::new(self.parse_fallback_expr()?))
        } else if self.at(&Token::LBrace) {
            self.advance();
            let mut stmts = Vec::new();
            while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                stmts.push(self.parse_func_stmt()?);
            }
            let body_span = self.peek_span();
            self.expect(&Token::RBrace)?;
            ClosureBody::Block(FunctionBody {
                stmts,
                span: body_span,
            })
        } else {
            return Err(self.error(format!(
                "expected '=>' or '{{' to start closure body, found {}",
                self.peek().human_name()
            )));
        };

        Ok(Expr::Closure {
            params,
            return_type,
            body,
            span,
        })
    }

    fn parse_mixed_shell_block(&mut self) -> Result<Expr, SparError> {
        let start_token = self.tokens[self.pos].clone();
        let foreign_shell = match &start_token.token {
            Token::ShellBlockStart => None,
            Token::ShellForeignBlockStart(shell) => Some(shell.clone()),
            _ => return Err(self.error("expected a shell block")),
        };
        self.advance();
        let start = start_token.span;
        let mut statements = Vec::new();
        while !self.at(&Token::ShellBlockEnd) && !self.at(&Token::Eof) {
            statements.push(self.parse_func_stmt()?);
        }
        let end = self.expect(&Token::ShellBlockEnd)?.span;
        let all_commands = statements.iter().all(|statement| {
            matches!(statement, Statement::Expression(Expr::Shell(shell), _)
            if shell.statements.is_empty()
                && !shell.steps.iter().any(|(_, step)| match step {
                    ShellStep::Command(command) => {
                        command.background || command_references_last_status(command)
                    }
                    ShellStep::Pipeline(commands) => {
                        commands.last().is_some_and(|command| command.background)
                            || commands.iter().any(command_references_last_status)
                    }
                    ShellStep::MixedPipeline(_) => false,
                }))
        });
        let steps = if all_commands {
            let mut flattened = Vec::new();
            for statement in &statements {
                let Statement::Expression(Expr::Shell(shell), _) = statement else {
                    unreachable!("all_commands checked")
                };
                for (join, step) in shell.steps.iter().cloned() {
                    flattened.push((join, step));
                }
            }
            flattened
        } else {
            Vec::new()
        };
        if all_commands {
            statements.clear();
        }
        Ok(Expr::Shell(ShellExpr {
            statements,
            steps,
            span: Span::new(start.start, end.end, start.line, start.col).with_file(start.file),
            foreign_shell,
            end_line: end.line,
            run_now: false,
        }))
    }

    fn parse_scope_expr(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        self.advance(); // contextual `scope`
        self.expect(&Token::LBrace)?;
        let mut statements = Vec::new();
        let mut tail = None;
        while !self.at(&Token::RBrace) {
            if self.at(&Token::Eof) {
                return Err(self.error("expected `}` to close scope expression"));
            }
            if matches!(
                self.peek(),
                Token::KwTry
                    | Token::KwIf
                    | Token::KwFor
                    | Token::KwWhile
                    | Token::KwLoop
                    | Token::KwReturn
                    | Token::KwBreak
                    | Token::KwContinue
                    | Token::Var
                    | Token::KwConst
                    | Token::ShellWord(_)
            ) || self.looks_like_field_assignment()
                || (self.at_ident() && (self.next_is(&Token::Eq) || self.next_is(&Token::PlusEq)))
            {
                statements.push(self.parse_func_stmt()?);
                continue;
            }
            let expr_span = self.peek_span();
            let expr = self.parse_expr()?;
            if self.at(&Token::Semicolon) {
                self.advance();
                statements.push(FuncStmt::Expression(expr, expr_span));
            } else if self.at(&Token::RBrace) {
                tail = Some(Box::new(expr));
                break;
            } else {
                return Err(self.error("expected `;` or `}` in scope expression"));
            }
        }
        let end = self.peek_span().end;
        self.expect(&Token::RBrace)?;
        let mut span = span;
        span.end = end;
        Ok(Expr::Scope {
            statements,
            tail,
            span,
        })
    }

    fn parse_list_literal(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        self.expect(&Token::LBracket)?;

        let mut items = Vec::new();
        if !self.at(&Token::RBracket) {
            items.push(self.parse_expr()?);
            while self.at(&Token::Comma) {
                self.advance();
                if self.at(&Token::RBracket) {
                    break;
                }
                items.push(self.parse_expr()?);
            }
        }

        self.expect(&Token::RBracket)?;
        Ok(Expr::List(items, span))
    }

    fn parse_object_literal(&mut self) -> Result<Expr, SparError> {
        let open = self.peek_span();
        self.expect(&Token::LBrace)?;
        let mut items = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            items.push(self.parse_object_item()?);
        }
        let close = self.expect(&Token::RBrace)?.span.clone();
        // Cover the whole `{ ... }` so the formatter can tell which comments
        // sit inside it.
        let span = Span::new(open.start, close.end, open.line, open.col).with_file(open.file);
        Ok(Expr::Object(items, span))
    }

    /// Object literals are values, not section declarations. In particular,
    /// `shell: shell;` means a field named `shell` whose value is the
    /// contextual identifier `shell`; it must not be reinterpreted as a
    /// declaration of type `shell`. Typed section fields continue to use
    /// `parse_field_decl`.
    fn parse_object_item(&mut self) -> Result<ObjectItem, SparError> {
        if self.at(&Token::DotDotDot) {
            return Ok(ObjectItem::Spread(self.parse_spread()?));
        }

        // A bare name (or quoted name) remains a Record field. Other key
        // expressions, including integers and enum variants, are Map entries.
        if !self.at(&Token::StringStart)
            && !(matches!(self.peek(), Token::Ident(_)) && self.next_is(&Token::Colon))
        {
            let span = self.peek_span();
            let key = self.parse_expr()?;
            self.expect(&Token::Colon)?;
            let value = self.parse_expr()?;
            if self.at(&Token::Semicolon) || self.at(&Token::Comma) {
                self.advance();
            } else if !self.at(&Token::RBrace) {
                return Err(self.error("expected `;` or `,` after Map entry"));
            }
            return Ok(ObjectItem::MapEntry { key, value, span });
        }

        let span = self.peek_span();
        let name = if self.at(&Token::StringStart) {
            let string = self.parse_interp_string()?;
            match string.parts.as_slice() {
                [StringPart::Literal(name)] => name.clone(),
                _ => return Err(self.error("object keys cannot contain interpolation")),
            }
        } else {
            self.expect_ident()?.0
        };
        self.expect(&Token::Colon)?;
        let value = FieldValue::Expr(self.parse_expr()?);
        if self.at(&Token::Semicolon) || self.at(&Token::Comma) {
            self.advance();
        } else if !self.at(&Token::RBrace) {
            return Err(self.error("expected `;` or `,` after object field"));
        }
        Ok(ObjectItem::Field(FieldDecl {
            name,
            is_private: false,
            attributes: Vec::new(),
            ty: None,
            value: Some(value),
            span,
            end_line: self.prev_line(),
        }))
    }

    fn parse_interp_string(&mut self) -> Result<InterpolString, SparError> {
        let span = self.peek_span();
        self.expect(&Token::StringStart)?;

        let mut parts = Vec::new();

        loop {
            match self.peek() {
                Token::StringFragment(_) => {
                    let st = self.advance().clone();
                    if let Token::StringFragment(s) = st.token {
                        parts.push(StringPart::Literal(s));
                    }
                }
                Token::StringEnd => {
                    self.advance();
                    break;
                }
                Token::InterpolStart => {
                    self.advance();
                    let expr = self.parse_expr()?;
                    self.expect(&Token::InterpolEnd)?;
                    parts.push(StringPart::Expr(Box::new(expr)));
                }
                _ => {
                    return Err(self.error(format!(
                        "unexpected {} inside string",
                        self.peek().human_name()
                    )))
                }
            }
        }

        Ok(InterpolString { parts, span })
    }

    fn parse_namespace_ref_or_fn_call(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        let (name, name_span) = self.expect_ident()?;

        if name == "shell" && !self.in_block_head && self.at(&Token::LBrace) {
            return Err(self.error(
                "the `shell` type is internal; use `ShellResult<T, E>` for functions that run commands, or prefix a single command with `~`",
            ));
        }

        if let Some(type_arguments) = self.try_parse_call_type_arguments()? {
            return self.parse_user_call(name, name_span, type_arguments);
        }

        if self.at(&Token::LParen) {
            if matches!(name.as_str(), "env" | "str" | "int" | "float" | "bool") {
                return self.parse_fn_call(name, span);
            }
            return self.parse_user_call(name, name_span, Vec::new());
        }

        let mut segments = vec![name];
        while self.at(&Token::ColonColon) {
            self.advance();
            let (seg, seg_span) = self.expect_ident()?;
            if let Some(type_arguments) = self.try_parse_call_type_arguments()? {
                let qualified = format!("{}::{}", segments.join("::"), seg);
                return self.parse_user_call(qualified, seg_span, type_arguments);
            }
            if self.at(&Token::LParen) {
                // cross-file call: alias::fn(args)
                let qualified = format!("{}::{}", segments.join("::"), seg);
                return self.parse_user_call(qualified, seg_span, Vec::new());
            }
            segments.push(seg);
        }

        Ok(Expr::NamespaceRef(NamespaceRef { segments, span }))
    }

    #[expect(
        dead_code,
        reason = "legacy parser helper retained for syntax migration"
    )]
    fn call_uses_named_arguments(&self) -> bool {
        matches!(
            (self.tokens.get(self.pos + 1), self.tokens.get(self.pos + 2)),
            (Some(first), Some(second))
                if matches!(
                    first.token,
                    Token::Ident(_) | Token::KwExec | Token::TypeShell
                ) && second.token == Token::Colon
        )
    }

    fn parse_fn_call(&mut self, name: String, mut span: Span) -> Result<Expr, SparError> {
        self.expect(&Token::LParen)?;
        let args = self.parse_named_call_args()?;
        self.expect(&Token::RParen)?;
        span.end = self.tokens[self.pos - 1].span.end;
        Ok(Expr::FnCall(FnCall { name, args, span }))
    }

    fn parse_named_call_args(&mut self) -> Result<Vec<CallArg>, SparError> {
        let mut args = Vec::new();
        while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
            if !self.at_ident()
                || self.tokens.get(self.pos + 1).map(|token| &token.token) != Some(&Token::Colon)
            {
                return Err(self.error(
                    "positional arguments were removed; pass arguments by name, for example `value: ...`",
                ));
            }
            let param_name_span = self.peek_span();
            let (param_name, _) = self.expect_ident()?;
            self.expect(&Token::Colon)?;
            let value = self.parse_expr()?;
            args.push(CallArg {
                param_name,
                param_name_span: param_name_span.clone(),
                value,
                span: param_name_span,
            });
            if self.at(&Token::Comma) {
                self.advance();
                if self.at(&Token::RParen) {
                    break;
                }
            } else if !self.at(&Token::RParen) {
                return Err(self.error("expected ',' or ')' after named argument"));
            }
        }
        Ok(args)
    }

    fn parse_user_call(
        &mut self,
        name: String,
        name_span: Span,
        type_arguments: Vec<SparType>,
    ) -> Result<Expr, SparError> {
        let mut span = name_span.clone();
        self.expect(&Token::LParen)?;
        let args = self.parse_named_call_args()?;
        self.expect(&Token::RParen)?;
        span.end = self.tokens[self.pos - 1].span.end;
        Ok(Expr::Call {
            name,
            name_span,
            type_arguments,
            args,
            span,
        })
    }

    fn parse_comprehension(&mut self) -> Result<Expr, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwFor)?;
        let (var_name, var_name_span) = self.expect_ident()?;
        self.expect(&Token::KwIn)?;
        let source = self.parse_block_head_expr()?;
        self.expect(&Token::LBrace)?;
        let body = self.parse_expr()?;
        self.expect(&Token::RBrace)?;
        Ok(Expr::Comprehension {
            var_name,
            var_name_span,
            source: Box::new(source),
            body: Box::new(body),
            span,
        })
    }

    fn expect_function_keyword(&mut self) -> Result<(), SparError> {
        if self.at(&Token::KwFn) || self.at(&Token::KwFunction) {
            self.advance();
            Ok(())
        } else {
            Err(self.error(format!("expected 'fn', found {}", self.peek().human_name())))
        }
    }

    fn parse_function_decl(
        &mut self,
        is_private: bool,
        is_async: bool,
    ) -> Result<FunctionDecl, SparError> {
        let span = self.peek_span();
        let is_const = if self.at(&Token::KwConst) {
            self.advance();
            true
        } else {
            false
        };
        if is_async {
            self.expect(&Token::KwAsync)?;
        }
        self.expect_function_keyword()?;
        let (name, name_span) = self.expect_ident()?;
        let type_parameters = self.parse_type_parameters()?;
        let previous_type_parameters =
            std::mem::replace(&mut self.active_type_parameters, type_parameters.clone());
        self.expect(&Token::LParen)?;
        let mut params = Vec::new();
        let mut saw_default = false;
        while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
            let param_span = self.peek_span();
            let (param_name, _) = self.expect_ident()?;
            self.expect(&Token::Colon)?;
            let ty = mark_type_parameters(self.parse_type()?, &type_parameters);
            let default = if self.at(&Token::Eq) {
                self.advance();
                Some(self.parse_expr()?)
            } else {
                None
            };
            if default.is_none()
                && saw_default
                && !(self.in_decorator_definition && param_name == "next")
            {
                return Err(self.error(
                    "a required function parameter cannot follow a parameter with a default",
                ));
            }
            saw_default |= default.is_some();
            params.push(Param {
                name: param_name,
                ty,
                default,
                span: param_span,
            });
            if self.at(&Token::Comma) {
                self.advance();
            }
        }
        self.expect(&Token::RParen)?;
        self.expect(&Token::Arrow)?;
        let ret_span = self.peek_span();
        let ret = mark_type_parameters(self.parse_function_return_type()?, &type_parameters);
        self.expect(&Token::LBrace)?;
        let mut stmts = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            stmts.push(self.parse_func_stmt()?);
        }
        let body_span = self.peek_span();
        self.expect(&Token::RBrace)?;
        self.active_type_parameters = previous_type_parameters;
        Ok(FunctionDecl {
            name,
            name_span,
            attributes: Vec::new(),
            type_parameters,
            params,
            ret,
            ret_span,
            body: FunctionBody {
                stmts,
                span: body_span,
            },
            is_async,
            is_const,
            is_private,
            decorator_factory: false,
            trusted_native: false,
            span,
        })
    }

    fn parse_top_level_function_decl(
        &mut self,
        is_private: bool,
        is_async: bool,
    ) -> Result<FunctionDecl, SparError> {
        let decl = self.parse_function_decl(is_private, is_async)?;
        self.expect(&Token::Semicolon)?;
        Ok(decl)
    }

    fn parse_function_group_decl(
        &mut self,
        is_private: bool,
    ) -> Result<FunctionGroupDecl, SparError> {
        let span = self.peek_span();
        self.advance(); // consume the 'functionGroup' ident
        let (name, name_span) = self.expect_ident()?;
        self.expect(&Token::LBrace)?;
        let mut functions = Vec::new();
        while self.at(&Token::KwFunction)
            || self.at(&Token::KwFn)
            || self.at(&Token::KwAsync)
            || self.at(&Token::KwConst)
            || self.at(&Token::Private)
        {
            if self.at(&Token::Private) {
                self.advance();
                let is_async = self.at(&Token::KwAsync);
                functions.push(self.parse_function_decl(true, is_async)?);
            } else {
                let is_async = self.at(&Token::KwAsync);
                functions.push(self.parse_function_decl(false, is_async)?);
            }
        }
        self.expect(&Token::RBrace)?;
        self.expect(&Token::Semicolon)?;
        Ok(FunctionGroupDecl {
            is_private,
            name,
            name_span,
            functions,
            span,
        })
    }

    fn looks_like_field_assignment(&self) -> bool {
        if !matches!(self.peek(), Token::Ident(_)) {
            return false;
        }
        let mut index = self.pos + 1;
        let mut saw_field = false;
        while self
            .tokens
            .get(index)
            .is_some_and(|token| token.token == Token::Dot)
        {
            let Some(name) = self.tokens.get(index + 1) else {
                return false;
            };
            if !matches!(name.token, Token::Ident(_)) {
                return false;
            }
            saw_field = true;
            index += 2;
        }
        saw_field
            && self
                .tokens
                .get(index)
                .is_some_and(|token| token.token == Token::Eq || token.token == Token::PlusEq)
    }

    fn parse_func_stmt(&mut self) -> Result<FuncStmt, SparError> {
        if matches!(self.peek(), Token::ShellWord(_)) {
            let span = self.peek_span();
            let (shell, consumed) = parse_bare_command_statement(&self.tokens[self.pos..])?;
            self.pos += consumed;
            return Ok(FuncStmt::Expression(Expr::Shell(shell), span));
        }
        if self.at(&Token::KwTry) {
            return self.parse_try_stmt();
        }
        if self.at(&Token::KwIf) {
            return Ok(FuncStmt::If(self.parse_if_stmt()?));
        }
        if self.at(&Token::KwFor) {
            return self.parse_for_stmt();
        }
        if self.at(&Token::KwWhile) || self.at(&Token::KwLoop) {
            return self.parse_while_stmt();
        }
        if self.at(&Token::KwReturn) {
            let start_span = self.peek_span();
            self.advance(); // consume 'return'
            let ret_value = if self.at(&Token::Semicolon) {
                ReturnValue::Void
            } else {
                // Object returns are ordinary expressions. There is no
                // section-specific return grammar anymore.
                ReturnValue::Expr(self.parse_expr()?)
            };
            self.expect(&Token::Semicolon)?;
            return Ok(FuncStmt::Return(ret_value, start_span));
        }
        if self.at(&Token::KwBreak) {
            let span = self.peek_span();
            self.advance();
            self.expect(&Token::Semicolon)?;
            return Ok(FuncStmt::Break(span));
        }
        if self.at(&Token::KwContinue) {
            let span = self.peek_span();
            self.advance();
            self.expect(&Token::Semicolon)?;
            return Ok(FuncStmt::Continue(span));
        }
        if self.at(&Token::Var)
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|token| token.token == Token::LParen)
        {
            return self.parse_tuple_binding();
        }
        if self.at(&Token::Var) || self.at(&Token::KwConst) {
            return Ok(FuncStmt::LocalVar(self.parse_local_var_decl()?));
        }

        if self.looks_like_field_assignment() {
            let span = self.peek_span();
            let (base, _) = self.expect_ident()?;
            let mut fields = Vec::new();
            while self.at(&Token::Dot) {
                self.advance();
                let (field, _) = self.expect_ident()?;
                fields.push(field);
            }
            let compound = self.at(&Token::PlusEq);
            self.advance();
            let rhs = self.parse_expr()?;
            let value = if compound {
                let mut base_expr = Expr::NamespaceRef(NamespaceRef {
                    segments: vec![base.clone()],
                    span: span.clone(),
                });
                for field in &fields {
                    base_expr = Expr::FieldAccess {
                        base: Box::new(base_expr),
                        field: field.clone(),
                        field_span: span.clone(),
                        span: span.clone(),
                    };
                }
                Expr::BinaryOp(BinaryOp {
                    op: BinOp::Add,
                    lhs: Box::new(base_expr),
                    rhs: Box::new(rhs),
                    span: span.clone(),
                })
            } else {
                rhs
            };
            self.expect(&Token::Semicolon)?;
            return Ok(FuncStmt::FieldAssignment {
                base,
                fields,
                value,
                span,
            });
        }

        if self.at_ident() && (self.next_is(&Token::Eq) || self.next_is(&Token::PlusEq)) {
            let span = self.peek_span();
            let (name, _) = self.expect_ident()?;
            let compound = self.at(&Token::PlusEq);
            self.advance();
            let rhs = self.parse_expr()?;
            let value = if compound {
                Expr::BinaryOp(BinaryOp {
                    op: BinOp::Add,
                    lhs: Box::new(Expr::NamespaceRef(NamespaceRef {
                        segments: vec![name.clone()],
                        span: span.clone(),
                    })),
                    rhs: Box::new(rhs),
                    span: span.clone(),
                })
            } else {
                rhs
            };
            self.expect(&Token::Semicolon)?;
            return Ok(FuncStmt::Assignment { name, value, span });
        }

        let span = self.peek_span();
        let stmt_start = self.pos;
        let expression = self.parse_expr()?;
        if !matches!(
            expression,
            Expr::Call { .. }
                | Expr::FnCall(_)
                | Expr::MethodCall { .. }
                | Expr::Shell(_)
                | Expr::ExecShell(_)
                | Expr::StructuredPipe { .. }
                | Expr::Scope { .. }
        ) {
            let mut message =
                "only function calls may be used as expression statements".to_string();
            if self.looks_like_command(stmt_start) {
                let removed_keyword = matches!(
                    self.tokens.get(stmt_start).map(|t| &t.token),
                    Some(Token::Ident(name)) if name == "command"
                );
                let text_start = if removed_keyword {
                    stmt_start + 1
                } else {
                    stmt_start
                };
                let shown = self
                    .exact_command_text(text_start)
                    .unwrap_or_else(|| "<command>".into());
                if removed_keyword {
                    message = format!(
                        "the `command` keyword was removed; write `~ {shown}` to run a shell command, or move shell-heavy code into a function returning `ShellResult<T, E>`"
                    );
                } else {
                    message.push_str(&format!(
                        "; if you meant to run a shell command here, write `~ {shown}`, or move shell-heavy code into a function returning `ShellResult<T, E>`"
                    ));
                }
            }
            return Err(SparError::ParseError { message, span });
        }
        self.expect(&Token::Semicolon)?;
        Ok(FuncStmt::Expression(expression, span))
    }

    /// True when the statement starting at token `start` reads like a shell
    /// command (`echo hi`, `ls -la`, `cat /etc/hosts`).
    fn looks_like_command(&self, start: usize) -> bool {
        let Some(first) = self.tokens.get(start) else {
            return false;
        };
        if !matches!(first.token, Token::Ident(_)) {
            return false;
        }
        let Some(second) = self.tokens.get(start + 1) else {
            return false;
        };
        match &second.token {
            Token::Ident(_) | Token::IntLit(_) | Token::FloatLit(_) | Token::StringStart => true,
            // `ls -la`, `cat /etc`: space before the sign, none after it.
            Token::Minus | Token::Slash => self.tokens.get(start + 2).is_some_and(|after| {
                second.span.start > first.span.end && second.span.end == after.span.start
            }),
            _ => false,
        }
    }

    /// The statement's text rebuilt from tokens, only when the rebuild is
    /// provably the user's text: identifiers, `-`, `/`, `.` up to the `;`.
    /// Anything else (strings, numbers, `=`, globs) yields None.
    fn exact_command_text(&self, start: usize) -> Option<String> {
        let mut text = String::new();
        let mut prev_end: Option<usize> = None;
        for st in &self.tokens[start..] {
            let piece = match &st.token {
                Token::Semicolon => return Some(text),
                Token::Ident(name) => name.as_str(),
                Token::Minus => "-",
                Token::Slash => "/",
                Token::Dot => ".",
                _ => return None,
            };
            if let Some(end) = prev_end {
                if st.span.start > end {
                    text.push(' ');
                }
            }
            text.push_str(piece);
            prev_end = Some(st.span.end);
        }
        None
    }

    fn parse_try_stmt(&mut self) -> Result<FuncStmt, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwTry)?;
        self.expect(&Token::LBrace)?;
        let mut body = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            body.push(self.parse_func_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        self.expect(&Token::KwCatch)?;
        let (catch_name, catch_span) = if self.at(&Token::LBrace) {
            (None, self.peek_span())
        } else {
            let (name, span) = self.expect_ident()?;
            (Some(name), span)
        };
        self.expect(&Token::LBrace)?;
        let mut handler = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            handler.push(self.parse_func_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        Ok(FuncStmt::Try(TryStmt {
            body,
            catch_name,
            catch_span,
            handler,
            span,
            end_line: self.prev_line(),
        }))
    }

    fn parse_while_stmt(&mut self) -> Result<FuncStmt, SparError> {
        let span = self.peek_span();
        let condition = if self.at(&Token::KwLoop) {
            self.advance();
            None
        } else {
            self.expect(&Token::KwWhile)?;
            Some(self.parse_block_head_expr()?)
        };
        self.expect(&Token::LBrace)?;
        let mut body = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            body.push(self.parse_func_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        Ok(FuncStmt::While(WhileStmt {
            condition,
            body,
            span,
            end_line: self.prev_line(),
        }))
    }

    fn parse_for_stmt(&mut self) -> Result<FuncStmt, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwFor)?;
        let binding = if self.at(&Token::LParen) {
            self.advance();
            let (index_name, index_span) = self.expect_ident()?;
            self.expect(&Token::Comma)?;
            let (value_name, value_span) = self.expect_ident()?;
            self.expect(&Token::RParen)?;
            if index_name == value_name {
                return Err(SparError::ParseError {
                    message: "indexed loop bindings must use two different names".into(),
                    span: value_span,
                });
            }
            ForBinding::Indexed {
                index_name,
                index_span,
                value_name,
                value_span,
            }
        } else {
            let (name, name_span) = self.expect_ident()?;
            ForBinding::Value {
                name,
                span: name_span,
            }
        };
        self.expect(&Token::KwIn)?;
        let iterable = self.parse_block_head_expr()?;
        self.expect(&Token::LBrace)?;
        let mut body = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            body.push(self.parse_func_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        Ok(FuncStmt::For(ForStmt {
            binding,
            iterable,
            body,
            span,
            end_line: self.prev_line(),
        }))
    }

    fn parse_tuple_binding(&mut self) -> Result<FuncStmt, SparError> {
        let span = self.peek_span();
        self.expect(&Token::Var)?;
        self.expect(&Token::LParen)?;
        let mut names = vec![self.expect_ident()?];
        while self.at(&Token::Comma) {
            self.advance();
            if self.at(&Token::RParen) {
                break;
            }
            names.push(self.expect_ident()?);
        }
        self.expect(&Token::RParen)?;
        if names.len() < 2 {
            return Err(self.error("tuple binding needs at least two names"));
        }
        let mut seen = std::collections::HashSet::new();
        for (name, name_span) in &names {
            if !seen.insert(name) {
                return Err(SparError::ParseError {
                    message: format!("duplicate tuple binding `{name}`"),
                    span: name_span.clone(),
                });
            }
        }
        let ty = if self.at(&Token::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&Token::Eq)?;
        let value = self.parse_expr()?;
        self.expect(&Token::Semicolon)?;
        Ok(FuncStmt::TupleBinding {
            names,
            ty,
            value,
            span,
        })
    }

    fn parse_local_var_decl(&mut self) -> Result<LocalVarDecl, SparError> {
        let span = self.peek_span();
        let is_const = self.at(&Token::KwConst);
        if is_const {
            self.advance();
        } else {
            self.expect(&Token::Var)?;
        }
        let mutable = if self.at(&Token::KwMut) {
            if is_const {
                return Err(self.error("`const` bindings cannot be `mut`"));
            }
            self.advance();
            true
        } else {
            false
        };
        let (name, _) = self.expect_ident()?;
        let ty = if self.at(&Token::Colon) {
            self.advance();
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(&Token::Eq)?;
        let value = self.parse_expr()?;
        self.expect(&Token::Semicolon)?;
        Ok(LocalVarDecl {
            name,
            mutable,
            is_const,
            ty,
            value,
            span,
        })
    }

    fn parse_if_stmt(&mut self) -> Result<IfStmt, SparError> {
        let span = self.peek_span();
        self.expect(&Token::KwIf)?;
        let condition = self.parse_block_head_expr()?;
        self.expect(&Token::LBrace)?;
        let mut then_stmts = Vec::new();
        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            then_stmts.push(self.parse_func_stmt()?);
        }
        self.expect(&Token::RBrace)?;
        let then_end_line = self.prev_line();
        let mut else_if = false;
        let else_stmts = if self.at(&Token::KwElse) {
            self.advance();
            if self.at(&Token::KwIf) {
                // `else if ...` is an `else` holding one nested `if`.
                else_if = true;
                let nested = self.parse_if_stmt()?;
                vec![FuncStmt::If(nested)]
            } else {
                self.expect(&Token::LBrace)?;
                let mut stmts = Vec::new();
                while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                    stmts.push(self.parse_func_stmt()?);
                }
                self.expect(&Token::RBrace)?;
                stmts
            }
        } else {
            Vec::new()
        };
        Ok(IfStmt {
            condition,
            then_stmts,
            else_stmts,
            span,
            then_end_line,
            else_if,
            end_line: self.prev_line(),
        })
    }

    fn parse_task_decl(&mut self, exported: bool) -> Result<TaskDecl, SparError> {
        let span = self.peek_span();
        self.advance(); // consume the 'task' ident
        if self.at(&Token::LBracket) {
            return Err(self.error("task [Name] is removed; write task Name"));
        }
        let (name, name_span) = self.expect_ident()?;

        let params = if self.at(&Token::LParen) {
            self.advance();
            let mut params = Vec::new();
            let mut saw_default = false;
            let mut saw_variadic = false;
            while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
                if saw_variadic {
                    return Err(self.error("a variadic task parameter must be last"));
                }
                let param_span = self.peek_span();
                let variadic = if self.at(&Token::Star) {
                    self.advance();
                    true
                } else {
                    false
                };
                let (param_name, _) = self.expect_ident()?;
                self.expect(&Token::Colon)?;
                let ty = self.parse_type()?;
                let default = if self.at(&Token::Eq) {
                    if variadic {
                        return Err(self.error("a variadic task parameter cannot have a default"));
                    }
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                if default.is_none() && saw_default && !variadic {
                    return Err(self.error(
                        "a required task parameter cannot follow a parameter with a default",
                    ));
                }
                saw_default |= default.is_some();
                saw_variadic = variadic;
                params.push(TaskParam {
                    name: param_name,
                    ty,
                    default,
                    variadic,
                    span: param_span,
                });
                if self.at(&Token::Comma) {
                    self.advance();
                }
            }
            self.expect(&Token::RParen)?;
            params
        } else {
            Vec::new()
        };

        self.expect(&Token::LBrace)?;

        let mut description = None;
        let mut default = None;
        let mut quiet = None;
        let mut private = None;
        let mut group = None;
        let mut confirm = None;
        let mut depends_on = Vec::new();
        let mut env = Vec::new();
        let mut cwd = None;
        let mut run_blocks: Vec<RunBlock> = Vec::new();
        let mut seen_run_labels: std::collections::HashSet<Option<String>> =
            std::collections::HashSet::new();
        let mut field_spans: Vec<(String, Span)> = Vec::new();

        while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
            let (field_name, field_span) = if self.at(&Token::Private) {
                let field_span = self.peek_span();
                self.advance();
                ("private".to_string(), field_span)
            } else if matches!(self.peek(), Token::Ident(n) if n == "shell") {
                return Err(self.error(
                    "the task 'shell' field is removed; use run bash { ... } to select a shell",
                ));
            } else {
                self.expect_ident()?
            };
            if field_name != "run" {
                field_spans.push((field_name.clone(), field_span.clone()));
            }
            match field_name.as_str() {
                "run" => {
                    let (shell, shell_span, os_label, os_span) = self.parse_run_header()?;
                    let run_start = field_span.clone();
                    let body = match shell {
                        RunShell::Bash => RunBody::Bash(self.parse_run_block()?),
                        RunShell::Spar => {
                            let Expr::Shell(native) = self.parse_mixed_shell_block()? else {
                                unreachable!("mixed shell parser always returns Expr::Shell")
                            };
                            self.expect(&Token::Semicolon)?;
                            if native.steps.is_empty() && native.statements.is_empty() {
                                return Err(SparError::ParseError {
                                    message: "task 'run' block must contain at least one command"
                                        .to_string(),
                                    span: run_start,
                                });
                            }
                            RunBody::Native(native)
                        }
                    };
                    if !seen_run_labels.insert(os_label.clone()) {
                        let message = match &os_label {
                            Some(label) => format!("task 'run {label}' block may only appear once"),
                            None => "task can only have one default 'run {}' block".to_string(),
                        };
                        return Err(SparError::ParseError {
                            message,
                            span: run_start,
                        });
                    }
                    run_blocks.push(RunBlock {
                        shell,
                        shell_span,
                        os: os_label,
                        os_span,
                        body,
                        span: run_start,
                    });
                }
                "description" => {
                    self.expect(&Token::Colon)?;
                    description = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "default" => {
                    self.expect(&Token::Colon)?;
                    default = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "quiet" => {
                    self.expect(&Token::Colon)?;
                    quiet = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "private" => {
                    self.expect(&Token::Colon)?;
                    private = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "group" => {
                    self.expect(&Token::Colon)?;
                    group = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "confirm" => {
                    self.expect(&Token::Colon)?;
                    confirm = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "cwd" => {
                    self.expect(&Token::Colon)?;
                    cwd = Some(self.parse_expr()?);
                    self.expect(&Token::Semicolon)?;
                }
                "dependsOn" => {
                    self.expect(&Token::Colon)?;
                    self.expect(&Token::LBracket)?;
                    while !self.at(&Token::RBracket) && !self.at(&Token::Eof) {
                        depends_on.push(self.parse_task_ref()?);
                        if !self.at(&Token::Comma) {
                            break;
                        }
                        self.advance();
                    }
                    self.expect(&Token::RBracket)?;
                    self.expect(&Token::Semicolon)?;
                }
                "env" => {
                    self.expect(&Token::Colon)?;
                    self.expect(&Token::LBrace)?;
                    while !self.at(&Token::RBrace) && !self.at(&Token::Eof) {
                        let (key, _) = self.expect_ident()?;
                        self.expect(&Token::Colon)?;
                        let value = self.parse_expr()?;
                        self.expect(&Token::Semicolon)?;
                        env.push((key, value));
                    }
                    self.expect(&Token::RBrace)?;
                    self.expect(&Token::Semicolon)?;
                }
                other => {
                    return Err(SparError::ParseError {
                        message: format!(
                            "unknown task field '{other}'; expected 'description', 'default', 'quiet', 'private', 'group', 'confirm', 'dependsOn', 'cwd', 'env', or 'run'"
                        ),
                        span: field_span,
                    });
                }
            }
        }
        let closing_span = self.peek_span();
        self.expect(&Token::RBrace)?;
        self.expect(&Token::Semicolon)?;

        if run_blocks.is_empty() {
            return Err(SparError::ParseError {
                message: format!("task '{name}' must declare at least one 'run' block"),
                span,
            });
        }

        Ok(TaskDecl {
            origin: None,
            exported,
            name,
            name_span,
            params,
            description,
            default,
            quiet,
            private,
            group,
            confirm,
            depends_on,
            env,
            cwd,
            run_blocks,
            span,
            field_spans,
            closing_span,
        })
    }

    fn parse_task_ref(&mut self) -> Result<TaskRef, SparError> {
        let (mut name, span) = self.expect_ident()?;
        while self.at(&Token::ColonColon) {
            self.advance();
            let (segment, _) = self.expect_ident()?;
            name.push_str("::");
            name.push_str(&segment);
        }
        let mut args = Vec::new();
        if self.at(&Token::LParen) {
            self.advance();
            while !self.at(&Token::RParen) && !self.at(&Token::Eof) {
                let (param_name, param_name_span) = self.expect_ident()?;
                self.expect(&Token::Colon)?;
                let value = self.parse_expr()?;
                args.push(CallArg {
                    param_name,
                    param_name_span: param_name_span.clone(),
                    value,
                    span: param_name_span,
                });
                if !self.at(&Token::Comma) {
                    break;
                }
                self.advance();
            }
            self.expect(&Token::RParen)?;
        }
        Ok(TaskRef { name, args, span })
    }

    /// Parses the optional `[spar|bash] [linux|macos|windows]` words between
    /// `run` and its body. Shell first, OS second; both optional.
    fn parse_run_header(&mut self) -> Result<RunHeader, SparError> {
        const OS: [&str; 3] = ["linux", "macos", "windows"];
        let mut shell = RunShell::Spar;
        let mut shell_span = None;
        let mut os = None;
        let mut os_span = None;
        while let Token::Ident(word) = self.peek().clone() {
            let span = self.peek_span();
            match word.as_str() {
                "spar" | "bash" if os.is_some() => {
                    return Err(self.error("expected shell before OS: run <shell> <os> { }"));
                }
                "spar" | "bash" if shell_span.is_none() => {
                    shell = if word == "bash" {
                        RunShell::Bash
                    } else {
                        RunShell::Spar
                    };
                    shell_span = Some(span);
                }
                w if OS.contains(&w) && os.is_none() => {
                    os = Some(word.clone());
                    os_span = Some(span);
                }
                other => {
                    return Err(self.error(format!(
                        "unknown run option '{other}'; expected spar, bash, linux, macos, or windows"
                    )));
                }
            }
            self.advance();
        }
        Ok((shell, shell_span, os, os_span))
    }

    /// Parses a task's `run { ... };` body. The lexer has already turned the
    /// opening `{` into `RunStart` and will terminate the body with
    /// `RunEnd`; between those, `ShellFragment` text and `${expr}`
    /// interpolation islands (`InterpolStart`/`InterpolEnd`, same tokens
    /// string interpolation uses) alternate. This function splits the
    /// flattened part sequence into one `ShellCommand` per top-level `;`
    /// (i.e. a `;` that isn't inside a single- or double-quoted shell
    /// string) — mirroring how each line of a Just recipe is one shell
    /// invocation, echoed and failure-checked independently.
    fn parse_run_block(&mut self) -> Result<Vec<ShellCommand>, SparError> {
        self.expect(&Token::RunStart)?;
        let block_span = self.peek_span();

        enum RawPart {
            Text(String),
            Expr(Expr),
        }
        let mut raw: Vec<RawPart> = Vec::new();
        loop {
            match self.peek().clone() {
                Token::ShellFragment(s) => {
                    self.advance();
                    raw.push(RawPart::Text(s));
                }
                Token::InterpolStart => {
                    self.advance();
                    let expr = self.parse_expr()?;
                    self.expect(&Token::InterpolEnd)?;
                    raw.push(RawPart::Expr(expr));
                }
                Token::RunEnd => {
                    self.advance();
                    break;
                }
                _ => {
                    return Err(self.error(format!(
                        "unexpected {} inside run block",
                        self.peek().human_name()
                    )))
                }
            }
        }
        self.expect(&Token::Semicolon)?;

        let mut leading_literal = String::new();
        for part in &raw {
            match part {
                RawPart::Text(text) => leading_literal.push_str(text),
                RawPart::Expr(_) => break,
            }
        }
        let is_shebang = leading_literal.trim_start().starts_with("#!");

        let mut commands: Vec<ShellCommand> = Vec::new();
        if is_shebang {
            let mut parts = raw
                .into_iter()
                .map(|part| match part {
                    RawPart::Text(text) => ShellTemplatePart::Literal(text),
                    RawPart::Expr(expr) => ShellTemplatePart::Expr(expr),
                })
                .collect();
            push_shell_command(&mut parts, &mut commands, &block_span, true);
        } else {
            let mut current: Vec<ShellTemplatePart> = Vec::new();
            let mut literal = String::new();
            let mut in_single = false;
            let mut in_double = false;

            for part in raw {
                match part {
                    RawPart::Expr(e) => {
                        if !literal.is_empty() {
                            current.push(ShellTemplatePart::Literal(std::mem::take(&mut literal)));
                        }
                        current.push(ShellTemplatePart::Expr(e));
                    }
                    RawPart::Text(s) => {
                        let mut chars = s.chars().peekable();
                        while let Some(c) = chars.next() {
                            match c {
                                '\\' => {
                                    literal.push(c);
                                    if let Some(next) = chars.next() {
                                        literal.push(next);
                                    }
                                }
                                '\'' if !in_double => {
                                    in_single = !in_single;
                                    literal.push(c);
                                }
                                '"' if !in_single => {
                                    in_double = !in_double;
                                    literal.push(c);
                                }
                                ';' if !in_single && !in_double => {
                                    if !literal.is_empty() {
                                        current.push(ShellTemplatePart::Literal(std::mem::take(
                                            &mut literal,
                                        )));
                                    }
                                    push_shell_command(
                                        &mut current,
                                        &mut commands,
                                        &block_span,
                                        false,
                                    );
                                }
                                _ => literal.push(c),
                            }
                        }
                    }
                }
            }
            if !literal.is_empty() {
                current.push(ShellTemplatePart::Literal(literal));
            }
            push_shell_command(&mut current, &mut commands, &block_span, false);
        }

        if commands.is_empty() {
            return Err(SparError::ParseError {
                message: "task 'run' block must contain at least one command".to_string(),
                span: block_span,
            });
        }
        Ok(commands)
    }
}

/// True if `word` contains a bare `$?` or `$!` reference. Used to keep a
/// block containing one out of the `.steps` flattening
/// `parse_mixed_shell_block` otherwise applies to a run of plain commands
/// (see the `all_commands` check there) — flattening word-expands every
/// step upfront, before any of them run, so `$?`/`$!` would only ever see
/// whatever value preceded the whole block instead of the immediately
/// preceding step's outcome. Keeping the block as separate statements
/// instead makes each one execute (and update `$?`/`$!`'s backing state)
/// before the next one's words are built.
fn word_references_last_status(word: &ShellWord) -> bool {
    word.parts
        .iter()
        .any(|part| matches!(part, ShellWordPart::Environment(name) if name == "?" || name == "!"))
}

/// Same check as `word_references_last_status`, applied to every word a
/// command touches: its program name, arguments, environment assignment
/// values, and redirect targets.
fn command_references_last_status(command: &ShellCommandExpr) -> bool {
    word_references_last_status(&command.program)
        || command.args.iter().any(word_references_last_status)
        || command
            .environment
            .iter()
            .any(|entry| word_references_last_status(&entry.value))
        || [&command.stdin, &command.stdout, &command.stderr]
            .into_iter()
            .flatten()
            .any(|redirect| word_references_last_status(&redirect.target))
        || command
            .redirections
            .iter()
            .any(|redirect| match &redirect.target {
                ShellFdRedirectTarget::File(file) => word_references_last_status(&file.target),
                ShellFdRedirectTarget::Duplicate(_) => false,
            })
}

/// Trims leading/trailing whitespace-only literal parts and, if anything
/// meaningful remains, appends one `ShellCommand` built from `parts` (which
/// is left empty for the caller to reuse).
fn push_shell_command(
    parts: &mut Vec<ShellTemplatePart>,
    commands: &mut Vec<ShellCommand>,
    span: &Span,
    is_shebang: bool,
) {
    if let Some(ShellTemplatePart::Literal(s)) = parts.first_mut() {
        *s = s.trim_start().to_string();
    }
    if let Some(ShellTemplatePart::Literal(s)) = parts.last_mut() {
        *s = s.trim_end().to_string();
    }
    parts.retain(|p| !matches!(p, ShellTemplatePart::Literal(s) if s.is_empty()));
    if !parts.is_empty() {
        commands.push(ShellCommand {
            parts: std::mem::take(parts),
            is_shebang,
            span: span.clone(),
        });
    } else {
        parts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BinOp, Expr, FnCall, Literal, SparType, StringPart, TopLevelItem};

    fn parse_str(src: &str) -> Program {
        let tokens = crate::lexer::Lexer::new(src)
            .tokenize()
            .expect("lex failed");
        Parser::new(tokens).parse().expect("parse failed")
    }

    fn parse_err(src: &str) -> String {
        let tokens = crate::lexer::Lexer::new(src)
            .tokenize()
            .expect("lex failed");
        Parser::new(tokens).parse().unwrap_err().to_string()
    }

    fn first_item(src: &str) -> TopLevelItem {
        parse_str(src).items.into_iter().next().expect("no items")
    }

    #[test]
    fn parses_callable_type_annotations() {
        let item = first_item("var f: fn(int) -> int;");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert_eq!(
            decl.ty,
            Some(SparType::Function {
                params: vec![CallableParamType {
                    name: "arg0".into(),
                    ty: SparType::Int
                }],
                return_type: Box::new(SparType::Int),
            })
        );

        let item = first_item("var map: fn(string, int) -> bool;");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert_eq!(
            decl.ty,
            Some(SparType::Function {
                params: vec![
                    CallableParamType {
                        name: "arg0".into(),
                        ty: SparType::Str
                    },
                    CallableParamType {
                        name: "arg1".into(),
                        ty: SparType::Int
                    },
                ],
                return_type: Box::new(SparType::Bool),
            })
        );
    }

    #[test]
    fn parses_expression_and_block_closures() {
        let program = parse_str(
            "function main() -> int {\n\
                 var a: fn(int) -> int = fn(x: int) -> int => x + 1;\n\
                 var b: fn(int) -> int = fn(x: int) -> int { return x + 1; };\n\
                 return 0;\n\
             };",
        );
        let TopLevelItem::Function(function) = &program.items[0] else {
            panic!("not function")
        };
        let Statement::LocalVar(a) = &function.body.stmts[0] else {
            panic!("not local var a")
        };
        let Expr::Closure {
            params,
            return_type,
            body,
            ..
        } = &a.value
        else {
            panic!("a is not closure")
        };
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "x");
        assert_eq!(params[0].ty, Some(SparType::Int));
        assert_eq!(return_type.as_ref(), Some(&SparType::Int));
        assert!(matches!(body, ClosureBody::Expr(_)));

        let Statement::LocalVar(b) = &function.body.stmts[1] else {
            panic!("not local var b")
        };
        let Expr::Closure { body, .. } = &b.value else {
            panic!("b is not closure")
        };
        assert!(matches!(body, ClosureBody::Block(_)));
    }

    #[test]
    fn rejects_incomplete_callable_and_closure_syntax() {
        let err = parse_err("var f: fn(int -> int;");
        assert!(
            err.contains("expected ')'") || err.contains("found '->'"),
            "got: {err}"
        );

        let err = parse_err("var f: fn(int) int;");
        assert!(err.contains("expected '->'"), "got: {err}");

        let err = parse_err("function main() -> int { var f = fn(x: int) -> int; return 0; };");
        assert!(
            err.contains("expected '=>' or '{'") || err.contains("closure"),
            "got: {err}"
        );
    }

    #[test]
    fn test_import_no_alias() {
        let item = first_item(r#"use mod base;"#);
        let TopLevelItem::Import(decl) = item else {
            panic!("not import")
        };
        assert_eq!(decl.path, "base");
        assert!(matches!(decl.kind, ImportKind::Bare(None)));
    }

    #[test]
    fn test_import_with_alias() {
        let item = first_item(r#"use mod config::base as config;"#);
        let TopLevelItem::Import(decl) = item else {
            panic!("not import")
        };
        assert_eq!(decl.path, "config/base");
        assert!(matches!(decl.kind, ImportKind::Bare(Some(ref a)) if a == "config"));
    }

    #[test]
    fn test_package_selective_import_is_explicit() {
        let item = first_item(r#"use pkg std::{ println };"#);
        let TopLevelItem::Import(decl) = item else {
            panic!("not import")
        };
        assert!(decl.package);
        assert_eq!(decl.path, "std");
        assert!(
            matches!(decl.kind, ImportKind::Selective(ref items) if items.len() == 1 && items[0].name == "println")
        );
    }

    #[test]
    fn test_package_submodule_import_keeps_package_intent() {
        let item = first_item(r#"use pkg std::fs::{ createFile };"#);
        let TopLevelItem::Import(decl) = item else {
            panic!("not import")
        };
        assert!(decl.package);
        assert_eq!(decl.path, "std/fs");
    }

    #[test]
    fn test_local_extensionless_import_is_not_a_package() {
        let item = first_item(r#"use mod utils::helper::{ helper };"#);
        let TopLevelItem::Import(decl) = item else {
            panic!("not import")
        };
        assert!(!decl.package);
        assert_eq!(decl.path, "utils/helper");
    }

    #[test]
    fn test_import_interpolation_error() {
        let err = parse_err(r#"import "${bad}.spar";"#);
        assert!(
            err.contains("`import` source syntax was removed"),
            "got: {err}"
        );
    }

    #[test]
    fn test_required_var_decl() {
        let item = first_item("var port: int = 3000;");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert!(!decl.exported);
        assert_eq!(decl.name, "port");
        assert_eq!(decl.ty, Some(SparType::Int));
        assert!(decl.value.is_some());
        let val = decl.value.unwrap();
        assert!(matches!(val, Expr::Literal(Literal::Int(3000))));
    }

    #[test]
    fn test_nullable_var_question_mark_is_rejected() {
        let err = parse_err("var logLevel?: string;");
        assert!(err.contains("Option<T>"), "got: {err}");
    }

    #[test]
    fn test_exported_var() {
        let item = first_item(r#"export var version: string = "1.0.0";"#);
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert!(decl.exported);
        assert_eq!(decl.name, "version");
    }

    #[test]
    fn test_typed_list_var() {
        let item = first_item("var ports: [int] = [3000, 8080];");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert_eq!(decl.ty, Some(SparType::List(Box::new(SparType::Int))));
        assert!(matches!(decl.value, Some(Expr::List(_, _))));
    }

    #[test]
    fn test_dynamic_var_with_value() {
        let item = first_item(r#"dynamic var tags = [2026, "prod", true];"#);
        let TopLevelItem::Dynamic(decl) = item else {
            panic!("not dynamic")
        };
        assert_eq!(decl.name, "tags");
        assert!(matches!(decl.value, Some(Expr::List(_, _))));
    }

    #[test]
    fn test_dynamic_nullable_question_mark_is_rejected() {
        let err = parse_err("dynamic var meta?;");
        assert!(err.contains("Option<T>"), "got: {err}");
    }

    #[test]
    fn test_dynamic_non_list_error() {
        let err = parse_err("dynamic var bad = 3000;");
        assert!(
            err.contains("dynamic variables must be assigned a list literal"),
            "got: {err}"
        );
    }

    #[test]
    fn legacy_section_declaration_is_rejected() {
        let err = parse_err("[server]{ port: int = 3000; };");
        assert!(
            err.contains("legacy section") && err.contains("struct"),
            "got: {err}"
        );
    }

    #[test]
    fn exported_legacy_section_is_rejected() {
        let err = parse_err("export [Defaults]{ workers: int = 4; };");
        assert!(
            err.contains("legacy section") && err.contains("export struct"),
            "got: {err}"
        );
    }

    #[test]
    fn canonical_struct_rejects_declaration_spread() {
        let error = parse_err("struct Project { ...baseProject; };");
        assert!(error.contains("expected a name"), "{error}");
    }

    #[test]
    fn nullable_struct_field_question_mark_is_rejected() {
        let err = parse_err("struct Server { logLevel?: string; };");
        assert!(err.contains("Option<T>"), "got: {err}");
    }

    #[test]
    fn test_arithmetic_expr() {
        let item = first_item("var timeout: int = 30 * 3;");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        let Some(Expr::BinaryOp(op)) = decl.value else {
            panic!("not binop")
        };
        assert_eq!(op.op, BinOp::Mul);
        assert!(matches!(*op.lhs, Expr::Literal(Literal::Int(30))));
        assert!(matches!(*op.rhs, Expr::Literal(Literal::Int(3))));
    }

    #[test]
    fn test_fallback_expr() {
        let item = first_item(r#"var port: int = env(name: "PORT") ?? 3000;"#);
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        let Some(Expr::BinaryOp(op)) = decl.value else {
            panic!("not binop")
        };
        assert_eq!(op.op, BinOp::Fallback);
        assert!(matches!(*op.lhs, Expr::FnCall(FnCall { ref name, .. }) if name == "env"));
        assert!(matches!(*op.rhs, Expr::Literal(Literal::Int(3000))));
    }

    #[test]
    fn test_namespace_ref() {
        let item = first_item("var x: int = global::port;");
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        let Some(Expr::NamespaceRef(nr)) = decl.value else {
            panic!("not ns ref")
        };
        assert_eq!(nr.segments, vec!["global", "port"]);
    }

    #[test]
    fn test_interpolated_string_expr() {
        let item = first_item(r#"var url: string = "http://${global::host}";"#);
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        let Some(Expr::String(s)) = decl.value else {
            panic!("not string")
        };
        assert_eq!(s.parts.len(), 3);
        assert!(matches!(&s.parts[0], StringPart::Literal(l) if l == "http://"));
        let StringPart::Expr(e) = &s.parts[1] else {
            panic!("not expr part")
        };
        let Expr::NamespaceRef(nr) = e.as_ref() else {
            panic!("not ns ref")
        };
        assert_eq!(nr.segments, vec!["global", "host"]);
        assert!(matches!(&s.parts[2], StringPart::Literal(l) if l.is_empty()));
    }

    #[test]
    fn test_env_fn_call() {
        let item = first_item(r#"var mode: string = env(name: "APP_MODE");"#);
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        let Some(Expr::FnCall(fc)) = decl.value else {
            panic!("not fn call")
        };
        assert_eq!(fc.name, "env");
        assert_eq!(fc.args.len(), 1);
        assert_eq!(fc.args[0].param_name, "name");
        assert!(matches!(&fc.args[0].value, Expr::String(_)));
    }

    #[test]
    fn positional_call_syntax_is_rejected_with_named_argument_migration_hint() {
        let error = parse_err(r#"var x: string = foo("bar");"#);
        assert!(
            error.contains("positional arguments were removed"),
            "{error}"
        );
        assert!(error.contains("value:"), "{error}");
    }

    #[test]
    fn malformed_legacy_section_reports_migration_error() {
        let err = parse_err("[server]{");
        assert!(err.contains("legacy section"), "got: {err}");
    }

    #[test]
    fn top_level_struct_requires_trailing_semicolon() {
        assert!(parse_err("struct User { name: string; }").contains("expected ';'"));
        parse_str("struct User { name: string; };");
    }

    #[test]
    fn top_level_schema_requires_trailing_semicolon() {
        let missing = "schema Server { port: int; }";
        assert!(parse_err(missing).contains("expected ';'"));
        parse_str("schema Server { port: int; };");
    }

    #[test]
    fn top_level_function_requires_trailing_semicolon() {
        let missing = "function answer() -> int { return 42; }";
        assert!(parse_err(missing).contains("expected ';'"));
        parse_str("function answer() -> int { return 42; };");
    }

    #[test]
    fn top_level_function_group_requires_trailing_semicolon() {
        let body = "functionGroup Math { function answer() -> int { return 42; } }";
        assert!(parse_err(body).contains("expected ';'"));
        parse_str(&format!("{body};"));
    }

    #[test]
    fn full_program_uses_struct_instead_of_section() {
        let src = r#"
            use mod base;
            var port: int = 3000;
            struct Server { host: string = "localhost"; };
        "#;
        let prog = parse_str(src);
        assert_eq!(prog.items.len(), 3);
        assert!(matches!(&prog.items[2], TopLevelItem::Struct(decl) if decl.name == "Server"));
    }

    #[test]
    fn section_type_is_rejected_everywhere() {
        let err = parse_err("struct MetaData { manual: section; };");
        assert!(
            err.contains("section") && err.contains("named"),
            "got: {err}"
        );
    }

    #[test]
    fn dynamic_object_literal_still_parses() {
        let item = first_item(r#"var metadata: Record = { author: "occ"; };"#);
        let TopLevelItem::Var(decl) = item else {
            panic!("not var")
        };
        assert!(matches!(decl.value, Some(Expr::Object(_, _))));
    }

    #[test]
    fn private_legacy_section_is_rejected() {
        let err = parse_err("private [Defaults]{ timeout: int = 30; };");
        assert!(
            err.contains("legacy section") && err.contains("private struct"),
            "got: {err}"
        );
    }

    #[test]
    fn return_inside_bare_if_parses() {
        let src = r#"
function f(score: int) -> string {
    if score >= 90 { return "A"; }
    return "C";
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        assert!(Parser::new(tokens).parse().is_ok());
    }

    #[test]
    fn return_inside_both_if_and_else_parses() {
        let src = r#"
function f(debug: bool) -> int {
    if debug { return 1; } else { return 2; }
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        assert!(Parser::new(tokens).parse().is_ok());
    }

    #[test]
    fn return_with_section_type_is_rejected() {
        let src = r#"
function f(debug: bool) -> section {
    return { mode: string(true); };
};
"#;
        let err = parse_err(src);
        assert!(err.contains("section"), "got: {err}");
    }

    #[test]
    fn multiple_local_vars_then_return_in_sequence_parses() {
        let src = r#"
function f(a: int) -> int {
    var x: int = a;
    var y: int = x;
    return y;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        assert!(Parser::new(tokens).parse().is_ok());
    }

    #[test]
    fn shell_block_parses_spar_statements_and_native_commands_together() {
        let src = r#"
function install(files: [string]) -> __shell {
    return __shell {
        var mut installed: int = 0;
        for file in files {
            echo "Installing ${file}";
            installed = installed + 1;
        }
        if installed > 0 {
            echo "Installed ${installed} files";
        }
    };
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        Parser::new(tokens)
            .parse()
            .expect("native shell blocks must reuse ordinary Spar statements");
    }

    #[test]
    fn shell_block_parses_multiline_lists_and_named_calls() {
        let src = r#"
function verifyZip(archive: string) -> __shell {
    return __shell { unzip -l "${archive}"; };
};

function main() -> __shell {
    return __shell {
        var files: [string] = [
            "Cargo.toml",
            "Cargo.lock",
            "src/main.rs",
        ];
        verifyZip(
            archive: files[0]
        );
    };
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        Parser::new(tokens)
            .parse()
            .expect("multiline Spar statements inside shell blocks must parse as Spar");
    }

    #[test]
    fn shell_block_parses_multiline_native_commands_with_and_without_backslash() {
        let src = r#"
function main() -> __shell {
    return __shell {
        printf "%s\\n"
            one
            two;

        printf "%s\\n" \\
            three \\
            four;
    };
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        Parser::new(tokens)
            .parse()
            .expect("native commands may span physical lines until their semicolon");
    }

    #[test]
    fn shell_background_command_can_be_followed_by_spar_and_native_statements() {
        let src = r#"
function main() -> __shell {
    return __shell {
        sleep 1 &
        println(value: "background started");
        echo done;
    };
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        Parser::new(tokens)
            .parse()
            .expect("background '&' must terminate its command before the next statement");
    }

    #[test]
    fn structured_exec_requires_exactly_one_command_or_pipeline() {
        let source = "function f() -> int { var r = exec { true; false; }; return 0; };";
        let tokens = crate::lexer::Lexer::new(source).tokenize().unwrap();
        let error = Parser::new(tokens).parse().unwrap_err();
        assert!(
            format!("{error:?}").contains("exactly one command or pipeline"),
            "{error:?}"
        );

        let source = "function f() -> int { var r = exec { var x: int = 1; true; }; return 0; };";
        let tokens = crate::lexer::Lexer::new(source).tokenize().unwrap();
        assert!(Parser::new(tokens).parse().is_err());
    }

    #[test]
    fn bare_if_without_else_parses() {
        let src = r#"
function f(flag: bool) -> int {
    if flag { var x: int = 1; }
    return 0;
};
"#;
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        assert!(Parser::new(tokens).parse().is_ok());
    }

    #[test]
    fn private_var_is_rejected() {
        let src = "private var x: int = 1;";
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        let result = Parser::new(tokens).parse();
        assert!(result.is_err(), "'private var' must be a parse error");
        let e = result.unwrap_err();
        let msg = format!("{e:?}");
        assert!(
            msg.contains("variable") || msg.contains("export var"),
            "error message must explain 'private var' is invalid, got: {msg}"
        );
    }

    fn bash_commands(block: &RunBlock) -> &[ShellCommand] {
        match &block.body {
            RunBody::Bash(commands) => commands,
            RunBody::Native(_) => panic!("expected a bash run block"),
        }
    }

    fn task_decl(src: &str) -> TaskDecl {
        match first_item(src) {
            TopLevelItem::Task(t) => *t,
            other => panic!("expected a task declaration, got {other:?}"),
        }
    }

    #[test]
    fn minimal_task_parses() {
        let task = task_decl(
            r#"task Build {
    run bash {
        cargo build;
    };
};"#,
        );
        assert_eq!(task.name, "Build");
        assert!(task.params.is_empty());
        assert!(task.depends_on.is_empty());
        assert_eq!(task.run_blocks.len(), 1);
        assert_eq!(bash_commands(&task.run_blocks[0]).len(), 1);
        assert!(!bash_commands(&task.run_blocks[0])[0].is_shebang);
        assert!(matches!(
            &bash_commands(&task.run_blocks[0])[0].parts[..],
            [ShellTemplatePart::Literal(s)] if s.trim() == "cargo build"
        ));
    }

    #[test]
    fn top_level_task_requires_trailing_semicolon() {
        let missing = "task Build { run { true; }; }";
        assert!(parse_err(missing).contains("expected ';'"));
        parse_str("task Build { run { true; }; };");
    }

    #[test]
    fn task_dependencies_parse() {
        let task = task_decl(
            r#"task Test {
    dependsOn: [Build, Lint];

    run {
        cargo test;
    };
};"#,
        );
        assert_eq!(
            task.depends_on
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            ["Build", "Lint"]
        );
    }

    #[test]
    fn task_parameters_parse() {
        let task = task_decl(
            r#"task Deploy(environment: string) {
    run bash {
        ./deploy.sh ${environment};
    };
};"#,
        );
        assert_eq!(task.params.len(), 1);
        assert_eq!(task.params[0].name, "environment");
        assert_eq!(task.params[0].ty, SparType::Str);
        assert_eq!(bash_commands(&task.run_blocks[0]).len(), 1);
        assert!(matches!(
            &bash_commands(&task.run_blocks[0])[0].parts[..],
            [ShellTemplatePart::Literal(_), ShellTemplatePart::Expr(_)]
        ));
    }

    #[test]
    fn task_parameters_support_defaults_and_a_final_variadic() {
        let task = task_decl(
            r#"task Deploy(environment: string = "staging", *extra: string) {
    run { echo ${environment} ${extra}; };
};"#,
        );
        assert_eq!(task.params.len(), 2);
        assert_eq!(task.params[0].name, "environment");
        assert_eq!(task.params[0].ty, SparType::Str);
        assert!(matches!(
            task.params[0].default,
            Some(Expr::String(ref string))
                if matches!(&string.parts[..], [StringPart::Literal(value)] if value == "staging")
        ));
        assert!(!task.params[0].variadic);
        assert_eq!(task.params[1].name, "extra");
        assert_eq!(task.params[1].ty, SparType::Str);
        assert!(task.params[1].default.is_none());
        assert!(task.params[1].variadic);
    }

    #[test]
    fn task_parameters_reject_invalid_default_and_variadic_ordering() {
        for src in [
            "task Deploy(*first: string, *second: string) { run { echo hi; }; }",
            "task Deploy(*extra: string, environment: string) { run { echo hi; }; }",
            "task Deploy(*extra: string = \"x\") { run { echo hi; }; }",
            "task Deploy(optional: string = \"x\", required: string) { run { echo hi; }; };",
        ] {
            assert!(
                Parser::new(crate::lexer::Lexer::new(src).tokenize().unwrap())
                    .parse()
                    .is_err()
            );
        }
    }

    #[test]
    fn task_env_parses() {
        let task = task_decl(
            r#"task Server {
    env: {
        RUST_LOG: "debug";
        PORT: "8080";
    };

    run {
        cargo run;
    };
};"#,
        );
        assert_eq!(task.env.len(), 2);
        assert_eq!(task.env[0].0, "RUST_LOG");
        assert_eq!(task.env[1].0, "PORT");
    }

    #[test]
    fn task_v2_metadata_fields_parse() {
        let task = task_decl(
            r#"task Deploy {
    private: true;
    group: "release";
    confirm: "Really deploy?";
    run { ./deploy.sh; };
};"#,
        );
        assert!(matches!(
            task.private,
            Some(Expr::Literal(Literal::Bool(true)))
        ));
        assert!(task.group.is_some());
        assert!(task.confirm.is_some());
    }

    #[test]
    fn task_cwd_parses() {
        let task = task_decl(
            r#"task Web {
    cwd: "./web";

    run {
        npm run dev;
    };
};"#,
        );
        assert!(task.cwd.is_some());
    }

    #[test]
    fn task_description_default_quiet_parse() {
        let task = task_decl(
            r#"task Test {
    description: "Run the complete test suite";
    default: true;
    quiet: true;

    run {
        cargo test;
    };
};"#,
        );
        assert!(task.description.is_some());
        assert!(matches!(
            task.default,
            Some(Expr::Literal(Literal::Bool(true)))
        ));
        assert!(matches!(
            task.quiet,
            Some(Expr::Literal(Literal::Bool(true)))
        ));
    }

    #[test]
    fn multiple_run_commands_split_in_declaration_order() {
        let task = task_decl(
            r#"task Example {
    run bash {
        echo "hello world";
        cargo test --workspace;
        npm run build;
    };
};"#,
        );
        assert_eq!(bash_commands(&task.run_blocks[0]).len(), 3);
    }

    #[test]
    fn shebang_run_block_is_one_verbatim_command() {
        let task = task_decl(
            r#"task Script {
    run bash {
        #!/usr/bin/env bash
        echo one
        echo two
        if true; then echo three; fi
    };
};"#,
        );
        assert_eq!(bash_commands(&task.run_blocks[0]).len(), 1);
        assert!(bash_commands(&task.run_blocks[0])[0].is_shebang);
        assert!(matches!(
            &bash_commands(&task.run_blocks[0])[0].parts[..],
            [ShellTemplatePart::Literal(script)]
                if script.contains("if true; then echo three; fi")
        ));
    }

    #[test]
    fn load_env_attribute_defaults_to_dotenv_and_must_be_first() {
        let program = Parser::new(
            crate::lexer::Lexer::new("#![LoadEnv]\ntask Build { run { echo build; }; };")
                .tokenize()
                .unwrap(),
        )
        .parse()
        .expect("#![LoadEnv] must parse");
        assert_eq!(program.load_env.as_deref(), Some(".env"));
        assert!(!program.is_schema_file);
        assert!(Parser::new(
            crate::lexer::Lexer::new(
                "var name: string = \"spar\";\n#![LoadEnv]\ntask Build { run { echo build; }; };",
            )
            .tokenize()
            .unwrap(),
        )
        .parse()
        .is_err());
    }

    #[test]
    fn load_env_attribute_accepts_a_custom_path() {
        let program = parse_str(
            "#![LoadEnv(path:\".env.production\")]\ntask Build { run { echo build; }; };",
        );
        assert_eq!(program.load_env.as_deref(), Some(".env.production"));
    }

    #[test]
    fn unknown_file_attribute_is_rejected() {
        let message = parse_err("#![Unknown]\ntask Build { run { echo build; }; };");
        assert!(
            message.contains("unknown file attribute `Unknown`"),
            "got: {message}"
        );
    }

    #[test]
    fn native_shell_words_are_contextual_identifiers_outside_construct_position() {
        // `type` declarations were removed (use `struct`) and struct/type
        // names must be PascalCase now, so a lowercase `command` type name
        // is no longer expressible — this still covers "exec"/
        // "shell" as ordinary field and function/param names.
        parse_str(
            r#"
            struct Holder {
                command: string = "field";
                exec: string = "value";
                shell: string = "name";
            };
            function command(exec: string) -> string { return exec; };
            var commandValue: string = command(exec: "ok");
            "#,
        );
    }

    #[test]
    fn task_missing_run_block_is_a_parse_error() {
        let msg = parse_err("task Build {\n};");
        assert!(msg.contains("run"), "got: {msg}");
    }

    #[test]
    fn task_unknown_field_is_a_parse_error() {
        let msg = parse_err(
            r#"task Build {
    bogus: true;
    run { echo hi; };
};"#,
        );
        assert!(msg.contains("unknown task field"), "got: {msg}");
    }

    #[test]
    fn task_without_brackets_parses_with_native_default_shell() {
        let task = task_decl("task Build { run { echo hi; }; };");
        assert_eq!(task.name, "Build");
        assert_eq!(task.run_blocks[0].shell, RunShell::Spar);
        assert!(matches!(task.run_blocks[0].body, RunBody::Native(_)));
    }

    #[test]
    fn run_header_combinations_parse() {
        let t = task_decl(
            "task T { run bash { true; }; run windows { echo w; }; run bash macos { true; }; };",
        );
        assert_eq!(t.run_blocks[0].shell, RunShell::Bash);
        assert_eq!(t.run_blocks[0].os, None);
        assert_eq!(t.run_blocks[1].shell, RunShell::Spar);
        assert_eq!(t.run_blocks[1].os.as_deref(), Some("windows"));
        assert_eq!(t.run_blocks[2].shell, RunShell::Bash);
        assert_eq!(t.run_blocks[2].os.as_deref(), Some("macos"));
    }

    #[test]
    fn removed_and_invalid_task_syntax_gives_hints() {
        assert!(parse_err("task [Build] { run { true; }; };")
            .contains("task [Name] is removed; write task Name"));
        assert!(parse_err("task B { shell: [\"sh\"]; run { true; }; };")
            .contains("the task 'shell' field is removed; use run bash { ... } to select a shell"));
        assert!(parse_err("task B { run windows bash { true; }; };")
            .contains("expected shell before OS: run <shell> <os> { }"));
        assert!(parse_err("task B { run zsh { true; }; };")
            .contains("unknown run option 'zsh'; expected spar, bash, linux, macos, or windows"));
    }

    #[test]
    fn one_run_block_per_os_slot_regardless_of_shell() {
        assert!(parse_err("task B { run { true; }; run bash { true; }; };")
            .contains("task can only have one default 'run {}' block"));
        assert!(
            parse_err("task B { run windows { true; }; run bash windows { true; }; };")
                .contains("task 'run windows' block may only appear once")
        );
    }

    #[test]
    fn task_duplicate_run_block_is_a_parse_error() {
        let msg = parse_err(
            r#"task Build {
    run { echo one; };
    run { echo two; };
};"#,
        );
        assert!(
            msg.contains("only have one default") || msg.contains("only appear once"),
            "got: {msg}"
        );
    }

    #[test]
    fn task_accepts_bare_and_labeled_run_blocks() {
        let src = "task T {\n\
            run {\n\
                echo default;\n\
            };\n\
            run windows {\n\
                echo win;\n\
            };\n\
            run linux {\n\
                echo linux;\n\
            };\n\
        };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let TopLevelItem::Task(task) = &program.items[0] else {
            panic!("expected a task");
        };
        assert_eq!(task.run_blocks.len(), 3);
        assert_eq!(task.run_blocks[0].os, None);
        assert_eq!(task.run_blocks[1].os.as_deref(), Some("windows"));
        assert_eq!(task.run_blocks[2].os.as_deref(), Some("linux"));
        assert_eq!(task.run_blocks[0].os_span, None);
        let windows_span = task.run_blocks[1]
            .os_span
            .as_ref()
            .expect("labeled block must carry a span for its label");
        let windows_text = &src[windows_span.start..windows_span.end];
        assert_eq!(
            windows_text, "windows",
            "os_span must point at the label token itself, not the 'run' keyword"
        );
    }

    #[test]
    fn task_rejects_duplicate_run_block_for_same_os() {
        let src = "task T {\n\
            run windows {\n\
                echo a;\n\
            };\n\
            run windows {\n\
                echo b;\n\
            };\n\
        };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let err = crate::parser::Parser::new(tokens)
            .parse()
            .expect_err("must reject");
        let message = format!("{err}");
        assert!(message.contains("windows"), "{message}");
    }

    #[test]
    fn task_rejects_two_default_run_blocks() {
        let src = "task T {\n\
            run {\n\
                echo a;\n\
            };\n\
            run {\n\
                echo b;\n\
            };\n\
        };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let err = crate::parser::Parser::new(tokens)
            .parse()
            .expect_err("must reject");
        let message = format!("{err}");
        assert!(
            message.contains("default") || message.contains("once"),
            "{message}"
        );
    }

    #[test]
    fn task_requires_at_least_one_run_block() {
        let src = "task T {\n\
            description: \"no run at all\";\n\
        };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        assert!(crate::parser::Parser::new(tokens).parse().is_err());
    }

    #[test]
    fn task_with_only_labeled_run_blocks_and_no_default_parses() {
        let src = "task T {\n\
            run windows {\n\
                echo win;\n\
            };\n\
            run macos {\n\
                echo mac;\n\
            };\n\
        };";
        let tokens = crate::lexer::Lexer::new(src).tokenize().expect("lex");
        let program = crate::parser::Parser::new(tokens).parse().expect("parse");
        let TopLevelItem::Task(task) = &program.items[0] else {
            panic!("expected a task");
        };
        assert_eq!(task.run_blocks.len(), 2);
    }
}
