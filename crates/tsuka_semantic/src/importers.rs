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
use tsrs_scanner::skip_trivia;
use tsrs_tsoptions::ParseConfigHost;
use tsrs_vfs::FS;

/// The keywords and calls whose next string literal names a module, and the `src` of a `<script>`; `import(` comes before
/// its prefix `import`.
const LOADERS: &[&str] =
    &["from", "import(", "import", "require(", "requireActual(", "requireMock(", "importActual(", "src="];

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
    walk_into(dir, fs, skipped, source, &mut vec![fs.realpath(dir)], out);
}

/// `walked` holds the real paths of the directory where the walk started and of the links it followed. A link to a place in
/// or above one of them leads to files that are found anyway, or has no end.
fn walk_into(
    dir: &str,
    fs: &dyn FS,
    skipped: &dyn Fn(&str) -> bool,
    source: &dyn Fn(&str) -> bool,
    walked: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    let entries = fs.get_accessible_entries(dir);
    out.extend(entries.files.iter().filter(|name| source(name)).map(|name| tspath::combine_paths(dir, &[name])));
    for name in entries.directories.iter().filter(|name| name.as_str() != "node_modules" && !name.starts_with('.')) {
        let path = tspath::combine_paths(dir, &[name]);
        if skipped(&path) {
            continue;
        }
        if entries.symlinks.as_ref().is_some_and(|links| links.contains(name)) {
            let real = fs.realpath(&path);
            let overlaps =
                |seen: &String| crate::under_root(seen, &real).is_some() || crate::under_root(&real, seen).is_some();
            if walked.iter().any(overlaps) {
                continue;
            }
            walked.push(real);
        }
        walk_into(&path, fs, skipped, source, walked, out);
    }
}

/// What each import, re-export or module-loading call in `text` takes, and the module it names. A match in a comment or a
/// string only costs one resolution.
pub(crate) fn imports(text: &str) -> impl Iterator<Item = (ImportedNames, &str)> {
    let mut rest = text.as_bytes();
    let mut in_word = false;
    let mut last_end = 0;
    std::iter::from_fn(move || {
        while let Some((&byte, tail)) = rest.split_first() {
            let word_start = !in_word;
            in_word = is_word(byte);
            let at = text.len() - rest.len();
            rest = tail;
            // Every loader starts with one of these: most bytes need no comparison.
            if !word_start || !matches!(byte, b'f' | b'i' | b'r' | b's') {
                continue;
            }
            let load = text.get(at..).unwrap_or_default();
            let Some((loader, after)) = LOADERS.iter().find_map(|loader| Some((*loader, load.strip_prefix(loader)?)))
            else {
                continue;
            };
            let after = after.get(skip_trivia(after, 0) as usize..).unwrap_or_default();
            let Some(quote) = after.chars().next().filter(|quote| matches!(quote, '"' | '\'' | '`')) else {
                continue;
            };
            let body = after.get(1..).unwrap_or_default();
            let Some((specifier, closing)) = body.find([quote, '\n']).and_then(|len| body.split_at_checked(len)) else {
                continue;
            };
            rest = closing.as_bytes().get(1..).unwrap_or_default();
            in_word = false;
            if closing.starts_with(quote) && !specifier.is_empty() {
                let since_last = text.get(last_end..at).unwrap_or_default();
                last_end = text.len() - rest.len();
                let names = match loader {
                    "from" => imported_names(since_last).unwrap_or(ImportedNames::All),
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

/// Where the comment that starts `text` ends.
fn comment_end(text: &str) -> Option<usize> {
    let (body, close) = match text.strip_prefix("//") {
        Some(line) => (line, "\n"),
        None => (text.strip_prefix("/*")?, "*/"),
    };
    Some(body.find(close).map_or(text.len(), |at| 2 + at + close.len()))
}

/// `text` with each comment replaced by a line break. It may start or end anywhere in a file, so a string without an end
/// is no string.
pub(crate) fn without_comments(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, found)) = rest.find(['/', '"', '\'', '`']).and_then(|at| rest.split_at_checked(at)) {
        code.push_str(before);
        if let Some(end) = comment_end(found) {
            code.push('\n');
            rest = found.get(end..).unwrap_or_default();
            continue;
        }
        let (kept, tail) = found.split_at_checked(string_end(found).unwrap_or(1)).unwrap_or((found, ""));
        code.push_str(kept);
        rest = tail;
    }
    code.push_str(rest);
    code
}

/// Where the string that starts `text` ends: after its closing quote, or after the line for one that has none.
fn string_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next().filter(|&(_, quote)| quote != '/')?;
    while let Some((at, char)) = chars.next() {
        if char == '\\' {
            chars.next();
        } else if char == quote || (char == '\n' && quote != '`') {
            return Some(at + 1);
        }
    }
    None
}

/// The names of the import or export clause that ends `text`: `type A, { b as c }` is `default` and `b`. `None` when it
/// takes the whole module or is not understood.
fn imported_names(text: &str) -> Option<ImportedNames> {
    let code = without_comments(text);
    let keyword_end = |keyword: &str| {
        code.rmatch_indices(keyword).map(|(at, _)| (at, at + keyword.len())).find_map(|(at, end)| {
            let bytes = code.as_bytes();
            let starts = at.checked_sub(1).is_none_or(|before| !bytes.get(before).copied().is_some_and(is_word));
            (starts && !bytes.get(end).copied().is_some_and(is_word)).then_some(end)
        })
    };
    let clause = code.get(keyword_end("import").max(keyword_end("export"))?..)?;
    let (default, listed) = match clause.split_once('{') {
        Some((default, listed)) => (default, listed.trim_end().strip_suffix('}')?),
        None => (clause, ""),
    };
    let default = default.trim().trim_end_matches(',').trim_end();
    let is_name = |text: &str| !text.contains(|other: char| other.is_ascii() && !is_word(other as u8));
    let default = match default.strip_prefix("type").map_or(default, str::trim_start) {
        "" => None,
        name if is_name(name) => Some("default".to_owned()),
        _ => return None,
    };
    let listed = listed.split(',').filter_map(|item| {
        let item = item.trim();
        let mut words = item.strip_prefix("type ").unwrap_or(item).split_whitespace();
        words.next().map(str::to_owned)
    });
    Some(ImportedNames::Listed(default.into_iter().chain(listed).collect()))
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
        assert_eq!(taken("<script src='./setup.ts'></script>"), [ImportedNames::All]);
    }

    #[test]
    fn comments_do_not_hide_names() {
        let taken = |text| imports(text).map(|(names, _)| names).collect::<Vec<_>>();
        let listed = ImportedNames::listed;
        assert_eq!(taken("import { load, // it's the loader\n other } from './a';"), [listed(&["load", "other"])]);
        assert_eq!(
            taken("import {\n  // eslint-disable-next-line import/no-deprecated\n  load,\n} from './a';"),
            [listed(&["load"])]
        );
        assert_eq!(taken("const all = 'src/*';\nimport { a, /* b, */ c } from './a';"), [listed(&["a", "c"])]);
        assert_eq!(taken("import(/* webpackChunkName: 'x' */ './a');"), [ImportedNames::All]);
        assert_eq!(taken("export const a = b, { c } = from './a';"), [ImportedNames::All]);
    }
}
