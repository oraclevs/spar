//! `SparManifest.spar` — the project manifest, written in Spar itself.
//!
//! Deliberately restricted to package metadata declarations with literal fields
//! (no interpolation, function calls, or imports). Parsing a
//! manifest never runs the resolver, type checker, or evaluator — it's a
//! plain AST walk over the lexer/parser output, so it's bootstrap-safe
//! and deterministic without needing the rest of the language pipeline.

use std::collections::BTreeMap;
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
    "linuxX8664Gnu", "linuxX8664Musl", "linuxX8664", "linuxAarch64Gnu",
    "linuxAarch64Musl", "linuxAarch64", "macosX8664", "macosAarch64",
    "windowsX8664Msvc", "windowsX8664",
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
        let [TopLevelItem::Var(binding)] = program.items.as_slice() else { return Err(unsupported(path)) };
        if binding.name != "sparConfig" || !(matches!(&binding.ty, SparType::InlineRecord) || matches!(&binding.ty, SparType::Named(name) if name == "Record")) || binding.mutable || binding.exported {
            return Err(manifest_err(path, "manifest requires one `var sparConfig: Record = { ... };` binding"));
        }
        let Some(Expr::Object(items, _)) = binding.value.as_ref() else {
            return Err(manifest_err(path, "sparConfig must be a record literal"));
        };
        let mut fields = record_fields(items, path)?;
        for key in fields.keys() {
            if !crate::package::metadata::MANIFEST_FIELDS.iter().any(|field| field.name == key) {
                if let Some(nearby) = crate::package::metadata::MANIFEST_FIELDS.iter()
                    .filter(|field| crate::resolver::levenshtein(key, field.name) <= 2)
                    .min_by_key(|field| crate::resolver::levenshtein(key, field.name)) {
                    return Err(manifest_err(path, &format!("unknown sparConfig field '{key}'; did you mean '{}'?", nearby.name)));
                }
            }
        }
        let name = take_string(&mut fields, "name", path)?;
        if !is_valid_package_name(&name) {
            return Err(manifest_err(path, &format!("package name '{name}' is invalid")));
        }
        let version_text = take_string(&mut fields, "version", path)?;
        let version = semver::Version::parse(&version_text).map_err(|error| manifest_err(path, &format!("version '{version_text}' is not valid SemVer: {error}")))?;
        let kind_text = take_string(&mut fields, "kind", path)?;
        let kind = match kind_text.as_str() {
            "application" => PackageKind::Application,
            "library" => PackageKind::Library,
            "config" => PackageKind::Config,
            _ => return Err(manifest_err(path, &format!("kind '{kind_text}' is invalid; expected application, library, or config"))),
        };
        let entry = fields.remove("entry").map(|expr| plain_string(&expr, path, "entry").map(PathBuf::from)).transpose()?.unwrap_or_else(|| PathBuf::from(kind.conventional_entry()));
        if entry.is_absolute() || entry.components().any(|part| matches!(part, std::path::Component::ParentDir | std::path::Component::Prefix(_))) {
            return Err(manifest_err(path, "entry must be a relative path within the package"));
        }
        let dependencies = take_string_record(&mut fields, "dependencies", path)?;
        let overrides = take_string_record(&mut fields, "overrides", path)?;
        if dependencies.contains_key(crate::stdlib::STD_PACKAGE_NAME) || overrides.contains_key(crate::stdlib::STD_PACKAGE_NAME) {
            return Err(manifest_err(path, "dependency alias 'std' is reserved"));
        }
        for (alias, request) in dependencies.iter().chain(overrides.iter()) {
            if alias.is_empty() { return Err(manifest_err(path, "dependency alias cannot be empty")); }
            crate::package::source::PackageSource::parse(request).map_err(|error| manifest_err(path, &format!("dependency '{alias}' has an invalid request: {error}")))?;
        }
        for (alias, request) in &overrides {
            if !dependencies.contains_key(alias) || !matches!(crate::package::source::PackageSource::parse(request), Ok(crate::package::source::PackageSource::LocalPath(_))) {
                return Err(manifest_err(path, &format!("override '{alias}' requires a declared dependency and a path: source")));
            }
        }
        let native = fields.remove("native").map(|expr| {
            let Expr::Object(items, _) = expr else { return Err(manifest_err(path, "native must be a record")) };
            let entries = record_fields(&items, path)?;
            let mut strings = BTreeMap::new();
            for (key, value) in entries { strings.insert(key.clone(), plain_string(&value, path, &key)?); }
            native_spec(strings, path)
        }).transpose()?;
        let mut runtime = RuntimeSettings::default();
        if let Some(expr) = fields.remove("runtime") {
            let Expr::Object(items, _) = expr else { return Err(manifest_err(path, "runtime must be a record")) };
            for (key, value) in record_fields(&items, path)? {
                let text = match value {
                    Expr::Literal(crate::ast::Literal::Bool(v)) => v.to_string(),
                    Expr::Literal(crate::ast::Literal::Int(v)) => v.to_string(),
                    _ => plain_string(&value, path, &key)?,
                };
                runtime.set(&key, &text).map_err(|error| manifest_err(path, &error))?;
            }
        }
        if fields.get("env").is_some_and(|value| !matches!(value, Expr::Object(_, _))) {
            return Err(manifest_err(path, "env must be a record"));
        }
        for (key, value) in &fields { validate_config_value(value, path, key, key == "env")?; }
        Ok(Self { name, version, kind, entry, dependencies, overrides, native, runtime, config: fields })
    }

    /// Renders this manifest back to canonical Spar source — the CLI's
    /// `init`/`add`/`remove` write manifests this way rather than
    /// text-patching an existing file, so the result is always a valid,
    /// literal-only manifest regardless of how the file looked before.
    /// This does not preserve comments or formatting a human added by
    /// hand; manifests are tool-managed the same way
    /// `SparLock.spar` is.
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
                out.push_str(&format!(
                    "        interface: \"{}\";\n",
                    escape(interface)
                ));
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
            out.push_str(&runtime.replace(": bool = ", ": ").replace(": int = ", ": ").replace(": string = ", ": "));
            out.push_str("    };\n");
        }

        for (key, value) in &self.config {
            out.push_str(&format!("    {key}: {};\n", crate::formatter::format_expression(value)));
        }

        out.push_str("};\n");

        out
    }

    pub fn write(&self, path: &Path) -> Result<(), PackageError> {
        std::fs::write(path, self.render()).map_err(|e| PackageError::Io {
            message: format!("failed to write {}: {e}", path.display()),
        })
    }

    /// Resolve only the manifest's late `env` values against an explicit
    /// environment lookup. Package installation never calls this method.
    pub fn resolved_env_with(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<BTreeMap<String, crate::evaluator::ConfigValue>, PackageError> {
        let Some(env) = self.config.get("env") else { return Ok(BTreeMap::new()) };
        let Expr::Object(items, _) = env else { return Err(manifest_err(Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE), "env must be a record")) };
        record_fields(items, Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE))?
            .into_iter()
            .map(|(key, value)| {
                resolve_env_value(&value, &lookup)
                    .map(|resolved| (key.clone(), resolved))
                    .map_err(|message| manifest_err(Path::new(crate::package::metadata::PACKAGE_MANIFEST_FILE), &format!("env.{key}: {message}")))
            })
            .collect()
    }
}

fn resolve_env_value(value: &Expr, lookup: &impl Fn(&str) -> Option<String>) -> Result<crate::evaluator::ConfigValue, String> {
    use crate::ast::Literal;
    use crate::evaluator::ConfigValue;
    if let Expr::Call { name, args, .. } = value {
        if name == "getEnvOr" {
            if args.len() != 2 || args[0].param_name != "key" || args[1].param_name != "fallback" {
                return Err("getEnvOr requires named key and fallback arguments".into());
            }
            let key = literal_str(&args[0].value).ok_or("getEnvOr key must be a literal string")?;
            let fallback = resolve_env_value(&args[1].value, lookup)?;
            let Some(text) = lookup(key) else { return Ok(fallback) };
            return match fallback {
                ConfigValue::Int(_) => text.parse::<i64>().map(ConfigValue::Int).map_err(|_| format!("environment variable '{key}' is not a valid int")),
                ConfigValue::Float(_) => text.parse::<f64>().map(ConfigValue::Float).map_err(|_| format!("environment variable '{key}' is not a valid float")),
                ConfigValue::Bool(_) => match text.as_str() { "true" => Ok(ConfigValue::Bool(true)), "false" => Ok(ConfigValue::Bool(false)), _ => Err(format!("environment variable '{key}' is not a valid bool")) },
                ConfigValue::Str(_) => Ok(ConfigValue::Str(text)),
                _ => Err("getEnvOr fallback must be a scalar".into()),
            };
        }
    }
    match value {
        Expr::Literal(Literal::Int(value)) => Ok(ConfigValue::Int(*value)),
        Expr::Literal(Literal::Float(value)) => Ok(ConfigValue::Float(*value)),
        Expr::Literal(Literal::Bool(value)) => Ok(ConfigValue::Bool(*value)),
        Expr::String(_) => literal_str(value).map(|text| ConfigValue::Str(text.to_owned())).ok_or("interpolation is not permitted in env values".into()),
        Expr::Grouped(inner, _) => resolve_env_value(inner, lookup),
        _ => Err("env values must be scalars or getEnvOr calls".into()),
    }
}

fn record_fields(items: &[ObjectItem], path: &Path) -> Result<BTreeMap<String, Expr>, PackageError> {
    let mut values = BTreeMap::new();
    for item in items {
        let ObjectItem::Field(field) = item else { return Err(manifest_err(path, "spreads are not allowed in sparConfig")) };
        let Some(FieldValue::Expr(value)) = &field.value else { return Err(manifest_err(path, &format!("field '{}' needs a value", field.name))) };
        if values.insert(field.name.clone(), value.clone()).is_some() {
            return Err(manifest_err(path, &format!("duplicate field '{}'", field.name)));
        }
    }
    Ok(values)
}

fn plain_string(value: &Expr, path: &Path, field: &str) -> Result<String, PackageError> {
    literal_str(value).map(str::to_owned).ok_or_else(|| manifest_err(path, &format!("field '{field}' must be a literal string")))
}

fn take_string(fields: &mut BTreeMap<String, Expr>, field: &str, path: &Path) -> Result<String, PackageError> {
    let value = fields.remove(field).ok_or_else(|| manifest_err(path, &format!("sparConfig is missing required field '{field}'")))?;
    plain_string(&value, path, field)
}

fn take_string_record(fields: &mut BTreeMap<String, Expr>, field: &str, path: &Path) -> Result<BTreeMap<String, String>, PackageError> {
    let Some(value) = fields.remove(field) else { return Ok(BTreeMap::new()) };
    let Expr::Object(items, _) = value else { return Err(manifest_err(path, &format!("field '{field}' must be a record"))) };
    record_fields(&items, path)?.into_iter().map(|(key, value)| {
        plain_string(&value, path, &format!("{field}.{key}")).map(|text| (key, text))
    }).collect()
}

fn validate_config_value(value: &Expr, path: &Path, field: &str, env: bool) -> Result<(), PackageError> {
    match value {
        Expr::Literal(_) => Ok(()),
        Expr::String(_) if literal_str(value).is_some() => Ok(()),
        Expr::Grouped(inner, _) => validate_config_value(inner, path, field, env),
        Expr::List(items, _) => {
            for item in items { validate_config_value(item, path, field, env)?; }
            Ok(())
        }
        Expr::Object(items, _) => {
            for (key, item) in record_fields(items, path)? { validate_config_value(&item, path, &format!("{field}.{key}"), env)?; }
            Ok(())
        }
        Expr::Call { name, args, .. } if env && name == "getEnvOr" => {
            if args.len() != 2 || args[0].param_name != "key" || args[1].param_name != "fallback" {
                return Err(manifest_err(path, &format!("{field}: getEnvOr requires named key and fallback arguments")));
            }
            plain_string(&args[0].value, path, "getEnvOr.key")?;
            if !matches!(args[1].value, Expr::Literal(_) | Expr::String(_)) {
                return Err(manifest_err(path, &format!("{field}: getEnvOr fallback must be a scalar literal")));
            }
            validate_config_value(&args[1].value, path, field, false)
        }
        _ => Err(manifest_err(path, &format!("field '{field}' must be declarative; calls, references, I/O and interpolation cannot affect project metadata"))),
    }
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
