use crate::error::Span;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    // Keywords
    Var,
    KwMut,
    Export,
    Import,
    Use,
    As,
    Dynamic,
    Private, // the keyword "private" as a section prefix

    // Type keywords
    TypeStr,
    TypeInt,
    TypeUInt,
    TypeFixed(crate::numeric::FixedKind),
    TypeFloat,
    TypeBool,
    TypeSection, // removed legacy keyword, retained only for migration diagnostics
    TypeVoid,    // the keyword "void" — only legal as a function return type
    TypeShell,

    // Boolean literals
    True,
    False,

    // Value literals
    IntLit(i64),
    I64MinMagnitude,
    UIntLit(u64),
    FixedIntLit(crate::numeric::FixedKind, i64),
    FixedFloatLit(f32),
    FloatLit(f64),

    // String interpolation sequence
    StringStart,
    StringFragment(String),
    InterpolStart,
    InterpolEnd,
    CommandSubStart,
    CommandSubEnd,
    StringEnd,

    // Identifiers
    Ident(String),

    // Arithmetic operators
    Plus,
    PlusEq,
    Minus,
    Star,
    Slash,
    Percent,

    // Assignment and fallback
    Eq,
    QuestionQuestion,

    // Comparison + boolean operators
    EqEq,
    NotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    AndAnd,
    OrOr,
    Pipe,           // `|` value pipe or closure delimiter outside shell mode
    StructuredPipe, // `|>` legacy value pipe, retained for migration errors
    Bang,
    At,              // `@`
    HashBracket,     // `#[` opens an attribute
    HashBangBracket, // `#![` opens a file attribute

    // Function keywords
    KwAsync,
    KwAwait,
    KwFunction,
    KwFn,
    KwReturn,
    KwIf,
    KwElse,
    KwFor,
    KwWhile,
    KwConst,
    KwLoop,
    KwMatch,
    KwIn,
    KwBreak,
    KwContinue,
    KwTry,
    KwCatch,
    KwStruct,
    KwImpl,
    ShellMarker,
    KwExec,

    // Arrows
    Arrow,
    FatArrow,

    // Punctuation
    Colon,
    Semicolon,
    Question,
    Dot,
    Comma,
    DotDotDot,
    ColonColon,

    // Dedicated native shell-language tokens.
    ShellBlockStart,
    ShellForeignBlockStart(String),
    ShellBlockEnd,
    ShellWord(String),
    ShellLiteralWord(String),
    /// Raw Spar expression following a typed `|` inside native shell syntax.
    /// The shell lexer preserves it as text so the ordinary Spar parser can
    /// parse/type-check the structured stage instead of treating it as argv.
    ShellStructuredStage(String),
    /// Raw decoder specification captured after a native `| from` bridge.
    ShellDecoderStage(String),
    ShellPipe,
    ShellRedirectAppend,
    ShellRedirectStderr,
    ShellFdRedirect {
        fd: u32,
        append: bool,
    },
    ShellFdDuplicate {
        fd: u32,
        target: u32,
    },
    ShellRedirectBoth {
        append: bool,
    },
    ShellBackground,

    // Delimiters
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,

    // Raw shell body of a task's `run { ... }` block. Emitted only when the
    // lexer sees `run` immediately followed by `{` (see `Lexer::maybe_enter_run_body`).
    RunStart,
    ShellFragment(String),
    RunEnd,

    Eof,
}

#[derive(Debug, Clone)]
pub struct SpannedToken {
    pub token: Token,
    pub span: Span,
}

impl SpannedToken {
    pub fn new(token: Token, span: Span) -> Self {
        Self { token, span }
    }

    pub fn is(&self, other: &Token) -> bool {
        &self.token == other
    }
}

impl Token {
    pub fn human_name(&self) -> &'static str {
        match self {
            Token::Semicolon => "';'",
            Token::Colon => "':'",
            Token::Comma => "','",
            Token::Dot => "'.'",
            Token::Eq => "'='",
            Token::LBrace => "'{'",
            Token::RBrace => "'}'",
            Token::LBracket => "'['",
            Token::RBracket => "']'",
            Token::LParen => "'('",
            Token::RParen => "')'",
            Token::Question => "'?'",
            Token::QuestionQuestion => "'??'",
            Token::DotDotDot => "'...'",
            Token::ColonColon => "'::'",
            Token::Plus => "'+'",
            Token::PlusEq => "'+='",
            Token::Minus => "'-'",
            Token::Star => "'*'",
            Token::Slash => "'/'",
            Token::Percent => "'%'",
            Token::Var => "'var'",
            Token::KwMut => "'mut'",
            Token::Export => "'export'",
            Token::Import => "'import'",
            Token::Use => "'use'",
            Token::As => "'as'",
            Token::Dynamic => "'dynamic'",
            Token::Private => "'private'",
            Token::True => "'true'",
            Token::False => "'false'",
            Token::TypeInt => "'int'",
            Token::TypeUInt => "'u64'",
            Token::TypeFixed(kind) => kind.name(),
            Token::TypeFloat => "'float'",
            Token::TypeStr => "'string'",
            Token::TypeBool => "'bool'",
            Token::TypeSection => "'section'",
            Token::TypeVoid => "'void'",
            Token::TypeShell => "'__shell'",
            Token::EqEq => "'=='",
            Token::NotEq => "'!='",
            Token::Lt => "'<'",
            Token::Gt => "'>'",
            Token::LtEq => "'<='",
            Token::GtEq => "'>='",
            Token::AndAnd => "'&&'",
            Token::OrOr => "'||'",
            Token::Pipe => "'|'",
            Token::Bang => "'!'",
            Token::At => "'@'",
            Token::HashBracket => "'#['",
            Token::HashBangBracket => "'#!['",
            Token::KwAsync => "'async'",
            Token::KwAwait => "'await'",
            Token::KwFunction => "'function'",
            Token::KwFn => "'fn'",
            Token::KwReturn => "'return'",
            Token::KwIf => "'if'",
            Token::KwElse => "'else'",
            Token::KwFor => "'for'",
            Token::KwWhile => "'while'",
            Token::KwConst => "'const'",
            Token::KwLoop => "'loop'",
            Token::KwMatch => "'match'",
            Token::KwIn => "'in'",
            Token::KwBreak => "'break'",
            Token::KwContinue => "'continue'",
            Token::KwTry => "'try'",
            Token::KwCatch => "'catch'",
            Token::KwStruct => "'struct'",
            Token::KwImpl => "'impl'",
            Token::ShellMarker => "'~'",
            Token::KwExec => "'exec'",
            Token::Arrow => "'->'",
            Token::FatArrow => "'=>'",
            Token::StructuredPipe => "'|>'",
            Token::Ident(_) => "identifier",
            Token::StringStart => "string",
            Token::StringFragment(_) => "string content",
            Token::StringEnd => "end of string",
            Token::InterpolStart => "'${'",
            Token::InterpolEnd => "'}'",
            Token::CommandSubStart => "'$('",
            Token::CommandSubEnd => "')'",
            Token::IntLit(_) => "integer literal",
            Token::I64MinMagnitude => "i64 minimum magnitude",
            Token::UIntLit(_) => "unsigned integer literal",
            Token::FixedIntLit(_, _) => "fixed-width integer literal",
            Token::FixedFloatLit(_) => "f32 literal",
            Token::FloatLit(_) => "float literal",
            Token::RunStart => "'{'",
            Token::ShellFragment(_) => "shell text",
            Token::RunEnd => "end of run block",
            Token::ShellBlockStart => "'__shell {'",
            Token::ShellForeignBlockStart(_) => "foreign shell block",
            Token::ShellBlockEnd => "end of shell block",
            Token::ShellWord(_) => "shell word",
            Token::ShellLiteralWord(_) => "literal shell word",
            Token::ShellStructuredStage(_) => "structured shell stage",
            Token::ShellDecoderStage(_) => "shell decoder stage",
            Token::ShellPipe => "'|'",
            Token::ShellRedirectAppend => "'>>'",
            Token::ShellRedirectStderr => "'2>'",
            Token::ShellFdRedirect { .. } => "file-descriptor redirect",
            Token::ShellFdDuplicate { .. } => "file-descriptor duplication",
            Token::ShellRedirectBoth { append: false } => "'&>'",
            Token::ShellRedirectBoth { append: true } => "'&>>'",
            Token::ShellBackground => "'&'",
            Token::Eof => "end of file",
        }
    }
}

pub fn keyword_or_ident(s: String) -> Token {
    match s.as_str() {
        "var" => Token::Var,
        "mut" => Token::KwMut,
        "export" => Token::Export,
        "import" => Token::Import,
        "use" => Token::Use,
        "as" => Token::As,
        "dynamic" => Token::Dynamic,
        "private" => Token::Private,
        "string" => Token::TypeStr,
        "int" | "i64" => Token::TypeInt,
        "u64" => Token::TypeUInt,
        "i8" => Token::TypeFixed(crate::numeric::FixedKind::I8),
        "i16" => Token::TypeFixed(crate::numeric::FixedKind::I16),
        "i32" => Token::TypeFixed(crate::numeric::FixedKind::I32),
        "u8" => Token::TypeFixed(crate::numeric::FixedKind::U8),
        "u16" => Token::TypeFixed(crate::numeric::FixedKind::U16),
        "u32" => Token::TypeFixed(crate::numeric::FixedKind::U32),
        "f32" => Token::TypeFixed(crate::numeric::FixedKind::F32),
        "float" | "f64" => Token::TypeFloat,
        "bool" => Token::TypeBool,
        "section" => Token::TypeSection,
        "void" => Token::TypeVoid,
        "__shell" => Token::TypeShell,
        "true" => Token::True,
        "false" => Token::False,
        "async" => Token::KwAsync,
        "await" => Token::KwAwait,
        "function" => Token::KwFunction,
        "fn" => Token::KwFn,
        "return" => Token::KwReturn,
        "if" => Token::KwIf,
        "else" => Token::KwElse,
        "for" => Token::KwFor,
        "while" => Token::KwWhile,
        "const" => Token::KwConst,
        "loop" => Token::KwLoop,
        "match" => Token::KwMatch,
        "in" => Token::KwIn,
        "break" => Token::KwBreak,
        "continue" => Token::KwContinue,
        "try" => Token::KwTry,
        "catch" => Token::KwCatch,
        "struct" => Token::KwStruct,
        "impl" => Token::KwImpl,
        "exec" => Token::KwExec,
        _ => Token::Ident(s),
    }
}
