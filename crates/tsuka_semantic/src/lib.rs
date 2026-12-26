//! Whole-program semantic fact extraction for TypeScript projects via `tsrs`.
//!
//! # Process-wide `tsrs` state
//!
//! The first call into this crate initializes two process-wide `tsrs` settings via a `Once` guard:
//! `tsrs_core::fast::set_enabled(true)` and `tsrs_compiler::use_go_default_checker_count()`. These remain active for
//! the lifetime of the process and affect all subsequent `tsrs` programs created in the same process.

pub mod code;
mod entry;
mod extract;
pub mod facts;
mod importers;
mod overlay;
mod workspace;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, Once, OnceLock, PoisonError};

use serde_json::Value;
use tsrs_ast::{Diagnostic, SourceFile};
use tsrs_compiler::{Program, ProgramOptions, new_compiler_host};
use tsrs_core::context::Context;
use tsrs_core::{CompilerOptions, P, tspath};
use tsrs_tsoptions::get_parsed_command_line_of_config_file;
use tsrs_vfs::{FS, bundled, osvfs};

use crate::facts::{Location, ProgramFacts, TypeError};
use crate::owned::OwnedProgram;

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Io { path: String, source: std::io::Error },
    Manifest { path: String, source: serde_json::Error },
    TsConfig { path: String, message: String },
    NoSourceFiles { path: String },
    NoTypeScriptFiles { root: String },
    Thread(std::io::Error),
    Compiler(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "{path}: {source}"),
            Self::Manifest { path, source } => write!(f, "{path}: {source}"),
            Self::TsConfig { path, message } => write!(f, "{path}: {message}"),
            Self::NoSourceFiles { path } => write!(
                f,
                "{path} includes no source files; if it only references other projects, run tsuka on each of them"
            ),
            Self::NoTypeScriptFiles { root } => write!(
                f,
                "{root} has no tsconfig.json and no .ts, .tsx, .mts or .cts files outside node_modules, dist and build"
            ),
            Self::Thread(source) => write!(f, "cannot start the analysis thread: {source}"),
            Self::Compiler(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Manifest { source, .. } => Some(source),
            Self::Thread(source) => Some(source),
            Self::TsConfig { .. } | Self::NoSourceFiles { .. } | Self::NoTypeScriptFiles { .. } | Self::Compiler(_) => {
                None
            }
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// The number of checkers; `None` lets tsrs choose.
    pub checkers: Option<usize>,
    /// Keep the code of functions as trees, for the rule that compares code that differs.
    pub code: bool,
}

/// An in-memory override for a single project file path during overlay analysis or diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOverride {
    /// Replace (or virtually create) the file with the given UTF-8 contents.
    Replace(String),
    /// Hide the file as if it had been removed from disk.
    Delete,
}

/// The stack that the `tsrs` CLI gives its checkers. They recurse deeply, as does the extraction of facts, and a
/// pool of one checker runs on the calling thread.
const STACK_SIZE: usize = 512 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Diagnostics {
    Skip,
    Collect,
}

/// Reads the project whose `tsconfig.json` is in `root` and describes it as facts.
pub fn analyze(root: &Path, options: &Options) -> Result<ProgramFacts, Error> {
    let empty = BTreeMap::new();
    analyze_overlay(root, options, &empty)
}

/// Reads the project with in-memory file overrides and describes it as facts.
pub fn analyze_overlay(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
) -> Result<ProgramFacts, Error> {
    run_on_worker(|| analyze_here(root, options, overlay, Diagnostics::Skip).map(|(facts, _)| facts))
}

/// Reads the project from disk, returning both extracted facts and TypeScript compiler errors for the project's own
/// source files.
pub fn analyze_with_diagnostics(root: &Path, options: &Options) -> Result<(ProgramFacts, Vec<TypeError>), Error> {
    let empty = BTreeMap::new();
    analyze_overlay_with_diagnostics(root, options, &empty)
}

/// Reads the project with in-memory file overrides, returning both extracted facts and TypeScript compiler errors for
/// the project's own source files.
pub fn analyze_overlay_with_diagnostics(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
) -> Result<(ProgramFacts, Vec<TypeError>), Error> {
    run_on_worker(|| analyze_here(root, options, overlay, Diagnostics::Collect))
}

/// Checks the project with in-memory file overrides and returns TypeScript compiler errors for the project's own
/// source files without extracting lint facts.
pub fn diagnose(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
) -> Result<Vec<TypeError>, Error> {
    run_on_worker(|| diagnose_here(root, options, overlay))
}

fn run_on_worker<T: Send>(job: impl FnOnce() -> Result<T, Error> + Send) -> Result<T, Error> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("tsuka".into())
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, job)
            .map_err(Error::Thread)?;
        worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn analyze_here(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
    diagnostics: Diagnostics,
) -> Result<(ProgramFacts, Vec<TypeError>), Error> {
    let (loaded, outside) = load_own_files(root, options, overlay)?;
    let surface = entry::public_declarations(
        &loaded.root,
        &*loaded.fs,
        &loaded.program,
        &loaded.ctx,
        &loaded.files,
        &outside.unread,
    )?;
    let (mut files_facts, mut raw_errors) = extract_facts(&loaded, &surface.public, options, diagnostics)?;
    let fake_timers_everywhere = fake_timers_everywhere(&loaded.root, &*loaded.fs);
    let project: BTreeSet<String> = files_facts.iter().map(|facts| facts.path.clone()).collect();
    let (root, program_files) = into_project_files(loaded);
    for_each_outside_program(&root, options, overlay, &outside, &program_files, |outside| {
        let (mut facts, errors) = extract_facts(outside, &surface.public, options, diagnostics)?;
        facts.iter_mut().for_each(|facts| keep_project_evidence(facts, &project));
        files_facts.extend(facts);
        raw_errors.extend(errors);
        Ok(())
    })?;
    files_facts.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((
        ProgramFacts {
            files: files_facts,
            public: surface.public,
            public_inputs: surface.public_inputs,
            fake_timers_everywhere,
            cli_only_packages: surface.cli_only_packages,
            packages: surface.packages,
        },
        finish_errors(raw_errors),
    ))
}

fn extract_facts(
    loaded: &LoadedProgram,
    public: &BTreeSet<facts::SymbolKey>,
    options: &Options,
    diagnostics: Diagnostics,
) -> Result<(Vec<facts::FileFacts>, Vec<TypeError>), Error> {
    let results = Mutex::new((Vec::with_capacity(loaded.files.len()), Vec::new()));
    let caches = Mutex::new(BTreeMap::new());
    let structural_owners = OnceLock::new();
    let host = importers::Host::new(Arc::clone(&loaded.fs), &loaded.root);
    let modules = importers::Modules::new(&host, loaded.program.options());
    let compiler_options = loaded.program.options();
    let own_module = |specifier: &str, containing: &str| {
        modules
            .resolve(specifier, containing)
            .and_then(|file_name| loaded.program.get_source_file(file_name))
            .filter(|&file| is_own_source(&loaded.root, file))
    };
    run_checkers(loaded, |checker, file| {
        let checker_id = std::ptr::from_ref(&*checker) as usize;
        let mut cache = caches.lock().unwrap_or_else(PoisonError::into_inner).remove(&checker_id).unwrap_or_default();
        let context = extract::FileContext {
            root: &loaded.root,
            public,
            outside: loaded.outside,
            no_unchecked_indexed_access: compiler_options.no_unchecked_indexed_access == tsrs_core::Tristate::True,
            strict_null_checks: compiler_options.get_strict_option_value(compiler_options.strict_null_checks),
            code: options.code && !loaded.outside,
            own_module: &own_module,
            files: &loaded.files,
            structural_owners: &structural_owners,
        };
        let facts = extract::file_facts(&context, checker, file, &mut cache);
        caches.lock().unwrap_or_else(PoisonError::into_inner).insert(checker_id, cache);
        let file_errors = if diagnostics == Diagnostics::Collect {
            collect_file_errors(&loaded.root, &loaded.program, &loaded.ctx, checker, file)
        } else {
            Vec::new()
        };
        let mut out = results.lock().unwrap_or_else(PoisonError::into_inner);
        out.0.push(facts);
        out.1.extend(file_errors);
    })?;
    Ok(results.into_inner().unwrap_or_else(PoisonError::into_inner))
}

/// Keeps what an outside file says about the project: its uses and imports of project declarations, and its classes
/// that implement or extend one. Everything else describes the outside file itself, which nothing checks. Its classes
/// have no members in the facts, as in every file that is not production code, so references to them say nothing.
fn keep_project_evidence(facts: &mut facts::FileFacts, project: &BTreeSet<String>) {
    let in_project = |key: &facts::SymbolKey| project.contains(&*key.file);
    let all = std::mem::take(facts);
    *facts = facts::FileFacts {
        path: all.path,
        kind: all.kind,
        outside: all.outside,
        classes: all
            .classes
            .into_iter()
            .filter(|class| {
                class.extends.as_ref().is_some_and(in_project)
                    || class.implements.iter().any(|entry| in_project(&entry.target))
            })
            .collect(),
        extended_interfaces: all.extended_interfaces.into_iter().filter(in_project).collect(),
        refs: all.refs.into_iter().filter(|reference| in_project(&reference.to)).collect(),
        calls: all.calls.into_iter().filter(|call| in_project(&call.callee)).collect(),
        whole_reads: all.whole_reads.into_iter().filter(in_project).collect(),
        instantiations: all.instantiations.into_iter().filter(|new| in_project(&new.target)).collect(),
        import_bindings: all.import_bindings.into_iter().filter(|binding| in_project(&binding.target)).collect(),
        structural_reads: all.structural_reads,
        untyped_reads: all.untyped_reads,
        name_compares: all.name_compares,
        fake_timers: all.fake_timers,
        fake_timer_helpers: all.fake_timer_helpers,
        wait_helpers: all.wait_helpers,
        date_mocked: all.date_mocked,
        test_cases: all.test_cases,
        is_worker_thread: all.is_worker_thread,
        supplied_props: all.supplied_props.into_iter().filter(|s| in_project(&s.prop)).collect(),
        open_origin: all.open_origin.into_iter().filter(in_project).collect(),
        emitter_fires: all.emitter_fires.into_iter().filter(|f| in_project(&f.emitter_field)).collect(),
        string_events: all.string_events.into_iter().filter(|op| in_project(&op.owner)).collect(),
        enum_member_uses: all.enum_member_uses.into_iter().filter(|u| in_project(&u.enum_key)).collect(),
        generic_open_origin: all.generic_open_origin.into_iter().filter(|(k, _)| in_project(k)).collect(),
        type_arg_targets: all.type_arg_targets.into_iter().filter(|t| in_project(&t.target)).collect(),
        ..facts::FileFacts::default()
    };
}

fn diagnose_here(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
) -> Result<Vec<TypeError>, Error> {
    let (loaded, outside) = load_own_files(root, options, overlay)?;
    let mut errors = collect_errors(&loaded)?;
    let (root, program_files) = into_project_files(loaded);
    for_each_outside_program(&root, options, overlay, &outside, &program_files, |outside| {
        errors.extend(collect_errors(outside)?);
        Ok(())
    })?;
    Ok(finish_errors(errors))
}

fn collect_errors(loaded: &LoadedProgram) -> Result<Vec<TypeError>, Error> {
    let errors = Mutex::new(Vec::new());
    run_checkers(loaded, |checker, file| {
        let file_errors = collect_file_errors(&loaded.root, &loaded.program, &loaded.ctx, checker, file);
        if !file_errors.is_empty() {
            errors.lock().unwrap_or_else(PoisonError::into_inner).extend(file_errors);
        }
    })?;
    Ok(errors.into_inner().unwrap_or_else(PoisonError::into_inner))
}

/// Frees the project's program, keeping the root and the file names its outside programs must leave out.
fn into_project_files(loaded: LoadedProgram) -> (String, BTreeSet<String>) {
    let files = loaded.files.iter().map(|file| file.file_name().to_owned()).collect();
    (loaded.root, files)
}

/// Outside files go through programs of their own, this many at a time, once the project's program is freed: a
/// program with all of them holds the project, their test libraries and their facts at once.
const OUTSIDE_BATCH: usize = 240;

/// The files outside `tsconfig.json` that import its files.
struct Outside {
    /// The importers, in path order.
    importers: Vec<String>,
    /// The project's files, and the importers, that declare globals or augment modules. A program has only its roots
    /// and what they import, so without these roots an outside file sees other types than in the project.
    ambient: Vec<String>,
    /// What files that the checker cannot read import from the project.
    unread: Vec<importers::UnreadImport>,
}

/// Builds a program for each batch of importers and visits it with its files that are neither in the project
/// nor visited before, such as a helper that two batches import.
fn for_each_outside_program(
    root: &str,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
    outside: &Outside,
    project: &BTreeSet<String>,
    mut visit: impl FnMut(&LoadedProgram) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    for batch in outside.importers.chunks(OUTSIDE_BATCH) {
        let roots: Vec<String> =
            outside.ambient.iter().filter(|path| !batch.contains(path)).chain(batch).cloned().collect();
        let (program, fs, _) = load_program(root, options, overlay, Some(&roots))?;
        let mut files = Vec::new();
        for &file in program.source_files() {
            if is_own_source(root, file)
                && !project.contains(file.file_name())
                && visited.insert(file.file_name().to_owned())
            {
                files.push(file);
            }
        }
        let loaded =
            LoadedProgram { root: root.to_owned(), fs, ctx: Context::default(), files, outside: true, program };
        visit(&loaded)?;
    }
    Ok(())
}

fn run_checkers(
    loaded: &LoadedProgram,
    visit: impl Fn(&mut tsrs_checker::Checker, P<SourceFile>) + Sync,
) -> Result<(), Error> {
    let pooled = loaded.program.for_each_checker_group(&loaded.ctx, &loaded.files, |checker, _, file| {
        visit(checker, file);
    });
    if !pooled {
        return Err(Error::Compiler("tsrs created the program without a checker pool".into()));
    }
    Ok(())
}

fn finish_errors(mut type_errors: Vec<TypeError>) -> Vec<TypeError> {
    type_errors.sort();
    type_errors.dedup();
    type_errors
}

mod owned {
    use std::ops::Deref;
    use std::sync::Arc;

    use tsrs_ast::{Diagnostic, SourceFile};
    use tsrs_checker::Checker;
    use tsrs_compiler::{Program, ProgramOptions, ProgramRegions, new_program};
    use tsrs_core::P;
    use tsrs_core::context::{Context, ContextError};

    /// Owns a one-shot `tsrs` `Program` and frees its allocations on drop. The `&'static Program` never leaves this
    /// module: only `new` makes one, and no `Deref` borrow outlives it.
    pub(crate) struct OwnedProgram {
        program: &'static Program,
        /// The memory of the program's files and checkers, given back after the program. Facts own their data, so
        /// nothing that outlives the program points into it.
        #[expect(dead_code, reason = "held only for its drop")]
        regions: Arc<ProgramRegions>,
    }

    impl OwnedProgram {
        pub(crate) fn new(mut options: ProgramOptions) -> Result<Self, ContextError> {
            // Without regions, what a program allocates stays in the threads' arenas after the program is freed, and
            // every further program of the run adds its whole size.
            let regions = Arc::new(ProgramRegions::default());
            options.regions = Some(Arc::clone(&regions));
            options.checker_regions = true;
            new_program(&Context::default(), options).map(|program| Self { program, regions })
        }

        /// `tsrs` wants the program as `&'static` here, which `Deref` does not give out.
        pub(crate) fn semantic_diagnostics(
            &self,
            ctx: &Context,
            checker: &mut Checker,
            file: P<SourceFile>,
        ) -> Vec<P<Diagnostic>> {
            self.program.get_semantic_diagnostics_with_checker(ctx, checker, file)
        }
    }

    impl Deref for OwnedProgram {
        type Target = Program;

        fn deref(&self) -> &Self::Target {
            self.program
        }
    }

    impl Drop for OwnedProgram {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // A panic may have stopped a checker half way through its work: leak the program rather than run the
            // `tsrs` teardown over state whose invariants may no longer hold.
            if std::thread::panicking() {
                return;
            }
            // SAFETY: `new` made `self.program` with `new_program` and nothing passes it to `update_program`, so no other
            // `Program` shares its processed files or mapper. The reference never leaves this module and every
            // borrow from `Deref` ends before `self` is dropped, so nothing uses the program afterwards.
            unsafe { tsrs_compiler::free_unshared_program(self.program) };
        }
    }
}

struct LoadedProgram {
    root: String,
    fs: Arc<dyn FS>,
    ctx: Context,
    files: Vec<P<SourceFile>>,
    /// The files are outside `tsconfig.json`, read only because they import its files.
    outside: bool,
    program: OwnedProgram,
}

/// Loads the program of `tsconfig.json`, and finds the files outside it that import its files.
fn load_own_files(
    root: &Path,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
) -> Result<(LoadedProgram, Outside), Error> {
    let canonical =
        std::fs::canonicalize(root).map_err(|source| Error::Io { path: root.display().to_string(), source })?;
    let Some(canonical_str) = canonical.to_str() else {
        return Err(Error::Io {
            path: canonical.display().to_string(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "project path is not valid UTF-8"),
        });
    };
    let root = normalize_fs_path_str(canonical_str);
    let (program, fs, config_source) = load_program(&root, options, overlay, None)?;
    let files: Vec<P<SourceFile>> =
        program.source_files().iter().copied().filter(|file| is_own_source(&root, *file)).collect();
    if files.is_empty() {
        return Err(match config_source {
            ConfigSource::TsConfig => Error::NoSourceFiles { path: tspath::combine_paths(&root, &["tsconfig.json"]) },
            ConfigSource::Default => Error::NoTypeScriptFiles { root },
        });
    }
    let found = find_importers(&root, &program, &files, overlay);
    let ambient = if found.files.is_empty() {
        Vec::new()
    } else {
        ambient_files(&root, &program).into_iter().chain(found.ambient).collect()
    };
    let outside = Outside { importers: found.files, ambient, unread: found.unread };
    Ok((LoadedProgram { root, fs, ctx: Context::default(), files, outside: false, program }, outside))
}

fn collect_file_errors(
    root: &str,
    program: &OwnedProgram,
    ctx: &Context,
    checker: &mut tsrs_checker::Checker,
    file: P<SourceFile>,
) -> Vec<TypeError> {
    let mut diagnostics = program.get_syntactic_diagnostics(ctx, Some(file));
    diagnostics.extend(program.get_bind_diagnostics(ctx, Some(file)));
    diagnostics.extend(program.semantic_diagnostics(ctx, checker, file));
    diagnostics.into_iter().filter_map(|diagnostic| to_type_error(root, file, diagnostic)).collect()
}

/// The 1-based line and UTF-16 column of `pos`, clamping `pos` to a valid UTF-8 boundary inside `file`.
pub(crate) fn line_and_column(file: P<SourceFile>, pos: u32) -> (u32, u32) {
    let text = file.text();
    let clamped = text.floor_char_boundary((pos as usize).min(text.len()));
    let pos = u32::try_from(clamped).unwrap_or(u32::MAX);
    let (line, column) = tsrs_scanner::get_ecma_line_and_utf16_character_of_position(&*file, pos);
    (u32::try_from(line).unwrap_or(u32::MAX - 1) + 1, column.saturating_add(1))
}

fn to_type_error(root: &str, fallback: P<SourceFile>, diagnostic: P<Diagnostic>) -> Option<TypeError> {
    if diagnostic.category().name() != "error" {
        return None;
    }
    let (file, line, column, end_line, end_column) = match diagnostic.file() {
        Some(file) => {
            let start = diagnostic.pos().unwrap_or(0);
            let end = diagnostic.end().unwrap_or(start).max(start);
            let (line, column) = line_and_column(file, start);
            let (end_line, end_column) = line_and_column(file, end);
            (file, line, column, end_line, end_column)
        }
        None => (fallback, 1, 1, 1, 1),
    };
    let at = Location {
        file: extract::intern(under_root(root, file.file_name()).unwrap_or(file.file_name())),
        line,
        column,
        end_line,
        end_column,
    };
    Some(TypeError { at, code: diagnostic.code(), message: diagnostic.localize() })
}

/// Whether a JSON Jest configuration value enables fake timers globally.
fn json_enables_fake_timers(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.get("enableGlobally") == Some(&Value::Bool(true))
                || map.get("timers").and_then(Value::as_str).is_some_and(|timers| matches!(timers, "fake" | "modern"))
                || map.values().any(json_enables_fake_timers)
        }
        Value::Array(items) => items.iter().any(json_enables_fake_timers),
        _ => false,
    }
}

/// Whether the Jest configuration, in `package.json` or a `jest.config` file, turns fake timers on for every test.
fn fake_timers_everywhere(root: &str, fs: &dyn FS) -> bool {
    let in_manifest = fs
        .read_file(&tspath::combine_paths(root, &["package.json"]))
        .and_then(|manifest| serde_json::from_str::<Value>(&manifest).ok())
        .and_then(|manifest| manifest.get("jest").map(json_enables_fake_timers))
        .unwrap_or(false);
    if in_manifest {
        return true;
    }
    let in_json_config = fs
        .read_file(&tspath::combine_paths(root, &["jest.config.json"]))
        .and_then(|config| serde_json::from_str::<Value>(&config).ok())
        .is_some_and(|config| json_enables_fake_timers(&config));
    if in_json_config {
        return true;
    }
    ["jest.config.js", "jest.config.ts", "jest.config.mjs", "jest.config.cjs"].into_iter().any(|file| {
        fs.read_file(&tspath::combine_paths(root, &[file])).is_some_and(|config| {
            let compact = compact_js_without_line_comments(&config);
            ["enableGlobally:true", "timers:fake", "timers:modern"].iter().any(|setting| compact.contains(setting))
        })
    })
}

/// Strips `//` line comments (outside string/template literals), whitespace, and quotes for lightweight JS config matching.
fn compact_js_without_line_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            } else if matches!(b, b'"' | b'\'' | b'`') {
                quote = Some(b);
            } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            }
            i += 1;
        }
        // A backslash ending the line steps `i` past its end; the whole line is code then.
        let code = line.get(..i).unwrap_or(line);
        out.extend(code.chars().filter(|&ch| !ch.is_whitespace() && !matches!(ch, '"' | '\'')));
    }
    out
}

#[derive(Clone, Copy)]
enum ConfigSource {
    TsConfig,
    /// [`DEFAULT_TSCONFIG`], for a project without a `tsconfig.json`.
    Default,
}

/// Stands in for a missing `tsconfig.json`, so a project without one is checked as `tsc` checks a strict bundler project.
const DEFAULT_TSCONFIG: &str = r#"{
  "compilerOptions": {
    "strict": true,
    "target": "esnext",
    "module": "esnext",
    "moduleResolution": "bundler",
    "allowImportingTsExtensions": true,
    "noEmit": true
  },
  "include": ["**/*.ts", "**/*.tsx", "**/*.mts", "**/*.cts"],
  "exclude": ["node_modules", "dist", "build"]
}"#;

fn ambient_files(root: &str, program: &Program) -> Vec<String> {
    program
        .source_files()
        .iter()
        .filter(|file| is_own_path(root, file.file_name()))
        .filter(|file| file.is_declaration_file() || declares_ambient(file.text()))
        .map(|file| file.file_name().to_owned())
        .collect()
}

pub(crate) fn declares_ambient(text: &str) -> bool {
    text.contains("declare global") || text.contains("declare module")
}

/// The files outside `program` that import its files, in path order.
fn find_importers(
    root: &str,
    program: &Program,
    files: &[P<SourceFile>],
    overlay: &BTreeMap<String, FileOverride>,
) -> importers::Importers {
    // Discovery reads the disk, not the overlay: a file that a fix deletes still has its importers, whose type errors
    // then reject the fix.
    let mut known: BTreeSet<String> = files.iter().map(|file| file.file_name().to_owned()).collect();
    known.extend(
        overlay
            .iter()
            .filter(|(_, change)| **change == FileOverride::Delete)
            .map(|(path, _)| tspath::get_normalized_absolute_path(path, root)),
    );
    let disk: Arc<dyn FS> = Arc::new(bundled::wrap_fs(osvfs::fs()));
    let host = importers::Host::new(Arc::clone(&disk), root);
    let modules = importers::Modules::new(&host, program.options());
    importers::importers(root, &*disk, &modules, &program.options(), &known)
}

fn load_program(
    root: &str,
    options: &Options,
    overlay: &BTreeMap<String, FileOverride>,
    roots: Option<&[String]>,
) -> Result<(OwnedProgram, Arc<dyn FS>, ConfigSource), Error> {
    // Process-wide tsrs initialization, once per process. Lazy `.d.ts` parsing stays off: the checkers fill in the
    // lazy parts of declaration files outside the program's regions, so every program of a run adds memory that is
    // never given back. Fast mode would give a checker to every core, and each checker adds memory.
    static TSRS_INIT: Once = Once::new();
    TSRS_INIT.call_once(|| {
        tsrs_core::fast::set_enabled(true);
        tsrs_compiler::use_go_default_checker_count();
    });
    let tsconfig = tspath::combine_paths(root, &["tsconfig.json"]);
    let (fs, config_source): (Arc<dyn FS>, _) = if overlay.is_empty() && osvfs::fs().file_exists(&tsconfig) {
        (Arc::new(bundled::wrap_fs(osvfs::fs())), ConfigSource::TsConfig)
    } else {
        let mut overlay_fs = overlay::OverlayFs::new(osvfs::fs(), root, overlay);
        let config_source = if overlay_fs.file_exists(&tsconfig) {
            ConfigSource::TsConfig
        } else {
            overlay_fs.insert_override(&tsconfig, FileOverride::Replace(DEFAULT_TSCONFIG.to_owned()));
            ConfigSource::Default
        };
        (Arc::new(bundled::wrap_fs(overlay_fs)), config_source)
    };
    let host = importers::Host::new(Arc::clone(&fs), root);
    let overrides = CompilerOptions {
        checkers: options.checkers.map(|checkers| i64::try_from(checkers).unwrap_or(i64::MAX)),
        skip_lib_check: tsrs_core::Tristate::True,
        ..CompilerOptions::default()
    };
    let (config, errors) = get_parsed_command_line_of_config_file(&tsconfig, Some(&overrides), None, &host, None);
    let Some(mut config) = config else {
        let message = errors.first().map_or_else(|| "cannot be read".to_owned(), |error| error.localize());
        return Err(Error::TsConfig { path: tsconfig, message });
    };
    if let Some(roots) = roots {
        config.parsed_config.file_names = roots.to_vec();
    }
    let compiler_host = new_compiler_host(root, Arc::clone(&fs), &bundled::default_lib_path(), None, None, None);
    let mut program_options = ProgramOptions::new(P::new(config), compiler_host);
    program_options.use_source_of_project_reference = true;
    let program = OwnedProgram::new(program_options).map_err(|error| Error::Compiler(error.to_string()))?;
    Ok((program, fs, config_source))
}

pub(crate) fn trim_trailing_slashes(mut normalized: &str) -> &str {
    let root_len = tspath::get_root_length(normalized);
    while normalized.len() > root_len
        && let Some(stripped) = normalized.strip_suffix('/')
    {
        normalized = stripped;
    }
    normalized
}

pub(crate) fn trim_trailing_slashes_owned(normalized: &mut String) {
    let root_len = tspath::get_root_length(normalized);
    while normalized.len() > root_len && normalized.ends_with('/') {
        normalized.pop();
    }
}

/// Normalizes an OS path string (including Windows `\\?\` verbatim prefixes and backslashes) into `tsrs`'s
/// forward-slash representation without a trailing slash (except for roots such as `/` or `C:/`).
fn normalize_fs_path_str(raw: &str) -> String {
    let stripped: Cow<'_, str> = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        Cow::Owned(format!(r"\\{unc}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        Cow::Borrowed(rest)
    } else {
        Cow::Borrowed(raw)
    };
    let mut normalized = tspath::normalize_path(&stripped);
    trim_trailing_slashes_owned(&mut normalized);
    normalized
}

/// The path of `file_name` relative to `root`, empty for `root` itself, if `file_name` is under `root`. On a
/// case-insensitive file system `root` matches in any case: an import that leaves the project and comes back may
/// spell it differently, and `tsrs` keeps that spelling.
pub(crate) fn under_root<'a>(root: &str, file_name: &'a str) -> Option<&'a str> {
    strip_root(root, file_name, osvfs::fs().use_case_sensitive_file_names())
}

/// Only a root (`/`, `C:/`, `//server/`) keeps its trailing slash, so no separator follows it.
fn strip_root<'a>(root: &str, path: &'a str, case_sensitive: bool) -> Option<&'a str> {
    let (head, rest) = path.split_at_checked(root.len())?;
    let same = head == root
        || (!case_sensitive
            && tspath::get_canonical_file_name(head, false) == tspath::get_canonical_file_name(root, false));
    if !same {
        return None;
    }
    if rest.is_empty() || root.ends_with('/') { Some(rest) } else { rest.strip_prefix('/') }
}

fn is_own_source(root: &str, file: P<SourceFile>) -> bool {
    !file.is_declaration_file() && is_own_path(root, file.file_name())
}

/// Under `root` and not in a dependency. Only the path below `root` is checked for `node_modules`, so a project
/// that itself sits in a `node_modules` directory still has sources.
pub(crate) fn is_own_path(root: &str, file_name: &str) -> bool {
    under_root(root, file_name).is_some_and(|rel| !rel.split('/').any(|segment| segment == "node_modules"))
}

fn relative(root: &str, file_name: &str) -> String {
    under_root(root, file_name).unwrap_or(file_name).to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;

    pub(crate) struct TempDir {
        path: PathBuf,
        #[cfg(unix)]
        restore_perms: Vec<PathBuf>,
    }

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let base = std::env::var_os("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
            let path = base.join("semantic-tests").join(format!("{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self {
                path,
                #[cfg(unix)]
                restore_perms: Vec::new(),
            }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }

        #[cfg(unix)]
        fn track_mode_restore(&mut self, file: PathBuf) {
            self.restore_perms.push(file);
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for file in &self.restore_perms {
                    let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o644));
                }
            }
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn normalize_fs_path_handles_windows_verbatim_and_unix_root() {
        assert_eq!(normalize_fs_path_str(r"\\?\C:\Users\dev\app\"), "C:/Users/dev/app");
        assert_eq!(normalize_fs_path_str(r"\\?\UNC\server\share\app\"), "//server/share/app");
        assert_eq!(normalize_fs_path_str("/tmp/project/"), "/tmp/project");
        assert_eq!(normalize_fs_path_str("/"), "/");
        assert_eq!(relative("/", "/src/index.ts"), "src/index.ts");
        assert_eq!(relative("C:/Users/dev/app", "C:/Users/dev/app/src/index.ts"), "src/index.ts");
        assert_eq!(relative("/app", "/application/index.ts"), "/application/index.ts");
    }

    #[test]
    fn strip_root_ignores_case_only_where_the_file_system_does() {
        assert_eq!(strip_root("/Repo", "/repo/lib/b.ts", false), Some("lib/b.ts"));
        assert_eq!(strip_root("/Repo", "/repo/lib/b.ts", true), None);
        assert_eq!(strip_root("/Repo", "/Repo", true), Some(""));
        assert_eq!(strip_root("/Repo", "/repository/b.ts", false), None);
    }

    #[test]
    fn a_file_reached_through_a_differently_cased_root_is_own() {
        if osvfs::fs().use_case_sensitive_file_names() {
            return;
        }
        let dir = TempDir::new("cased-root");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("lib")).unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
        let shouted = dir.path().file_name().unwrap().to_str().unwrap().to_uppercase();
        let import = format!("import {{ b }} from '../../{shouted}/lib/b';\nexport const a = b;\n");
        std::fs::write(dir.path().join("src/a.ts"), import).unwrap();
        std::fs::write(dir.path().join("lib/b.ts"), "export const b = 1;\n").unwrap();
        let facts = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() }).unwrap();
        let paths: Vec<_> = facts.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["lib/b.ts", "src/a.ts"]);
    }

    #[test]
    fn a_project_at_a_drive_root_owns_its_files() {
        let drive = normalize_fs_path_str(r"\\?\C:\");
        assert_eq!(drive, "C:/");
        assert_eq!(relative(&drive, "C:/src/index.ts"), "src/index.ts");
        assert!(is_own_path(&drive, "C:/src/index.ts"));
        assert!(!is_own_path(&drive, "C:/node_modules/dep/index.ts"));
        assert!(!is_own_path(&drive, "D:/src/index.ts"));
        let share = normalize_fs_path_str(r"\\?\UNC\server\share\");
        assert_eq!(share, "//server/share");
        assert_eq!(relative(&share, "//server/share/src/index.ts"), "src/index.ts");
    }

    #[test]
    fn analyze_survives_a_deeply_nested_expression_with_one_checker() {
        let dir = TempDir::new("deep-expression");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
        let chain = vec![r#""a""#; 20_000].join(" + ");
        std::fs::write(dir.path().join("src/big.ts"), format!("export const text = {chain};\n")).unwrap();
        let facts = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() });
        assert_eq!(facts.unwrap().files.len(), 1);
    }

    #[test]
    fn analyze_without_tsconfig_uses_default_include() {
        let dir = TempDir::new("no-tsconfig");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(dir.path().join("src/b.mts"), "export const b = 2;\n").unwrap();
        let facts = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() });
        assert_eq!(facts.unwrap().files.len(), 2);
    }

    #[test]
    fn analyze_without_tsconfig_or_sources_says_so() {
        let dir = TempDir::new("no-tsconfig-no-sources");
        std::fs::write(dir.path().join("index.js"), "export const a = 1;\n").unwrap();
        let result = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() });
        assert!(matches!(result, Err(Error::NoTypeScriptFiles { .. })), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_tsconfig_error_carries_the_reason() {
        use std::os::unix::fs::PermissionsExt;
        let mut dir = TempDir::new("bad-tsconfig");
        let tsconfig = dir.path().join("tsconfig.json");
        std::fs::write(&tsconfig, "{}").unwrap();
        std::fs::set_permissions(&tsconfig, std::fs::Permissions::from_mode(0o000)).unwrap();
        dir.track_mode_restore(tsconfig.clone());
        // Root ignores mode bits, so the file stays readable and the premise does not hold.
        let readable = std::fs::read(&tsconfig).is_ok();
        let result = analyze(dir.path(), &Options { checkers: Some(1), ..Options::default() });
        if readable {
            return;
        }
        match result {
            Err(Error::TsConfig { message, .. }) => assert!(!message.trim().is_empty()),
            other => panic!("expected Error::TsConfig, got {other:?}"),
        }
    }

    #[test]
    fn is_own_path_looks_for_node_modules_below_the_root_only() {
        assert!(is_own_path("/repo/node_modules/pkg", "/repo/node_modules/pkg/src/index.ts"));
        assert!(is_own_path("/", "/src/index.ts"));
        assert!(!is_own_path("/repo", "/repo/node_modules/dep/index.ts"));
        assert!(!is_own_path("/repo", "/repo/packages/a/node_modules/dep/index.ts"));
        assert!(!is_own_path("/repo", "/repository/src/index.ts"));
    }

    #[test]
    fn fake_timers_json_and_comment_skipping() {
        let on: Value = serde_json::from_str(r#"{ "fakeTimers": { "enableGlobally": true } }"#).unwrap();
        let off: Value = serde_json::from_str(r#"{ "fakeTimers": { "enableGlobally": false } }"#).unwrap();
        let modern: Value = serde_json::from_str(r#"{ "timers": "modern" }"#).unwrap();
        assert!(json_enables_fake_timers(&on));
        assert!(!json_enables_fake_timers(&off));
        assert!(json_enables_fake_timers(&modern));

        let commented = "export default {\n  // enableGlobally: true,\n  timers: 'real',\n};\n";
        assert!(!compact_js_without_line_comments(commented).contains("enableGlobally:true"));
        let active = "export default { fakeTimers: { enableGlobally: true } };\n";
        assert!(compact_js_without_line_comments(active).contains("enableGlobally:true"));
        let continued = "export default { timers: 'fake', note: 'line \\\n  continues' };\n";
        assert!(compact_js_without_line_comments(continued).contains("timers:fake"));
    }
}
