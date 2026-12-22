#[path = "loader_scope.rs"]
pub(crate) mod scope;

use crate::ast::Program;
use crate::error::SparError;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LoadedImport {
    pub path: String,
    pub exports: HashSet<String>,
    #[serde(default)]
    pub global_types: HashMap<String, crate::ast::SparType>,
    #[serde(default)]
    pub constants: HashMap<String, crate::ConfigValue>,
    /// Full provider constant scope for compile-time calls into exported const functions.
    #[serde(skip)]
    pub(crate) const_values: HashMap<String, crate::ConfigValue>,
    pub functions: HashMap<String, crate::ast::FunctionDecl>,
    #[serde(skip)]
    pub(crate) private_const_functions: Vec<crate::ast::FunctionDecl>,
    #[serde(default)]
    pub overloads: HashMap<String, Vec<crate::ast::FunctionDecl>>,
    #[serde(default)]
    pub function_groups: HashMap<String, crate::ast::FunctionGroupDecl>,
    pub structs: HashMap<String, crate::ast::StructDecl>,
    /// Shape metadata for nominal types visible in an exported signature but
    /// not directly imported by the caller. These names are source scoped.
    #[serde(default)]
    pub hidden_structs: HashMap<String, crate::ast::StructDecl>,
    #[serde(default)]
    pub enums: HashMap<String, crate::ast::EnumDecl>,
    /// Methods implemented for exported structs, keyed by the struct's
    /// spelling in this module. The compiled body stays in this module.
    #[serde(default)]
    pub methods: HashMap<String, Vec<LoadedMethod>>,
    /// Package-resolution scope that applies while evaluating this imported
    /// module. Local modules inherit their caller's scope; package modules
    /// receive a locator scoped to the resolved dependency so their own
    /// `import pkg ...` statements follow that dependency's lockfile edges.
    pub locator: Option<crate::package::ModuleLocator>,
    /// Where `path` actually resolved to on disk — a plain
    /// `base_dir.join(path)` for a filesystem import, or a store
    /// snapshot path for an explicit package import resolved through a
    /// `ModuleLocator`. Evaluation reads this directly instead of
    /// re-deriving it from `path`, so it only ever needs to know how to
    /// resolve an import once.
    pub resolved_path: PathBuf,
    pub module_root: PathBuf,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LoadedMethod {
    pub module_owner: String,
    pub declaration: crate::ast::ImplMethodDecl,
}

pub(crate) fn read_source_with_overlays(
    path: &Path,
    overlays: &HashMap<PathBuf, String>,
) -> std::io::Result<String> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    overlays
        .get(&canonical)
        .cloned()
        .map(Ok)
        .unwrap_or_else(|| crate::stdlib::read_module_source(path))
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResolvedImportSource {
    pub path: PathBuf,
    pub locator: Option<crate::package::ModuleLocator>,
}

#[derive(Clone)]
pub struct ImportLoader {
    base_dir: PathBuf,
    target_triple: Option<String>,
    module_root: PathBuf,
    project_root: Option<PathBuf>,
    locator: Option<crate::package::ModuleLocator>,
    bundled_packages: crate::compiler::BundledPackageRoots,
    source_overlays: std::sync::Arc<HashMap<PathBuf, String>>,
    /// Import the `std/data` functions the program neither declares nor
    /// imports itself (see `CompileOptions::data_prelude`).
    data_prelude: bool,
    /// The command hints tell users to run for package management.
    package_command: String,
}

impl ImportLoader {
    pub fn new(base: &Path) -> Self {
        let base_dir = if base.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            base.to_path_buf()
        };
        let base_dir = base_dir.canonicalize().unwrap_or(base_dir);
        Self {
            target_triple: None,
            module_root: local_module_root(&base_dir),
            project_root: base_dir
                .ancestors()
                .find(|ancestor| {
                    ancestor
                        .join(crate::package::metadata::PACKAGE_MANIFEST_FILE)
                        .is_file()
                })
                .map(Path::to_path_buf),
            base_dir,
            locator: None,
            bundled_packages: crate::compiler::BundledPackageRoots::default(),
            source_overlays: std::sync::Arc::new(HashMap::new()),
            data_prelude: false,
            package_command: "spar".to_string(),
        }
    }

    pub fn with_package_command(mut self, name: String) -> Self {
        self.package_command = name;
        self
    }

    pub fn with_target_triple(mut self, target: Option<String>) -> Self {
        self.target_triple = target;
        self
    }

    pub fn with_data_prelude(mut self, enabled: bool) -> Self {
        self.data_prelude = enabled;
        self
    }

    /// Makes a bare (non-filesystem-looking) import string resolve
    /// through `locator`'s package lock/store instead of failing as a
    /// missing file — chainable so existing `ImportLoader::new(...)`
    /// call sites are unaffected.
    pub fn with_locator(mut self, locator: crate::package::ModuleLocator) -> Self {
        self.locator = Some(locator);
        self
    }

    pub fn with_bundled_packages(
        mut self,
        bundled_packages: crate::compiler::BundledPackageRoots,
    ) -> Self {
        self.bundled_packages = bundled_packages;
        self
    }

    pub fn with_source_overlays(mut self, overlays: HashMap<PathBuf, String>) -> Self {
        self.source_overlays = std::sync::Arc::new(overlays);
        self
    }

    fn read_module_source(&self, path: &Path) -> std::io::Result<String> {
        read_source_with_overlays(path, &self.source_overlays)
    }

    pub fn with_module_root(mut self, root: &Path) -> Self {
        self.module_root = root.to_path_buf();
        self
    }

    /// Resolves one import declaration to a concrete Spar source file and
    /// the package-resolution scope that applies inside that file.
    ///
    /// Package imports use `use pkg ...`; local modules use `use mod ...`.
    /// Local/module imports are resolved relative to `base_dir`, gain a
    /// `.spar` suffix automatically when omitted, and inherit the caller's
    /// package-resolution scope. Package dependencies are never guessed from
    /// a local import; source must opt in with `use pkg ...`.
    pub fn resolve_import(
        &self,
        decl: &crate::ast::ImportDecl,
    ) -> Result<ResolvedImportSource, SparError> {
        if decl.package {
            if let Some(path) = crate::stdlib::resolve_bundled_import(&decl.path) {
                return Ok(ResolvedImportSource {
                    path,
                    locator: self.locator.clone(),
                });
            }
            if decl.path == "std" || decl.path.starts_with("std/") {
                return Err(SparError::ResolveError {
                    message: format!(
                        "cannot resolve bundled standard-library module '{}'",
                        decl.path
                    ),
                    hint: Some("check the std module path; bundled std imports cannot escape the std package".into()),
                    span: decl.span.clone(),
                });
            }
            if let Some(path) = self.bundled_packages.resolve(&decl.path) {
                if !path.is_file() {
                    return Err(SparError::ResolveError {
                        message: format!("cannot resolve bundled package module '{}'", decl.path),
                        hint: Some("check the bundled package module path".into()),
                        span: decl.span.clone(),
                    });
                }
                return Ok(ResolvedImportSource {
                    path,
                    locator: self.locator.clone(),
                });
            }
            if self.bundled_packages.contains_package(&decl.path) {
                return Err(SparError::ResolveError {
                    message: format!("cannot resolve bundled package module '{}'", decl.path),
                    hint: Some(
                        "bundled package imports cannot escape their registered source root".into(),
                    ),
                    span: decl.span.clone(),
                });
            }
            let locator = self
                .locator
                .as_ref()
                .ok_or_else(|| SparError::ResolveError {
                    message: format!(
                        "cannot resolve package import '{}' — no package lock/store is configured",
                        decl.path
                    ),
                    hint: Some(format!(
                        "run `{} install` in a project with SparManifest.spar, then try again",
                        self.package_command
                    )),
                    span: decl.span.clone(),
                })?;
            return locator
                .resolve_import_scoped(&self.base_dir, &decl.path)
                .map(|(path, scoped)| ResolvedImportSource {
                    path,
                    locator: Some(scoped),
                })
                .ok_or_else(|| SparError::ResolveError {
                    message: format!(
                        "cannot resolve package import '{}' — dependency or module was not found",
                        decl.path
                    ),
                    hint: Some(format!(
                        "run `{cmd} add {alias} <source>` to add this dependency, or `{cmd} install` if the lockfile changed",
                        cmd = self.package_command,
                        alias = decl.path.split('/').next().unwrap_or(&decl.path),
                    )),
                    span: decl.span.clone(),
                });
        }

        let raw = if decl.path_or_symbol {
            match self.single_local_target(decl)? {
                SingleLocalTarget::Module(path) | SingleLocalTarget::Missing(path) => path,
                SingleLocalTarget::Symbol(path) => path,
            }
        } else {
            decl.path.clone()
        };
        let path = self.local_path(&raw, &decl.span)?;
        let path = match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let root = self.allowed_root().canonicalize().map_err(|error| {
                    SparError::ResolveError {
                        message: format!("cannot resolve local module root: {error}"),
                        hint: None,
                        span: decl.span.clone(),
                    }
                })?;
                let target = path
                    .canonicalize()
                    .map_err(|error| SparError::ResolveError {
                        message: format!("cannot resolve local module '{}': {error}", decl.path),
                        hint: None,
                        span: decl.span.clone(),
                    })?;
                if !target.starts_with(&root) {
                    return Err(SparError::ResolveError {
                        message: format!("local module '{}' escapes its source directory", raw),
                        hint: None,
                        span: decl.span.clone(),
                    });
                }
                target
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut existing = path.as_path();
                while !existing.exists() {
                    existing = existing.parent().ok_or_else(|| SparError::ResolveError {
                        message: format!("cannot resolve local module '{}'", raw),
                        hint: None,
                        span: decl.span.clone(),
                    })?;
                }
                let root = self.allowed_root().canonicalize().map_err(|error| {
                    SparError::ResolveError {
                        message: format!("cannot resolve local module root: {error}"),
                        hint: None,
                        span: decl.span.clone(),
                    }
                })?;
                if !existing
                    .canonicalize()
                    .is_ok_and(|resolved| resolved.starts_with(root))
                {
                    return Err(SparError::ResolveError {
                        message: format!("local module '{}' escapes its source directory", raw),
                        hint: None,
                        span: decl.span.clone(),
                    });
                }
                path
            }
            Err(error) => {
                return Err(SparError::ResolveError {
                    message: format!("cannot inspect local module '{}': {error}", decl.path),
                    hint: None,
                    span: decl.span.clone(),
                })
            }
        };
        Ok(ResolvedImportSource {
            path,
            locator: self.locator.clone(),
        })
    }

    fn single_local_target(
        &self,
        decl: &crate::ast::ImportDecl,
    ) -> Result<SingleLocalTarget, SparError> {
        let crate::ast::ImportKind::Selective(items) = &decl.kind else {
            unreachable!()
        };
        let requested = format!("{}/{}", decl.path, items[0].name);
        let module = self.local_path(&requested, &decl.span)?;
        let symbol_file = self.local_path(&decl.path, &decl.span)?;
        let module_exists = std::fs::symlink_metadata(&module).is_ok();
        let symbol_exists = std::fs::symlink_metadata(&symbol_file).is_ok();
        match (module_exists, symbol_exists) {
            (true, true) => Err(SparError::ResolveError {
                message: format!("ambiguous local import '{}': both {} and {} exist", requested.replace('/', "::"), module.display(), symbol_file.display()),
                hint: Some(format!("use `use mod {} as {};` for the module, or `use mod {}::{{{} }};` for the symbol", requested.replace('/', "::"), items[0].name, decl.path.replace('/', "::"), items[0].name)),
                span: decl.span.clone(),
            }),
            (true, false) => Ok(SingleLocalTarget::Module(requested)),
            (false, true) => Ok(SingleLocalTarget::Symbol(decl.path.clone())),
            (false, false) => Ok(SingleLocalTarget::Missing(requested)),
        }
    }

    /// Resolve the ungrouped local path/symbol ambiguity once for compiler
    /// expansion and editor navigation. Grouped imports remain selective.
    pub fn normalize_import(
        &self,
        decl: &crate::ast::ImportDecl,
    ) -> Result<crate::ast::ImportDecl, SparError> {
        if !decl.path_or_symbol {
            return Ok(decl.clone());
        }
        match self.single_local_target(decl)? {
            SingleLocalTarget::Module(path) => {
                let mut module = decl.clone();
                module.path = path;
                module.path_or_symbol = false;
                module.kind = crate::ast::ImportKind::Bare(None);
                Ok(module)
            }
            SingleLocalTarget::Symbol(_) => Ok(decl.clone()),
            SingleLocalTarget::Missing(path) => Err(SparError::ResolveError {
                message: format!(
                    "cannot find local module '{}' (expected {})",
                    path.replace('/', "::"),
                    self.local_path(&path, &decl.span)?.display()
                ),
                hint: None,
                span: decl.span.clone(),
            }),
        }
    }

    fn allowed_root(&self) -> &Path {
        self.project_root.as_deref().unwrap_or(&self.module_root)
    }

    fn local_path(&self, raw: &str, span: &crate::error::Span) -> Result<PathBuf, SparError> {
        if Path::new(raw).components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        }) {
            return Err(SparError::ResolveError {
                message: format!("local module '{}' escapes its project root", raw),
                hint: None,
                span: span.clone(),
            });
        }
        let (mut base, relative) = if let Some(rest) = raw.strip_prefix("app/") {
            let root = self
                .project_root
                .as_ref()
                .ok_or_else(|| SparError::ResolveError {
                    message: "`use mod app::...` requires a SparManifest.spar project".into(),
                    hint: None,
                    span: span.clone(),
                })?;
            (root.clone(), rest)
        } else if let Some(rest) = raw.strip_prefix("self/") {
            (self.base_dir.clone(), rest)
        } else if raw.starts_with("super/") {
            let mut rest = raw;
            let mut base = self.base_dir.clone();
            while let Some(next) = rest.strip_prefix("super/") {
                base = base
                    .parent()
                    .ok_or_else(|| SparError::ResolveError {
                        message: "`super` escapes the project root".into(),
                        hint: None,
                        span: span.clone(),
                    })?
                    .to_path_buf();
                rest = next;
            }
            (base, rest)
        } else {
            (self.module_root.clone(), raw)
        };
        if relative.is_empty()
            || relative
                .split('/')
                .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err(SparError::ResolveError {
                message: format!("invalid local module path '{}'", raw),
                hint: None,
                span: span.clone(),
            });
        }
        base = local_module_path(&base, relative);
        if !base.starts_with(self.allowed_root()) {
            return Err(SparError::ResolveError {
                message: format!("local module '{}' escapes its project root", raw),
                hint: None,
                span: span.clone(),
            });
        }
        Ok(base)
    }
}

enum SingleLocalTarget {
    Module(String),
    Symbol(String),
    Missing(String),
}

pub(crate) fn local_module_root(base: &Path) -> PathBuf {
    for ancestor in base.ancestors() {
        let manifest_path = ancestor.join(crate::package::metadata::PACKAGE_MANIFEST_FILE);
        if manifest_path.is_file() {
            if let Ok(source) = std::fs::read_to_string(&manifest_path) {
                if let Ok(manifest) =
                    crate::package::PackageManifest::parse(&source, &manifest_path)
                {
                    return ancestor.join(manifest.entry.parent().unwrap_or_else(|| Path::new("")));
                }
            }
            return ancestor.join("src");
        }
    }
    base.to_path_buf()
}

fn local_module_path(base_dir: &Path, raw: &str) -> PathBuf {
    let mut path = base_dir.join(raw);
    // Source module names always address a `.spar` file; a same-named
    // extensionless file cannot change resolution based on filesystem state.
    if path.extension().is_none() {
        path.set_extension("spar");
    }
    path
}

/// Splice selective import targets into `program`'s own top-level items,
/// in place, before resolve/typecheck ever run. `use mod path as alias;`
/// and `use mod path;` pass through untouched — they're still
/// handled by `collect_imports` / `validate_schema_imports`.
pub fn expand_imports(
    program: &mut Program,
    loader: &mut ImportLoader,
) -> Result<(), Vec<SparError>> {
    // The memo belongs to the outermost call only: files can change between compiles.
    let outermost = IMPORT_DEPTH.with(|depth| {
        depth.set(depth.get() + 1);
        depth.get() == 1
    });
    if outermost {
        IMPORT_MEMO.with(|memo| memo.borrow_mut().clear());
    }
    let result = expand_imports_inner(program, loader);
    IMPORT_DEPTH.with(|depth| depth.set(depth.get() - 1));
    if outermost {
        IMPORT_MEMO.with(|memo| memo.borrow_mut().clear());
    }
    result
}

pub fn expand_namespace_tasks(
    program: &mut Program,
    loader: &ImportLoader,
) -> Result<(), Vec<SparError>> {
    use crate::ast::{ImportItem, ImportKind, TopLevelItem};

    let requested = program
        .items
        .iter()
        .filter_map(|item| {
            let TopLevelItem::Task(task) = item else {
                return None;
            };
            Some(task.depends_on.iter().filter_map(|dependency| {
                let (alias, name) = dependency.name.split_once("::")?;
                Some((alias.to_string(), name.to_string(), dependency.span.clone()))
            }))
        })
        .flatten()
        .collect::<Vec<_>>();
    let mut declared: HashSet<String> = program
        .items
        .iter()
        .filter_map(top_level_name)
        .map(str::to_string)
        .collect();
    let mut errors = Vec::new();
    for (alias, name, span) in requested {
        let qualified = format!("{alias}::{name}");
        if declared.contains(&qualified) {
            continue;
        }
        let import = program.items.iter().find_map(|item| {
            let TopLevelItem::Import(decl) = item else {
                return None;
            };
            let import_alias = match &decl.kind {
                ImportKind::Aliased(value) | ImportKind::Bare(value) => {
                    value.clone().unwrap_or_else(|| {
                        decl.path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&decl.path)
                            .trim_end_matches(".spar")
                            .to_string()
                    })
                }
                _ => return None,
            };
            (import_alias == alias).then_some(decl)
        });
        let Some(import) = import else {
            continue;
        };
        let import = match loader.normalize_import(import) {
            Ok(import) => import,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let item = ImportItem {
            name,
            name_span: span.clone(),
            alias: Some(qualified),
            span,
        };
        match splice_selective(&import, &[item], false, false, loader) {
            Ok(items) => {
                for mut item in items {
                    if let TopLevelItem::Task(task) = &mut item {
                        task.private =
                            Some(crate::ast::Expr::Literal(crate::ast::Literal::Bool(true)));
                    }
                    if let Some(name) = top_level_name(&item) {
                        if !declared.insert(name.to_string()) {
                            if name.starts_with("SparModule") || name.starts_with("sparModule") {
                                continue;
                            }
                            errors.push(SparError::ResolveError {
                            message: format!("imported task '{name}' collides with a declaration already in scope"),
                            hint: None, span: top_level_span(&item).unwrap_or_else(crate::Span::dummy),
                        });
                            continue;
                        }
                    }
                    program.items.push(item);
                }
            }
            Err(mut found) => errors.append(&mut found),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn expand_imports_inner(
    program: &mut Program,
    loader: &mut ImportLoader,
) -> Result<(), Vec<SparError>> {
    use crate::ast::{ImportKind, TopLevelItem};

    let mut errors: Vec<SparError> = Vec::new();
    let mut declared: HashSet<String> = program
        .items
        .iter()
        .filter_map(top_level_name)
        .map(|s| s.to_string())
        .collect();
    let mut function_origins: HashMap<String, PathBuf> = HashMap::new();
    let mut imported_function_decls: HashSet<(String, PathBuf, usize, usize)> = HashSet::new();

    if loader.data_prelude {
        add_data_prelude(program, &declared);
    }

    let old_items = std::mem::take(&mut program.items);
    let mut new_items: Vec<TopLevelItem> = Vec::with_capacity(old_items.len());
    let mut imported_helpers = HashSet::new();
    let mut imported_type_origins: HashMap<String, (PathBuf, String)> = HashMap::new();

    for item in old_items {
        let TopLevelItem::Import(decl) = &item else {
            new_items.push(item);
            continue;
        };
        let decl = decl.clone();

        let decl = match loader.normalize_import(&decl) {
            Ok(decl) => decl,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        if matches!(decl.kind, ImportKind::Bare(_)) {
            new_items.push(TopLevelItem::Import(decl));
            continue;
        }
        let spliced = match &decl.kind {
            ImportKind::Aliased(_) | ImportKind::Bare(_) | ImportKind::Schema => {
                new_items.push(item);
                continue;
            }
            ImportKind::Selective(requested) => {
                splice_selective(&decl, requested, false, false, loader)
            }
            ImportKind::TypeSelective(requested) => {
                splice_selective(&decl, requested, true, false, loader)
            }
            ImportKind::Wildcard => splice_selective(&decl, &[], false, true, loader),
        };

        match spliced {
            Ok(items) => {
                for it in items {
                    if let Some(name) = top_level_name(&it) {
                        if let TopLevelItem::Function(function) = &it {
                            if let Some(source) = crate::source_map::lookup(function.name_span.file)
                            {
                                let identity = (
                                    name.to_string(),
                                    PathBuf::from(source.path),
                                    function.name_span.start,
                                    function.name_span.end,
                                );
                                if !imported_function_decls.insert(identity) {
                                    continue;
                                }
                            }
                        }
                        let origin = match &it {
                            TopLevelItem::Struct(decl) => decl.origin.as_ref(),
                            TopLevelItem::Enum(decl) => decl.origin.as_ref(),
                            _ => None,
                        };
                        if origin
                            .is_some_and(|origin| imported_type_origins.get(name) == Some(origin))
                        {
                            continue;
                        }
                        if (name.starts_with("sparModule") || name.starts_with("SparModule"))
                            && imported_helpers.contains(name)
                        {
                            continue;
                        }
                        let function_origin = match &it {
                            TopLevelItem::Function(function) => {
                                crate::source_map::lookup(function.name_span.file)
                                    .map(|source| PathBuf::from(source.path))
                            }
                            _ => None,
                        };
                        if !declared.insert(name.to_string())
                            && function_origin
                                .as_ref()
                                .is_none_or(|origin| function_origins.get(name) != Some(origin))
                        {
                            let span = top_level_span(&it).unwrap_or_else(|| decl.span.clone());
                            errors.push(SparError::ResolveError {
                                message: format!(
                                    "'{}' brought in from '{}' collides with a declaration already in scope",
                                    name, decl.path
                                ),
                                hint: None,
                                span,
                            });
                            continue;
                        }
                        if let Some(origin) = function_origin {
                            function_origins.insert(name.to_string(), origin);
                        }
                        if name.starts_with("sparModule") || name.starts_with("SparModule") {
                            imported_helpers.insert(name.to_string());
                        }
                        if let Some(origin) = origin {
                            imported_type_origins.insert(name.to_string(), origin.clone());
                        }
                    }
                    new_items.push(it);
                }
            }
            Err(es) => errors.extend(es),
        }
    }

    // A declaration reached through multiple selective-import paths has one
    // nominal identity. Prefer a directly visible spelling over hidden names.
    let mut canonical_types: HashMap<(PathBuf, String), String> = HashMap::new();
    for item in &new_items {
        let (name, origin) = match item {
            TopLevelItem::Struct(decl) => (&decl.name, &decl.origin),
            TopLevelItem::Enum(decl) => (&decl.name, &decl.origin),
            _ => continue,
        };
        if let Some(origin) = origin {
            canonical_types
                .entry(origin.clone())
                .and_modify(|current| {
                    if current.starts_with("SparModule") && !name.starts_with("SparModule") {
                        *current = name.clone();
                    }
                })
                .or_insert_with(|| name.clone());
        }
    }
    let mut type_aliases = HashMap::new();
    for item in &new_items {
        let (name, origin) = match item {
            TopLevelItem::Struct(decl) => (&decl.name, &decl.origin),
            TopLevelItem::Enum(decl) => (&decl.name, &decl.origin),
            _ => continue,
        };
        if let Some(canonical) = origin.as_ref().and_then(|key| canonical_types.get(key)) {
            if name != canonical {
                type_aliases.insert(name.clone(), canonical.clone());
            }
        }
    }
    new_items.retain(|item| match item {
        TopLevelItem::Struct(decl) => !type_aliases.contains_key(&decl.name),
        TopLevelItem::Enum(decl) => !type_aliases.contains_key(&decl.name),
        _ => true,
    });
    for item in &mut new_items {
        scope::remap_references(item, &type_aliases);
    }
    // Repeated routes to the same source method are not new declarations.
    // Keep distinct source locations so genuine duplicate methods still fail.
    let mut imported_methods = HashSet::new();
    for item in &mut new_items {
        if let TopLevelItem::Impl(implementation) = item {
            if let Some(origin) = &implementation.origin {
                let owner = implementation.target.clone();
                implementation.methods.retain(|method| {
                    imported_methods.insert((
                        origin.clone(),
                        format!("{owner:?}"),
                        method.function.name.clone(),
                        method.function.span.start,
                        method.function.span.end,
                    ))
                });
            }
        }
    }

    // Retain unambiguous transitive type spellings for existing callers while
    // keeping the actual dependency declarations scoped to their source module.
    let mut implicit_types: HashMap<String, Option<String>> = HashMap::new();
    for item in &new_items {
        if matches!(item, TopLevelItem::Struct(decl) if decl.origin_private) {
            continue;
        }
        let (name, origin) = match item {
            TopLevelItem::Struct(decl) => (&decl.name, &decl.origin),
            TopLevelItem::Enum(decl) => (&decl.name, &decl.origin),
            _ => continue,
        };
        let Some((_, original)) = origin else {
            continue;
        };
        if !name.starts_with("SparModule") || declared.contains(original) {
            continue;
        }
        implicit_types
            .entry(original.clone())
            .and_modify(|existing| {
                if existing.as_ref() != Some(name) {
                    *existing = None;
                }
            })
            .or_insert_with(|| Some(name.clone()));
    }
    let implicit_types = implicit_types
        .into_iter()
        .filter_map(|(original, name)| name.map(|name| (original, name)))
        .collect();
    for item in &mut new_items {
        scope::remap_references(item, &implicit_types);
    }
    program.items = new_items;
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Prepends `use pkg std::data::{ ... };` for every `std/data`
/// function the program does not already declare or import. The program's own
/// names always win, wherever they appear, so a later `var count` at an
/// interactive prompt never collides with the prelude.
fn add_data_prelude(program: &mut Program, declared: &HashSet<String>) {
    use crate::ast::{ImportDecl, ImportItem, ImportKind, TopLevelItem};

    let mut taken = declared.clone();
    for item in &program.items {
        match item {
            TopLevelItem::Enum(decl) => {
                taken.insert(decl.name.clone());
            }
            TopLevelItem::FunctionGroup(decl) => {
                taken.insert(decl.name.clone());
            }
            TopLevelItem::Import(ImportDecl {
                kind: ImportKind::Selective(requested) | ImportKind::TypeSelective(requested),
                ..
            }) => {
                for item in requested {
                    taken.insert(item.alias.clone().unwrap_or_else(|| item.name.clone()));
                }
            }
            _ => {}
        }
    }

    let requested = crate::stdlib::DATA_FUNCTIONS
        .iter()
        .filter(|name| !taken.contains(**name))
        .map(|name| ImportItem {
            name: (*name).to_string(),
            name_span: crate::error::Span::dummy(),
            alias: None,
            span: crate::error::Span::dummy(),
        })
        .collect::<Vec<_>>();
    if requested.is_empty() {
        return;
    }
    program.items.insert(
        0,
        TopLevelItem::Import(ImportDecl {
            path: "std/data".to_string(),
            package: true,
            path_or_symbol: false,
            kind: ImportKind::Selective(requested),
            span: crate::error::Span::dummy(),
        }),
    );
}

fn top_level_name(item: &crate::ast::TopLevelItem) -> Option<&str> {
    use crate::ast::TopLevelItem;
    match item {
        TopLevelItem::Var(v) => Some(&v.name),
        TopLevelItem::Struct(s) => Some(s.name.as_str()),
        TopLevelItem::Trait(t) => Some(t.name.as_str()),
        TopLevelItem::Function(f) => Some(&f.name),
        TopLevelItem::Type(t) => Some(&t.name),
        TopLevelItem::Enum(e) => Some(&e.name),
        TopLevelItem::Task(t) => Some(&t.name),
        _ => None,
    }
}

fn top_level_span(item: &crate::ast::TopLevelItem) -> Option<crate::error::Span> {
    use crate::ast::TopLevelItem;
    match item {
        TopLevelItem::Var(v) => Some(v.span.clone()),
        TopLevelItem::Struct(s) => Some(s.span.clone()),
        TopLevelItem::Trait(t) => Some(t.span.clone()),
        TopLevelItem::Function(f) => Some(f.span.clone()),
        TopLevelItem::Type(t) => Some(t.span.clone()),
        TopLevelItem::Enum(e) => Some(e.span.clone()),
        TopLevelItem::Task(t) => Some(t.span.clone()),
        _ => None,
    }
}

/// Reset a selectively-imported item's visibility so it behaves as an
/// internal local declaration in the importing file — not schema-validated,
/// not emitted, not part of the importing file's own export surface.
/// Root-cause fix for: splicing preserved `exported`/`private` verbatim
/// from the source file, so an `export struct Colors {...}` pulled in via
/// `import { Colors } from "...";` was indistinguishable from a section the
/// importing file declared and exported itself, and got flagged by schema
/// Rule 2 as "not declared in any imported schema."
fn localize_visibility(item: crate::ast::TopLevelItem) -> crate::ast::TopLevelItem {
    use crate::ast::TopLevelItem;
    match item {
        TopLevelItem::Var(mut v) => {
            v.exported = false;
            TopLevelItem::Var(v)
        }
        TopLevelItem::Struct(mut s) => {
            s.exported = false;
            s.private = true;
            TopLevelItem::Struct(s)
        }
        TopLevelItem::Trait(mut t) => {
            t.exported = false;
            TopLevelItem::Trait(t)
        }
        TopLevelItem::Function(mut f) => {
            f.is_private = true;
            TopLevelItem::Function(f)
        }
        TopLevelItem::Type(mut t) => {
            t.exported = false;
            TopLevelItem::Type(t)
        }
        TopLevelItem::Enum(mut e) => {
            e.exported = false;
            TopLevelItem::Enum(e)
        }
        TopLevelItem::Task(mut t) => {
            t.exported = false;
            TopLevelItem::Task(t)
        }
        TopLevelItem::FunctionGroup(mut g) => {
            g.is_private = true;
            TopLevelItem::FunctionGroup(g)
        }
        other => other,
    }
}

/// Point a selectively-imported item's top-level span at the importing
/// declaration. Source-tagged variable spans retain their origin so naming
/// warnings and other diagnostics can name the file that declared them.
/// Nested spans are already left at their source locations.
fn retag_top_level_span(
    item: crate::ast::TopLevelItem,
    span: &crate::error::Span,
) -> crate::ast::TopLevelItem {
    use crate::ast::TopLevelItem;
    match item {
        TopLevelItem::Var(mut v) => {
            if v.span.file == 0 {
                v.span = span.clone();
            }
            TopLevelItem::Var(v)
        }
        TopLevelItem::Struct(mut s) => {
            s.span = span.clone();
            TopLevelItem::Struct(s)
        }
        TopLevelItem::Trait(mut t) => {
            t.span = span.clone();
            t.name_span = span.clone();
            TopLevelItem::Trait(t)
        }
        TopLevelItem::Function(mut f) => {
            f.span = span.clone();
            TopLevelItem::Function(f)
        }
        TopLevelItem::Type(mut t) => {
            t.span = span.clone();
            t.name_span = span.clone();
            TopLevelItem::Type(t)
        }
        TopLevelItem::Enum(mut e) => {
            e.span = span.clone();
            e.name_span = span.clone();
            TopLevelItem::Enum(e)
        }
        TopLevelItem::Task(mut t) => {
            t.span = span.clone();
            t.name_span = span.clone();
            TopLevelItem::Task(t)
        }
        TopLevelItem::FunctionGroup(mut g) => {
            g.span = span.clone();
            g.name_span = span.clone();
            TopLevelItem::FunctionGroup(g)
        }
        other => other,
    }
}

fn rename_top_level_item(
    item: crate::ast::TopLevelItem,
    new_name: &str,
) -> crate::ast::TopLevelItem {
    use crate::ast::TopLevelItem;
    match item {
        TopLevelItem::Var(mut v) => {
            v.name = new_name.to_string();
            TopLevelItem::Var(v)
        }
        TopLevelItem::Struct(mut s) => {
            s.name = new_name.to_string();
            TopLevelItem::Struct(s)
        }
        TopLevelItem::Trait(mut t) => {
            t.name = new_name.to_string();
            TopLevelItem::Trait(t)
        }
        TopLevelItem::Function(mut f) => {
            f.name = new_name.to_string();
            TopLevelItem::Function(f)
        }
        TopLevelItem::Type(mut t) => {
            t.name = new_name.to_string();
            TopLevelItem::Type(t)
        }
        TopLevelItem::Enum(mut e) => {
            e.name = new_name.to_string();
            TopLevelItem::Enum(e)
        }
        TopLevelItem::Task(mut t) => {
            t.name = new_name.to_string();
            TopLevelItem::Task(t)
        }
        TopLevelItem::FunctionGroup(mut g) => {
            g.name = new_name.to_string();
            TopLevelItem::FunctionGroup(g)
        }
        other => other,
    }
}

fn impl_target_name(implementation: &crate::ast::ImplDecl) -> Option<&str> {
    match &implementation.target {
        crate::ast::SparType::Named(name) => Some(name.as_str()),
        crate::ast::SparType::Applied { name, .. } => Some(name.as_str()),
        _ => None,
    }
}

pub(crate) fn rename_spar_type(ty: &mut crate::ast::SparType, from: &str, to: &str) {
    use crate::ast::SparType;
    match ty {
        SparType::Named(name) if name == from => *name = to.to_string(),
        SparType::Applied { name, arguments } => {
            if name == from {
                *name = to.to_string();
            }
            for argument in arguments {
                rename_spar_type(argument, from, to);
            }
        }
        SparType::List(inner) => rename_spar_type(inner, from, to),
        SparType::FixedList { element, .. } => rename_spar_type(element, from, to),
        SparType::Tuple(items) => {
            for item in items {
                rename_spar_type(item, from, to);
            }
        }
        SparType::Union(items) => {
            for item in items {
                rename_spar_type(item, from, to);
            }
        }
        SparType::Function {
            params,
            return_type,
        } => {
            for param in params {
                rename_spar_type(&mut param.ty, from, to);
            }
            rename_spar_type(return_type, from, to);
        }
        _ => {}
    }
}

fn retarget_impl(
    mut implementation: crate::ast::ImplDecl,
    from: &str,
    to: &str,
) -> crate::ast::ImplDecl {
    rename_spar_type(&mut implementation.target, from, to);
    for method in &mut implementation.methods {
        for parameter in &mut method.function.params {
            rename_spar_type(&mut parameter.ty, from, to);
        }
        rename_spar_type(&mut method.function.ret, from, to);
    }
    implementation
}

fn splice_selective(
    decl: &crate::ast::ImportDecl,
    requested: &[crate::ast::ImportItem],
    types_only: bool,
    wildcard: bool,
    loader: &ImportLoader,
) -> Result<Vec<crate::ast::TopLevelItem>, Vec<SparError>> {
    use crate::ast::TopLevelItem;

    let resolved = loader.resolve_import(decl).map_err(|error| vec![error])?;
    let full_path = resolved.path.clone();
    if !crate::stdlib::module_source_exists(&full_path) {
        return Err(vec![SparError::ResolveError {
            message: format!(
                "cannot find import file '{}' — file does not exist",
                decl.path
            ),
            hint: Some("check the file path and ensure it is relative to the current file".into()),
            span: decl.span.clone(),
        }]);
    }

    let canonical = full_path
        .canonicalize()
        .unwrap_or_else(|_| full_path.clone());
    // Every module is read, parsed and expanded once per compile: a shared dependency (the SDK imported by
    // every file of every package) used to be re-parsed and re-expanded for each importer.
    let memoized = IMPORT_MEMO.with(|memo| memo.borrow().get(&canonical).cloned());
    let mut imported_program = match memoized {
        Some(program) => program,
        None => {
            let src = loader.read_module_source(&full_path).map_err(|e| {
                vec![SparError::ResolveError {
                    message: format!("cannot read import file '{}': {}", decl.path, e),
                    hint: None,
                    span: decl.span.clone(),
                }]
            })?;

            let file_id = crate::source_map::register(&full_path.display().to_string(), &src);
            let tokens = crate::lexer::Lexer::new(&src)
                .tokenize_file(file_id)
                .map_err(|e| {
                    vec![SparError::ResolveError {
                        message: format!("import file '{}' has a lex error: {}", decl.path, e),
                        hint: None,
                        span: decl.span.clone(),
                    }]
                })?;

            let mut imported_program = crate::parser::Parser::new(tokens).parse().map_err(|e| {
                vec![SparError::ResolveError {
                    message: format!("import file '{}' has a parse error: {}", decl.path, e),
                    hint: None,
                    span: decl.span.clone(),
                }]
            })?;
            crate::attributes::filter_cfg(&mut imported_program, loader.target_triple.as_deref())?;

            if crate::stdlib::is_bundled_std_path(&full_path) {
                mark_program_trusted_native(&mut imported_program);
            }

            // The imported module's own imports (resolved from *its* directory and
            // package scope) must be visible to the functions we splice, so expand
            // them inside the module first. They land as private items that the
            // dependency closure below can pull in on demand. A failure here is left
            // for the ordinary resolver to report against the unresolved call.
            let module_dir = full_path.parent().unwrap_or_else(|| Path::new("."));
            let mut module_loader = ImportLoader::new(module_dir)
                .with_target_triple(loader.target_triple.clone())
                .with_bundled_packages(loader.bundled_packages.clone())
                .with_package_command(loader.package_command.clone());
            module_loader.source_overlays = loader.source_overlays.clone();
            if !decl.package {
                module_loader.module_root = loader.module_root.clone();
            }
            if let Some(locator) = &resolved.locator {
                module_loader = module_loader.with_locator(locator.clone());
            }
            let already_expanding = SPLICE_STACK.with(|stack| stack.borrow().contains(&canonical));
            if !already_expanding {
                SPLICE_STACK.with(|stack| stack.borrow_mut().push(canonical.clone()));
                let _ = expand_imports_inner(&mut imported_program, &mut module_loader);
                let namespace_result =
                    expand_namespace_tasks(&mut imported_program, &module_loader);
                SPLICE_STACK.with(|stack| {
                    stack.borrow_mut().pop();
                });
                namespace_result?;
            }
            if !already_expanding {
                IMPORT_MEMO.with(|memo| {
                    memo.borrow_mut()
                        .insert(canonical.clone(), imported_program.clone())
                });
            }
            imported_program
        }
    };

    let wildcard_items = if wildcard {
        let mut seen = HashSet::new();
        imported_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Var(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::Struct(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::Trait(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::Function(decl) if !decl.is_private => Some(decl.name.as_str()),
                TopLevelItem::Type(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::Enum(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::Task(decl) if decl.exported => Some(decl.name.as_str()),
                TopLevelItem::FunctionGroup(decl) if !decl.is_private => Some(decl.name.as_str()),
                _ => None,
            })
            .map(|name| crate::ast::ImportItem {
                name: name.to_string(),
                name_span: decl.span.clone(),
                alias: None,
                span: decl.span.clone(),
            })
            .filter(|item| seen.insert(item.name.clone()))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let requested = if wildcard { &wildcard_items } else { requested };
    scope::isolate(&mut imported_program, requested, &canonical, decl.package);
    let mut available: Vec<(&str, &TopLevelItem)> = imported_program
        .items
        .iter()
        .filter_map(|it| match it {
            TopLevelItem::Var(v) if v.exported => Some((v.name.as_str(), it)),
            TopLevelItem::Struct(s) if s.exported => Some((s.name.as_str(), it)),
            TopLevelItem::Trait(t) if t.exported => Some((t.name.as_str(), it)),
            TopLevelItem::Function(f) if !f.is_private => Some((f.name.as_str(), it)),
            TopLevelItem::Type(t) if t.exported => Some((t.name.as_str(), it)),
            TopLevelItem::Enum(e) if e.exported => Some((e.name.as_str(), it)),
            TopLevelItem::Task(t) if t.exported => Some((t.name.as_str(), it)),
            TopLevelItem::FunctionGroup(g) if !g.is_private => Some((g.name.as_str(), it)),
            _ => None,
        })
        .collect();

    let mut errors = Vec::new();
    let mut spliced = Vec::new();

    for req in requested {
        match available.iter().find(|(n, _)| *n == req.name) {
            None => {
                let candidates = available.iter().map(|(n, _)| *n);
                let hint = crate::resolver::suggest(&req.name, candidates);
                errors.push(SparError::ResolveError {
                    message: format!("'{}' is not exported by '{}'", req.name, decl.path),
                    hint,
                    span: req.name_span.clone(),
                });
            }
            Some((_, item)) => {
                if types_only
                    && !matches!(
                        item,
                        TopLevelItem::Struct(_) | TopLevelItem::Type(_) | TopLevelItem::Enum(_)
                    )
                {
                    errors.push(SparError::ResolveError {
                        message: format!(
                            "'{}' is not a type or enum — `import type {{...}}` can only bring in \
                             `type` or `enum` declarations",
                            req.name
                        ),
                        hint: None,
                        span: req.name_span.clone(),
                    });
                    continue;
                }
                let final_name = req.alias.clone().unwrap_or_else(|| req.name.clone());
                let renamed = rename_top_level_item((*item).clone(), &final_name);
                let localized = localize_visibility(renamed);
                // Each item gets its OWN span (not the whole import line) —
                // so `import { A, B }` positions A's and B's tokens/errors
                // at their own names in the brace list, not both at one spot.
                spliced.push(retag_top_level_span(localized, &req.span));
                if matches!(item, TopLevelItem::Function(_)) {
                    for (_, overload) in available
                        .iter()
                        .filter(|(name, _)| *name == req.name)
                        .skip(1)
                    {
                        let renamed = rename_top_level_item((*overload).clone(), &final_name);
                        spliced.push(retag_top_level_span(
                            localize_visibility(renamed),
                            &req.span,
                        ));
                    }
                }
                if matches!(item, TopLevelItem::Struct(_)) {
                    for implementation in imported_program.items.iter().filter_map(|candidate| {
                        let TopLevelItem::Impl(implementation) = candidate else {
                            return None;
                        };
                        (impl_target_name(implementation) == Some(req.name.as_str()))
                            .then_some(implementation)
                    }) {
                        let implementation =
                            retarget_impl(implementation.clone(), &req.name, &final_name);
                        spliced.push(TopLevelItem::Impl(implementation));
                    }
                }
            }
        }
    }

    // Private dependency shapes remain internal under their module-derived name.
    // They are added only after explicit import requests have passed visibility checks.
    for item in &imported_program.items {
        let name = match item {
            TopLevelItem::Struct(decl) => &decl.name,
            TopLevelItem::Type(decl) => &decl.name,
            TopLevelItem::Enum(decl) => &decl.name,
            TopLevelItem::Trait(decl) => &decl.name,
            _ => continue,
        };
        if name.starts_with("SparModule")
            && !available.iter().any(|(existing, _)| *existing == name)
        {
            available.push((name, item));
        }
    }

    // Transitively pull in any type referenced by a spliced type's own
    // fields (e.g. `packages: Option<Libs>;` inside `FlutterType`) that the caller
    // didn't name explicitly. Without this, splicing only the exactly
    // requested items leaves `Libs` undeclared in the importing file even
    // though it was never meant to be a user-facing import target — it's
    // load-bearing structure of `FlutterType`, not something the caller
    // should have to know about. Pulled-in types keep their original name
    // (never aliased) and are localized like any other spliced item; the
    // loop is index-based over a growing `spliced`, so a dependency that
    // itself references further types is picked up on a later pass.
    let mut pulled: HashSet<String> = requested.iter().map(|r| r.name.clone()).collect();
    let mut i = 0;
    while i < spliced.len() {
        match &spliced[i] {
            TopLevelItem::Type(t) => {
                let mut refs = Vec::new();
                collect_named_type_refs(&t.fields, &mut refs);
                if let Some(alias) = &t.alias {
                    collect_spar_type_refs(alias, &mut refs);
                }
                let parent_name = t.name.clone();
                for name in refs {
                    pull_dependency(
                        &name,
                        &parent_name,
                        "field",
                        "type",
                        &available,
                        &mut pulled,
                        &mut spliced,
                        &mut errors,
                        decl,
                        |item| {
                            matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                        },
                    );
                }
            }
            TopLevelItem::Function(function) => {
                let parent_name = function.name.clone();
                let mut type_refs = Vec::new();
                for parameter in &function.params {
                    collect_spar_type_refs(&parameter.ty, &mut type_refs);
                }
                collect_spar_type_refs(&function.ret, &mut type_refs);
                let mut called = HashSet::new();
                collect_calls_in_statements(&function.body.stmts, &mut called);
                for name in type_refs {
                    if !available.iter().any(|(candidate, item)| {
                        *candidate == name
                            && matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                    }) {
                        continue;
                    }
                    pull_dependency(
                        &name,
                        &parent_name,
                        "signature",
                        "type",
                        &available,
                        &mut pulled,
                        &mut spliced,
                        &mut errors,
                        decl,
                        |item| {
                            matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                        },
                    );
                }
                // Functions the spliced body calls travel with it, whether
                // they are private helpers of the module or came in through
                // the module's own imports.
                let mut called = called.into_iter().collect::<Vec<_>>();
                called.sort();
                for name in called {
                    if name.contains("::") || pulled.contains(&name) {
                        continue;
                    }
                    let helper = imported_program
                        .items
                        .iter()
                        .find(|item| matches!(item, TopLevelItem::Function(f) if f.name == name));
                    if let Some(helper) = helper {
                        pulled.insert(name);
                        let localized = localize_visibility(helper.clone());
                        spliced.push(retag_top_level_span(localized, &decl.span));
                    }
                }
            }
            TopLevelItem::FunctionGroup(group) => {
                let parent_name = group.name.clone();
                let mut type_refs = Vec::new();
                for function in &group.functions {
                    for parameter in &function.params {
                        collect_spar_type_refs(&parameter.ty, &mut type_refs);
                    }
                    collect_spar_type_refs(&function.ret, &mut type_refs);
                }
                for name in type_refs {
                    if !available.iter().any(|(candidate, item)| {
                        *candidate == name
                            && matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                    }) {
                        continue;
                    }
                    pull_dependency(
                        &name,
                        &parent_name,
                        "signature",
                        "type",
                        &available,
                        &mut pulled,
                        &mut spliced,
                        &mut errors,
                        decl,
                        |item| {
                            matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                        },
                    );
                }
            }
            TopLevelItem::Struct(s) => {
                let parent_name = s.name.clone();
                let mut type_refs = Vec::new();
                if let Some(tb) = &s.type_binding {
                    collect_spar_type_refs(&tb.ty, &mut type_refs);
                }
                for field in s.type_decl().fields {
                    if let crate::ast::TypeFieldShape::Primitive(ty) = field.shape {
                        collect_spar_type_refs(&ty, &mut type_refs);
                    }
                }
                type_refs.retain(|name| {
                    !s.type_parameters
                        .iter()
                        .any(|parameter| parameter.name == *name)
                        && !matches!(
                            name.as_str(),
                            "Map"
                                | "Option"
                                | "Result"
                                | "ShellResult"
                                | "Promise"
                                | "Table"
                                | "Stream"
                                | "Sequence"
                                | "Lookup"
                                | "MapEntry"
                                | "List"
                                | "Record"
                                | "Bytes"
                                | "Schema"
                                | "Args"
                        )
                });
                let mut section_refs = Vec::new();
                collect_section_item_refs(&s.items, &mut section_refs);
                for name in type_refs {
                    pull_dependency(
                        &name,
                        &parent_name,
                        "type binding",
                        "type",
                        &available,
                        &mut pulled,
                        &mut spliced,
                        &mut errors,
                        decl,
                        |item| {
                            matches!(
                                item,
                                TopLevelItem::Struct(_)
                                    | TopLevelItem::Type(_)
                                    | TopLevelItem::Enum(_)
                            )
                        },
                    );
                }
                for name in section_refs {
                    pull_dependency(
                        &name,
                        &parent_name,
                        "spread",
                        "section",
                        &available,
                        &mut pulled,
                        &mut spliced,
                        &mut errors,
                        decl,
                        |item| matches!(item, TopLevelItem::Struct(_)),
                    );
                }
            }
            _ => {}
        }
        if let TopLevelItem::Struct(declaration) = &spliced[i] {
            let owner = declaration.name.clone();
            let implementations = imported_program
                .items
                .iter()
                .filter_map(|item| match item {
                    TopLevelItem::Impl(implementation)
                        if impl_target_name(implementation) == Some(owner.as_str()) =>
                    {
                        Some(implementation.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            for mut implementation in implementations {
                implementation.methods.retain(|method| !spliced.iter().any(|item| {
                    matches!(item, TopLevelItem::Impl(existing)
                        if impl_target_name(existing) == Some(owner.as_str())
                        && existing.methods.iter().any(|prior| prior.function.name == method.function.name))
                }));
                if !implementation.methods.is_empty() {
                    spliced.push(TopLevelItem::Impl(implementation));
                }
            }
        }
        let mut dependencies = scope::dependencies(&spliced[i])
            .into_iter()
            .collect::<Vec<_>>();
        dependencies.sort();
        for name in dependencies {
            if pulled.contains(&name) {
                continue;
            }
            if let Some(item) = imported_program.items.iter().find(|item| match item {
                TopLevelItem::Var(decl) => decl.name == name,
                TopLevelItem::Function(decl) => decl.name == name,
                TopLevelItem::Struct(decl) => decl.name == name,
                TopLevelItem::Trait(decl) => decl.name == name,
                TopLevelItem::Enum(decl) => decl.name == name,
                TopLevelItem::Task(decl) => decl.name == name,
                _ => false,
            }) {
                pulled.insert(name);
                let mut helper = localize_visibility(item.clone());
                if let TopLevelItem::Task(task) = &mut helper {
                    task.private = Some(crate::ast::Expr::Literal(crate::ast::Literal::Bool(true)));
                }
                spliced.push(helper);
            }
        }
        i += 1;
    }

    if errors.is_empty() {
        let aliases = requested
            .iter()
            .filter_map(|item| {
                item.alias
                    .as_ref()
                    .map(|alias| (item.name.clone(), alias.clone()))
            })
            .collect();
        for item in &mut spliced {
            scope::remap_references(item, &aliases);
        }
        Ok(spliced)
    } else {
        Err(errors)
    }
}

thread_local! {
    /// Parsed and import-expanded modules of the compile in progress, keyed by canonical path.
    static IMPORT_MEMO: std::cell::RefCell<HashMap<PathBuf, Program>> = std::cell::RefCell::new(HashMap::new());
    static IMPORT_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Modules whose own imports are currently being expanded for a
    /// selective splice; guards against import cycles between modules.
    static SPLICE_STACK: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Every function name called (directly, or inside interpolations and shell
/// blocks) anywhere in `statements`.
fn collect_calls_in_statements(statements: &[crate::ast::Statement], out: &mut HashSet<String>) {
    use crate::ast::{ReturnValue, Statement};
    for statement in statements {
        match statement {
            Statement::LocalVar(local) => collect_calls_in_expr(&local.value, out),
            Statement::TupleBinding { value, .. } => collect_calls_in_expr(value, out),
            Statement::Assignment { value, .. }
            | Statement::FieldAssignment { value, .. }
            | Statement::Expression(value, _) => collect_calls_in_expr(value, out),
            Statement::If(branch) => {
                collect_calls_in_expr(&branch.condition, out);
                collect_calls_in_statements(&branch.then_stmts, out);
                collect_calls_in_statements(&branch.else_stmts, out);
            }
            Statement::Return(value, _) => match value {
                ReturnValue::Void => {}
                ReturnValue::Expr(expr) => collect_calls_in_expr(expr, out),
            },
            Statement::For(looped) => {
                collect_calls_in_expr(&looped.iterable, out);
                collect_calls_in_statements(&looped.body, out);
            }
            Statement::While(looped) => {
                if let Some(condition) = &looped.condition {
                    collect_calls_in_expr(condition, out);
                }
                collect_calls_in_statements(&looped.body, out);
            }
            Statement::Try(attempt) => {
                collect_calls_in_statements(&attempt.body, out);
                collect_calls_in_statements(&attempt.handler, out);
            }
            Statement::Break(_) | Statement::Continue(_) => {}
        }
    }
}

fn collect_calls_in_items(items: &[crate::ast::ObjectItem], out: &mut HashSet<String>) {
    use crate::ast::{FieldValue, ObjectItem};
    for item in items {
        match item {
            ObjectItem::Field(field) => match &field.value {
                Some(FieldValue::Expr(expr)) => collect_calls_in_expr(expr, out),
                Some(FieldValue::Object(nested)) => collect_calls_in_items(nested, out),
                None => {}
            },
            ObjectItem::Spread(spread) => collect_calls_in_expr(&spread.expr, out),
            ObjectItem::MapEntry { key, value, .. } => {
                collect_calls_in_expr(key, out);
                collect_calls_in_expr(value, out);
            }
        }
    }
}

fn collect_calls_in_expr(expr: &crate::ast::Expr, out: &mut HashSet<String>) {
    use crate::ast::{Expr, StringPart};
    match expr {
        Expr::Scope {
            statements, tail, ..
        } => {
            collect_calls_in_statements(statements, out);
            if let Some(tail) = tail {
                collect_calls_in_expr(tail, out);
            }
        }
        Expr::Match {
            scrutinee, arms, ..
        } => {
            collect_calls_in_expr(scrutinee, out);
            for arm in arms {
                collect_calls_in_expr(&arm.body, out);
            }
        }
        Expr::Call { name, args, .. } => {
            out.insert(name.clone());
            for argument in args {
                collect_calls_in_expr(&argument.value, out);
            }
        }
        Expr::Closure { body, .. } => match body {
            crate::ast::ClosureBody::Expr(value) => collect_calls_in_expr(value, out),
            crate::ast::ClosureBody::Block(body) => collect_calls_in_statements(&body.stmts, out),
        },
        Expr::FnCall(call) => {
            out.insert(call.name.clone());
            for argument in &call.args {
                collect_calls_in_expr(&argument.value, out);
            }
        }
        Expr::BinaryOp(operation) => {
            collect_calls_in_expr(&operation.lhs, out);
            collect_calls_in_expr(&operation.rhs, out);
        }
        Expr::Unary { operand: inner, .. }
        | Expr::Grouped(inner, _)
        | Expr::TupleField { base: inner, .. }
        | Expr::Await { value: inner, .. }
        | Expr::Cast { value: inner, .. }
        | Expr::FieldAccess { base: inner, .. } => collect_calls_in_expr(inner, out),
        Expr::MethodCall { receiver, args, .. } => {
            collect_calls_in_expr(receiver, out);
            for argument in args {
                collect_calls_in_expr(&argument.value, out);
            }
        }
        Expr::StructuredPipe { input, stage, .. } => {
            collect_calls_in_expr(input, out);
            collect_calls_in_expr(stage, out);
        }
        Expr::List(items, _) | Expr::Tuple(items, _) => {
            for item in items {
                collect_calls_in_expr(item, out);
            }
        }
        Expr::Index { source, index, .. } => {
            collect_calls_in_expr(source, out);
            collect_calls_in_expr(index, out);
        }
        Expr::Comprehension { source, body, .. } => {
            collect_calls_in_expr(source, out);
            collect_calls_in_expr(body, out);
        }
        Expr::Object(items, _) => collect_calls_in_items(items, out),
        Expr::String(string) => {
            for part in &string.parts {
                if let StringPart::Expr(inner) = part {
                    collect_calls_in_expr(inner, out);
                }
            }
        }
        Expr::Shell(shell) | Expr::ExecShell(shell) | Expr::CommandSubstitution(shell) => {
            collect_calls_in_shell(shell, out)
        }
        Expr::Literal(_) | Expr::NamespaceRef(_) => {}
    }
}

fn collect_calls_in_shell(shell: &crate::ast::ShellExpr, out: &mut HashSet<String>) {
    use crate::ast::ShellStep;
    collect_calls_in_statements(&shell.statements, out);
    for (_, step) in &shell.steps {
        match step {
            ShellStep::Command(command) => collect_calls_in_shell_command(command, out),
            ShellStep::Pipeline(commands) => {
                for command in commands {
                    collect_calls_in_shell_command(command, out);
                }
            }
            ShellStep::MixedPipeline(pipeline) => {
                for command in pipeline.input.iter().chain(pipeline.output.iter()) {
                    collect_calls_in_shell_command(command, out);
                }
                for stage in &pipeline.stages {
                    collect_calls_in_expr(stage, out);
                }
            }
        }
    }
}

fn collect_calls_in_shell_command(
    command: &crate::ast::ShellCommandExpr,
    out: &mut HashSet<String>,
) {
    use crate::ast::ShellFdRedirectTarget;
    let mut words = vec![&command.program];
    words.extend(command.environment.iter().map(|entry| &entry.value));
    words.extend(command.args.iter());
    for redirect in [&command.stdin, &command.stdout, &command.stderr]
        .into_iter()
        .flatten()
    {
        words.push(&redirect.target);
    }
    for redirect in &command.redirections {
        if let ShellFdRedirectTarget::File(file) = &redirect.target {
            words.push(&file.target);
        }
    }
    for word in words {
        for part in &word.parts {
            match part {
                crate::ast::ShellWordPart::Expr(expr) => collect_calls_in_expr(expr, out),
                crate::ast::ShellWordPart::CommandSubstitution(shell) => {
                    collect_calls_in_shell(shell, out)
                }
                crate::ast::ShellWordPart::Literal(_)
                | crate::ast::ShellWordPart::Environment(_) => {}
            }
        }
    }
}

fn collect_named_type_refs(fields: &[crate::ast::TypeField], out: &mut Vec<String>) {
    use crate::ast::TypeFieldShape;
    for f in fields {
        match &f.shape {
            TypeFieldShape::Primitive(ty) => collect_spar_type_refs(ty, out),
            TypeFieldShape::Named(name) => out.push(name.clone()),
            TypeFieldShape::TypeParameter(_) => {}
            TypeFieldShape::Applied { name, arguments } => {
                if !builtin_type_constructor(name) {
                    out.push(name.clone());
                }
                for argument in arguments {
                    collect_spar_type_refs(argument, out);
                }
            }
            TypeFieldShape::InlineRecord(nested) => collect_named_type_refs(nested, out),
        }
    }
}

fn collect_spar_type_refs(ty: &crate::ast::SparType, out: &mut Vec<String>) {
    use crate::ast::SparType;
    match ty {
        SparType::Named(name) => out.push(name.clone()),
        SparType::Applied { name, arguments } => {
            if !builtin_type_constructor(name) {
                out.push(name.clone());
            }
            for argument in arguments {
                collect_spar_type_refs(argument, out);
            }
        }
        SparType::List(inner) => collect_spar_type_refs(inner, out),
        SparType::FixedList { element, .. } => collect_spar_type_refs(element, out),
        SparType::Tuple(items) => {
            for item in items {
                collect_spar_type_refs(item, out);
            }
        }
        SparType::Union(items) => {
            for item in items {
                collect_spar_type_refs(item, out);
            }
        }
        SparType::Function {
            params,
            return_type,
        } => {
            for param in params {
                collect_spar_type_refs(&param.ty, out);
            }
            collect_spar_type_refs(return_type, out);
        }
        SparType::Any
        | SparType::Str
        | SparType::Int
        | SparType::UInt
        | SparType::Fixed(_)
        | SparType::Float
        | SparType::Bool
        | SparType::InlineRecord
        | SparType::Void
        | SparType::Shell
        | SparType::Error
        | SparType::TypeParameter(_)
        | SparType::ConstLength(_) => {}
    }
}

fn builtin_type_constructor(name: &str) -> bool {
    matches!(
        name,
        "Map"
            | "Option"
            | "Result"
            | "ShellResult"
            | "Promise"
            | "Table"
            | "Stream"
            | "Sequence"
            | "Lookup"
            | "MapEntry"
            | "List"
            | "Record"
            | "Bytes"
            | "Schema"
            | "Args"
    )
}

/// Collects `...Target;` spread names out of a section body, including
/// spreads nested inside inline section-typed field values (`field: {
/// ...Target; };`) — the same shape a selectively-imported section like
/// `Postgres -> PostgresType { environment: { ...ProductionEnvironment; }; }`
/// carries. Only single-segment refs are treated as candidate top-level
/// section names; a multi-segment path targets a field within an
/// already-resolved value, not another top-level item.
fn collect_section_item_refs(items: &[crate::ast::ObjectItem], out: &mut Vec<String>) {
    use crate::ast::{Expr, FieldValue, ObjectItem};
    for item in items {
        match item {
            ObjectItem::Spread(spread) => {
                if let Expr::NamespaceRef(nref) = &spread.expr {
                    if let [name] = nref.segments.as_slice() {
                        out.push(name.clone());
                    }
                }
            }
            ObjectItem::Field(f) => {
                if let Some(FieldValue::Object(nested)) = &f.value {
                    collect_section_item_refs(nested, out);
                }
            }
            ObjectItem::MapEntry { .. } => {}
        }
    }
}

/// Shared transitive-dependency resolver used while splicing a selectively
/// imported item: `name` was referenced structurally (a type binding, a type
/// field, or a spread target) by `parent_name` but wasn't itself requested.
/// It must still be exported by the source file — the same rule that governs
/// explicitly requested items — since a transitive pull is not a back door
/// around visibility.
#[allow(clippy::too_many_arguments)]
fn pull_dependency<F: Fn(&crate::ast::TopLevelItem) -> bool>(
    name: &str,
    parent_name: &str,
    dep_site: &str,
    label: &str,
    available: &[(&str, &crate::ast::TopLevelItem)],
    pulled: &mut HashSet<String>,
    spliced: &mut Vec<crate::ast::TopLevelItem>,
    errors: &mut Vec<SparError>,
    decl: &crate::ast::ImportDecl,
    matches_kind: F,
) {
    if !pulled.insert(name.to_string()) {
        return;
    }
    match available.iter().find(|(n, _)| *n == name) {
        Some((_, dep_item)) if matches_kind(dep_item) => {
            if let crate::ast::TopLevelItem::Struct(structure) = dep_item {
                if structure.origin_private {
                    let original = structure
                        .origin
                        .as_ref()
                        .map(|(_, original)| original.as_str())
                        .unwrap_or(name);
                    errors.push(SparError::ResolveError {
                        message: format!(
                            "public signature of '{parent_name}' exposes private type '{original}'"
                        ),
                        hint: Some("export the type or remove it from the public signature".into()),
                        span: decl.span.clone(),
                    });
                    return;
                }
            }
            let localized = localize_visibility((*dep_item).clone());
            spliced.push(retag_top_level_span(localized, &decl.span));
        }
        Some(_) => {} // name resolves to a different-shaped item; resolver reports the mismatch
        None => {
            errors.push(SparError::ResolveError {
                message: format!(
                    "{} `{}`, used by `{}`'s {}, is not exported by '{}' — \
                     export it so the transitive import can resolve",
                    label, name, parent_name, dep_site, decl.path
                ),
                hint: None,
                span: decl.span.clone(),
            });
        }
    }
}

fn scoped_type_name(origin: &(PathBuf, String)) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    origin.0.hash(&mut hash);
    format!(
        "SparModule{:x}{}{}",
        hash.finish(),
        origin.1[..1].to_uppercase(),
        &origin.1[1..]
    )
}

fn remap_loaded_type(ty: &mut crate::ast::SparType, names: &HashMap<String, String>) {
    for (from, to) in names {
        rename_spar_type(ty, from, to);
    }
}

pub(crate) fn mark_program_trusted_native(program: &mut Program) {
    for item in &mut program.items {
        match item {
            crate::ast::TopLevelItem::Function(function) => {
                function.trusted_native = true;
            }
            crate::ast::TopLevelItem::FunctionGroup(group) => {
                for function in &mut group.functions {
                    function.trusted_native = true;
                }
            }
            crate::ast::TopLevelItem::Impl(implementation) => {
                for method in &mut implementation.methods {
                    method.function.trusted_native = true;
                }
            }
            _ => {}
        }
    }
}

pub fn collect_imports(
    program: &Program,
    loader: &mut ImportLoader,
) -> Result<HashMap<String, LoadedImport>, Vec<SparError>> {
    use crate::ast::TopLevelItem;

    let mut errors: Vec<SparError> = Vec::new();
    let mut result: HashMap<String, LoadedImport> = HashMap::new();
    let caller_types: HashMap<_, _> = program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Struct(decl) => decl
                .origin
                .clone()
                .map(|origin| (origin, decl.name.clone())),
            TopLevelItem::Enum(decl) => decl
                .origin
                .clone()
                .map(|origin| (origin, decl.name.clone())),
            _ => None,
        })
        .collect();

    for item in &program.items {
        let TopLevelItem::Import(decl) = item else {
            continue;
        };
        let decl_alias = match &decl.kind {
            crate::ast::ImportKind::Aliased(alias) | crate::ast::ImportKind::Bare(alias) => alias,
            _ => continue,
        };

        let alias = decl_alias.clone().unwrap_or_else(|| {
            decl.path
                .rsplit('/')
                .next()
                .unwrap_or(&decl.path)
                .trim_end_matches(".spar")
                .to_string()
        });

        let resolved = match loader.resolve_import(decl) {
            Ok(source) => source,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let full_path = resolved.path;
        let import_locator = resolved.locator;
        if !crate::stdlib::module_source_exists(&full_path) {
            errors.push(SparError::ResolveError {
                message: format!(
                    "cannot find import file '{}' — file does not exist",
                    decl.path
                ),
                hint: Some(if decl.package {
                    format!(
                        "check the package alias/module path and run `{} install` if dependencies changed",
                        loader.package_command
                    )
                } else {
                    "check the module path; `use mod name` resolves the source-relative `name.spar` file".into()
                }),
                span: decl.span.clone(),
            });
            continue;
        }

        // Parse the imported file to extract exported names
        let src = match loader.read_module_source(&full_path) {
            Ok(s) => s,
            Err(e) => {
                errors.push(SparError::ResolveError {
                    message: format!("cannot read import file '{}': {}", decl.path, e),
                    hint: None,
                    span: decl.span.clone(),
                });
                continue;
            }
        };

        let file_id = crate::source_map::register(&full_path.display().to_string(), &src);
        let tokens = match crate::lexer::Lexer::new(&src).tokenize_file(file_id) {
            Ok(t) => t,
            Err(e) => {
                errors.push(SparError::ResolveError {
                    message: format!("import file '{}' has a lex error: {}", decl.path, e),
                    hint: None,
                    span: decl.span.clone(),
                });
                continue;
            }
        };

        let mut imported_program = match crate::parser::Parser::new(tokens).parse() {
            Ok(p) => p,
            Err(e) => {
                errors.push(SparError::ResolveError {
                    message: format!("import file '{}' has a parse error: {}", decl.path, e),
                    hint: None,
                    span: decl.span.clone(),
                });
                continue;
            }
        };
        if let Err(mut cfg_errors) =
            crate::attributes::filter_cfg(&mut imported_program, loader.target_triple.as_deref())
        {
            errors.append(&mut cfg_errors);
            continue;
        }

        let private_types: HashSet<_> = imported_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Struct(structure) if structure.private && !structure.exported => {
                    Some(structure.name.as_str())
                }
                _ => None,
            })
            .collect();
        let public_structs: HashSet<_> = imported_program
            .items
            .iter()
            .filter_map(|item| match item {
                TopLevelItem::Struct(structure) if structure.exported => {
                    Some(structure.name.as_str())
                }
                _ => None,
            })
            .collect();
        let mut private_signature_error = false;
        for item in &imported_program.items {
            let mut references = Vec::new();
            let public_name = match item {
                TopLevelItem::Struct(structure) if structure.exported => {
                    if let Some(binding) = &structure.type_binding {
                        collect_spar_type_refs(&binding.ty, &mut references);
                    }
                    for field in &structure.items {
                        if let crate::ast::ObjectItem::Field(field) = field {
                            if let Some(ty) = &field.ty {
                                collect_spar_type_refs(ty, &mut references);
                            }
                        }
                    }
                    Some(structure.name.as_str())
                }
                TopLevelItem::Function(function) if !function.is_private => {
                    for param in &function.params {
                        collect_spar_type_refs(&param.ty, &mut references);
                    }
                    collect_spar_type_refs(&function.ret, &mut references);
                    Some(function.name.as_str())
                }
                TopLevelItem::Trait(trait_decl) if trait_decl.exported => {
                    for method in &trait_decl.methods {
                        for param in &method.function.params {
                            collect_spar_type_refs(&param.ty, &mut references);
                        }
                        collect_spar_type_refs(&method.function.ret, &mut references);
                    }
                    Some(trait_decl.name.as_str())
                }
                TopLevelItem::Type(type_decl) if type_decl.exported => {
                    if let Some(alias) = &type_decl.alias {
                        collect_spar_type_refs(alias, &mut references);
                    }
                    collect_named_type_refs(&type_decl.fields, &mut references);
                    Some(type_decl.name.as_str())
                }
                TopLevelItem::Enum(enum_decl) if enum_decl.exported => {
                    for variant in &enum_decl.variants {
                        for (_, ty) in &variant.fields {
                            collect_spar_type_refs(ty, &mut references);
                        }
                    }
                    Some(enum_decl.name.as_str())
                }
                TopLevelItem::FunctionGroup(group) if !group.is_private => {
                    for function in &group.functions {
                        for param in &function.params {
                            collect_spar_type_refs(&param.ty, &mut references);
                        }
                        collect_spar_type_refs(&function.ret, &mut references);
                    }
                    Some(group.name.as_str())
                }
                TopLevelItem::Impl(implementation)
                    if impl_target_name(implementation)
                        .is_some_and(|owner| public_structs.contains(owner)) =>
                {
                    for method in &implementation.methods {
                        if method.function.is_private {
                            continue;
                        }
                        for param in &method.function.params {
                            collect_spar_type_refs(&param.ty, &mut references);
                        }
                        collect_spar_type_refs(&method.function.ret, &mut references);
                    }
                    impl_target_name(implementation)
                }
                _ => None,
            };
            let Some(public_name) = public_name else {
                continue;
            };
            for reference in references {
                if private_types.contains(reference.as_str()) {
                    errors.push(SparError::ResolveError {
                        message: format!(
                            "public signature of '{public_name}' exposes private type '{reference}'"
                        ),
                        hint: Some("export the type or remove it from the public signature".into()),
                        span: decl.span.clone(),
                    });
                    private_signature_error = true;
                }
            }
        }
        if private_signature_error {
            continue;
        }

        let mut stack = vec![full_path
            .canonicalize()
            .unwrap_or_else(|_| full_path.clone())];
        let mut import_loader =
            ImportLoader::new(full_path.parent().expect("imported module has parent"));
        import_loader.source_overlays = loader.source_overlays.clone();
        import_loader.target_triple = loader.target_triple.clone();
        if !decl.package {
            import_loader.module_root = loader.module_root.clone();
        }
        import_loader.locator = import_locator.clone();
        import_loader.bundled_packages = loader.bundled_packages.clone();
        import_loader.package_command = loader.package_command.clone();
        if let Err(error) = validate_import_graph(
            &imported_program,
            &import_loader,
            &mut stack,
            &mut HashSet::new(),
        ) {
            errors.push(error);
            continue;
        }

        if crate::stdlib::is_bundled_std_path(&full_path) {
            mark_program_trusted_native(&mut imported_program);
        }

        // A namespace function may return a type imported from a third module.
        // Match its source identity to the caller's spelling before recording
        // the signature; equal short names from different files stay distinct.
        let mut expanded_program = None;
        if imported_program.items.iter().any(|item| {
            matches!(item, TopLevelItem::Import(import) if matches!(import.kind,
                crate::ast::ImportKind::Selective(_) | crate::ast::ImportKind::TypeSelective(_) | crate::ast::ImportKind::Wildcard))
        }) {
            let mut program = imported_program.clone();
            if let Err(mut found) = expand_imports(&mut program, &mut import_loader) {
                errors.append(&mut found);
                continue;
            }
            expanded_program = Some(program);
        }
        let source_program = expanded_program.as_ref().unwrap_or(&imported_program);
        let canonical_path = full_path
            .canonicalize()
            .unwrap_or_else(|_| full_path.clone());
        let mut type_names: HashMap<_, _> = source_program
            .items
            .iter()
            .filter_map(|item| {
                let (name, origin, exported) = match item {
                    TopLevelItem::Struct(decl) => (&decl.name, &decl.origin, decl.exported),
                    TopLevelItem::Enum(decl) => (&decl.name, &decl.origin, decl.exported),
                    _ => return None,
                };
                let origin = origin
                    .clone()
                    .unwrap_or_else(|| (canonical_path.clone(), name.clone()));
                let canonical = caller_types.get(&origin).cloned().unwrap_or_else(|| {
                    if exported && origin.0 == canonical_path {
                        format!("{alias}::{name}")
                    } else {
                        scoped_type_name(&origin)
                    }
                });
                (name != &canonical).then(|| (name.clone(), canonical))
            })
            .collect();
        let mut hidden_structs = HashMap::new();
        for item in &source_program.items {
            let TopLevelItem::Struct(structure) = item else {
                continue;
            };
            let Some(origin) = &structure.origin else {
                continue;
            };
            if !structure.origin_private && !caller_types.contains_key(origin) {
                hidden_structs.insert(scoped_type_name(origin), structure.clone());
            }
        }
        for item in &source_program.items {
            let TopLevelItem::Import(import) = item else {
                continue;
            };
            let namespace = match &import.kind {
                crate::ast::ImportKind::Aliased(name) | crate::ast::ImportKind::Bare(name) => {
                    name.clone().unwrap_or_else(|| {
                        import
                            .path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&import.path)
                            .to_string()
                    })
                }
                _ => continue,
            };
            let Ok(target) = import_loader.resolve_import(import) else {
                continue;
            };
            let target = target.path.canonicalize().unwrap_or(target.path);
            // A namespace signature may mention `md::Inner` without the
            // caller importing Inner. Keep its source identity and field
            // shape available for type checking, without exporting the name.
            if let Ok(source) = loader.read_module_source(&target) {
                let target_file =
                    crate::source_map::register(&target.display().to_string(), &source);
                if let Ok(tokens) = crate::lexer::Lexer::new(&source).tokenize_file(target_file) {
                    if let Ok(module) = crate::parser::Parser::new(tokens).parse() {
                        let local_type_names: HashMap<_, _> = module
                            .items
                            .iter()
                            .filter_map(|item| match item {
                                TopLevelItem::Struct(structure) if structure.exported => {
                                    let origin = (target.clone(), structure.name.clone());
                                    Some((
                                        structure.name.clone(),
                                        caller_types
                                            .get(&origin)
                                            .cloned()
                                            .unwrap_or_else(|| scoped_type_name(&origin)),
                                    ))
                                }
                                _ => None,
                            })
                            .collect();
                        for item in &module.items {
                            let TopLevelItem::Struct(structure) = item else {
                                continue;
                            };
                            if !structure.exported {
                                continue;
                            }
                            let origin = (target.clone(), structure.name.clone());
                            let canonical = caller_types
                                .get(&origin)
                                .cloned()
                                .unwrap_or_else(|| scoped_type_name(&origin));
                            type_names.insert(
                                format!("{namespace}::{}", structure.name),
                                canonical.clone(),
                            );
                            if !caller_types.contains_key(&origin) {
                                let mut declaration = structure.clone();
                                if let Some(binding) = &mut declaration.type_binding {
                                    remap_loaded_type(&mut binding.ty, &local_type_names);
                                }
                                for item in &mut declaration.items {
                                    if let crate::ast::ObjectItem::Field(field) = item {
                                        if let Some(ty) = &mut field.ty {
                                            remap_loaded_type(ty, &local_type_names);
                                        }
                                    }
                                }
                                hidden_structs.insert(canonical, declaration);
                            }
                        }
                    }
                }
            }
            for ((path, original), visible) in &caller_types {
                if *path == target {
                    type_names.insert(format!("{namespace}::{original}"), visible.clone());
                }
            }
        }
        for declaration in hidden_structs.values_mut() {
            if let Some(binding) = &mut declaration.type_binding {
                remap_loaded_type(&mut binding.ty, &type_names);
            }
            for item in &mut declaration.items {
                if let crate::ast::ObjectItem::Field(field) = item {
                    if let Some(ty) = &mut field.ty {
                        remap_loaded_type(ty, &type_names);
                    }
                }
            }
        }

        // Collect exported symbol names and the types available without
        // compiling the imported module.
        let mut exports = HashSet::new();
        let mut global_types = HashMap::new();
        let mut inferred_exports = Vec::new();
        let mut functions = HashMap::new();
        let mut private_const_functions = Vec::new();
        let mut overloads: HashMap<String, Vec<crate::ast::FunctionDecl>> = HashMap::new();
        let mut function_groups = HashMap::new();
        let mut structs = HashMap::new();
        let mut enums = HashMap::new();
        let mut methods: HashMap<String, Vec<LoadedMethod>> = HashMap::new();
        for item in &imported_program.items {
            match item {
                TopLevelItem::Var(v) if v.exported => {
                    exports.insert(v.name.clone());
                    if let Some(ty) = &v.ty {
                        let mut ty = ty.clone();
                        remap_loaded_type(&mut ty, &type_names);
                        global_types.insert(v.name.clone(), ty);
                    } else {
                        inferred_exports.push(v.name.clone());
                    }
                }
                TopLevelItem::Struct(s) if s.exported => {
                    exports.insert(s.name.clone());
                    let mut declaration = s.clone();
                    if let Some(binding) = &mut declaration.type_binding {
                        remap_loaded_type(&mut binding.ty, &type_names);
                    }
                    for item in &mut declaration.items {
                        if let crate::ast::ObjectItem::Field(field) = item {
                            if let Some(ty) = &mut field.ty {
                                remap_loaded_type(ty, &type_names);
                            }
                        }
                    }
                    structs.insert(s.name.clone(), declaration);
                }
                TopLevelItem::Trait(t) if t.exported => {
                    exports.insert(t.name.clone());
                }
                TopLevelItem::Function(f) if !f.is_private => {
                    exports.insert(f.name.clone());
                    let mut declaration = f.clone();
                    for param in &mut declaration.params {
                        remap_loaded_type(&mut param.ty, &type_names);
                    }
                    remap_loaded_type(&mut declaration.ret, &type_names);
                    if functions.contains_key(&f.name) {
                        overloads
                            .entry(f.name.clone())
                            .or_default()
                            .push(declaration);
                    } else {
                        functions.insert(f.name.clone(), declaration);
                    }
                }
                TopLevelItem::Function(f) if f.is_const => {
                    private_const_functions.push(f.clone());
                }
                TopLevelItem::Type(t) if t.exported => {
                    exports.insert(t.name.clone());
                }
                TopLevelItem::Enum(e) if e.exported => {
                    exports.insert(e.name.clone());
                    let mut declaration = e.clone();
                    for variant in &mut declaration.variants {
                        for (_, ty) in &mut variant.fields {
                            remap_loaded_type(ty, &type_names);
                        }
                    }
                    enums.insert(e.name.clone(), declaration);
                }
                TopLevelItem::FunctionGroup(g) if !g.is_private => {
                    exports.insert(g.name.clone());
                    let mut group = g.clone();
                    for function in &mut group.functions {
                        for param in &mut function.params {
                            remap_loaded_type(&mut param.ty, &type_names);
                        }
                        remap_loaded_type(&mut function.ret, &type_names);
                    }
                    function_groups.insert(g.name.clone(), group);
                }
                _ => {}
            }
        }

        // The provider compiler expands trait defaults before building method
        // headers. Mirror that expansion for the imported signature catalog.
        let mut method_program = source_program.clone();
        crate::compiler::expand_trait_defaults(&mut method_program);
        for item in &method_program.items {
            let TopLevelItem::Impl(implementation) = item else {
                continue;
            };
            let Some(module_owner) = impl_target_name(implementation) else {
                continue;
            };
            let Some(owner_struct) = method_program.items.iter().find_map(|item| match item {
                TopLevelItem::Struct(decl) if decl.name == module_owner => Some(decl),
                _ => None,
            }) else {
                continue;
            };
            let owner_origin = owner_struct
                .origin
                .clone()
                .unwrap_or_else(|| (canonical_path.clone(), owner_struct.name.clone()));
            for (exported_name, exported_struct) in &structs {
                let exported_origin = exported_struct
                    .origin
                    .clone()
                    .unwrap_or_else(|| (canonical_path.clone(), exported_name.clone()));
                if exported_origin != owner_origin {
                    continue;
                }
                for method in &implementation.methods {
                    let mut declaration = method.clone();
                    // Method signatures are consumed by the importing module without
                    // resolving the provider's impl body. Bind `Self` to the
                    // provider's nominal target before remapping that target to
                    // the visible imported name.
                    let owner_type = implementation.target.clone();
                    for parameter in &mut declaration.function.params {
                        parameter.ty =
                            crate::typechecker::replace_trait_self(&parameter.ty, &owner_type);
                        remap_loaded_type(&mut parameter.ty, &type_names);
                    }
                    declaration.function.ret = crate::typechecker::replace_trait_self(
                        &declaration.function.ret,
                        &owner_type,
                    );
                    remap_loaded_type(&mut declaration.function.ret, &type_names);
                    methods
                        .entry(exported_name.clone())
                        .or_default()
                        .push(LoadedMethod {
                            module_owner: module_owner.to_string(),
                            declaration,
                        });
                }
            }
        }

        if !inferred_exports.is_empty() {
            // An inferred export may depend on other declarations in the
            // provider. Ask its normal compiler pipeline for the canonical
            // types; this is read-only and does not evaluate initializers.
            let module_root = if decl.package {
                local_module_root(full_path.parent().expect("imported module has parent"))
            } else {
                loader.module_root.clone()
            };
            let compiled = crate::compiler::Compiler::new(crate::compiler::CompileOptions {
                base_dir: full_path
                    .parent()
                    .expect("imported module has parent")
                    .to_path_buf(),
                target_triple: loader.target_triple.clone(),
                module_root: Some(module_root),
                source_path: Some(full_path.clone()),
                evaluate: false,
                locator: import_locator.clone(),
                package_command: loader.package_command.clone(),
                bundled_packages: loader.bundled_packages.clone(),
                import_overlays: (*loader.source_overlays).clone(),
                file_id,
                ..crate::compiler::CompileOptions::default()
            })
            .compile(&src);
            if let Some(symbols) = compiled.symbols {
                for name in inferred_exports {
                    if let Some(crate::resolver::GlobalEntry::Var { ty, .. }) =
                        symbols.globals.get(&name)
                    {
                        let mut ty = ty.clone();
                        remap_loaded_type(&mut ty, &type_names);
                        global_types.insert(name, ty);
                    }
                }
            }
        }

        let nested_imports =
            if source_program.items.iter().any(|item| {
                matches!(item, TopLevelItem::Import(import) if matches!(import.kind,
                crate::ast::ImportKind::Aliased(_) | crate::ast::ImportKind::Bare(_)))
            }) && imported_program.items.iter().any(
                |item| matches!(item, TopLevelItem::Var(decl) if decl.exported && decl.is_const),
            ) {
                match collect_imports(source_program, &mut import_loader) {
                    Ok(imports) => imports,
                    Err(mut found) => {
                        errors.append(&mut found);
                        continue;
                    }
                }
            } else {
                HashMap::new()
            };
        let (provider_constants, const_errors) =
            crate::constants::check_program_with_imports(source_program, &nested_imports);
        let constants = if const_errors.is_empty() {
            imported_program
                .items
                .iter()
                .filter_map(|item| match item {
                    TopLevelItem::Var(decl) if decl.exported && decl.is_const => provider_constants
                        .get(&decl.name)
                        .cloned()
                        .map(|value| (decl.name.clone(), value)),
                    _ => None,
                })
                .collect()
        } else {
            HashMap::new()
        };

        result.insert(
            alias,
            LoadedImport {
                path: decl.path.clone(),
                exports,
                global_types,
                constants,
                const_values: provider_constants,
                functions,
                private_const_functions,
                overloads,
                function_groups,
                structs,
                hidden_structs,
                enums,
                methods,
                resolved_path: full_path.clone(),
                module_root: if decl.package {
                    local_module_root(full_path.parent().expect("imported module has parent"))
                } else {
                    loader.module_root.clone()
                },
                locator: import_locator,
            },
        );
    }

    if errors.is_empty() {
        Ok(result)
    } else {
        Err(errors)
    }
}

/// Validate namespace imports that are otherwise only read one level deep by
/// `collect_imports`. This also catches cycles before runtime module loading.
fn validate_import_graph(
    program: &Program,
    loader: &ImportLoader,
    stack: &mut Vec<PathBuf>,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), SparError> {
    for item in &program.items {
        let crate::ast::TopLevelItem::Import(decl) = item else {
            continue;
        };
        let resolved = loader.resolve_import(decl)?;
        let path = resolved
            .path
            .canonicalize()
            .map_err(|error| SparError::ResolveError {
                message: format!("cannot resolve imported module '{}': {error}", decl.path),
                hint: None,
                span: decl.span.clone(),
            })?;
        if let Some(cycle) = crate::depgraph::find_cycle_in_stack(stack, &path) {
            return Err(SparError::ResolveError {
                message: format!(
                    "import cycle detected: {}",
                    cycle
                        .iter()
                        .map(|part| part.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" -> ")
                ),
                hint: None,
                span: decl.span.clone(),
            });
        }
        if !visited.insert(path.clone()) {
            continue;
        }
        let source = loader
            .read_module_source(&path)
            .map_err(|error| SparError::ResolveError {
                message: format!("cannot read imported module '{}': {error}", decl.path),
                hint: None,
                span: decl.span.clone(),
            })?;
        let file_id = crate::source_map::register(&path.display().to_string(), &source);
        let tokens = crate::Lexer::new(&source).tokenize_file(file_id)?;
        let mut child = crate::Parser::new(tokens).parse()?;
        crate::attributes::filter_cfg(&mut child, loader.target_triple.as_deref())
            .map_err(|errors| errors.into_iter().next().expect("cfg errors are nonempty"))?;
        let mut child_loader =
            ImportLoader::new(path.parent().expect("canonical module has parent"));
        child_loader.source_overlays = loader.source_overlays.clone();
        child_loader.target_triple = loader.target_triple.clone();
        if !decl.package {
            child_loader.module_root = loader.module_root.clone();
        }
        child_loader.locator = resolved.locator;
        child_loader.bundled_packages = loader.bundled_packages.clone();
        child_loader.package_command = loader.package_command.clone();
        stack.push(path);
        let result = validate_import_graph(&child, &child_loader, stack, visited);
        stack.pop();
        result?;
    }
    Ok(())
}

fn type_fields_to_schema_fields(
    type_fields: &[crate::ast::TypeField],
    _schema_prog: &Program,
) -> Vec<crate::ast::SchemaField> {
    use crate::ast::{SchemaField, SchemaFieldShape, SparType, TypeFieldShape};

    type_fields
        .iter()
        .map(|tf| {
            let ty = match &tf.shape {
                TypeFieldShape::Primitive(ty) => ty.clone(),
                TypeFieldShape::InlineRecord(_) => SparType::InlineRecord,
                TypeFieldShape::Named(name) => SparType::Named(name.clone()),
                TypeFieldShape::TypeParameter(name) => SparType::TypeParameter(name.clone()),
                TypeFieldShape::Applied { name, arguments } => SparType::Applied {
                    name: name.clone(),
                    arguments: arguments.clone(),
                },
            };
            SchemaField {
                name: tf.name.clone(),
                shape: SchemaFieldShape::Type(ty),
                span: tf.span.clone(),
            }
        })
        .collect()
}

fn expand_schema_from(schema_prog: &mut Program) -> Result<(), Vec<SparError>> {
    use crate::ast::{SchemaDecl, TopLevelItem};

    let mut errors: Vec<SparError> = Vec::new();
    let mut generated: Vec<TopLevelItem> = Vec::new();

    for item in &schema_prog.items {
        let TopLevelItem::SchemaFrom(sf) = item else {
            continue;
        };

        let source = schema_prog.items.iter().find_map(|item| match item {
            TopLevelItem::Struct(decl) if decl.name == sf.source_type => Some(decl.type_decl()),
            TopLevelItem::Type(decl) if decl.name == sf.source_type => Some(decl.clone()),
            _ => None,
        });

        match source {
            None => {
                errors.push(SparError::SchemaError {
                    message: format!(
                        "SchemaFrom references undeclared type `{}` — bring it in with \
                         `import {{ {} }} from \"...\";`",
                        sf.source_type, sf.source_type
                    ),
                    span: sf.source_type_span.clone(),
                });
            }
            Some(t) => {
                let fields = type_fields_to_schema_fields(&t.fields, schema_prog);
                generated.push(TopLevelItem::Schema(SchemaDecl {
                    name: sf.name.clone(),
                    fields,
                    span: sf.span.clone(),
                }));
            }
        }
    }

    schema_prog
        .items
        .retain(|it| !matches!(it, TopLevelItem::SchemaFrom(_)));
    schema_prog.items.extend(generated);

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validate config `program` against any `import schema "..."` declarations it contains.
/// Loads each schema file, verifies it declares schemas, then checks every
/// struct whose name matches a schema; structs with no schema are ignored.
///
/// On success, also returns every config section's schema-derived field
/// list, keyed by section name. The typechecker uses this to exempt
/// schema-bound sections from the "every field needs an explicit type"
/// rule that applies to sections with neither a `-> Type` binding nor a
/// schema — the schema already tells it each field's expected shape.
pub fn validate_schema_imports(
    program: &crate::ast::Program,
    base_dir: &std::path::Path,
) -> Result<
    std::collections::HashMap<String, Vec<crate::ast::SchemaField>>,
    Vec<crate::error::SparError>,
> {
    validate_schema_imports_with_loader(program, &ImportLoader::new(base_dir))
}

pub(crate) fn validate_schema_imports_with_loader(
    program: &crate::ast::Program,
    loader: &ImportLoader,
) -> Result<
    std::collections::HashMap<String, Vec<crate::ast::SchemaField>>,
    Vec<crate::error::SparError>,
> {
    validate_schema_imports_with_loader_and_imports(program, loader).map(|(bindings, _)| bindings)
}

#[allow(clippy::type_complexity)] // Return both validated fields and their import spans to the compiler.
pub(crate) fn validate_schema_imports_with_loader_and_imports(
    program: &crate::ast::Program,
    loader: &ImportLoader,
) -> Result<
    (
        std::collections::HashMap<String, Vec<crate::ast::SchemaField>>,
        HashSet<(u32, usize, usize)>,
    ),
    Vec<crate::error::SparError>,
> {
    use crate::ast::TopLevelItem;
    use crate::error::SparError;

    let mut errors: Vec<SparError> = Vec::new();
    let mut bindings: std::collections::HashMap<String, Vec<crate::ast::SchemaField>> =
        std::collections::HashMap::new();
    let mut schema_import_spans = HashSet::new();

    // Preserve nominal identity when schema modules import a dependency privately
    // while the configuration imports that same declaration under a public alias.
    let mut identity_program = program.clone();
    if identity_program.items.iter().any(|item| {
        matches!(item,
        TopLevelItem::Import(decl) if matches!(decl.kind, crate::ast::ImportKind::Selective(_)))
    }) {
        expand_imports(&mut identity_program, &mut loader.clone())?;
    }
    let visible_origins: HashMap<_, _> = identity_program
        .items
        .iter()
        .filter_map(|item| match item {
            TopLevelItem::Struct(decl) => decl
                .origin
                .clone()
                .map(|origin| (origin, decl.name.clone())),
            TopLevelItem::Enum(decl) => decl
                .origin
                .clone()
                .map(|origin| (origin, decl.name.clone())),
            _ => None,
        })
        .collect();

    // Build config section map once — it is the same for every schema import.
    let mut config_sections: std::collections::HashMap<String, &crate::ast::StructDecl> =
        std::collections::HashMap::new();
    for cfg_item in &program.items {
        if let TopLevelItem::Struct(s) = cfg_item {
            config_sections.insert(s.name.clone(), s);
        }
    }

    // Which import first declared each schema name; schema names share one
    // namespace across every `import schema` in the file.
    let mut schema_origin: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for item in &program.items {
        let TopLevelItem::Import(decl) = item else {
            continue;
        };
        let explicit_schema = matches!(decl.kind, crate::ast::ImportKind::Schema);
        if decl.package
            || (!explicit_schema && !matches!(decl.kind, crate::ast::ImportKind::Bare(_)))
        {
            continue;
        }

        // Resolve and load the schema file
        let full_path = match loader.resolve_import(decl) {
            Ok(source) => source.path,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        let schema_src = match loader.read_module_source(&full_path) {
            Ok(s) => s,
            Err(e) => {
                if !explicit_schema {
                    continue; // ordinary module errors belong to the import loader
                }
                errors.push(SparError::SchemaError {
                    message: format!("cannot read schema file '{}': {}", decl.path, e),
                    span: decl.span.clone(),
                });
                continue;
            }
        };

        let schema_file_id =
            crate::source_map::register(&full_path.display().to_string(), &schema_src);
        let schema_tokens =
            match crate::lexer::Lexer::new(&schema_src).tokenize_file(schema_file_id) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(SparError::SchemaError {
                        message: format!("schema file '{}' has a lex error: {}", decl.path, e),
                        span: decl.span.clone(),
                    });
                    continue;
                }
            };

        let mut schema_prog = match crate::parser::Parser::new(schema_tokens).parse() {
            Ok(p) => p,
            Err(e) => {
                errors.push(SparError::SchemaError {
                    message: format!("schema file '{}' has a parse error: {}", decl.path, e),
                    span: decl.span.clone(),
                });
                continue;
            }
        };

        if !schema_prog.is_schema_file {
            if !explicit_schema {
                continue;
            }
            errors.push(SparError::SchemaError {
                message: format!(
                    "'{}' is not a schema file — declare `schema Name {{ ... }};` in it",
                    decl.path
                ),
                span: decl.span.clone(),
            });
            continue;
        }
        schema_import_spans.insert((decl.span.file, decl.span.start, decl.span.end));

        // Resolve `import type {...}` inside the schema file so any
        // `SchemaFrom` below has real `TypeDecl`s to convert.
        let schema_file_base = full_path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        let mut schema_expand_loader = ImportLoader::new(&schema_file_base);
        schema_expand_loader.source_overlays = loader.source_overlays.clone();
        if let Err(es) = expand_imports(&mut schema_prog, &mut schema_expand_loader) {
            errors.extend(es.into_iter().map(|e| match e {
                SparError::ResolveError { message, span, .. } => {
                    SparError::SchemaError { message, span }
                }
                other => other,
            }));
            continue;
        }

        if let Err(es) = expand_schema_from(&mut schema_prog) {
            errors.extend(es);
            continue;
        }

        let schema_aliases: Vec<_> = schema_prog
            .items
            .iter()
            .filter_map(|item| {
                let (name, origin) = match item {
                    TopLevelItem::Struct(decl) => (&decl.name, &decl.origin),
                    TopLevelItem::Enum(decl) => (&decl.name, &decl.origin),
                    _ => return None,
                };
                visible_origins
                    .get(origin.as_ref()?)
                    .map(|visible| (name.clone(), visible.clone()))
            })
            .collect();
        for item in &mut schema_prog.items {
            if let TopLevelItem::Schema(decl) = item {
                for field in &mut decl.fields {
                    let crate::ast::SchemaFieldShape::Type(ty) = &mut field.shape;
                    for (from, to) in &schema_aliases {
                        rename_spar_type(ty, from, to);
                    }
                }
            }
        }

        // Build schema declaration map for this import: name → fields.
        // Schemas themselves are always required; value absence belongs to
        // `Option<T>` fields rather than a second schema-level optionality model.
        let mut schema_sections: std::collections::HashMap<String, &Vec<crate::ast::SchemaField>> =
            std::collections::HashMap::new();

        for schema_item in &schema_prog.items {
            if let TopLevelItem::Schema(s) = schema_item {
                if let Some(first) = schema_origin.get(&s.name) {
                    errors.push(SparError::SchemaError {
                        message: format!(
                            "schema `{}` is declared in both '{}' and '{}'",
                            s.name, first, decl.path
                        ),
                        span: decl.span.clone(),
                    });
                    continue;
                }
                schema_origin.insert(s.name.clone(), decl.path.clone());
                schema_sections.insert(s.name.clone(), &s.fields);
            }
        }

        // Every required schema must have a struct of the same name in this file;
        // structs with no schema are ordinary structs and are ignored.
        for (name, schema_fields) in &schema_sections {
            match config_sections.get(name) {
                None => {
                    let mut message = format!(
                        "schema `{}` ({}) has no matching struct in this file",
                        name, decl.path
                    );
                    if let Some(close) =
                        closest_name(name, config_sections.keys().map(String::as_str))
                    {
                        message.push_str(&format!("; did you mean `{close}`?"));
                    }
                    errors.push(SparError::SchemaError {
                        message,
                        span: decl.span.clone(),
                    });
                }
                Some(cfg_section) => {
                    bindings.insert(name.clone(), (*schema_fields).clone());
                    // Fix 2: skip field-level validation for sections that contain spread items.
                    // Spreads are resolved at runtime; we cannot statically know which fields
                    // they contribute, so a "missing required field" error would be a false positive.
                    let has_spreads = cfg_section
                        .items
                        .iter()
                        .any(|i| matches!(i, crate::ast::ObjectItem::Spread(_)));
                    if !has_spreads {
                        let config_fields: Vec<&crate::ast::FieldDecl> = cfg_section
                            .items
                            .iter()
                            .filter_map(|i| {
                                if let crate::ast::ObjectItem::Field(f) = i {
                                    Some(f)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        validate_fields(
                            schema_fields,
                            &config_fields,
                            name,
                            &mut errors,
                            &cfg_section.span,
                        );
                    }
                }
            }
        }
    }

    if errors.is_empty() {
        Ok((bindings, schema_import_spans))
    } else {
        Err(errors)
    }
}

/// The candidate within edit distance 2 of `target` (closest first, ties
/// broken alphabetically), used for "did you mean" hints.
fn closest_name<'a>(target: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(target, candidate);
        if distance > 2 {
            continue;
        }
        match best {
            Some((d, name)) if d < distance || (d == distance && name <= candidate) => {}
            _ => best = Some((distance, candidate)),
        }
    }
    best.map(|(_, name)| name)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

fn validate_fields(
    schema_fields: &[crate::ast::SchemaField],
    config_fields: &[&crate::ast::FieldDecl],
    section_path: &str,
    errors: &mut Vec<crate::error::SparError>,
    section_span: &crate::error::Span,
) {
    use crate::ast::{SchemaFieldShape, SparType};
    use crate::error::SparError;

    fn is_option_type(ty: &SparType) -> bool {
        matches!(
            ty,
            SparType::Applied { name, arguments }
                if name == "Option" && arguments.len() == 1
        )
    }

    // Check: every required schema field is present with correct type
    for sf in schema_fields {
        let cf = config_fields.iter().find(|f| f.name == sf.name);
        let SchemaFieldShape::Type(expected_ty) = &sf.shape;
        match cf {
            None if !is_option_type(expected_ty) => {
                errors.push(SparError::SchemaError {
                    message: format!(
                        "struct `{}` is missing required field `{}`",
                        section_path, sf.name
                    ),
                    span: section_span.clone(),
                });
            }
            None => {} // `Option<T>` may be omitted.
            Some(cf) => {
                match &cf.ty {
                    // Type omitted because the struct is bound to a declared type.
                    // The normal typechecker validates the initializer against that
                    // binding, including named nested structs.
                    None => {}
                    Some(actual_ty) if actual_ty != expected_ty => {
                        errors.push(SparError::SchemaError {
                            message: format!(
                                "field `{}::{}` declared as `{}` but schema expects `{}`",
                                section_path,
                                sf.name,
                                kl_type_name(actual_ty),
                                kl_type_name(expected_ty),
                            ),
                            span: cf.span.clone(),
                        });
                    }
                    Some(_) => {}
                }
            }
        }
    }

    // Check: no extra config fields beyond what the schema declares
    for cf in config_fields {
        if !schema_fields.iter().any(|sf| sf.name == cf.name) {
            errors.push(SparError::SchemaError {
                message: format!(
                    "field `{}::{}` is not declared in the schema",
                    section_path, cf.name
                ),
                span: cf.span.clone(),
            });
        }
    }
}

fn kl_type_name(ty: &crate::ast::SparType) -> String {
    match ty {
        crate::ast::SparType::Any => "Any".to_string(),
        crate::ast::SparType::Str => "string".to_string(),
        crate::ast::SparType::Int => "int".to_string(),
        crate::ast::SparType::UInt => "u64".to_string(),
        crate::ast::SparType::Fixed(kind) => kind.name().to_string(),
        crate::ast::SparType::Float => "float".to_string(),
        crate::ast::SparType::Bool => "bool".to_string(),
        crate::ast::SparType::InlineRecord => "Record".to_string(),
        crate::ast::SparType::Void => "void".to_string(),
        crate::ast::SparType::Shell => "ShellPlan".to_string(),
        crate::ast::SparType::Error => "error".to_string(),
        crate::ast::SparType::List(_) => "list".to_string(),
        crate::ast::SparType::FixedList { element, length } => {
            let length = match length.as_ref() {
                crate::ast::FixedListLength::Resolved(value) => value.to_string(),
                crate::ast::FixedListLength::Parameter(name) => name.clone(),
                crate::ast::FixedListLength::Expression { source, .. } => source.clone(),
            };
            format!("FixedList<{}, {length}>", kl_type_name(element))
        }
        crate::ast::SparType::Tuple(items) => format!(
            "({})",
            items
                .iter()
                .map(kl_type_name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        crate::ast::SparType::Union(items) => items
            .iter()
            .map(kl_type_name)
            .collect::<Vec<_>>()
            .join(" | "),
        crate::ast::SparType::Named(name) => name.clone(),
        crate::ast::SparType::TypeParameter(name) => name.clone(),
        crate::ast::SparType::ConstLength(length) => match length.as_ref() {
            crate::ast::FixedListLength::Resolved(value) => value.to_string(),
            crate::ast::FixedListLength::Parameter(name) => name.clone(),
            crate::ast::FixedListLength::Expression { source, .. } => source.clone(),
        },
        crate::ast::SparType::Applied { name, arguments } => format!(
            "{}<{}>",
            name,
            arguments
                .iter()
                .map(kl_type_name)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        crate::ast::SparType::Function {
            params,
            return_type,
        } => format!(
            "fn({}) -> {}",
            params
                .iter()
                .map(|param| format!("{}: {}", param.name, kl_type_name(&param.ty)))
                .collect::<Vec<_>>()
                .join(", "),
            kl_type_name(return_type)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::TopLevelItem;
    use tempfile::tempdir;

    fn parse_src(src: &str) -> Program {
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        crate::parser::Parser::new(tokens).parse().unwrap()
    }

    #[test]
    fn import_nonexistent_file_produces_error() {
        let dir = tempdir().unwrap();
        let src = r#"use mod absolutely_does_not_exist as cfg;"#;
        let program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let result = collect_imports(&program, &mut loader);
        assert!(result.is_err(), "missing import file must produce an error");
        let errs = result.unwrap_err();
        assert!(
            errs.iter().any(|e| matches!(e,
                SparError::ResolveError { message, .. } if message.contains("does not exist")
            )),
            "error must explain that the file was not found, got: {:?}",
            errs
        );
    }

    #[test]
    fn import_existing_file_succeeds() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("db.spar"),
            r#"export var host: string = "localhost";"#,
        )
        .unwrap();
        let src = r#"use mod db as db;"#;
        let program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let result = collect_imports(&program, &mut loader);
        assert!(
            result.is_ok(),
            "existing import must succeed, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn import_existing_file_exposes_exports() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            r#"export var version: string = "1.0"; var internal: int = 42;"#,
        )
        .unwrap();
        let src = r#"use mod shared as shared;"#;
        let program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let loaded = collect_imports(&program, &mut loader).unwrap();
        let imp = &loaded["shared"];
        assert!(
            imp.exports.contains("version"),
            "exported var must appear in exports"
        );
        assert!(
            !imp.exports.contains("internal"),
            "non-exported var must not appear"
        );
    }

    #[test]
    fn import_existing_file_exposes_function_group_exports() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            r#"
                functionGroup EdgeInsect { function only() -> int { return 1; } };
                private functionGroup Hidden { function f() -> int { return 1; } };
            "#,
        )
        .unwrap();
        let src = r#"use mod shared as shared;"#;
        let program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let loaded = collect_imports(&program, &mut loader).unwrap();
        let imp = &loaded["shared"];
        assert!(imp.exports.contains("EdgeInsect"), "got: {:?}", imp.exports);
        assert!(!imp.exports.contains("Hidden"), "got: {:?}", imp.exports);
    }

    #[test]
    fn import_existing_file_exposes_exported_type() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export struct PostgresType{ image: string; };\nstruct Internal { a: int; };\n",
        )
        .unwrap();
        let src = r#"use mod shared as shared;"#;
        let program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let loaded = collect_imports(&program, &mut loader).unwrap();
        let imp = &loaded["shared"];
        assert!(
            imp.exports.contains("PostgresType"),
            "exported type must appear in exports"
        );
        assert!(
            !imp.exports.contains("Internal"),
            "non-exported type must not appear"
        );
    }

    #[test]
    fn private_struct_without_a_schema_is_ignored() {
        use std::fs;
        let dir = tempdir().unwrap();

        // Schema declares only [Server]
        fs::write(
            dir.path().join("schema.spar"),
            concat!("", "schema Server { port: int; };\n",),
        )
        .unwrap();

        // Config has [Server] (public) and private [Defaults]
        let src = concat!(
            "use mod schema;\n",
            "struct Server { port: int = 8080; };\n",
            "private struct Defaults { timeout: int = 30; };\n",
        );
        let program = parse_src(src);
        let result = validate_schema_imports(&program, dir.path());
        assert!(
            result.is_ok(),
            "a private struct with no schema must be ignored, got: {:?}",
            result.err()
        );
    }

    // ── Phase 3: expand_imports (selective import) ──────────────────────

    #[test]
    fn expand_imports_splices_selective_section_and_var() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            concat!(
                "export var version: string = \"1.0\";\n",
                "export struct Server { port: int = 8080; };\n",
                "var internal: int = 42;\n",
            ),
        )
        .unwrap();
        let src = r#"use mod shared::{ version, Server };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");

        assert!(
            program
                .items
                .iter()
                .all(|it| !matches!(it, TopLevelItem::Import(_))),
            "the consumed import decl must be removed"
        );
        assert!(program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::Var(v) if v.name == "version")));
        assert!(program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::Struct(s) if s.name == "Server")));
    }

    #[test]
    fn expand_imports_selective_items_lose_exported_flag() {
        // Regression: a section/var/function/type pulled in via selective
        // import must NOT keep the `exported`/`is_private` flags it had in
        // its own source file — otherwise it's indistinguishable from a
        // declaration the importing file made and exported itself, and
        // silently becomes part of the importing file's own emit output.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            concat!(
                "export var version: string = \"1.0\";\n",
                "export struct Server { port: int = 8080; };\n",
                "export function greet() -> string { return \"hi\"; };\n",
                "export struct PostgresType{ image: string; };\n",
            ),
        )
        .unwrap();
        let src = r#"use mod shared::{ version, Server, greet, PostgresType };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");

        for item in &program.items {
            match item {
                TopLevelItem::Var(v) => assert!(!v.exported, "spliced var must not stay exported"),
                TopLevelItem::Struct(s) => {
                    assert!(!s.exported, "spliced section must not stay exported");
                    assert!(
                        s.private,
                        "spliced section must become private (exempt from schema/emit)"
                    );
                }
                TopLevelItem::Function(f) => {
                    assert!(f.is_private, "spliced function must become private")
                }
                TopLevelItem::Type(t) => {
                    assert!(!t.exported, "spliced type must not stay exported")
                }
                _ => {}
            }
        }
    }

    #[test]
    fn expand_imports_selective_var_span_points_to_source_file() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export var greeting: string = \"hi\";\n",
        )
        .unwrap();
        let src = r#"use mod shared::{ greeting };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");

        let spliced_span = program
            .items
            .iter()
            .find_map(|it| {
                if let TopLevelItem::Var(v) = it {
                    Some(v.span.clone())
                } else {
                    None
                }
            })
            .expect("expected a spliced var");
        let source = crate::source_map::lookup(spliced_span.file).expect("source-tagged span");
        assert_eq!(
            std::path::Path::new(&source.path),
            dir.path().join("shared.spar")
        );
        assert_eq!(&source.text[spliced_span.start..spliced_span.end], "var");
    }

    #[test]
    fn expand_imports_multiple_selective_items_get_distinct_spans() {
        // Two names in one `import { A, B }` must not collapse to the
        // same position — each gets its own item's span.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export var a: string = \"a\";\nexport var b: string = \"b\";\n",
        )
        .unwrap();
        let src = r#"use mod shared::{ a, b };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");

        let a_span = program
            .items
            .iter()
            .find_map(|it| {
                if let TopLevelItem::Var(v) = it {
                    if v.name == "a" {
                        return Some(v.span.clone());
                    }
                }
                None
            })
            .expect("expected spliced var a");
        let b_span = program
            .items
            .iter()
            .find_map(|it| {
                if let TopLevelItem::Var(v) = it {
                    if v.name == "b" {
                        return Some(v.span.clone());
                    }
                }
                None
            })
            .expect("expected spliced var b");
        assert_ne!(
            a_span, b_span,
            "each spliced item must get its own distinct span"
        );
    }

    #[test]
    fn expand_imports_applies_as_rename() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export struct PostgresType{ image: string; };\n",
        )
        .unwrap();
        let src = r#"use mod shared::{ PostgresType as PgType };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");

        assert!(program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::Struct(t) if t.name == "PgType")));
        assert!(!program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::Struct(t) if t.name.ends_with("PostgresType"))));
    }

    #[test]
    fn expand_imports_rejects_non_exported_name() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("shared.spar"), "var internal: int = 42;\n").unwrap();
        let src = r#"use mod shared::{ internal };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let err = expand_imports(&mut program, &mut loader).unwrap_err();
        assert!(err.iter().any(|e| matches!(e, SparError::ResolveError { message, .. } if message.contains("not exported"))),
            "got: {:?}", err);
    }

    #[test]
    fn expand_imports_rejects_collision_with_existing_declaration() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export var host: string = \"remote\";\n",
        )
        .unwrap();
        let src = concat!(
            "var host: string = \"local\";\n",
            "use mod shared::{ host };\n",
        );
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        let err = expand_imports(&mut program, &mut loader).unwrap_err();
        assert!(err.iter().any(|e| matches!(e, SparError::ResolveError { message, .. } if message.contains("already"))),
            "got: {:?}", err);
    }

    // ── Phase 3: import type (Task 4) ────────────────────────────────────

    #[test]
    fn expand_imports_ordinary_selective_accepts_variables() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "export var host: string = \"x\";\n",
        )
        .unwrap();
        let src = r#"use mod shared::{ host };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).unwrap();
        assert!(program.items.iter().any(
            |item| matches!(item, crate::ast::TopLevelItem::Var(decl) if decl.name == "host")
        ));
    }

    #[test]
    fn expand_imports_type_selective_transitively_pulls_dependent_type() {
        // Regression: `import { FlutterType }` must silently bring in
        // `Libs` too — FlutterType's own field (`packages: Option<Libs>;`) needs
        // it, and the caller never asked to import Libs directly.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            concat!(
                "export struct Libs{ dependencies: Option<List<string>>; };\n",
                "export struct FlutterType{ projectName: string; packages: Option<Libs>; };\n",
            ),
        )
        .unwrap();
        let src = r#"use mod types::{ FlutterType };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let has_libs = program.items.iter().any(|it| {
            matches!(
                it, TopLevelItem::Struct(t) if t.name.ends_with("Libs")
            )
        });
        assert!(
            has_libs,
            "Libs must be transitively spliced in, got items: {:?}",
            program.items
        );
    }

    #[test]
    fn expand_imports_selective_transitively_pulls_section_type_binding() {
        // Regression: `import { Postgres }` where `Postgres -> PostgresType`
        // must silently bring in `PostgresType` too — the caller never
        // asked for it directly, it's load-bearing structure of the
        // section they did ask for.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("compose.spar"),
            concat!(
                "export struct PostgresType{ image: string; };\n",
                "export struct Postgres { connection: PostgresType = PostgresType(image: \"postgres:16\"); };\n",
            ),
        )
        .unwrap();
        let src = r#"use mod compose::{ Postgres };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let has_type = program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::Struct(t) if t.name.ends_with("PostgresType")));
        assert!(
            has_type,
            "PostgresType must be transitively spliced in, got items: {:?}",
            program.items
        );
    }

    #[test]
    fn expand_imports_rejects_private_type_in_public_field() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("compose.spar"),
            concat!(
                "private struct ProductionEnvironment { nodeEnv: string = \"production\"; };\n",
                "export struct Postgres { environment: ProductionEnvironment = ProductionEnvironment(); };\n",
            ),
        )
        .unwrap();
        let src = r#"use mod compose::{ Postgres };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());

        let errors = expand_imports(&mut program, &mut loader).unwrap_err();
        assert!(
            errors.iter().any(|error| error.to_string().contains(
                "public signature of 'Postgres' exposes private type 'ProductionEnvironment'"
            )),
            "{errors:?}"
        );
    }

    #[test]
    fn expand_imports_type_selective_can_import_an_enum_directly() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            "export enum Protocol { Http, Https };\n",
        )
        .unwrap();
        let src = r#"use mod types::{ Protocol };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let has_protocol = program.items.iter().any(|it| {
            matches!(
                it, TopLevelItem::Enum(e) if e.name == "Protocol"
            )
        });
        assert!(
            has_protocol,
            "Protocol enum must be spliced in, got items: {:?}",
            program.items
        );
    }

    #[test]
    fn expand_imports_named_selective_can_import_a_function_group() {
        // Regression: `import { X } from "...";` (plain named import, not
        // `import type`) didn't recognize functionGroup exports at all —
        // `available`/rename/localize/retag all skipped `FunctionGroup`.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("shared.spar"),
            "functionGroup EdgeInsect { function only() -> int { return 1; } };\n",
        )
        .unwrap();
        let src = r#"use mod shared::{ EdgeInsect };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let has_group = program.items.iter().any(|it| {
            matches!(
                it, TopLevelItem::FunctionGroup(g) if g.name == "EdgeInsect"
            )
        });
        assert!(
            has_group,
            "EdgeInsect functionGroup must be spliced in, got items: {:?}",
            program.items
        );
    }

    #[test]
    fn expand_imports_type_selective_transitively_pulls_dependent_enum() {
        // A type's field can reference an enum, not just another type —
        // the transitive pull must handle both.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            concat!(
                "export enum RestartPolicy { Always, Never };\n",
                "export struct Container{ name: string; restart: RestartPolicy; };\n",
            ),
        )
        .unwrap();
        let src = r#"use mod types::{ Container };"#;
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let has_restart_policy = program.items.iter().any(|it| {
            matches!(
                it, TopLevelItem::Enum(e) if e.name.ends_with("RestartPolicy")
            )
        });
        assert!(
            has_restart_policy,
            "RestartPolicy enum must be transitively spliced in, got items: {:?}",
            program.items
        );
    }

    // ── Phase 3: import type inside @SchemaFile (Task 5) ─────────────────

    #[test]
    fn validate_schema_imports_resolves_import_type_inside_schema_file() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            "export struct PostgresType{ image: string; };\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("schema.spar"),
            concat!(
                "",
                "use mod types::{ PostgresType };\n",
                "schema Postgres { image: string; };\n",
            ),
        )
        .unwrap();
        let src = concat!(
            "use mod schema;\n",
            "struct Postgres { image: string = \"postgres:16\"; };\n",
        );
        let program = parse_src(src);
        let result = validate_schema_imports(&program, dir.path());
        assert!(result.is_ok(), "got: {:?}", result.err());
    }

    #[test]
    fn selectively_imported_section_is_not_checked_against_schema() {
        // Direct regression for the reported bug: `import { Colors } from
        // "lib.spar";` (a section exported by lib.spar for cross-file
        // reuse, e.g. `Colors::red`) must NOT be treated as one of the
        // importing file's own top-level config sections — it should be
        // exempt from schema Rule 2 ("every section must be declared in
        // the schema"), the same way a `private [Section]` already is.
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("lib.spar"),
            "export struct Colors { red: string = \"#ff0000\"; };\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("schema.spar"),
            "schema Container { x: string; };\n",
        )
        .unwrap();
        let src = concat!(
            "use mod schema;\n",
            "use mod lib::{ Colors };\n",
            "struct Container {\n",
            "    x: string = Colors::red;\n",
            "};\n",
        );
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let result = validate_schema_imports(&program, dir.path());
        assert!(result.is_ok(), "got: {:?}", result.err());
    }

    // ── Phase 3: SchemaFrom (Task 6) ──────────────────────────────────────

    #[test]
    fn expand_schema_from_generates_equivalent_schema_section() {
        // Schema files can't declare `type` per the parser's own rule —
        // this test exercises `expand_schema_from` directly against a
        // hand-built Program rather than going through the parser, since
        // the type here stands in for one that arrived via `import type`.
        let mut program = Program {
            is_schema_file: true,
            load_env: None,
            no_env: false,
            shebang: None,
            items: vec![
                TopLevelItem::Type(crate::ast::TypeDecl {
                    type_parameters: Vec::new(),
                    name: "PostgresType".into(),
                    name_span: crate::error::Span::dummy(),
                    exported: true,
                    alias: None,
                    fields: vec![
                        crate::ast::TypeField {
                            name: "image".into(),
                            shape: crate::ast::TypeFieldShape::Primitive(crate::ast::SparType::Str),
                            default: None,
                            span: crate::error::Span::dummy(),
                        },
                        crate::ast::TypeField {
                            name: "port".into(),
                            shape: crate::ast::TypeFieldShape::Applied {
                                name: "Option".into(),
                                arguments: vec![crate::ast::SparType::Int],
                            },
                            default: None,
                            span: crate::error::Span::dummy(),
                        },
                    ],
                    span: crate::error::Span::dummy(),
                    end_line: 0,
                }),
                TopLevelItem::SchemaFrom(crate::ast::SchemaFromDecl {
                    name: "Postgres".into(),
                    source_type: "PostgresType".into(),
                    source_type_span: crate::error::Span::dummy(),
                    span: crate::error::Span::dummy(),
                }),
            ],
        };
        expand_schema_from(&mut program).expect("expand must succeed");

        assert!(!program
            .items
            .iter()
            .any(|it| matches!(it, TopLevelItem::SchemaFrom(_))));
        let generated = program
            .items
            .iter()
            .find_map(|it| {
                if let TopLevelItem::Schema(s) = it {
                    Some(s)
                } else {
                    None
                }
            })
            .expect("SchemaFrom must generate a Schema");
        assert_eq!(generated.name, "Postgres");
        assert_eq!(generated.fields.len(), 2);
        assert!(generated.fields.iter().any(|f| {
            f.name == "image"
                && matches!(
                    &f.shape,
                    crate::ast::SchemaFieldShape::Type(crate::ast::SparType::Str)
                )
        }));
        assert!(generated.fields.iter().any(|f| {
            f.name == "port"
                && matches!(
                    &f.shape,
                    crate::ast::SchemaFieldShape::Type(crate::ast::SparType::Applied { name, arguments })
                        if name == "Option" && arguments == &vec![crate::ast::SparType::Int]
                )
        }));
    }

    #[test]
    fn expand_schema_from_expands_named_type_reference_recursively() {
        let mut program = Program {
            is_schema_file: true,
            load_env: None,
            no_env: false,
            shebang: None,
            items: vec![
                TopLevelItem::Type(crate::ast::TypeDecl {
                    type_parameters: Vec::new(),
                    name: "Border".into(),
                    name_span: crate::error::Span::dummy(),
                    exported: true,
                    alias: None,
                    fields: vec![crate::ast::TypeField {
                        name: "width".into(),
                        shape: crate::ast::TypeFieldShape::Primitive(crate::ast::SparType::Int),
                        default: None,
                        span: crate::error::Span::dummy(),
                    }],
                    span: crate::error::Span::dummy(),
                    end_line: 0,
                }),
                TopLevelItem::Type(crate::ast::TypeDecl {
                    type_parameters: Vec::new(),
                    name: "Decoration".into(),
                    name_span: crate::error::Span::dummy(),
                    exported: true,
                    alias: None,
                    fields: vec![crate::ast::TypeField {
                        name: "border".into(),
                        shape: crate::ast::TypeFieldShape::Named("Border".into()),
                        default: None,
                        span: crate::error::Span::dummy(),
                    }],
                    span: crate::error::Span::dummy(),
                    end_line: 0,
                }),
                TopLevelItem::SchemaFrom(crate::ast::SchemaFromDecl {
                    name: "Deco".into(),
                    source_type: "Decoration".into(),
                    source_type_span: crate::error::Span::dummy(),
                    span: crate::error::Span::dummy(),
                }),
            ],
        };
        expand_schema_from(&mut program).expect("expand must succeed");

        let generated = program
            .items
            .iter()
            .find_map(|it| {
                if let TopLevelItem::Schema(s) = it {
                    Some(s)
                } else {
                    None
                }
            })
            .expect("SchemaFrom must generate a Schema");
        let border_field = generated
            .fields
            .iter()
            .find(|f| f.name == "border")
            .expect("border field");
        assert!(matches!(
            &border_field.shape,
            crate::ast::SchemaFieldShape::Type(crate::ast::SparType::Named(name)) if name == "Border"
        ));
    }

    #[test]
    fn expand_schema_from_errors_on_undeclared_type() {
        let mut program = Program {
            is_schema_file: true,
            load_env: None,
            no_env: false,
            shebang: None,
            items: vec![TopLevelItem::SchemaFrom(crate::ast::SchemaFromDecl {
                name: "Postgres".into(),
                source_type: "NoSuchType".into(),
                source_type_span: crate::error::Span::dummy(),
                span: crate::error::Span::dummy(),
            })],
        };
        let err = expand_schema_from(&mut program).unwrap_err();
        assert!(err.iter().any(|e| matches!(e, SparError::SchemaError { message, .. } if message.contains("NoSuchType"))),
            "got: {:?}", err);
    }

    #[test]
    fn validate_schema_imports_accepts_config_matching_schema_from() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            "export struct PostgresType{ image: string; };\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("schema.spar"),
            concat!(
                "",
                "use mod types::{ PostgresType };\n",
                "schema Postgres from PostgresType;\n",
            ),
        )
        .unwrap();
        let src = concat!(
            "use mod schema;\n",
            "struct Postgres { image: string = \"postgres:16\"; };\n",
        );
        let program = parse_src(src);
        let result = validate_schema_imports(&program, dir.path());
        assert!(result.is_ok(), "got: {:?}", result.err());
    }

    #[test]
    fn validate_schema_imports_accepts_enum_typed_field_via_schema_from() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            concat!(
                "export enum RestartPolicy { Always, Never };\n",
                "export struct ServiceType{ image: string; restart: RestartPolicy; };\n",
            ),
        )
        .unwrap();
        fs::write(
            dir.path().join("schema.spar"),
            concat!(
                "",
                "use mod types::{ ServiceType };\n",
                "schema Service from ServiceType;\n",
            ),
        )
        .unwrap();
        let src = concat!(
            "use mod schema;\n",
            "use mod types::{ RestartPolicy };\n",
            "struct Service { image: string = \"nginx\"; restart: RestartPolicy = RestartPolicy::Always; };\n",
        );
        let program = parse_src(src);
        let result = validate_schema_imports(&program, dir.path());
        assert!(result.is_ok(), "got: {:?}", result.err());
    }

    #[test]
    fn validate_schema_imports_rejects_config_missing_schema_from_field() {
        use std::fs;
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("types.spar"),
            "export struct PostgresType{ image: string; port: int; };\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("schema.spar"),
            concat!(
                "",
                "use mod types::{ PostgresType };\n",
                "schema Postgres from PostgresType;\n",
            ),
        )
        .unwrap();
        let src = concat!(
            "use mod schema;\n",
            "struct Postgres { image: string = \"postgres:16\"; };\n", // missing required `port`
        );
        let program = parse_src(src);
        let result = validate_schema_imports(&program, dir.path());
        assert!(result.is_err());
    }

    #[test]
    fn registered_bundled_package_resolves_before_lockfile_packages() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sparsh");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("config.spar"),
            "struct SparshConfig{ enabled: Option<bool>; };\n",
        )
        .unwrap();

        let mut roots = crate::compiler::BundledPackageRoots::default();
        roots.register("sparsh", root.clone()).unwrap();
        let loader = ImportLoader::new(temp.path()).with_bundled_packages(roots);
        let tokens = crate::Lexer::new(r#"use pkg sparsh::config::{ SparshConfig };"#)
            .tokenize()
            .unwrap();
        let program = crate::Parser::new(tokens).parse().unwrap();
        let crate::ast::TopLevelItem::Import(decl) = &program.items[0] else {
            panic!("expected import declaration");
        };

        let resolved = loader.resolve_import(decl).unwrap();
        assert_eq!(resolved.path, root.join("config.spar"));
    }

    #[test]
    fn registered_bundled_package_rejects_parent_escape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("sparsh");
        std::fs::create_dir_all(&root).unwrap();
        let mut roots = crate::compiler::BundledPackageRoots::default();
        roots.register("sparsh", root).unwrap();
        assert!(roots.resolve("sparsh/../secret").is_none());
    }

    #[test]
    fn imported_struct_is_not_an_implicit_output_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lib.spar"),
            "export struct Shared { x: int = 1; };\n",
        )
        .unwrap();
        let src = "use mod lib::{ Shared };\nstruct Mine { y: int = 2; };\nvar sparOutput: Record = { Mine: Mine(); };\n";
        let mut program = parse_src(src);
        let mut loader = ImportLoader::new(dir.path());
        expand_imports(&mut program, &mut loader).expect("expand must succeed");
        let mut saw_shared = false;
        for item in &program.items {
            if let TopLevelItem::Struct(s) = item {
                if s.name == "Shared" {
                    saw_shared = true;
                    assert!(s.private, "imported struct must remain local");
                }
            }
        }
        assert!(saw_shared, "Shared should have been spliced in");
    }

    fn schema_result(
        schema_src: &str,
        config_src: &str,
    ) -> Result<
        std::collections::HashMap<String, Vec<crate::ast::SchemaField>>,
        Vec<crate::error::SparError>,
    > {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("s.spar"), schema_src).unwrap();
        let program = parse_src(&format!("use mod s;\n{config_src}"));
        validate_schema_imports(&program, dir.path())
    }

    fn messages(errors: Vec<crate::error::SparError>) -> Vec<String> {
        errors.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn matched_struct_is_type_checked() {
        let errors = schema_result(
            "schema Server { host: string; port: int; };",
            "struct Server { host: string = \"h\"; };",
        )
        .unwrap_err();
        assert!(messages(errors).iter().any(|m| m.contains("port")));
    }

    #[test]
    fn struct_without_schema_is_ignored() {
        assert!(schema_result(
            "schema Server { host: string; };",
            "struct Server { host: string = \"h\"; };\nstruct Other { z: int = 1; };",
        )
        .is_ok());
    }

    #[test]
    fn missing_required_schema_struct_is_an_error() {
        let errors = schema_result(
            "schema Server { host: string; };",
            "struct Other { z: int = 1; };",
        )
        .unwrap_err();
        let joined = messages(errors).join("\n");
        assert!(joined.contains("schema `Server`"), "{joined}");
        assert!(
            joined.contains("has no matching struct in this file"),
            "{joined}"
        );
        assert!(!joined.contains("did you mean"), "{joined}");
    }

    #[test]
    fn missing_struct_suggests_a_close_name() {
        let errors = schema_result(
            "schema Server { host: string; };",
            "struct Servr { host: string = \"h\"; };",
        )
        .unwrap_err();
        assert!(messages(errors)
            .join("\n")
            .contains("did you mean `Servr`?"));
    }

    #[test]
    fn distant_names_get_no_suggestion() {
        let errors = schema_result(
            "schema Server { host: string; };",
            "struct Database { host: string = \"h\"; };",
        )
        .unwrap_err();
        assert!(!messages(errors).join("\n").contains("did you mean"));
    }

    #[test]
    fn option_schema_field_may_be_omitted() {
        assert!(schema_result("schema Cache { ttl: Option<int>; };", "struct Cache {};").is_ok());
    }

    #[test]
    fn private_struct_is_validated_against_its_schema() {
        let errors = schema_result(
            "schema Server { host: string; port: int; };",
            "private struct Server { host: string = \"h\"; };",
        )
        .unwrap_err();
        assert!(messages(errors).iter().any(|m| m.contains("port")));
    }

    #[test]
    fn duplicate_schema_names_across_imports_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.spar"),
            "schema Server { host: string; };",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.spar"), "schema Server { port: int; };").unwrap();
        let program = parse_src(
            "use mod a;\nuse mod b;\nstruct Server { host: string = \"h\"; port: int = 1; };\n",
        );
        let errors = validate_schema_imports(&program, dir.path()).unwrap_err();
        let joined = messages(errors).join("\n");
        assert!(
            joined.contains("schema `Server` is declared in both"),
            "{joined}"
        );
        assert!(joined.contains("'a'") && joined.contains("'b'"), "{joined}");
    }

    #[test]
    fn all_schema_errors_are_reported_together() {
        let errors = schema_result(
            "schema A { x: int; };\nschema B { y: int; };",
            "struct Unrelated { z: int = 1; };",
        )
        .unwrap_err();
        assert_eq!(errors.len(), 2);
    }
}
