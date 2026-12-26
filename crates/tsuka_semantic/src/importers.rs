//! Source files below the project root that `tsconfig.json` leaves out but that import one of its files, such as
//! tests or scripts in an excluded directory. Their calls are evidence: a parameter that such a file leaves out is not
//! overwide, whatever the program alone says.
//!
//! Code that the checker cannot read, such as a `.vue` file or another package of the workspace, gives only the names it
//! imports. What it does with them is unknown, so they count as public.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tsrs_core::{CompilerOptions, P, RESOLUTION_MODE_COMMON_JS, RESOLUTION_MODE_ESM, ResolutionMode, tspath};
use tsrs_module::{DefaultResolver, ResolutionHost, ResolverOptions, new_resolver};
use tsrs_tsoptions::ParseConfigHost;
use tsrs_vfs::FS;

/// The keywords and calls whose next string literal names a module; `import(` comes before its prefix `import`.
const LOADERS: &[&str] = &["from", "import(", "import", "require(", "requireActual(", "requireMock(", "importActual("];

/// Files that import modules but that the checker does not read.
const UNREAD_EXTENSIONS: &[&str] = &[".vue", ".svelte", ".astro", ".mdx"];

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
    /// What files that the checker cannot read import from the project.
    pub(crate) unread: Vec<UnreadImport>,
}

/// An import of a project file by code that is not checked.
pub(crate) struct UnreadImport {
    pub(crate) file: String,
    pub(crate) names: ImportedNames,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ImportedNames {
    /// `import * as api`, `import()`, `require()`.
    All,
    Listed(Vec<String>),
}

impl ImportedNames {
    pub(crate) fn listed(names: &[&str]) -> Self {
        ImportedNames::Listed(names.iter().map(|&name| name.to_owned()).collect())
    }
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
    walk(root, fs, &|dir| skipped.contains(dir), &|name| source(name) || is_unread(name), &mut files);
    let mut unread = Vec::new();
    let mut ambient: BTreeSet<String> = BTreeSet::new();
    let mut importers_of: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files.into_iter().filter(|file| !project.contains(file)) {
        let Some(text) = fs.read_file(&file) else {
            continue;
        };
        if is_unread(&file) {
            unread.extend(imports(&text).filter_map(|(names, specifier)| {
                let target = modules.resolve(specifier, &file).filter(|target| project.contains(*target))?;
                Some(UnreadImport { file: target.to_owned(), names })
            }));
            continue;
        }
        let imports: BTreeSet<&str> = imports(&text)
            .filter_map(|(_, specifier)| modules.resolve(specifier, &file))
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
    Importers { files: found.into_iter().collect(), ambient: ambient.into_iter().collect(), unread }
}

/// Whether the checker cannot read a file that imports modules.
pub(crate) fn is_unread(name: &str) -> bool {
    UNREAD_EXTENSIONS.iter().any(|extension| name.ends_with(extension))
}

/// Collects the files below `dir` whose names `source` accepts, but for those in directories that `skipped` accepts by
/// path, in dependencies and in hidden directories.
pub(crate) fn walk(
    dir: &str,
    fs: &dyn FS,
    skipped: &dyn Fn(&str) -> bool,
    source: &dyn Fn(&str) -> bool,
    out: &mut Vec<String>,
) {
    let entries = fs.get_accessible_entries(dir);
    out.extend(entries.files.iter().filter(|name| source(name)).map(|name| tspath::combine_paths(dir, &[name])));
    for name in entries.directories.iter().filter(|name| name.as_str() != "node_modules" && !name.starts_with('.')) {
        let path = tspath::combine_paths(dir, &[name]);
        if !skipped(&path) {
            walk(&path, fs, skipped, source, out);
        }
    }
}

/// What each import, re-export or module-loading call in `text` takes, and the module it names. A match in a comment or a
/// string only costs one resolution.
pub(crate) fn imports(text: &str) -> impl Iterator<Item = (ImportedNames, &str)> {
    let mut rest = text.as_bytes();
    let mut in_word = false;
    std::iter::from_fn(move || {
        while let Some((&byte, tail)) = rest.split_first() {
            let word_start = !in_word;
            in_word = is_word(byte);
            let loader_at = text.len() - rest.len();
            let load = std::mem::replace(&mut rest, tail);
            // Every loader starts with one of these: most bytes need no comparison.
            if !word_start || !matches!(byte, b'f' | b'i' | b'r') {
                continue;
            }
            let Some((loader, after)) =
                LOADERS.iter().find_map(|loader| Some((*loader, load.strip_prefix(loader.as_bytes())?)))
            else {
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
            if closing.first() == Some(&quote)
                && !specifier.is_empty()
                && let Ok(specifier) = std::str::from_utf8(specifier)
            {
                let names = match loader {
                    "from" => text.get(..loader_at).map_or(ImportedNames::All, imported_names),
                    // `import "./setup"` only runs the module.
                    "import" => ImportedNames::Listed(Vec::new()),
                    _ => ImportedNames::All,
                };
                return Some((names, specifier));
            }
        }
        None
    })
}

/// The names of the import or export clause that ends `text`: `type A, { b as c }` is `default` and `b`.
fn imported_names(text: &str) -> ImportedNames {
    let keyword_ends = |keyword: &str| {
        text.rmatch_indices(keyword).map(|(at, _)| (at, at + keyword.len())).find_map(|(at, end)| {
            let bytes = text.as_bytes();
            let starts = at.checked_sub(1).is_none_or(|before| !bytes.get(before).copied().is_some_and(is_word));
            (starts && !bytes.get(end).copied().is_some_and(is_word)).then_some(end)
        })
    };
    let Some(clause) = keyword_ends("import").max(keyword_ends("export")).and_then(|end| text.get(end..)) else {
        return ImportedNames::All;
    };
    if clause.contains('*') {
        return ImportedNames::All;
    }
    let (default, listed) = clause.split_once('{').unwrap_or((clause, ""));
    let is_default = !matches!(default.trim().trim_end_matches(',').trim_end(), "" | "type");
    let listed = listed.trim_end().trim_end_matches('}').split(',').filter_map(|item| {
        let item = item.trim();
        let mut words = item.strip_prefix("type ").unwrap_or(item).split_whitespace();
        words.next().map(str::to_owned)
    });
    ImportedNames::Listed(is_default.then(|| "default".to_owned()).into_iter().chain(listed).collect())
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

#[cfg(test)]
mod tests {
    use super::{ImportedNames, imports};

    #[test]
    fn imports_follow_import_keywords_and_loader_calls() {
        let text = "import { a } from \"./a.js\";\nimport './side';\nconst b = require('../lib/b');\n\
                    const c = await import(`./c`);\njest.requireActual('./d');\nconst platform = 'from';\n\
                    reimport('./no');\n";
        let specifiers: Vec<&str> = imports(text).map(|(_, specifier)| specifier).collect();
        assert_eq!(specifiers, ["./a.js", "./side", "../lib/b", "./c", "./d"]);
    }

    #[test]
    fn imports_name_what_they_take() {
        let taken = |text| imports(text).map(|(names, _)| names).collect::<Vec<_>>();
        let listed = ImportedNames::listed;
        assert_eq!(
            taken("import { x } from './x';\nimport type A, {\n  importAll,\n  type B as C,\n} from './a';\n"),
            [listed(&["x"]), listed(&["default", "importAll", "B"])]
        );
        assert_eq!(taken("export { a } from './a';\nimport type { T } from './t';"), [listed(&["a"]), listed(&["T"])]);
        assert_eq!(taken("import * as ns from './a';\nimport('./b');"), [ImportedNames::All, ImportedNames::All]);
        assert_eq!(taken("import './side';"), [listed(&[])]);
    }
}
