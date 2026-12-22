//! `SparManifest.spar` — the project manifest, written in Spar itself.
//!
//! Bootstrap metadata is extracted from literals without running project code.
//! Other declarations and configuration expressions are checked by the normal compiler.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::ast::{Expr, FieldValue, ObjectItem, Program, SparType, StringPart, TopLevelItem};
use crate::package::error::PackageError;
use crate::runtime_config::RuntimeSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageKind {
    Application,
    Library,
    Config,
}

impl PackageKind {
    pub fn conventional_entry(self) -> &'static str {
        match self {
            PackageKind::Application => "src/main.spar",
            PackageKind::Library => "src/lib.spar",
            PackageKind::Config => "src/config.spar",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PackageKind::Application => "application",
            PackageKind::Library => "library",
            PackageKind::Config => "config",
        }
    }
}

/// Native extension declared under `sparConfig.native`.
///
/// ```spar
/// var sparConfig: Record = { native: {
///     module: "fastArray";
///     abi: "spar-native-1";
///     capabilities: "typed-arrays,strings";
///     interface: "native/interface.json";
///     linuxX8664Gnu: "native/linux-x86_64-gnu/libfastarray.so";
///     linuxX8664GnuSha256: "<hex>";
/// }; };
/// ```
/// Artifact keys use camel case (and an optional `Sha256` suffix); paths are relative to the package
/// root and may not escape it. Nothing is ever searched for: only the path named here is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSpec {
    pub module: String,
    pub abi: String,
    pub capabilities: Vec<String>,
    /// Static signature file used by tooling without loading machine code.
    pub interface: Option<String>,
    /// target key (`linuxX8664Gnu`) -> (relative path, optional lowercase hex sha256)
    pub artifacts: BTreeMap<String, (String, Option<String>)>,
}

pub const NATIVE_ABI_NAME: &str = "spar-native-1";
pub const NATIVE_TARGETS: &[&str] = &[
    "linuxX8664Gnu",
    "linuxX8664Musl",
    "linuxX8664",
    "linuxAarch64Gnu",
    "linuxAarch64Musl",
    "linuxAarch64",
    "macosX8664",
    "macosAarch64",
    "windowsX8664Msvc",
    "windowsX8664",
];

#[derive(Debug, Clone)]
pub struct PackageManifest {
    pub name: String,
    pub version: semver::Version,
    pub kind: PackageKind,
    /// Always populated — either the manifest's explicit `entry` field or
    /// `kind`'s conventional default. Explicit is authoritative.
    pub entry: PathBuf,
    /// alias → raw dependency request string, e.g. `"github:owner/http@1.4.0"`.
    pub dependencies: BTreeMap<String, String>,
    /// alias → raw local-development override request, e.g. `"path:../http"`.
    pub overrides: BTreeMap<String, String>,
    pub native: Option<NativeSpec>,
    /// `sparConfig.runtime` settings that replace the `SPAR_*` environment switches.
    pub runtime: RuntimeSettings,
    /// Declarative project settings with no package-manager side effects.
    pub config: BTreeMap<String, Expr>,
}

/// Result of the explicit, effect-limited configuration phase. Input names are
/// suitable for cache keys; environment values must never be written to one.
#[derive(Debug, Clone)]
pub struct EvaluatedManifestConfig {
    pub fields: BTreeMap<String, crate::evaluator::ConfigValue>,
    pub build_input_names: BTreeSet<String>,
}

impl PackageManifest {
    pub fn parse(source: &str, path: &Path) -> Result<Self, PackageError> {
        let tokens = crate::Lexer::new(source)
            .tokenize()
            .map_err(|e| manifest_err(path, &e.to_string()))?;
        let program = crate::Parser::new(tokens)
            .parse()
            .map_err(|e| manifest_err(path, &e.to_string()))?;
        Self::from_record_program(&program, path)
    }

    fn from_record_program(program: &Program, path: &Path) -> Result<Self, PackageError> {
        let mut bindings = program.items.iter().filter_map(|item| match item {
            TopLevelItem::Var(binding) if binding.name == "sparConfig" => Some(binding),
            _ => None,
        });
        let binding = bindings.next().ok_or_else(|| unsupported(path))?;
        if bindings.next().is_some() {
            return Err(manifest_err(
                path,
                "manifest has more than one sparConfig binding",
            ));
        }
        if binding.name != "sparConfig"
            || !(matches!(&binding.ty, Some(SparType::InlineRecord))
                || matches!(&binding.ty, Some(SparType::Named(name)) if name == "Record"))
            || binding.mutable
            || binding.exported
        {
            return Err(manifest_err(
                path,
                "manifest requires one `var sparConfig: Record = { ... };` binding",
            ));
        }
        let Some(Expr::Object(items, _)) = binding.value.as_ref() else {
            return Err(manifest_err(path, "sparConfig must be a record literal"));
        };
        let mut fields = record_fields(items, path)?;
        for key in fields.keys() {
            if !crate::package::metadata::MANIFEST_FIELDS
                .iter()
                .any(|field| field.name == key)
            {
                if let Some(nearby) = crate::package::metadata::MANIFEST_FIELDS
                    .iter()
                    .filter(|field| crate::resolver::levenshtein(key, field.name) <= 2)
                    .min_by_key(|field| crate::resolver::levenshtein(key, field.name))
                {
                    return Err(manifest_err(
                        path,
                        &format!(
                            "unknown sparConfig field '{key}'; did you mean '{}'?",
                            nearby.name
                        ),
                    ));
                }
            }
        }
        let name = take_string(&mut fields, "name", path)?;
        if !is_valid_package_name(&name) {
            return Err(manifest_err(
                path,
                &format!("package name '{name}' is invalid"),
            ));
        }
        let version_text = take_string(&mut fields, "version", path)?;
        let version = semver::Version::parse(&version_text).map_err(|error| {
            manifest_err(
                path,
                &format!("version '{version_text}' is not valid SemVer: {error}"),
            )
        })?;
        let kind_text = take_string(&mut fields, "kind", path)?;
        let kind = match kind_text.as_str() {
            "application" => PackageKind::Application,
            "library" => PackageKind::Library,
            "config" => PackageKind::Config,
            _ => {
                return Err(manifest_err(
                    path,
                    &format!(
                        "kind '{kind_text}' is invalid; expected application, library, or config"
                    ),
                ))
            }
        };
        let entry = fields
            .remove("entry")
            .map(|expr| plain_string(&expr, path, "entry").map(PathBuf::from))
            .transpose()?
            .unwrap_or_else(|| PathBuf::from(kind.conventional_entry()));
        if entry.is_absolute()
            || entry.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::ParentDir | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(manifest_err(
                path,
                "entry must be a relative path within the package",
            ));
        }
        let dependencies = take_string_record(&mut fields, "dependencies", path)?;
        let overrides = take_string_record(&mut fields, "overrides", path)?;
        if dependencies.contains_key(crate::stdlib::STD_PACKAGE_NAME)
            || overrides.contains_key(crate::stdlib::STD_PACKAGE_NAME)
        {
            return Err(manifest_err(path, "dependency alias 'std' is reserved"));
        }
        for (alias, request) in dependencies.iter().chain(overrides.iter()) {
            if alias.is_empty() {
                return Err(manifest_err(path, "dependency alias cannot be empty"));
            }
            crate::package::source::PackageSource::parse(request).map_err(|error| {
                manifest_err(
                    path,
                    &format!("dependency '{alias}' has an invalid request: {error}"),
                )
            })?;
        }
        for (alias, request) in &overrides {
            if !dependencies.contains_key(alias)
                || !matches!(
                    crate::package::source::PackageSource::parse(request),
                    Ok(crate::package::source::PackageSource::LocalPath(_))
                )
            {
                return Err(manifest_err(
                    path,
                    &format!(
                        "override '{alias}' requires a declared dependency and a path: source"
                    ),
                ));
            }
        }
        let native = fields
            .remove("native")
            .map(|expr| {
                let Expr::Object(items, _) = expr else {
                    return Err(manifest_err(path, "native must be a record"));
                };
                let entries = record_fields(&items, path)?;
                let mut strings = BTreeMap::new();
                for (key, value) in entries {
                    strings.insert(key.clone(), plain_string(&value, path, &key)?);
                }
                native_spec(strings, path)
            })
            .transpose()?;
        let mut runtime = RuntimeSettings::default();
        if let Some(expr) = fields.remove("runtime") {
            let Expr::Object(items, _) = expr else {
                return Err(manifest_err(path, "runtime must be a record"));
            };
            for (key, value) in record_fields(&items, path)? {
                let text = match value {
                    Expr::Literal(crate::ast::Literal::Bool(v)) => v.to_string(),
                    Expr::Literal(crate::ast::Literal::Int(v)) => v.to_string(),
                    _ => plain_string(&value, path, &key)?,
                };
                runtime
                    .set(&key, &text)
                    .map_err(|error| manifest_err(path, &error))?;
            }
        }
        if fields
            .get("env")
            .is_some_and(|value| !matches!(value, Expr::Object(_, _)))
        {
            return Err(manifest_err(path, "env must be a record"));
        }
        if let Some(Expr::Object(items, _)) = fields.get("env") {
            for (_, value) in record_fields(items, path)? {
                legacy_env_fallback(&value, path)?;
            }
        }
        if let Some(lints) = fields.get("lints") {
            lint_policy_from_expr(lints, path)?;
        }
        Ok(Self {
            name,
            version,
            kind,
            entry,
            dependencies,
            overrides,
            native,
            runtime,
            config: fields,
        })
    }

    /// Renders a new manifest with literal bootstrap metadata.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("var sparConfig: Record = {\n");
        out.push_str(&format!("    name: \"{}\";\n", escape(&self.name)));
        out.push_str(&format!("    version: \"{}\";\n", self.version));
        out.push_str(&format!("    kind: \"{}\";\n", self.kind.as_str()));
        out.push_str(&format!(
            "    entry: \"{}\";\n",
            escape(&self.entry.to_string_lossy())
        ));
        if !self.dependencies.is_empty() {
            out.push_str("    dependencies: {\n");
            for (alias, request) in &self.dependencies {
                out.push_str(&format!("        {alias}: \"{}\";\n", escape(request)));
            }
            out.push_str("    };\n");
        }

        if !self.overrides.is_empty() {
            out.push_str("    overrides: {\n");
            for (alias, request) in &self.overrides {
                out.push_str(&format!("        {alias}: \"{}\";\n", escape(request)));
            }
            out.push_str("    };\n");
        }

        if let Some(native) = &self.native {
            out.push_str("    native: {\n");
            out.push_str(&format!(
                "        module: \"{}\";\n",
                escape(&native.module)
            ));
            out.push_str(&format!("        abi: \"{}\";\n", escape(&native.abi)));
            if !native.capabilities.is_empty() {
                out.push_str(&format!(
                    "        capabilities: \"{}\";\n",
                    escape(&native.capabilities.join(","))
                ));
            }
            if let Some(interface) = &native.interface {
                out.push_str(&format!("        interface: \"{}\";\n", escape(interface)));
            }
            for (key, (path, sha)) in &native.artifacts {
                out.push_str(&format!("        {key}: \"{}\";\n", escape(path)));
                if let Some(sha) = sha {
                    out.push_str(&format!("        {key}Sha256: \"{sha}\";\n"));
                }
            }
            out.push_str("    };\n");
        }

        let runtime = render_runtime(&self.runtime);
        if !runtime.is_empty() {
            out.push_str("    runtime: {\n");
            out.push_str(
                &runtime
                    .replace(": bool = ", ": ")
                    .replace(": int = ", ": ")
                    .replace(": string = ", ": "),
            );
            out.push_str("    };\n");
        }

        for (key, value) in &self.config {
            out.push_str(&format!(
                "    {key}: {};\n",
                crate::formatter::format_expression(value)
            ));
        }

        out.push_str("};\n");

        out
    }

    pub fn write(&self, path: &Path) -> Result<(), PackageError> {
        let output = if path.exists() {
            let source = std::fs::read_to_string(path).map_err(|e| PackageError::Io {
                message: format!("failed to read {}: {e}", path.display()),
            })?;
            self.with_updated_dependencies(&source, path)?
        } else {
            self.render()
        };
        std::fs::write(path, output).map_err(|e| PackageError::Io {
            message: format!("failed to write {}: {e}", path.display()),
        })
    }

    /// Evaluate data-only configuration after normal import and type checks.
    /// The constant evaluator rejects calls and effects it cannot prove pure.
    /// `env` remains a separate late lookup through `resolved_env_with`.
    pub fn evaluate_pure_config(
        source: &str,
        path: &Path,
    ) -> Result<BTreeMap<String, crate::evaluator::ConfigValue>, PackageError> {
        let manifest = Self::parse(source, path)?;
        let compilation = crate::Compiler::new(crate::CompileOptions {
            evaluate: false,
            ..crate::CompileOptions::for_path(path)
        })
        .compile(source);
        if let Some(error) = compilation.errors.first() {
            return Err(manifest_err(path, &error.to_string()));
        }
        let program = compilation
            .program
            .expect("successful compilation has a program");
        let (constants, errors) =
            crate::constants::check_program_with_imports(&program, &compilation.imports);
        if let Some(error) = errors.first() {
            return Err(manifest_err(path, &error.to_string()));
        }
        manifest
            .config
            .iter()
            .filter(|(name, _)| name.as_str() != "env")
            .map(|(name, expression)| {
                crate::constants::eval_with_program(
                    expression,
                    &|symbol| constants.get(symbol).cloned(),
                    &crate::Span::dummy(),
                    Some(&program),
                )
                .map(|value| (name.clone(), value))
                .map_err(|error| manifest_err(path, &format!("{name}: {}", error.message)))
            })
            .collect()
    }

    /// Run executable configuration after bootstrap, imports and type checking.
    /// Native capabilities are denied at dispatch except environment reads.
    /// Shell expressions and module statements are rejected before evaluation
    /// because they execute outside the native dispatch boundary.
    pub fn evaluate_controlled_config(
        source: &str,
        path: &Path,
        mut options: crate::CompileOptions,
    ) -> Result<EvaluatedManifestConfig, PackageError> {
        let manifest = Self::parse(source, path)?;
        options.evaluate = false;
        options.source_path = Some(path.to_path_buf());
        options.base_dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let compilation = crate::Compiler::new(options.clone()).compile(source);
        if let Some(error) = compilation.errors.first() {
            return Err(manifest_err(path, &error.to_string()));
        }
        let program = compilation
            .program
            .as_ref()
            .expect("checked manifest program");
        reject_manifest_effects(program, path)?;
        let mut visited = BTreeSet::new();
        for import in compilation.imports.values() {
            reject_import_effects(import, &mut visited)?;
        }
        let input_names = std::sync::Arc::new(std::sync::Mutex::new(BTreeSet::new()));
        let natives = options
            .natives
            .restricted_for_manifest(std::sync::Arc::clone(&input_names));
        let mut context = crate::runtime::RuntimeContext::for_base_dir(&options.base_dir);
        if program.no_env {
            context.replace_environment(std::iter::empty());
        }
        let result =
            crate::evaluator::Evaluator::evaluate_with_imports_base_effects_natives_and_context(
                program,
                compilation
                    .symbols
                    .as_ref()
                    .expect("checked manifest symbols"),
                &compilation.imports,
                &options.base_dir,
                crate::host::HostRegistry::default(),
                natives,
                None,
                context,
            )
            .map_err(|errors| manifest_err(path, &errors[0].to_string()))?;
        let Some(crate::evaluator::ConfigValue::Object(record)) = result.globals.get("sparConfig")
        else {
            return Err(manifest_err(path, "evaluated sparConfig must be a Record"));
        };
        let mut fields = BTreeMap::new();
        for name in manifest.config.keys() {
            if let Some(value) = record.get(name) {
                fields.insert(name.clone(), value.clone());
            }
        }
        // Legacy getEnvOr is normalized only in the checked AST; resolve its
        // original expression at this late phase against the real environment.
        if let Some(Expr::Object(items, _)) = manifest.config.get("env") {
            let mut env = match fields.remove("env") {
                Some(crate::evaluator::ConfigValue::Object(env)) => env,
                _ => indexmap::IndexMap::new(),
            };
            for (key, expression) in record_fields(items, path)? {
                if let Some(input) = legacy_env_input_name(&expression) {
                    input_names
                        .lock()
                        .expect("manifest input names lock")
                        .insert(input.to_owned());
                    env.insert(
                        key,
                        resolve_env_value(&expression, &|name| {
                            (!program.no_env)
                                .then(|| std::env::var(name).ok())
                                .flatten()
                        })
                        .map_err(|message| manifest_err(path, &message))?,
                    );
                }
            }
            fields.insert("env".into(), crate::evaluator::ConfigValue::Object(env));
        }
        let build_input_names = input_names
            .lock()
            .expect("manifest input names lock")
            .clone();
        Ok(EvaluatedManifestConfig {
            fields,
            build_input_names,
        })
    }

    pub(crate) fn normalize_legacy_env_calls(
        program: &mut Program,
        path: &Path,
    ) -> Result<(), PackageError> {
        for item in &mut program.items {
            let TopLevelItem::Var(binding) = item else {
                continue;
            };
            if binding.name != "sparConfig" {
                continue;
            }
            let Some(Expr::Object(fields, _)) = &mut binding.value else {
                continue;
            };
            for field in fields {
                let ObjectItem::Field(field) = field else {
                    continue;
                };
                if field.name != "env" {
                    continue;
                }
                let Some(FieldValue::Expr(Expr::Object(values, _))) = &mut field.value else {
                    continue;
                };
                for value in values {
                    let ObjectItem::Field(value) = value else {
                        continue;
                    };
                    let Some(FieldValue::Expr(expression)) = &mut value.value else {
                        continue;
                    };
                    if let Some(fallback) = legacy_env_fallback(expression, path)? {
                        *expression = fallback;
                    }
                }
            }
        }
        Ok(())
    }

    fn with_updated_dependencies(&self, source: &str, path: &Path) -> Result<String, PackageError> {
        let tokens = crate::Lexer::new(source)
            .tokenize()
            .map_err(|error| manifest_err(path, &error.to_string()))?;
        let program = crate::Parser::new(tokens.clone())
            .parse()
            .map_err(|error| manifest_err(path, &error.to_string()))?;
        let previous = Self::from_record_program(&program, path)?;
        if self.name != previous.name
            || self.version != previous.version
            || self.kind != previous.kind
            || self.entry != previous.entry
            || self.native != previous.native
            || self.runtime != previous.runtime
            || self.config.keys().collect::<Vec<_>>() != previous.config.keys().collect::<Vec<_>>()
            || self.config.iter().any(|(name, value)| {
                previous.config.get(name).is_none_or(|old| {
                    crate::formatter::format_expression(value)
                        != crate::formatter::format_expression(old)
                })
            })
        {
            return Err(PackageError::Conflict {
                message: format!(
                    "{}: only dependency edits can preserve existing manifest source",
                    path.display()
                ),
            });
        }
        let binding = program
            .items
            .iter()
            .find_map(|item| match item {
                TopLevelItem::Var(binding) if binding.name == "sparConfig" => Some(binding),
                _ => None,
            })
            .expect("validated sparConfig binding");
        let Some(Expr::Object(items, object_span)) = binding.value.as_ref() else {
            unreachable!("validated sparConfig record")
        };
        let mut edits = Vec::new();
        let mut additions = String::new();
        for (name, values, before) in [
            ("dependencies", &self.dependencies, &previous.dependencies),
            ("overrides", &self.overrides, &previous.overrides),
        ] {
            if values == before {
                continue;
            }
            if let Some(field) = items.iter().find_map(|item| match item {
                ObjectItem::Field(field) if field.name == name => Some(field),
                _ => None,
            }) {
                let Some(FieldValue::Expr(Expr::Object(entries, span))) = field.value.as_ref()
                else {
                    unreachable!("validated dependency record")
                };
                let mut additions = String::new();
                for entry in entries {
                    let ObjectItem::Field(entry) = entry else {
                        unreachable!("validated dependency field")
                    };
                    let old = before
                        .get(&entry.name)
                        .expect("validated previous dependency");
                    let Some(new) = values.get(&entry.name) else {
                        let end = tokens
                            .iter()
                            .find(|token| {
                                token.span.start >= entry.span.start
                                    && token.span.start < span.end
                                    && matches!(token.token, crate::token::Token::Semicolon)
                            })
                            .map(|token| token.span.end)
                            .ok_or_else(|| {
                                manifest_err(path, "dependency field must end with a semicolon")
                            })?;
                        edits.push((entry.span.start, end, String::new()));
                        continue;
                    };
                    if old != new {
                        let start_token = tokens
                            .iter()
                            .find(|token| {
                                token.span.start >= entry.span.start
                                    && token.span.start < span.end
                                    && matches!(token.token, crate::token::Token::StringStart)
                            })
                            .ok_or_else(|| {
                                manifest_err(path, "dependency string start is missing")
                            })?;
                        let end_token = tokens
                            .iter()
                            .find(|token| {
                                token.span.start > start_token.span.start
                                    && token.span.start < span.end
                                    && matches!(token.token, crate::token::Token::StringEnd)
                            })
                            .ok_or_else(|| {
                                manifest_err(path, "dependency string end is missing")
                            })?;
                        edits.push((
                            start_token.span.start,
                            end_token.span.end,
                            format!("\"{}\"", escape(new)),
                        ));
                    }
                }
                for (alias, request) in values {
                    if !before.contains_key(alias) {
                        additions.push_str(&format!("\n        {alias}: \"{}\";", escape(request)));
                    }
                }
                if !additions.is_empty() {
                    edits.push((span.end - 1, span.end - 1, additions));
                }
            } else if !values.is_empty() {
                additions.push_str(&format!("\n    {name}: {};", render_string_record(values)));
            }
        }
        if !additions.is_empty() {
            edits.push((object_span.end - 1, object_span.end - 1, additions));
        }
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.0));
        let mut output = source.to_string();
        for (start, end, replacement) in edits {
            output.replace_range(start..end, &replacement);
        }
        Self::parse(&output, path)?;
        Ok(output)
    }

    /// Resolve only the manifest's late `env` values against an explicit
    /// environment lookup. Package installation never calls this method.
    pub fn resolved_env_with(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<BTreeMap<String, crate::evaluator::ConfigValue>, PackageError> {
        let Some(env) = self.config.get("env") else {
            return Ok(BTreeMap::new());
        };
        let Expr::Object(items, _) = env else {
            return Err(manifest_err(
                Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE),
                "env must be a record",
            ));
        };
        record_fields(
            items,
            Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE),
        )?
        .into_iter()
        .map(|(key, value)| {
            resolve_env_value(&value, &lookup)
                .map(|resolved| (key.clone(), resolved))
                .map_err(|message| {
                    manifest_err(
                        Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE),
                        &format!("env.{key}: {message}"),
                    )
                })
        })
        .collect()
    }

    /// Normalize manifest lint groups against the compiler's single rule catalog.
    pub fn lint_policy(&self) -> Result<BTreeMap<String, crate::lints::LintLevel>, PackageError> {
        self.config.get("lints").map_or_else(
            || Ok(BTreeMap::new()),
            |value| {
                lint_policy_from_expr(
                    value,
                    Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE),
                )
            },
        )
    }
}

fn reject_manifest_effects(program: &Program, path: &Path) -> Result<(), PackageError> {
    if program.load_env.is_some() {
        return Err(manifest_err(
            path,
            "manifest configuration cannot load an implicit environment file",
        ));
    }
    if program.items.iter().any(|item| {
        matches!(
            item,
            TopLevelItem::Statement(_) | TopLevelItem::Task(_) | TopLevelItem::Dynamic(_)
        )
    }) {
        return Err(manifest_err(path, "manifest configuration cannot execute module statements, tasks or dynamic declarations"));
    }
    let tree =
        serde_json::to_value(program).map_err(|error| manifest_err(path, &error.to_string()))?;
    fn has_shell(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
                matches!(
                    key.as_str(),
                    "Shell" | "ExecShell" | "CommandSubstitution" | "Await"
                ) || has_shell(value)
            }),
            serde_json::Value::Array(values) => values.iter().any(has_shell),
            _ => false,
        }
    }
    if has_shell(&tree) {
        return Err(manifest_err(
            path,
            "manifest configuration cannot execute shell, command substitution or async effects",
        ));
    }
    Ok(())
}

fn reject_import_effects(
    import: &crate::loader::LoadedImport,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<(), PackageError> {
    let path = &import.resolved_path;
    let identity = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(identity) {
        return Ok(());
    }
    let source = crate::stdlib::read_module_source(path)
        .map_err(|error| manifest_err(path, &error.to_string()))?;
    let tokens = crate::Lexer::new(&source)
        .tokenize()
        .map_err(|error| manifest_err(path, &error.to_string()))?;
    let mut program = crate::Parser::new(tokens)
        .parse()
        .map_err(|error| manifest_err(path, &error.to_string()))?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut expand_loader =
        crate::loader::ImportLoader::new(base).with_module_root(&import.module_root);
    let mut loader = crate::loader::ImportLoader::new(base).with_module_root(&import.module_root);
    if let Some(locator) = &import.locator {
        expand_loader = expand_loader.with_locator(locator.clone());
        loader = loader.with_locator(locator.clone());
    }
    crate::loader::expand_imports(&mut program, &mut expand_loader)
        .map_err(|errors| manifest_err(path, &errors[0].to_string()))?;
    reject_manifest_effects(&program, path)?;
    for child in crate::loader::collect_imports(&program, &mut loader)
        .map_err(|errors| manifest_err(path, &errors[0].to_string()))?
        .values()
    {
        reject_import_effects(child, visited)?;
    }
    Ok(())
}

fn legacy_env_input_name(expression: &Expr) -> Option<&str> {
    match expression {
        Expr::Grouped(inner, _) => legacy_env_input_name(inner),
        Expr::Call { name, args, .. } if name == "getEnvOr" => {
            args.first().and_then(|arg| literal_str(&arg.value))
        }
        _ => None,
    }
}

fn resolve_env_value(
    value: &Expr,
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<crate::evaluator::ConfigValue, String> {
    use crate::ast::Literal;
    use crate::evaluator::ConfigValue;
    if let Expr::Call { name, args, .. } = value {
        if name == "getEnvOr" {
            if args.len() != 2 || args[0].param_name != "key" || args[1].param_name != "fallback" {
                return Err("getEnvOr requires named key and fallback arguments".into());
            }
            let key = literal_str(&args[0].value).ok_or("getEnvOr key must be a literal string")?;
            let fallback = resolve_env_value(&args[1].value, lookup)?;
            let Some(text) = lookup(key) else {
                return Ok(fallback);
            };
            return match fallback {
                ConfigValue::Int(_) => text
                    .parse::<i64>()
                    .map(ConfigValue::Int)
                    .map_err(|_| format!("environment variable '{key}' is not a valid int")),
                ConfigValue::Float(_) => text
                    .parse::<f64>()
                    .map(ConfigValue::Float)
                    .map_err(|_| format!("environment variable '{key}' is not a valid float")),
                ConfigValue::Bool(_) => match text.as_str() {
                    "true" => Ok(ConfigValue::Bool(true)),
                    "false" => Ok(ConfigValue::Bool(false)),
                    _ => Err(format!("environment variable '{key}' is not a valid bool")),
                },
                ConfigValue::Str(_) => Ok(ConfigValue::Str(text)),
                _ => Err("getEnvOr fallback must be a scalar".into()),
            };
        }
    }
    match value {
        Expr::Literal(Literal::Int(value)) => Ok(ConfigValue::Int(*value)),
        Expr::Literal(Literal::Float(value)) => Ok(ConfigValue::Float(*value)),
        Expr::Literal(Literal::Bool(value)) => Ok(ConfigValue::Bool(*value)),
        Expr::String(_) => literal_str(value)
            .map(|text| ConfigValue::Str(text.to_owned()))
            .ok_or("interpolation is not permitted in env values".into()),
        Expr::Grouped(inner, _) => resolve_env_value(inner, lookup),
        _ => Err("env values must be scalars or getEnvOr calls".into()),
    }
}

fn legacy_env_fallback(value: &Expr, path: &Path) -> Result<Option<Expr>, PackageError> {
    match value {
        Expr::Grouped(inner, _) => legacy_env_fallback(inner, path),
        Expr::Call { name, args, .. } if name == "getEnvOr" => {
            if args.len() != 2 || args[0].param_name != "key" || args[1].param_name != "fallback" {
                return Err(manifest_err(
                    path,
                    "getEnvOr requires named key and fallback arguments",
                ));
            }
            plain_string(&args[0].value, path, "getEnvOr.key")?;
            if !matches!(&args[1].value, Expr::Literal(_)) && literal_str(&args[1].value).is_none()
            {
                return Err(manifest_err(
                    path,
                    "getEnvOr fallback must be a scalar literal",
                ));
            }
            Ok(Some(args[1].value.clone()))
        }
        _ => Ok(None),
    }
}

fn record_fields(
    items: &[ObjectItem],
    path: &Path,
) -> Result<BTreeMap<String, Expr>, PackageError> {
    let mut values = BTreeMap::new();
    for item in items {
        let ObjectItem::Field(field) = item else {
            return Err(manifest_err(path, "spreads are not allowed in sparConfig"));
        };
        let Some(FieldValue::Expr(value)) = &field.value else {
            return Err(manifest_err(
                path,
                &format!("field '{}' needs a value", field.name),
            ));
        };
        if values.insert(field.name.clone(), value.clone()).is_some() {
            return Err(manifest_err(
                path,
                &format!("duplicate field '{}'", field.name),
            ));
        }
    }
    Ok(values)
}

fn plain_string(value: &Expr, path: &Path, field: &str) -> Result<String, PackageError> {
    literal_str(value)
        .map(str::to_owned)
        .ok_or_else(|| manifest_err(path, &format!("field '{field}' must be a literal string")))
}

fn take_string(
    fields: &mut BTreeMap<String, Expr>,
    field: &str,
    path: &Path,
) -> Result<String, PackageError> {
    let value = fields.remove(field).ok_or_else(|| {
        manifest_err(
            path,
            &format!("sparConfig is missing required field '{field}'"),
        )
    })?;
    plain_string(&value, path, field)
}

fn take_string_record(
    fields: &mut BTreeMap<String, Expr>,
    field: &str,
    path: &Path,
) -> Result<BTreeMap<String, String>, PackageError> {
    let Some(value) = fields.remove(field) else {
        return Ok(BTreeMap::new());
    };
    let Expr::Object(items, _) = value else {
        return Err(manifest_err(
            path,
            &format!("field '{field}' must be a record"),
        ));
    };
    record_fields(&items, path)?
        .into_iter()
        .map(|(key, value)| {
            plain_string(&value, path, &format!("{field}.{key}")).map(|text| (key, text))
        })
        .collect()
}

fn lint_policy_from_expr(
    value: &Expr,
    path: &Path,
) -> Result<BTreeMap<String, crate::lints::LintLevel>, PackageError> {
    let Expr::Object(groups, _) = value else {
        return Err(manifest_err(path, "lints must be a record"));
    };
    let mut policy = BTreeMap::new();
    for (level, rules) in record_fields(groups, path)? {
        if level != "errors" && level != "warnings" {
            return Err(manifest_err(path, &format!("unknown lint level '{level}'")));
        }
        let Expr::Object(rules, _) = rules else {
            return Err(manifest_err(
                path,
                &format!("lints.{level} must be a record"),
            ));
        };
        for (name, enabled) in record_fields(&rules, path)? {
            let Expr::Literal(crate::ast::Literal::Bool(enabled)) = enabled else {
                return Err(manifest_err(
                    path,
                    &format!("lints.{level}.{name} must be a literal bool"),
                ));
            };
            let rules = if let Some(rule) = crate::lints::rule(&name) {
                vec![rule]
            } else if let Some(group) = crate::lints::group(&name) {
                group
            } else {
                return Err(manifest_err(
                    path,
                    &format!("unknown lint rule or group '{name}'"),
                ));
            };
            let normalized = if !enabled {
                crate::lints::LintLevel::Allow
            } else if level == "errors" {
                crate::lints::LintLevel::Deny
            } else {
                crate::lints::LintLevel::Warn
            };
            for rule in rules {
                if policy.insert(rule.name.to_owned(), normalized).is_some() {
                    return Err(manifest_err(
                        path,
                        &format!("lint '{}' has multiple levels", rule.name),
                    ));
                }
            }
        }
    }
    Ok(policy)
}

/// Old underscore keys remain readable so existing package manifests do not break.
fn native_target_key(key: &str) -> Option<String> {
    let known = match key {
        "linuxX8664Gnu" | "linux_x86_64_gnu" => Some("linuxX8664Gnu"),
        "linuxX8664Musl" | "linux_x86_64_musl" => Some("linuxX8664Musl"),
        "linuxX8664" | "linux_x86_64" => Some("linuxX8664"),
        "linuxAarch64Gnu" | "linux_aarch64_gnu" => Some("linuxAarch64Gnu"),
        "linuxAarch64Musl" | "linux_aarch64_musl" => Some("linuxAarch64Musl"),
        "linuxAarch64" | "linux_aarch64" => Some("linuxAarch64"),
        "macosX8664" | "macos_x86_64" => Some("macosX8664"),
        "macosAarch64" | "macos_aarch64" => Some("macosAarch64"),
        "windowsX8664Msvc" | "windows_x86_64_msvc" => Some("windowsX8664Msvc"),
        "windowsX8664" | "windows_x86_64" => Some("windowsX8664"),
        _ => None,
    };
    if let Some(known) = known {
        return Some(known.to_string());
    }
    let suffix = [
        "linux", "macos", "windows", "freebsd", "openbsd", "netbsd", "android", "ios",
    ]
    .iter()
    .find_map(|os| key.strip_prefix(os))?;
    if suffix
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_uppercase())
        && suffix.chars().all(|ch| ch.is_ascii_alphanumeric())
    {
        Some(key.to_string())
    } else {
        None
    }
}

fn native_spec(
    mut fields: BTreeMap<String, String>,
    path: &Path,
) -> Result<NativeSpec, PackageError> {
    let module = fields
        .remove("module")
        .ok_or_else(|| manifest_err(path, "`struct Native` is missing required field 'module'"))?;
    let abi = fields
        .remove("abi")
        .ok_or_else(|| manifest_err(path, "`struct Native` is missing required field 'abi'"))?;
    if abi != NATIVE_ABI_NAME && abi != "spar-native-0" {
        return Err(manifest_err(path, &format!("`struct Native` abi '{abi}' is not supported (expected '{NATIVE_ABI_NAME}' or 'spar-native-0')")));
    }
    let capabilities = fields
        .remove("capabilities")
        .map(|c| {
            c.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let interface = fields.remove("interface");
    let mut artifacts: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
    let keys: Vec<String> = fields.keys().cloned().collect();
    for key in keys {
        if key.ends_with("Sha256") || key.ends_with("_sha256") {
            continue;
        }
        let Some(canonical) = native_target_key(&key) else {
            return Err(manifest_err(path, &format!("`struct Native` field '{key}' is not a supported target key like 'linuxX8664Gnu'")));
        };
        let artifact = fields.remove(&key).unwrap();
        let sha = fields
            .remove(&format!("{key}Sha256"))
            .or_else(|| fields.remove(&format!("{key}_sha256")));
        if let Some(sha) = &sha {
            if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(manifest_err(
                    path,
                    &format!("`struct Native` field '{key}Sha256' must be 64 hex characters"),
                ));
            }
        }
        if artifacts
            .insert(
                canonical.clone(),
                (artifact, sha.map(|s| s.to_ascii_lowercase())),
            )
            .is_some()
        {
            return Err(manifest_err(
                path,
                &format!("duplicate native artifact target '{canonical}'"),
            ));
        }
    }
    if let Some(stray) = fields.keys().next() {
        return Err(manifest_err(
            path,
            &format!("`struct Native` field '{stray}' has no matching artifact path"),
        ));
    }
    Ok(NativeSpec {
        module,
        abi,
        capabilities,
        interface,
        artifacts,
    })
}

fn render_runtime(runtime: &RuntimeSettings) -> String {
    let mut out = String::new();
    let mut bool_field = |name: &str, value: Option<bool>| {
        if let Some(v) = value {
            out.push_str(&format!("    {name}: bool = {v};\n"));
        }
    };
    bool_field("vm", runtime.vm);
    bool_field("bytecode", runtime.bytecode);
    bool_field("jit", runtime.jit);
    bool_field("native", runtime.native);
    bool_field("nativeDebug", runtime.native_debug);
    if let Some(n) = runtime.async_workers {
        out.push_str(&format!("    asyncWorkers: int = {n};\n"));
    }
    if let Some(modules) = &runtime.native_modules {
        out.push_str(&format!(
            "    nativeModules: string = \"{}\";\n",
            escape(modules)
        ));
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn render_string_record(values: &BTreeMap<String, String>) -> String {
    if values.is_empty() {
        return "{}".into();
    }
    let mut out = String::from("{\n");
    for (alias, request) in values {
        out.push_str(&format!("        {alias}: \"{}\";\n", escape(request)));
    }
    out.push_str("    }");
    out
}

fn is_valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

fn unsupported(path: &Path) -> PackageError {
    manifest_err(
        path,
        "manifest requires one `var sparConfig: Record = { ... };` binding",
    )
}

fn manifest_err(path: &Path, message: &str) -> PackageError {
    PackageError::Manifest {
        message: format!("{}: {message}", path.display()),
    }
}

fn literal_str(expr: &Expr) -> Option<&str> {
    let Expr::String(s) = expr else {
        return None;
    };
    match s.parts.as_slice() {
        [] => Some(""),
        [StringPart::Literal(text)] => Some(text.as_str()),
        _ => None,
    }
}
