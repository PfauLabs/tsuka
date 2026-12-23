//! Source files below the project root that `tsconfig.json` leaves out but that import one of its files, such as
//! tests or scripts in an excluded directory. Their calls are evidence: a parameter that such a file leaves out is not
//! overwide, whatever the program alone says.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tsrs_core::{CompilerOptions, P, RESOLUTION_MODE_COMMON_JS, RESOLUTION_MODE_ESM, ResolutionMode, tspath};
use tsrs_module::{DefaultResolver, ResolutionHost, ResolverOptions, new_resolver};
use tsrs_tsoptions::ParseConfigHost;
use tsrs_vfs::FS;

/// The keywords and calls whose next string literal names a module; `import(` comes before its prefix `import`.
const LOADERS: &[&str] = &["from", "import(", "import", "require(", "requireActual(", "requireMock(", "importActual("];

pub(crate) struct Host {
    fs: Arc<dyn FS>,
    cwd: String,
}

impl Host {
    pub(crate) fn new(fs: Arc<dyn FS>, cwd: &str) -> Self {
        Host { fs, cwd: cwd.to_owned() }
    }
}

impl ResolutionHost for Host {
    fn fs(&self) -> &dyn FS {
        &*self.fs
    }

    fn get_current_directory(&self) -> &str {
        &self.cwd
    }
}

impl ParseConfigHost for Host {
    fn fs(&self) -> &dyn FS {
        &*self.fs
    }

    fn get_current_directory(&self) -> &str {
        &self.cwd
    }
}

/// Resolves module specifiers as the program's compiler options do.
pub(crate) struct Modules<'h> {
    resolver: DefaultResolver<'h>,
}

impl<'h> Modules<'h> {
    pub(crate) fn new(host: &'h Host, options: P<CompilerOptions>) -> Self {
        Modules { resolver: new_resolver(ResolverOptions::new(host, options)) }
    }

    /// The file that `specifier` names from `containing`, in CommonJS or ES module resolution.
    pub(crate) fn resolve(&self, specifier: &str, containing: &str) -> Option<&'static str> {
        [RESOLUTION_MODE_COMMON_JS, RESOLUTION_MODE_ESM]
            .into_iter()
            .find_map(|mode| self.resolve_in(specifier, containing, mode))
    }

    fn resolve_in(&self, specifier: &str, containing: &str, mode: ResolutionMode) -> Option<&'static str> {
        let (resolved, _) = self.resolver.resolve_module_name(specifier, containing, mode, None).ok()?;
        (resolved.is_resolved() && !resolved.is_external_library_import).then_some(resolved.resolved_file_name)
    }
}

/// The files below `root` that are not in `project` and import a file in it, directly or through another such file,
/// as a test does through a shared helper.
pub(crate) struct Importers {
    /// In path order.
    pub(crate) files: Vec<String>,
    /// The importers that declare globals or augment modules.
    pub(crate) ambient: Vec<String>,
}

pub(crate) fn importers(
    root: &str,
    fs: &dyn FS,
    modules: &Modules<'_>,
    options: &CompilerOptions,
    project: &BTreeSet<String>,
) -> Importers {
    let skipped: BTreeSet<String> = [&options.out_dir, &options.declaration_dir]
        .into_iter()
        .filter(|dir| !dir.is_empty())
        .map(|dir| {
            let mut path = tspath::get_normalized_absolute_path(dir, root);
            crate::trim_trailing_slashes_owned(&mut path);
            path
        })
        .collect();
    let allow_js = options.get_allow_js();
    let source = |name: &str| {
        tspath::has_implementation_ts_file_extension(name) || (allow_js && tspath::has_js_file_extension(name))
    };
    let mut files = Vec::new();
    walk(root, fs, &skipped, &source, &mut files);
    let mut ambient: BTreeSet<String> = BTreeSet::new();
    let mut importers_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files.into_iter().filter(|file| !project.contains(file)) {
        let Some(text) = fs.read_file(&file) else {
            continue;
        };
        let imports: BTreeSet<&str> = specifiers(&text)
            .filter_map(|specifier| modules.resolve(specifier, &file))
            .filter(|target| crate::is_own_path(root, target))
            .collect();
        if imports.is_empty() {
            continue;
        }
        if crate::declares_ambient(&text) {
            ambient.insert(file.clone());
        }
        for target in imports {
            importers_of.entry(target.to_owned()).or_default().push(file.clone());
        }
    }
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut pending: Vec<&String> = project.iter().filter_map(|target| importers_of.get(target)).flatten().collect();
    while let Some(file) = pending.pop() {
        if found.insert(file.clone()) {
            pending.extend(importers_of.get(file).into_iter().flatten());
        }
    }
    ambient.retain(|file| found.contains(file));
    Importers { files: found.into_iter().collect(), ambient: ambient.into_iter().collect() }
}

fn walk(dir: &str, fs: &dyn FS, skipped: &BTreeSet<String>, source: &dyn Fn(&str) -> bool, out: &mut Vec<String>) {
    let entries = fs.get_accessible_entries(dir);
    out.extend(entries.files.iter().filter(|name| source(name)).map(|name| tspath::combine_paths(dir, &[name])));
    for name in entries.directories.iter().filter(|name| name.as_str() != "node_modules" && !name.starts_with('.')) {
        let path = tspath::combine_paths(dir, &[name]);
        if !skipped.contains(&path) {
            walk(&path, fs, skipped, source, out);
        }
    }
}

/// The string literals that follow an import keyword or a module-loading call. A match in a comment or a string only
/// costs one resolution.
fn specifiers(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text.as_bytes();
    let mut in_word = false;
    std::iter::from_fn(move || {
        while let Some((&byte, tail)) = rest.split_first() {
            let word_start = !in_word;
            in_word = byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$');
            let text = std::mem::replace(&mut rest, tail);
            // Every loader starts with one of these: most bytes need no comparison.
            if !word_start || !matches!(byte, b'f' | b'i' | b'r') {
                continue;
            }
            let Some(after) = LOADERS.iter().find_map(|loader| text.strip_prefix(loader.as_bytes())) else {
                continue;
            };
            let Some((&quote, body)) =
                after.trim_ascii_start().split_first().filter(|(quote, _)| matches!(quote, b'"' | b'\'' | b'`'))
            else {
                continue;
            };
            let Some(len) = body.iter().position(|&byte| byte == quote || byte == b'\n') else {
                continue;
            };
            let (specifier, closing) = body.split_at(len);
            rest = closing.get(1..).unwrap_or_default();
            in_word = false;
            if closing.first() == Some(&quote) && !specifier.is_empty() {
                return std::str::from_utf8(specifier).ok();
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::specifiers;

    #[test]
    fn specifiers_follow_import_keywords_and_loader_calls() {
        let text = "import { a } from \"./a.js\";\nimport './side';\nconst b = require('../lib/b');\n\
                    const c = await import(`./c`);\njest.requireActual('./d');\nconst platform = 'from';\n\
                    reimport('./no');\n";
        assert_eq!(specifiers(text).collect::<Vec<_>>(), ["./a.js", "./side", "../lib/b", "./c", "./d"]);
    }
}
