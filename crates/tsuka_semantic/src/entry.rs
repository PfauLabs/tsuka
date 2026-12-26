use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use tsrs_ast::{self as ast, Kind, ModifierFlags, SourceFile, Symbol, SymbolFlags};
use tsrs_checker::types::{ObjectFlags, SignatureKind, TypeFlags};
use tsrs_checker::{Checker, Type};
use tsrs_compiler::Program;
use tsrs_core::P;
use tsrs_core::context::Context;
use tsrs_core::tspath;
use tsrs_tsoptions::outputpaths::{ForceEmitPaths, get_output_paths_for};
use tsrs_vfs::FS;
use tsrs_vfs::vfsmatch::{Usage, new_spec_matcher};

use crate::Error;
use crate::extract::{enum_decl_of_type, key_of_declaration, resolve_alias};
use crate::facts::{Package, SymbolKey};
use crate::importers::{ImportedNames, UnreadImport, without_comments};
use crate::workspace::{self, is_repository_root, is_workspace_manifest};

const ASSET_EXTENSIONS: &[&str] = &[
    ".json", ".css", ".scss", ".less", ".svg", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".wasm", ".md", ".txt",
    ".html", ".map",
];
const SOURCE_EXTENSIONS: &[&str] = &[".ts", ".tsx", ".mts", ".cts"];
const NON_SOURCE_MODULE_EXTENSIONS: &[&str] = &[".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs"];
const EMIT_PREFIXES: &[&str] = &["dist/", "lib/", "build/", "out/"];

const BUNDLER_CONFIGS: &[&str] = &[
    "tsup.config.ts",
    "tsup.config.js",
    "tsup.config.mjs",
    "tsdown.config.ts",
    "tsdown.config.js",
    "tsdown.config.mjs",
];
const METHODS: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

const SERVER_DEPS: &[&str] = &[
    "express",
    "fastify",
    "koa",
    "hono",
    "@nestjs/core",
    "next",
    "nuxt",
    "@sveltejs/kit",
    "socket.io",
    "@trpc/server",
    "graphql",
    "apollo-server",
    "@apollo/server",
    "elysia",
    "@modelcontextprotocol/sdk",
    "@modelcontextprotocol/server",
];

pub(crate) struct PackageSurface {
    pub(crate) public: BTreeSet<SymbolKey>,
    /// Project types appearing in input (contravariant) positions of public APIs (e.g. parameters of exported
    /// functions), which external callers may construct or pass in.
    pub(crate) public_inputs: BTreeSet<SymbolKey>,
    pub(crate) cli_only_packages: BTreeSet<String>,
    pub(crate) packages: BTreeMap<String, Package>,
}

/// The declarations that code outside the package (or outside a workspace package in a monorepo) can reach through
/// entry points in `package.json`, plus packages that declare `"bin"` without any server/HTTP/realtime dependency.
pub(crate) fn public_declarations(
    root: &str,
    fs: &dyn FS,
    program: &Program,
    ctx: &Context,
    files: &[P<SourceFile>],
    unread: &[UnreadImport],
) -> Result<PackageSurface, Error> {
    let packages = group_by_package(root, fs, files);
    let by_output = files_by_output_path(program, files);
    let collector = EntryCollector { root, fs, by_output: &by_output };
    let mut entries = Vec::new();
    let mut imported: Vec<(P<SourceFile>, ImportedNames)> = Vec::new();
    for import in unread {
        if let Some(&file) = by_output.get(&import.file) {
            imported.push((file, import.names.clone()));
        }
    }
    // File-based routers call what a route file exports under the name of a method.
    imported.extend(
        files.iter().filter(|file| is_route_file(file.file_name())).map(|&file| (file, ImportedNames::listed(METHODS))),
    );
    let mut cli_only_packages = BTreeSet::new();
    let mut listed = BTreeMap::new();
    for (pkg_dir, pkg_files) in &packages {
        let manifest_path = tspath::combine_paths(pkg_dir, &["package.json"]);
        let Some(text) = fs.read_file(&manifest_path) else {
            continue;
        };
        let rel = crate::under_root(root, pkg_dir);
        let is_ancestor = rel.is_none();
        let is_root = rel == Some("");
        let manifest = match serde_json::from_str::<Value>(&text) {
            Ok(manifest) => manifest,
            // A nested or enclosing ancestor package with a broken manifest publishes nothing.
            Err(_) if !is_root => continue,
            Err(source) => return Err(Error::Manifest { path: manifest_path, source }),
        };
        listed.insert(rel.unwrap_or("").to_owned(), package(&manifest));
        let private = manifest.get("private") == Some(&Value::Bool(true));
        let nested = rel.is_some_and(|path| !path.is_empty());
        if is_cli_only_manifest(&manifest) {
            cli_only_packages.insert(rel.unwrap_or("").to_owned());
        }
        if is_root {
            let package = manifest.get("name").and_then(Value::as_str).unwrap_or("");
            imported.extend(workspace::imports_of(package, pkg_dir, fs).into_iter().filter_map(|(names, path)| {
                let path = if path.is_empty() { "index" } else { &path };
                Some((resolve_entry(pkg_dir, path, &by_output)?, names))
            }));
        }
        if nested && private {
            continue;
        }
        collector.collect(pkg_dir, is_ancestor, &manifest, private, pkg_files, &mut entries);
    }

    if entries.is_empty() && imported.is_empty() {
        return Ok(PackageSurface {
            public: BTreeSet::new(),
            public_inputs: BTreeSet::new(),
            cli_only_packages,
            packages: listed,
        });
    }

    let mut checker = program.get_type_checker(ctx);
    let mut public = BTreeSet::new();
    let mut public_inputs = BTreeSet::new();
    let mut exported = Vec::new();
    let mut visited: BTreeSet<&'static str> = BTreeSet::new();
    for file in entries {
        if visited.insert(file.get().file_name())
            && let Some(module) = file.symbol()
        {
            collect_exports(root, &mut checker, module, &ImportedNames::All, &mut visited, &mut public, &mut exported);
        }
    }
    for (file, names) in imported {
        if let Some(module) = file.symbol() {
            collect_exports(root, &mut checker, module, &names, &mut visited, &mut public, &mut exported);
        }
    }
    let mut exposure = Exposure {
        root,
        checker: &mut checker,
        public: &mut public,
        public_inputs: &mut public_inputs,
        walked: BTreeSet::new(),
        members_walked: BTreeSet::new(),
        pending: Vec::new(),
    };
    exposure.run(exported);
    Ok(PackageSurface { public, public_inputs, cli_only_packages, packages: listed })
}

fn is_route_file(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| matches!(name, "route.ts" | "route.tsx"))
}

/// The packages that may be missing: no place for code that this one needs.
fn optional_peers(manifest: &Value) -> BTreeSet<&str> {
    let peers = manifest.get("peerDependenciesMeta").and_then(Value::as_object);
    let is_optional = |peer: &Value| peer.get("optional").and_then(Value::as_bool).unwrap_or(false);
    peers.into_iter().flatten().filter(|(_, peer)| is_optional(peer)).map(|(name, _)| name.as_str()).collect()
}

fn package(manifest: &Value) -> Package {
    let sections = ["dependencies", "devDependencies", "peerDependencies"];
    let listed = sections.iter().filter_map(|&section| manifest.get(section)?.as_object());
    let optional = optional_peers(manifest);
    Package {
        name: manifest.get("name").and_then(Value::as_str).unwrap_or("").to_owned(),
        dependencies: listed
            .flat_map(|section| section.keys())
            .filter(|name| !optional.contains(name.as_str()))
            .cloned()
            .collect(),
    }
}

fn is_cli_only_manifest(manifest: &Value) -> bool {
    if manifest.get("bin").is_none() || manifest.get("exports").is_some() {
        return false;
    }
    let has_server_dep = ["dependencies", "peerDependencies", "optionalDependencies"].iter().any(|section| {
        manifest
            .get(*section)
            .and_then(Value::as_object)
            .is_some_and(|deps| deps.keys().any(|dep| SERVER_DEPS.contains(&dep.as_str())))
    });
    !has_server_dep
}

/// Groups each source file under its nearest package directory (up to `root`, or an enclosing ancestor package above
/// `root`) that contains a `package.json`.
fn group_by_package(root: &str, fs: &dyn FS, files: &[P<SourceFile>]) -> BTreeMap<String, Vec<P<SourceFile>>> {
    let mut package_of_dir: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut packages: BTreeMap<String, Vec<P<SourceFile>>> = BTreeMap::new();
    for &file in files {
        let dir = tspath::get_directory_path(file.file_name());
        if dir == file.file_name() {
            continue;
        }
        if let Some(package) = nearest_package(root, fs, &dir, &mut package_of_dir) {
            packages.entry(package).or_default().push(file);
        }
    }
    packages
}

/// The nearest directory from `dir` up to `root` — and above `root` up to `node_modules`, a `.git` repo boundary, or
/// the filesystem root — that holds a `package.json`, caching every visited ancestor. Ancestor manifests above `root`
/// that declare `"workspaces"` are ignored because a workspace root manifest is not the sub-project's own package.
fn nearest_package(root: &str, fs: &dyn FS, dir: &str, cache: &mut BTreeMap<String, Option<String>>) -> Option<String> {
    if let Some(cached) = cache.get(dir) {
        return cached.clone();
    }
    crate::under_root(root, dir)?;
    let mut visited = Vec::new();
    let mut cur = dir.to_owned();
    let found = loop {
        if let Some(cached) = cache.get(&cur) {
            break cached.clone();
        }
        let under = crate::under_root(root, &cur);
        let above_root = under.is_none();
        if above_root && cur.rsplit('/').next() == Some("node_modules") {
            break None;
        }
        let manifest = tspath::combine_paths(&cur, &["package.json"]);
        visited.push(cur.clone());
        if fs.file_exists(&manifest) && !(above_root && is_workspace_manifest(fs, &manifest)) {
            break Some(cur);
        }
        if (above_root || under == Some("")) && is_repository_root(fs, &cur) {
            break None;
        }
        let parent = tspath::get_directory_path(&cur);
        if parent == cur {
            break None;
        }
        cur = parent;
    };
    for ancestor in visited {
        cache.insert(ancestor, found.clone());
    }
    found
}

struct EntryCollector<'a> {
    root: &'a str,
    fs: &'a dyn FS,
    by_output: &'a BTreeMap<String, P<SourceFile>>,
}

impl EntryCollector<'_> {
    fn collect(
        &self,
        pkg_dir: &str,
        is_ancestor: bool,
        manifest: &Value,
        private: bool,
        pkg_files: &[P<SourceFile>],
        entries: &mut Vec<P<SourceFile>>,
    ) {
        let mut groups: Vec<Vec<&str>> = Vec::new();
        let mut root_group = Vec::new();
        // Package managers put the fields of `publishConfig` in place of the ones beside it when they publish.
        let manifests = [Some(manifest), manifest.get("publishConfig")];
        for field in ["main", "module", "types", "typings"] {
            for value in manifests.into_iter().flatten().filter_map(|manifest| manifest.get(field)) {
                collect_strings(value, &mut root_group);
            }
        }
        if !root_group.is_empty() {
            groups.push(root_group);
        }
        let [own, published] = manifests.map(|manifest| manifest?.get("exports"));
        own.into_iter().for_each(|exports| collect_export_groups(exports, &mut groups));
        let own_groups = groups.len();
        published.into_iter().for_each(|exports| collect_export_groups(exports, &mut groups));

        entries.extend(self.executables(pkg_dir, manifest));
        entries.extend(self.bundled(pkg_dir, pkg_files));
        let mut any_matched = false;
        let mut fallback_needed = false;
        for (position, group) in groups.iter().enumerate() {
            let code: Vec<&str> = group.iter().copied().filter(|s| is_code_specifier(s)).collect();
            if code.is_empty() {
                continue;
            }
            let mut has_pattern = false;
            let mut matched = Vec::new();
            for &specifier in &code {
                if specifier.contains('*') {
                    has_pattern = true;
                    match_wildcard_entries(pkg_dir, specifier, pkg_files, self.by_output, &mut matched);
                } else if let Some(file) = resolve_entry(pkg_dir, specifier, self.by_output) {
                    matched.push(file);
                }
            }
            if !matched.is_empty() || has_pattern {
                if !matched.is_empty() {
                    any_matched = true;
                }
                entries.extend(matched);
            } else if !private && (position < own_groups || own_groups == 0) {
                // The package is published, and its entry points are unknown. When only the ones of `publishConfig` are,
                // the fields beside it name the same modules.
                if !is_ancestor {
                    entries.extend(pkg_files.iter().copied());
                    return;
                }
                if code.iter().any(|specifier| specifier_targets_root(pkg_dir, self.root, self.fs, specifier)) {
                    fallback_needed = true;
                }
            }
        }
        if is_ancestor && !any_matched && fallback_needed {
            entries.extend(pkg_files.iter().copied());
        }
    }

    /// The source files of `bin`. These are CLI executables, not an API: one that has no source file, such as a JavaScript
    /// wrapper, does not make the entry points unknown.
    fn executables(&self, pkg_dir: &str, manifest: &Value) -> Vec<P<SourceFile>> {
        let mut bins = Vec::new();
        manifest.get("bin").into_iter().for_each(|bin| collect_strings(bin, &mut bins));
        let paths = bins.into_iter().filter(|specifier| !specifier.contains('*'));
        paths.filter_map(|specifier| resolve_entry(pkg_dir, specifier, self.by_output)).collect()
    }

    /// The source files that the configuration of tsup or tsdown names: the entries it bundles.
    fn bundled(&self, pkg_dir: &str, pkg_files: &[P<SourceFile>]) -> Vec<P<SourceFile>> {
        let configs =
            BUNDLER_CONFIGS.iter().filter_map(|name| self.fs.read_file(&tspath::combine_paths(pkg_dir, &[name])));
        configs
            .flat_map(|config| {
                let config = without_comments(&config);
                let literals = config.split(['"', '\'', '`']).skip(1).step_by(2);
                let (patterns, paths): (Vec<&str>, Vec<&str>) = literals
                    .filter(|text| SOURCE_EXTENSIONS.iter().any(|extension| text.ends_with(extension)))
                    .filter(|text| !text.starts_with('!'))
                    .partition(|text| text.contains('*'));
                let matcher =
                    new_spec_matcher(&patterns, pkg_dir, Usage::Files, self.fs.use_case_sensitive_file_names());
                let matched = pkg_files
                    .iter()
                    .copied()
                    .filter(|file| matcher.as_ref().is_some_and(|matcher| matcher.match_string(file.file_name())));
                paths
                    .into_iter()
                    .filter_map(|path| resolve_entry(pkg_dir, path, self.by_output))
                    .chain(matched)
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

fn match_wildcard_entries(
    pkg_dir: &str,
    specifier: &str,
    pkg_files: &[P<SourceFile>],
    by_output: &BTreeMap<String, P<SourceFile>>,
    matched: &mut Vec<P<SourceFile>>,
) {
    let rel = specifier.strip_prefix("./").unwrap_or(specifier);
    let prefix = rel.split('*').next().unwrap_or("");
    let stripped = EMIT_PREFIXES.iter().find_map(|emit| prefix.strip_prefix(emit)).unwrap_or(prefix);
    if stripped.is_empty() {
        matched.extend(pkg_files.iter().copied());
        return;
    }
    let src_prefix = format!("src/{stripped}");
    let mut pkg_set: Option<BTreeSet<&'static str>> = None;
    for &file in pkg_files {
        if let Some(file_rel) = crate::under_root(pkg_dir, file.file_name())
            && (file_rel.starts_with(stripped) || file_rel.starts_with(&src_prefix))
        {
            matched.push(file);
        }
    }
    // Also match emitted output paths belonging to `pkg_files` (e.g. `outDir: "dist/esm"`).
    let normalized = tspath::normalize_path(&tspath::combine_paths(pkg_dir, &[prefix]));
    let raw_prefix =
        if prefix.ends_with('/') && !normalized.ends_with('/') { format!("{normalized}/") } else { normalized };
    for (out_path, &file) in by_output {
        if out_path.starts_with(&raw_prefix) {
            let names = pkg_set.get_or_insert_with(|| pkg_files.iter().map(|f| f.get().file_name()).collect());
            if names.contains(file.get().file_name()) {
                matched.push(file);
            }
        }
    }
}

/// Whether an unmatched non-wildcard specifier in an enclosing ancestor `package.json` plausibly targets files under
/// `root`, rather than a sibling sub-project outside `root`.
fn specifier_targets_root(pkg_dir: &str, root: &str, fs: &dyn FS, specifier: &str) -> bool {
    let direct = tspath::normalize_path(&tspath::combine_paths(pkg_dir, &[specifier]));
    let candidates = entry_source_candidates(pkg_dir, specifier);

    let mut existing_outside = false;
    for candidate in &candidates {
        if fs.file_exists(candidate) {
            if crate::under_root(root, candidate).is_some() {
                return true;
            }
            existing_outside = true;
        }
    }
    if existing_outside {
        return false;
    }

    let is_dts = [".d.ts", ".d.mts", ".d.cts"].iter().any(|ext| specifier.ends_with(ext));
    if is_dts && fs.file_exists(&direct) && crate::under_root(root, &direct).is_none() {
        return false;
    }

    crate::under_root(root, &direct).is_some()
        || candidates.iter().any(|candidate| crate::under_root(root, candidate).is_some())
}

/// One group for each subpath of a subpath map (`{ ".": ..., "./utils": ... }`), or one for the whole field.
fn collect_export_groups<'a>(exports: &'a Value, groups: &mut Vec<Vec<&'a str>>) {
    let subpaths: Vec<&'a Value> = match exports {
        Value::Object(map) if map.keys().any(|key| key.starts_with('.')) => map.values().collect(),
        _ => vec![exports],
    };
    for value in subpaths {
        let mut group = Vec::new();
        collect_strings(value, &mut group);
        if !group.is_empty() {
            groups.push(group);
        }
    }
}

fn is_code_specifier(specifier: &str) -> bool {
    let bytes = specifier.as_bytes();
    !ASSET_EXTENSIONS.iter().any(|ext| {
        bytes
            .len()
            .checked_sub(ext.len())
            .and_then(|start| bytes.get(start..))
            .is_some_and(|tail| tail.eq_ignore_ascii_case(ext.as_bytes()))
    })
}

fn resolve_entry(pkg_dir: &str, specifier: &str, by_output: &BTreeMap<String, P<SourceFile>>) -> Option<P<SourceFile>> {
    let path = tspath::normalize_path(&tspath::combine_paths(pkg_dir, &[specifier]));
    if let Some(&file) = by_output.get(&path).or_else(|| by_output.get(&format!("{path}.js"))) {
        return Some(file);
    }
    entry_source_candidates(pkg_dir, specifier).into_iter().find_map(|candidate| by_output.get(&candidate).copied())
}

fn entry_source_candidates(pkg_dir: &str, specifier: &str) -> Vec<String> {
    let rel = specifier.strip_prefix("./").unwrap_or(specifier);
    let stem = strip_module_extension(rel);
    let mut stems = Vec::new();
    let push_with_index = |stems: &mut Vec<String>, base: &str| {
        if !stems.iter().any(|existing| existing == base) {
            stems.push(base.to_owned());
        }
        if !base.is_empty() && base != "index" && !base.ends_with("/index") {
            let index = format!("{base}/index");
            if !stems.contains(&index) {
                stems.push(index);
            }
        }
    };
    push_with_index(&mut stems, stem);
    for prefix in EMIT_PREFIXES {
        if let Some(rest) = stem.strip_prefix(prefix) {
            push_with_index(&mut stems, &format!("src/{rest}"));
            push_with_index(&mut stems, rest);
            if let Some((_, leaf)) = rest.rsplit_once('/')
                && !leaf.is_empty()
                && leaf != "index"
            {
                let sub_index = format!("src/{leaf}/index");
                if !stems.contains(&sub_index) {
                    stems.push(sub_index);
                }
            }
        }
    }
    if !stem.contains('/') {
        push_with_index(&mut stems, &format!("src/{stem}"));
    }
    let mut paths = Vec::with_capacity(stems.len() * SOURCE_EXTENSIONS.len());
    for candidate in stems {
        for ext in SOURCE_EXTENSIONS {
            let file_rel = format!("{candidate}{ext}");
            paths.push(tspath::normalize_path(&tspath::combine_paths(pkg_dir, &[&file_rel])));
        }
    }
    paths
}

fn strip_module_extension(path: &str) -> &str {
    NON_SOURCE_MODULE_EXTENSIONS
        .iter()
        .chain(SOURCE_EXTENSIONS)
        .find_map(|extension| path.strip_suffix(extension))
        .unwrap_or(path)
}

fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text.as_str()),
        Value::Object(map) => map.values().for_each(|value| collect_strings(value, out)),
        Value::Array(items) => items.iter().for_each(|value| collect_strings(value, out)),
        _ => {}
    }
}

/// Each source file under its own path and the paths of the JavaScript and declarations emitted for it.
fn files_by_output_path(program: &Program, files: &[P<SourceFile>]) -> BTreeMap<String, P<SourceFile>> {
    let options = program.options();
    let mut by_path = BTreeMap::new();
    for &file in files {
        let outputs = get_output_paths_for(
            file,
            &options,
            program,
            ForceEmitPaths { dts: true, js: true, declaration_map: false },
        );
        for path in [file.file_name(), outputs.js_file_path(), outputs.declaration_file_path()] {
            if !path.is_empty() {
                by_path.insert(tspath::normalize_path(path), file);
            }
        }
    }
    by_path
}

/// Adds what `module` exports under one of `names` to `public`, with the exports of the modules and namespaces it exports in turn.
fn collect_exports(
    root: &str,
    checker: &mut Checker,
    module: P<Symbol>,
    names: &ImportedNames,
    visited: &mut BTreeSet<&'static str>,
    public: &mut BTreeSet<SymbolKey>,
    exported: &mut Vec<P<Symbol>>,
) {
    for export in checker.get_exports_of_module_exported(module) {
        if matches!(names, ImportedNames::Listed(names) if !names.iter().any(|name| name == export.name())) {
            continue;
        }
        let target = resolve_alias(checker, export);
        let Some(&declaration) = target.declarations().first() else {
            continue;
        };
        if declaration.kind() == Kind::SourceFile {
            if visited.insert(declaration.as_source_file_p().get().file_name()) {
                collect_exports(root, checker, target, &ImportedNames::All, visited, public, exported);
            }
        } else if let Some(key) = key_of_declaration(root, declaration)
            && public.insert(key)
        {
            exported.push(target);
            if target.flags().intersects(SymbolFlags::NamespaceModule | SymbolFlags::ValueModule) {
                collect_exports(root, checker, target, &ImportedNames::All, visited, public, exported);
            }
        }
    }
}

/// The project declarations that code outside the package receives through the types of what it exports:
/// `export interface Client { rci: Rci }` hands out `Rci`, and every public member of it, though nothing exports
/// `Rci` by name. A parameter type is what outside code passes in, so it is not handed out, but a callback
/// parameter's own parameters are.
struct Exposure<'a> {
    root: &'a str,
    checker: &'a mut Checker,
    public: &'a mut BTreeSet<SymbolKey>,
    public_inputs: &'a mut BTreeSet<SymbolKey>,
    /// Each type with whether outside code receives it (`true`) or passes it in.
    walked: BTreeSet<(P<Type>, bool)>,
    /// The project types whose members were walked, once each and for each direction: as an instance type, or as
    /// the anonymous type of a class's constructor or a function. Each instantiation of a generic type still has
    /// its arguments walked.
    members_walked: BTreeSet<(P<Symbol>, bool, bool)>,
    pending: Vec<(P<Type>, bool)>,
}

impl Exposure<'_> {
    fn run(&mut self, exported: Vec<P<Symbol>>) {
        for symbol in exported {
            let flags = symbol.flags();
            if flags.intersects(SymbolFlags::Class | SymbolFlags::Interface | SymbolFlags::TypeAlias) {
                let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
                self.pending.push((declared, true));
            }
            if flags.intersects(SymbolFlags::Value) {
                let value = self.checker.get_type_of_symbol_exported(symbol);
                self.pending.push((value, true));
            }
        }
        while let Some((t, out)) = self.pending.pop() {
            self.walk(t, out);
        }
    }

    fn walk(&mut self, t: P<Type>, out: bool) {
        if !self.walked.insert((t, out)) {
            return;
        }
        if let Some(alias) = t.alias().and_then(|alias| alias.symbol())
            && let Some(key) = alias.declarations().first().and_then(|&d| key_of_declaration(self.root, d))
        {
            if out {
                self.public.insert(key);
            } else {
                self.public_inputs.insert(key);
            }
        }
        if t.flags().intersects(TypeFlags::EnumLike)
            && let Some(key) = enum_decl_of_type(t).and_then(|d| key_of_declaration(self.root, d))
        {
            if out {
                self.public.insert(key);
            } else {
                self.public_inputs.insert(key);
            }
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            self.pending.extend(t.types().iter().map(|&part| (part, out)));
            return;
        }
        if !t.flags().contains(TypeFlags::Object) {
            return;
        }
        if t.object_flags().contains(ObjectFlags::Reference) {
            let arguments = self.checker.get_type_arguments_exported(t);
            self.pending.extend(arguments.iter().map(|&argument| (argument, out)));
        }
        // A lib type such as `Promise<Rci>` hands out its type arguments, not its own members.
        let Some(symbol) = t.symbol() else {
            return;
        };
        let Some(key) =
            symbol.declarations().first().and_then(|&declaration| key_of_declaration(self.root, declaration))
        else {
            return;
        };
        if out {
            self.public.insert(key);
        } else {
            self.public_inputs.insert(key);
        }
        if !self.members_walked.insert((symbol, t.object_flags().contains(ObjectFlags::Anonymous), out)) {
            return;
        }
        for &property in self.checker.get_properties_of_type_exported(t) {
            let hidden = property.declarations().first().is_some_and(|&declaration| {
                ast::has_syntactic_modifier(declaration, ModifierFlags::Private | ModifierFlags::Protected)
                    || declaration.name().is_some_and(|name| name.kind() == Kind::PrivateIdentifier)
            });
            if !hidden {
                let property_type = self.checker.get_type_of_symbol_exported(property);
                self.pending.push((property_type, out));
            }
        }
        for kind in [SignatureKind::Call, SignatureKind::Construct] {
            for &signature in self.checker.get_signatures_of_type_exported(t, kind) {
                for &parameter in signature.parameters() {
                    let parameter_type = self.checker.get_type_of_symbol_exported(parameter);
                    self.pending.push((parameter_type, !out));
                }
                let returned = self.checker.get_return_type_of_signature(signature);
                self.pending.push((returned, out));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::TempDir;
    use crate::{Error, Options, analyze};

    #[test]
    fn only_a_broken_root_manifest_stops_the_analysis() {
        let dir = TempDir::new("broken-manifests");
        let fixture = dir.path().join("tests/fixtures/broken");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
        std::fs::write(dir.path().join("package.json"), r#"{ "main": "src/index.ts" }"#).unwrap();
        std::fs::write(dir.path().join("src/index.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(fixture.join("package.json"), "{ broken").unwrap();
        std::fs::write(fixture.join("index.ts"), "export const b = 2;\n").unwrap();
        let facts = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let public: Vec<_> = facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(public, ["a"]);

        std::fs::write(dir.path().join("package.json"), "{ broken").unwrap();
        let result = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() });
        assert!(matches!(result, Err(Error::Manifest { .. })), "{result:?}");
    }

    #[test]
    fn ancestor_package_manifest_resolves_subproject_exports_without_leaking_siblings() {
        let dir = TempDir::new("ancestor-manifest");
        let pkg = dir.path().join("packages/vite");
        let node = pkg.join("src/node");
        let runner = pkg.join("src/module-runner");
        let client = pkg.join("src/client");
        std::fs::create_dir_all(&node).unwrap();
        std::fs::create_dir_all(&runner).unwrap();
        std::fs::create_dir_all(&client).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            r#"{
                "name": "vite",
                "bin": { "vite": "bin/vite.js" },
                "exports": {
                    ".": "./dist/node/index.js",
                    "./client": { "types": "./client.d.ts" },
                    "./module-runner": "./dist/node/module-runner.js",
                    "./dist/client/*": "./dist/client/*",
                    "./types/*": { "types": "./types/*" }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(pkg.join("client.d.ts"), "export interface ClientApi {}\n").unwrap();

        std::fs::write(node.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(node.join("index.ts"), "export const publicNode = 1;\n").unwrap();
        std::fs::write(node.join("helper.ts"), "export const internalNode = 2;\n").unwrap();

        std::fs::write(runner.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(runner.join("index.ts"), "export const publicRunner = 3;\n").unwrap();
        std::fs::write(runner.join("helper.ts"), "export const internalRunner = 4;\n").unwrap();

        std::fs::write(client.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(client.join("client.ts"), "export const publicClient = 5;\n").unwrap();

        let node_facts = analyze(&node, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let node_public: Vec<_> = node_facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(node_public, ["publicNode"]);
        assert!(node_facts.cli_only_packages.is_empty(), "library with exports is not cli-only");

        let runner_facts = analyze(&runner, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let runner_public: Vec<_> = runner_facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(runner_public, ["publicRunner"]);
        assert!(runner_facts.cli_only_packages.is_empty(), "library with exports is not cli-only");

        let client_facts = analyze(&client, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let client_public: Vec<_> = client_facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(client_public, ["publicClient"]);

        // An ancestor CLI-only package (`bin` without `exports` or server deps) still records `""` as cli-only.
        let cli_pkg = dir.path().join("packages/my-cli");
        let cli_src = cli_pkg.join("src");
        std::fs::create_dir_all(&cli_src).unwrap();
        std::fs::write(cli_pkg.join("package.json"), r#"{ "name": "my-cli", "bin": "./dist/cli.js" }"#).unwrap();
        std::fs::write(cli_src.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(cli_src.join("cli.ts"), "export const run = () => {};\n").unwrap();
        let cli_facts = analyze(&cli_src, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        assert_eq!(cli_facts.cli_only_packages.iter().map(String::as_str).collect::<Vec<_>>(), [""]);
    }

    #[test]
    fn ancestor_walk_ignores_workspace_root_and_stops_at_git_boundary() {
        let dir = TempDir::new("ancestor-boundaries");
        // Workspace root manifest above `root` is ignored.
        let ws = dir.path().join("workspace");
        let app = ws.join("packages/app");
        std::fs::create_dir_all(ws.join(".git")).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            ws.join("package.json"),
            r#"{ "name": "mono", "workspaces": ["packages/*"], "main": "./packages/app/index.ts" }"#,
        )
        .unwrap();
        std::fs::write(app.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(app.join("index.ts"), "export const x = 1;\n").unwrap();
        let ws_facts = analyze(&app, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        assert!(ws_facts.public.is_empty(), "workspace root must be ignored: {:?}", ws_facts.public);

        // `.git` file (worktree) stops ancestor walk before reaching outer package.json.
        let outer = dir.path().join("outer");
        let inner = outer.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(outer.join("package.json"), r#"{ "name": "outer", "main": "./inner/index.ts" }"#).unwrap();
        std::fs::write(inner.join(".git"), "gitdir: ../.git/worktrees/inner\n").unwrap();
        std::fs::write(inner.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(inner.join("index.ts"), "export const y = 2;\n").unwrap();
        let inner_facts = analyze(&inner, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        assert!(inner_facts.public.is_empty(), ".git boundary must stop walk: {:?}", inner_facts.public);

        // Repo root's own non-workspace package.json is still found before stopping at `.git`.
        let repo = dir.path().join("repo");
        let src = repo.join("src");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(repo.join("package.json"), r#"{ "name": "lib", "main": "./dist/index.js" }"#).unwrap();
        std::fs::write(src.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(src.join("index.ts"), "export const z = 3;\n").unwrap();
        let repo_facts = analyze(&src, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let repo_public: Vec<_> = repo_facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(repo_public, ["z"]);
    }

    #[test]
    fn broken_ancestor_manifest_does_not_fail_analysis() {
        let dir = TempDir::new("broken-ancestor");
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path().join("package.json"), "{ broken").unwrap();
        std::fs::write(sub.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(sub.join("index.ts"), "export const a = 1;\n").unwrap();
        let facts = analyze(&sub, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        assert!(facts.public.is_empty());
    }

    #[test]
    fn mcp_server_dependencies_exclude_package_from_cli_only() {
        for dep in ["@modelcontextprotocol/sdk", "@modelcontextprotocol/server"] {
            let dir = TempDir::new(dep.replace(['@', '/'], "-").as_str());
            std::fs::create_dir_all(dir.path().join("src")).unwrap();
            std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
            std::fs::write(
                dir.path().join("package.json"),
                format!(
                    r#"{{ "name": "mcp", "bin": {{ "mcp": "bin/cli.js" }}, "dependencies": {{ "{dep}": "^1.0.0" }} }}"#
                ),
            )
            .unwrap();
            std::fs::write(dir.path().join("src/index.ts"), "export const ok = true;\n").unwrap();
            let facts = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() }).unwrap();
            assert!(facts.cli_only_packages.is_empty(), "{dep} must not be cli-only");
        }
    }

    #[test]
    fn library_with_bin_and_exports_is_not_cli_only_and_unmatched_ancestor_subpath_does_not_leak() {
        let dir = TempDir::new("lib-bin-exports");
        let node_dir = dir.path().join("src/node");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
                "name": "vite-like",
                "bin": { "vite-like": "bin/cli.js" },
                "exports": {
                    ".": "./dist/node/index.js",
                    "./internal": "./dist/node/internal.js"
                }
            }"#,
        )
        .unwrap();
        std::fs::write(node_dir.join("tsconfig.json"), r#"{ "include": ["."] }"#).unwrap();
        std::fs::write(node_dir.join("index.ts"), "export { publicFn } from './api.js';\n").unwrap();
        std::fs::write(node_dir.join("api.ts"), "export function publicFn() { return 1; }\n").unwrap();
        std::fs::write(node_dir.join("internalIndex.ts"), "export function internalFn() { return 2; }\n").unwrap();

        let facts = analyze(&node_dir, &Options { checkers: Some(1), ..Options::default() }).unwrap();
        assert!(facts.cli_only_packages.is_empty(), "package with exports must not be cli-only");
        let public_names: Vec<_> = facts.public.iter().map(|key| key.name.as_ref()).collect();
        assert_eq!(public_names, ["publicFn"], "unmatched ./internal must not mark all subproject files public");
    }
}
