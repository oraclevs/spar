use crate::error::Span;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Program {
    pub is_schema_file: bool,
    pub load_env: Option<String>,
    #[serde(default)]
    pub no_env: bool,
    pub items: Vec<TopLevelItem>,
    /// A leading `#!...` line, if the source had one. Not produced by the
    /// parser itself — the lexer skips it as trivia; callers that care
    /// about round-tripping it read it off the `Lexer` before tokenizing
    /// and set it on the returned `Program`.
    pub shebang: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TopLevelItem {
    Import(ImportDecl),
    Var(VarDecl),
    Dynamic(DynamicDecl),
    Struct(StructDecl),
    Trait(TraitDecl),
    Impl(ImplDecl),
    Function(FunctionDecl),
    Schema(SchemaDecl),
    Type(TypeDecl),
    SchemaFrom(SchemaFromDecl),
    Enum(EnumDecl),
    FunctionGroup(FunctionGroupDecl),
    Task(Box<TaskDecl>),
    Statement(Statement),
}

/// A `task Name(params) { ... }` declaration. Metadata fields
/// (`description`, `default`, `quiet`, `cwd`, `env`) are ordinary Spar
/// expressions, evaluated by `task_lowering` the same way any other Spar
/// value is. Dependencies are task invocations in their own namespace.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskDecl {
    #[serde(default)]
    pub origin: Option<(std::path::PathBuf, String)>,
    #[serde(default)]
    pub exported: bool,
    pub name: String,
    pub name_span: Span,
    pub params: Vec<TaskParam>,
    pub description: Option<Expr>,
    pub default: Option<Expr>,
    pub quiet: Option<Expr>,
    pub private: Option<Expr>,
    pub group: Option<Expr>,
    pub confirm: Option<Expr>,
    pub depends_on: Vec<TaskRef>,
    pub env: Vec<(String, Expr)>,
    pub cwd: Option<Expr>,
    pub run_blocks: Vec<RunBlock>,
    pub span: Span,
    /// The source line of each metadata field (everything but `run`), in
    /// the order they appeared — lets the formatter flush standalone
    /// comments at the right point inside the task body even though these
    /// fields are re-printed in a fixed canonical order.
    pub field_spans: Vec<(String, Span)>,
    /// The closing `}`'s span, so the formatter can flush any comment
    /// trailing the last field/run block without leaking it outside the
    /// task body.
    pub closing_span: Span,
}

/// A task parameter carries task-runner-specific call-site behaviour.
/// Function parameters deliberately remain the simpler `Param` shape.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskParam {
    pub name: String,
    pub ty: SparType,
    pub default: Option<Expr>,
    pub variadic: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskRef {
    pub name: String,
    #[serde(default)]
    pub args: Vec<CallArg>,
    pub span: Span,
}

/// One shell invocation inside a `run { ... }` block — the raw text between
/// two top-level (not inside a shell quote) `;` separators, split at parse
/// time so the runner can echo/fail commands individually and preserve
/// declaration order (see `runner::TaskCommand`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellCommand {
    pub parts: Vec<ShellTemplatePart>,
    pub is_shebang: bool,
    pub span: Span,
}

/// Which language a `run` body is written in. `Spar` (the default) is the
/// native `shell {}` language; `Bash` is raw text handed to bash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RunShell {
    Spar,
    Bash,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum RunBody {
    Native(ShellExpr),
    Bash(Vec<ShellCommand>),
}

/// One `run [spar|bash] [os] { ... }` clause. `os: None` is the any-OS
/// fallback. A task has at most one block per OS slot regardless of shell
/// (enforced by the parser).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RunBlock {
    pub shell: RunShell,
    pub shell_span: Option<Span>,
    pub os: Option<String>,
    pub os_span: Option<Span>,
    pub body: RunBody,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ShellTemplatePart {
    /// Raw shell text, copied verbatim (quotes, pipes, redirects, braces).
    Literal(String),
    /// A `${expr}` interpolation island — an ordinary Spar expression parsed
    /// with the normal expression grammar. May be a bare identifier naming a
    /// task parameter (left as a neutral slot by `task_lowering`) or any
    /// other Spar expression (pre-evaluated by `task_lowering`).
    Expr(Expr),
}

/// A native command-language expression. This is not the same mechanism as
/// `ShellCommand`/`ShellTemplatePart` above — see the design doc's "Why this
/// needs a dedicated sub-grammar" section.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellExpr {
    /// Ordinary Spar statements retained for deferred execution. Native
    /// commands inside a mixed block are represented as shell-valued
    /// expression statements, so nested `if`/`for` reuse the normal AST.
    pub statements: Vec<Statement>,
    pub steps: Vec<(ShellJoin, ShellStep)>,
    pub span: Span,
    pub foreign_shell: Option<String>,
    /// Source line of the closing token, so the formatter keeps comments
    /// trailing the last statement inside the block.
    pub end_line: u32,
    /// True for the `~ cmd` statement form, which always runs its command
    /// even outside a shell-result body.
    pub run_now: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ShellJoin {
    Always,
    OnSuccess,
    OnFailure,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ShellStep {
    Command(Box<ShellCommandExpr>),
    Pipeline(Vec<ShellCommandExpr>),
    /// A shell pipeline that crosses explicitly from Unix bytes into Spar
    /// structured values and back into bytes. The process/value boundary is
    /// intentionally represented here instead of smuggling `from`/`to` in as
    /// executable command names.
    MixedPipeline(Box<ShellMixedPipeline>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum DecoderNamespace {
    Codec,
    Scoc,
    Custom,
}

impl DecoderNamespace {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codec => "codec",
            Self::Scoc => "scoc",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DecoderRef {
    pub namespace: Option<DecoderNamespace>,
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NamedDecoderArg {
    pub name: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellDecodeStage {
    pub decoder: DecoderRef,
    pub args: Vec<NamedDecoderArg>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellCodecStage {
    pub format: String,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellMixedPipeline {
    /// One or more external commands whose stdout is decoded by `from`.
    pub input: Vec<ShellCommandExpr>,
    pub decoder: ShellDecodeStage,
    /// Ordinary Spar expressions appearing on the right-hand side of `|>`.
    pub stages: Vec<Expr>,
    /// `|> to FORMAT`. Absent when the pipeline ends in a structured stage: the
    /// interactive shell then renders the result itself, and everywhere else
    /// it is written as JSON Lines.
    pub encoder: Option<ShellCodecStage>,
    /// Optional external byte pipeline fed from `to`.
    pub output: Vec<ShellCommandExpr>,
    /// `|> to FORMAT > file` / `>> file`: the serialized bytes go straight to a
    /// file, with no command in between. Mutually exclusive with `output`.
    pub encoder_redirect: Option<ShellRedirect>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellCommandExpr {
    pub environment: Vec<ShellEnvironmentEntry>,
    pub program: ShellWord,
    pub args: Vec<ShellWord>,
    pub stdin: Option<ShellRedirect>,
    pub stdout: Option<ShellRedirect>,
    pub stderr: Option<ShellRedirect>,
    pub redirections: Vec<ShellFdRedirect>,
    pub background: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellFdRedirect {
    pub fd: u32,
    pub target: ShellFdRedirectTarget,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ShellFdRedirectTarget {
    File(ShellRedirect),
    Duplicate(u32),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellEnvironmentEntry {
    pub name: String,
    /// The assigned value, a full word: `NAME=${expr}`, `NAME="a-${b}"` and
    /// `NAME=$OTHER` interpolate like any other command word.
    pub value: ShellWord,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellWord {
    pub text: String,
    pub parts: Vec<ShellWordPart>,
    pub span: Span,
    /// Unquoted `*`, `?` or `[...]` in a command argument: expand against the
    /// working directory at run time.
    pub glob: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ShellWordPart {
    Literal(String),
    Expr(Expr),
    Environment(String),
    /// Native command substitution embedded in one argv word, e.g.
    /// `"prefix-$(printf value)"`. The result is UTF-8 text and is
    /// appended to the surrounding word without implicit splitting.
    CommandSubstitution(ShellExpr),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShellRedirect {
    pub target: ShellWord,
    #[serde(with = "crate::compiled::redirect_mode_serde")]
    pub mode: spar_command::RedirectMode,
    pub span: Span,
}

/// One enum variant. `fields` is empty for unit variants.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EnumVariantDecl {
    pub name: String,
    pub fields: Vec<(String, SparType)>,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EnumDecl {
    /// Source module and original declaration name, retained across selective aliases.
    pub origin: Option<(std::path::PathBuf, String)>,
    pub name: String,
    pub name_span: Span,
    pub exported: bool,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
    pub variants: Vec<EnumVariantDecl>,
    pub span: Span,
    /// Source line of each variant, in order.
    pub variant_lines: Vec<u32>,
    /// Source line of the closing `}`.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypeDecl {
    pub name: String,
    pub name_span: Span,
    pub type_parameters: Vec<TypeParameter>,
    pub exported: bool,
    /// A transparent `typeDef` target. `None` denotes a nominal type shape.
    #[serde(default)]
    pub alias: Option<SparType>,
    pub fields: Vec<TypeField>,
    pub span: Span,
    /// Source line of the closing `}` (0 for compiler-synthesized types).
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypeField {
    pub name: String,
    pub shape: TypeFieldShape,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum TypeFieldShape {
    Primitive(SparType),
    Named(String),
    TypeParameter(String),
    Applied {
        name: String,
        arguments: Vec<SparType>,
    },
    /// Internal structural shape used while validating dynamic record data.
    /// There is no public `section` syntax that can construct this shape.
    InlineRecord(Vec<TypeField>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TypeBinding {
    pub ty: SparType,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TypeParameter {
    pub name: String,
    #[serde(default)]
    pub bounds: Vec<String>,
    #[serde(default)]
    pub is_const: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportItem {
    pub name: String,
    pub name_span: Span,
    pub alias: Option<String>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ImportKind {
    /// `use mod path as alias;` — `None` means derive the alias from the
    /// path's file stem, exactly as today.
    Aliased(Option<String>),
    /// `use mod moduleName;` or `use pkg packageName;` — whole namespace by name.
    Bare(Option<String>),
    /// `use mod path;`
    Schema,
    /// `use mod path::{ A, B as C };`
    Selective(Vec<ImportItem>),
    /// `import type { A, B } from "path";`
    TypeSelective(Vec<ImportItem>),
    /// `use pkg jet::*;` or `use mod helpers::*;` — every exported member.
    Wildcard,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImportDecl {
    pub path: String,
    /// Explicit package-namespace import (`import pkg ...`). When false,
    /// the path is resolved strictly as a local/module import.
    pub package: bool,
    /// An ungrouped `use mod a::b;` may name `a/b.spar` or symbol `b` in
    /// `a.spar`. The loader resolves the two explicit candidates.
    #[serde(default)]
    pub path_or_symbol: bool,
    pub kind: ImportKind,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SchemaField {
    pub name: String,
    pub shape: SchemaFieldShape,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum SchemaFieldShape {
    Type(SparType),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SchemaDecl {
    pub name: String,
    pub fields: Vec<SchemaField>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SchemaFromDecl {
    pub name: String,
    pub source_type: String,
    pub source_type_span: Span,
    pub span: Span,
}

/// A `#[name]` attribute attached to a top-level declaration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<CallArg>,
    #[serde(default)]
    pub positional: Vec<Expr>,
    pub span: Span,
}

/// Built-in item attribute names. Custom names are resolved after imports load.
pub const KNOWN_ATTRIBUTES: &[&str] = &[
    "cfg",
    "attribute",
    "derive",
    "decorator",
    "allow",
    "expect",
    "warn",
    "deny",
    "forbid",
    "mustUse",
    "deprecated",
    "constructor",
];

pub struct BuiltinFileAttributeSpec {
    pub name: &'static str,
    pub documentation: &'static str,
    pub options: &'static [(&'static str, &'static str, &'static str)],
}

pub const FILE_ATTRIBUTE_SPECS: &[BuiltinFileAttributeSpec] = &[
    BuiltinFileAttributeSpec {
        name: "no_env",
        documentation: "Start the program without inherited host environment variables. Explicit task env entries and runtime env.set remain available.",
        options: &[],
    },
    BuiltinFileAttributeSpec {
        name: "LoadEnv",
        documentation: "Load a dotenv file from the source directory and overlay its keys on the runtime environment. A missing file is allowed.",
        options: &[("path", "string", ".env")],
    },
];

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct VarDecl {
    pub exported: bool,
    pub mutable: bool,
    /// Declared with `const`: immutable, and its initializer must be a compile-time constant.
    pub is_const: bool,
    pub name: String,
    pub ty: Option<SparType>,
    pub value: Option<Expr>,
    pub span: Span,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DynamicDecl {
    pub name: String,
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StructDecl {
    /// Whether the declaration was private before import localization.
    pub origin_private: bool,
    /// Source module and original declaration name, retained across selective aliases.
    pub origin: Option<(std::path::PathBuf, String)>,
    #[serde(default)]
    pub origin_package: bool,
    pub type_parameters: Vec<TypeParameter>,
    pub exported: bool,
    pub private: bool,
    pub name: String,
    pub items: Vec<ObjectItem>,
    pub type_binding: Option<TypeBinding>,
    pub span: Span,
    /// Source line of the closing `}`, so the formatter can keep comments
    /// trailing the last field inside the body.
    pub end_line: u32,
    pub attributes: Vec<Attribute>,
}

impl StructDecl {
    /// Derived validation metadata; the struct declaration owns fields and defaults.
    pub fn type_decl(&self) -> TypeDecl {
        TypeDecl {
            name: self.name.clone(),
            name_span: self.span.clone(),
            type_parameters: self.type_parameters.clone(),
            exported: self.exported,
            alias: None,
            fields: self
                .items
                .iter()
                .filter_map(|item| {
                    let ObjectItem::Field(field) = item else {
                        return None;
                    };
                    Some(TypeField {
                        name: field.name.clone(),
                        shape: TypeFieldShape::Primitive(field.ty.clone()?),
                        default: match &field.value {
                            Some(FieldValue::Expr(value)) => Some(value.clone()),
                            _ => None,
                        },
                        span: field.span.clone(),
                    })
                })
                .collect(),
            span: self.span.clone(),
            end_line: self.end_line,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImplDecl {
    pub origin: Option<std::path::PathBuf>,
    pub trait_name: Option<String>,
    pub target: SparType,
    pub type_parameters: Vec<TypeParameter>,
    pub methods: Vec<ImplMethodDecl>,
    pub span: Span,
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TraitDecl {
    pub origin: Option<std::path::PathBuf>,
    pub origin_name: Option<String>,
    pub origin_package: bool,
    pub name: String,
    pub name_span: Span,
    pub exported: bool,
    pub methods: Vec<ImplMethodDecl>,
    pub span: Span,
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImplMethodDecl {
    pub function: FunctionDecl,
    pub receiver: Option<MethodReceiver>,
    #[serde(default)]
    pub has_body: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MethodReceiver {
    pub mutable: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ObjectItem {
    Field(FieldDecl),
    MapEntry { key: Expr, value: Expr, span: Span },
    Spread(SpreadStmt),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FieldDecl {
    pub name: String,
    /// A private struct field is visible only to code in its defining module.
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
    /// `None` when the type is inferred from the enclosing struct's
    /// `-> TypeName` binding (`name: value;`, no explicit type). Always
    /// `Some` in a struct with no binding — the typechecker enforces
    /// that, not the parser.
    pub ty: Option<SparType>,
    pub value: Option<FieldValue>,
    pub span: Span,
    /// Source line of the closing `}` for a nested-object value, else the
    /// field's own line — lets the formatter keep comments inside the body.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpreadStmt {
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CallableParamType {
    pub name: String,
    pub ty: SparType,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FixedListLength {
    Resolved(usize),
    Parameter(String),
    Expression { source: String, span: Span },
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum SparType {
    Any,
    Str,
    Int,
    UInt,
    Fixed(crate::numeric::FixedKind),
    Float,
    Bool,
    /// Internal dynamic-record marker. Source code spells this `Record`;
    /// there is no public anonymous typed-section syntax.
    InlineRecord,
    /// Function return type only — the parser never accepts `void` for a
    /// var, param, field, or list element type, so this variant can't
    /// reach storage positions.
    Void,
    Shell,
    Error,
    List(Box<SparType>),
    /// A fixed-length list. `Expression` is resolved from compile-time constants before checking.
    FixedList {
        element: Box<SparType>,
        length: Box<FixedListLength>,
    },
    /// `(int, str)` — a fixed-size, heterogeneous sequence of two or more elements.
    Tuple(Vec<SparType>),
    /// Type-only `|`; values retain their concrete runtime representation.
    Union(Vec<SparType>),
    Named(String), // a declared `type X { ... }`, referenced by name
    TypeParameter(String),
    /// A compile-time integer argument to a const-generic declaration.
    ConstLength(Box<FixedListLength>),
    Applied {
        name: String,
        arguments: Vec<SparType>,
    },
    Function {
        params: Vec<CallableParamType>,
        return_type: Box<SparType>,
    },
}

impl SparType {
    pub(crate) fn union(members: Vec<SparType>) -> SparType {
        let mut normalized = Vec::new();
        for member in members {
            let entries = match member {
                SparType::Union(entries) => entries,
                other => vec![other],
            };
            for entry in entries {
                if !normalized.contains(&entry) {
                    normalized.push(entry);
                }
            }
        }
        if normalized.len() == 1 {
            normalized.pop().unwrap()
        } else {
            SparType::Union(normalized)
        }
    }
}

/// The right-hand side of a field declaration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum FieldValue {
    /// Field values are ordinary expressions. Dynamic object literals use
    /// `Expr::Object`; typed nested values use named type/struct constructors.
    Expr(Expr),
    /// Internal object payload retained for synthesized/config values. The
    /// source parser does not use this for typed nesting.
    Object(Vec<ObjectItem>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClosureParam {
    pub name: String,
    pub ty: Option<SparType>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ClosureBody {
    Expr(Box<Expr>),
    Block(FunctionBody),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MatchArm {
    pub pattern: Pattern,
    #[serde(default)]
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum PatternLiteral {
    Int(i64),
    UInt(u64),
    FixedInt(crate::numeric::FixedKind, i64),
    FixedFloat(f32),
    Float(f64),
    Bool(bool),
    Str(String),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Pattern {
    Wildcard(Span),
    Literal(PatternLiteral, Span),
    Variant {
        enum_name: String,
        variant: String,
        bindings: Vec<PatternBinding>,
        span: Span,
    },
    OptionSome {
        binding: Option<String>,
        span: Span,
    },
    OptionNone(Span),
    ResultOk {
        binding: Option<String>,
        span: Span,
    },
    ResultErr {
        binding: Option<String>,
        span: Span,
    },
    Type {
        ty: SparType,
        binding: Option<String>,
        span: Span,
    },
    Struct {
        type_name: String,
        bindings: Vec<PatternBinding>,
        span: Span,
    },
}

/// `field` is the variant field read; `local` is the name it is bound to inside the arm.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PatternBinding {
    pub field: String,
    pub local: String,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Expr {
    Literal(Literal),
    String(InterpolString),
    NamespaceRef(NamespaceRef),
    FnCall(FnCall),
    BinaryOp(BinaryOp),
    List(Vec<Expr>, Span),
    Grouped(Box<Expr>, Span),
    /// `(a, b, ...)` — two or more comma-separated elements.
    Tuple(Vec<Expr>, Span),
    /// `tuple.0` — constant positional access.
    TupleField {
        base: Box<Expr>,
        index: usize,
        index_span: Span,
        span: Span,
    },
    Call {
        name: String,
        name_span: Span,
        type_arguments: Vec<SparType>,
        args: Vec<CallArg>,
        span: Span,
    },
    /// `match scrutinee { Enum::Variant(a, b) => expr, _ => expr }`
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
        span: Span,
    },
    Closure {
        params: Vec<ClosureParam>,
        return_type: Option<SparType>,
        body: ClosureBody,
        span: Span,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
        span: Span,
    },
    /// Checked conversion. `as?` returns `Option<target>` on a failed cast.
    Cast {
        value: Box<Expr>,
        target: SparType,
        fallible: bool,
        span: Span,
    },
    Await {
        value: Box<Expr>,
        span: Span,
    },
    Comprehension {
        var_name: String,
        var_name_span: Span,
        source: Box<Expr>,
        body: Box<Expr>,
        span: Span,
    },
    Index {
        source: Box<Expr>,
        index: Box<Expr>,
        span: Span,
    },
    FieldAccess {
        base: Box<Expr>,
        field: String,
        field_span: Span,
        span: Span,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        method_span: Span,
        type_arguments: Vec<SparType>,
        args: Vec<CallArg>,
        span: Span,
    },
    StructuredPipe {
        input: Box<Expr>,
        stage: Box<Expr>,
        span: Span,
    },
    /// A lexical expression block. Its final expression is present only when
    /// it has no trailing semicolon.
    Scope {
        statements: Vec<Statement>,
        tail: Option<Box<Expr>>,
        span: Span,
    },
    /// An anonymous dynamic object literal — `{ field: value; ...Spread; }`.
    /// Typed nested values are constructed through named type/struct
    /// constructors instead of inline section bodies.
    Object(Vec<ObjectItem>, Span),
    Shell(ShellExpr),
    ExecShell(ShellExpr),
    CommandSubstitution(ShellExpr),
}

impl Expr {
    /// The expression's own source span. Literals carry none (their parent
    /// does), so this is `None` for them.
    pub fn span(&self) -> Option<&Span> {
        match self {
            Expr::Literal(_) => None,
            Expr::String(value) => Some(&value.span),
            Expr::NamespaceRef(value) => Some(&value.span),
            Expr::FnCall(value) => Some(&value.span),
            Expr::BinaryOp(value) => Some(&value.span),
            Expr::List(_, span)
            | Expr::Grouped(_, span)
            | Expr::Tuple(_, span)
            | Expr::TupleField { span, .. }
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
            | Expr::Object(_, span) => Some(span),
            Expr::Shell(value) | Expr::ExecShell(value) | Expr::CommandSubstitution(value) => {
                Some(&value.span)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// `%` — remainder with the sign of the dividend (Rust semantics).
    Rem,
    Fallback,
    Eq,
    NotEq,
    Lt,
    Gt,
    LtEq,
    GtEq,
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum UnOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BinaryOp {
    pub op: BinOp,
    pub lhs: Box<Expr>,
    pub rhs: Box<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Literal {
    Int(i64),
    UInt(u64),
    FixedInt(crate::numeric::FixedKind, i64),
    FixedFloat(f32),
    Float(f64),
    Bool(bool),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InterpolString {
    pub parts: Vec<StringPart>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum StringPart {
    Literal(String),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NamespaceRef {
    pub segments: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FnCall {
    pub name: String,
    pub args: Vec<CallArg>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CallArg {
    pub param_name: String,
    pub param_name_span: Span,
    pub value: Expr,
    pub span: Span,
}

impl std::ops::Deref for CallArg {
    type Target = Expr;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FunctionDecl {
    pub name: String,
    pub name_span: Span,
    #[serde(default)]
    pub attributes: Vec<Attribute>,
    pub type_parameters: Vec<TypeParameter>,
    pub params: Vec<Param>,
    pub ret: SparType,
    pub ret_span: Span,
    pub body: FunctionBody,
    pub is_async: bool,
    #[serde(default)]
    pub is_const: bool,
    pub is_private: bool,
    /// Compiler-created generic decorator factory, never set by source parsing.
    #[serde(default)]
    pub decorator_factory: bool,
    /// Compiler-owned trust marker. Source parsing always sets this false;
    /// the loader marks functions originating from the bundled std package
    /// so only trusted library code can call private native capabilities.
    pub trusted_native: bool,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FunctionGroupDecl {
    pub is_private: bool,
    pub name: String,
    pub name_span: Span,
    pub functions: Vec<FunctionDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: SparType,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FunctionBody {
    pub stmts: Vec<FuncStmt>,
    pub span: Span,
}

/// One executable Spar statement.
///
/// Function bodies currently expose the historical `FuncStmt` alias below;
/// module and nested block support can therefore grow around one statement
/// representation without duplicating control-flow nodes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Statement {
    LocalVar(LocalVarDecl),
    TupleBinding {
        names: Vec<(String, Span)>,
        ty: Option<SparType>,
        value: Expr,
        span: Span,
    },
    Assignment {
        name: String,
        value: Expr,
        span: Span,
    },
    FieldAssignment {
        base: String,
        fields: Vec<String>,
        value: Expr,
        span: Span,
    },
    Expression(Expr, Span),
    If(IfStmt),
    Return(ReturnValue, Span),
    For(ForStmt),
    /// `while cond { .. }`, or `loop { .. }` when `condition` is `None`.
    While(WhileStmt),
    Break(Span),
    Continue(Span),
    Try(TryStmt),
}

/// Backward-compatible name retained for embedders that inspect the public AST.
pub type FuncStmt = Statement;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TryStmt {
    pub body: Vec<Statement>,
    pub catch_name: Option<String>,
    pub catch_span: Span,
    pub handler: Vec<Statement>,
    pub span: Span,
    /// Source line of the `catch` handler's closing `}`.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ForStmt {
    pub binding: ForBinding,
    pub iterable: Expr,
    pub body: Vec<Statement>,
    pub span: Span,
    /// Source line of the closing `}`.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WhileStmt {
    /// `None` for `loop { .. }` (runs until `break`/`return`).
    pub condition: Option<Expr>,
    pub body: Vec<Statement>,
    pub span: Span,
    /// Source line of the closing `}`.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ForBinding {
    Value {
        name: String,
        span: Span,
    },
    Indexed {
        index_name: String,
        index_span: Span,
        value_name: String,
        value_span: Span,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LocalVarDecl {
    pub name: String,
    pub mutable: bool,
    /// Declared with `const`: immutable, and its initializer must be a compile-time constant.
    pub is_const: bool,
    pub ty: Option<SparType>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IfStmt {
    pub condition: Expr,
    pub then_stmts: Vec<FuncStmt>,
    pub else_stmts: Vec<FuncStmt>,
    pub span: Span,
    /// Source line of the `}` closing the `then` block (the `else` line
    /// when there is an else branch).
    pub then_end_line: u32,
    /// True when written `else if ...`: `else_stmts` is then exactly one
    /// nested `if`, printed back as an `else if` chain.
    pub else_if: bool,
    /// Source line of the last closing `}`.
    pub end_line: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ReturnValue {
    /// Bare `return;` — only legal inside a `-> void` function.
    Void,
    Expr(Expr),
}
