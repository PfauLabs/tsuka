mod blocking;
mod calls;
mod classes;
mod clock;
mod code;
mod config;
mod data;
mod directives;
mod enums;
mod errors;
mod events;
mod refs;
mod sleeps;
mod stubs;
mod types;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use tsrs_ast::{self as ast, FunctionFlags, Kind, Node, NodeFlags, SourceFile, Symbol, SymbolFlags};
use tsrs_checker::types::TypeFlags;
use tsrs_checker::{Checker, Type};
use tsrs_core::P;

use crate::code::Local;
use crate::facts::{
    AsyncCallable, AsyncCallableKind, FileFacts, FileKind, ImportBinding, Location, SymbolKey, TypeName,
};
use crate::{is_own_source, line_and_column, relative};
pub(crate) use refs::StructuralOwners;

/// Lib keyed-collection constructors whose empty `new C()` is pure and constant.
pub(super) const KEYED_COLLECTIONS: &[&str] = &["Map", "Set", "WeakMap", "WeakSet"];

/// Primitive, empty, and unknown type flags that contain no nested object or interface references.
pub(super) const PRIMITIVE_TYPES: TypeFlags = TypeFlags::StringLike
    .union(TypeFlags::NumberLike)
    .union(TypeFlags::BooleanLike)
    .union(TypeFlags::BigIntLike)
    .union(TypeFlags::ESSymbolLike)
    .union(TypeFlags::Void)
    .union(TypeFlags::Undefined)
    .union(TypeFlags::Null)
    .union(TypeFlags::Never)
    .union(TypeFlags::AnyOrUnknown);

#[derive(Default)]
pub(crate) struct CheckerCache {
    decl_keys: BTreeMap<P<Node>, Option<SymbolKey>>,
    /// The project-relative path of each file, or `None` for a file that is not the project's.
    paths: BTreeMap<P<SourceFile>, Option<Arc<str>>>,
    nullable_param: BTreeMap<P<Node>, bool>,
    union_param_arms: BTreeMap<P<Node>, Option<Vec<P<Type>>>>,
    type_names: BTreeMap<P<Type>, Option<TypeName>>,
    /// What the trees say about the type of a value.
    value_types: BTreeMap<P<Type>, Local>,
    /// The code of each interface and type alias that functions name.
    type_codes: BTreeMap<P<Node>, Option<u64>>,
    handed_out: BTreeMap<P<Type>, (Vec<SymbolKey>, Vec<SymbolKey>)>,
    /// The instance fields of every class in the program, by name, built on the first structural read.
    class_fields: Option<BTreeMap<String, NamedFields>>,
    /// The names in the `untyped_reads` of the production files seen so far.
    untyped_in_prod: BTreeSet<String>,
}

/// The class fields of one name.
#[derive(Default)]
struct NamedFields {
    fields: Vec<ClassField>,
    /// For each type that a read went through, the positions in `fields` of those whose instances fit it, but for some
    /// that a production file had already reached.
    fitting: BTreeMap<P<Type>, Box<[usize]>>,
}

/// A class instance field that a read through an interface or a type literal may reach.
struct ClassField {
    class: P<Node>,
    instance: P<Type>,
    generic: bool,
    /// The field is in the `fitted_reads` of a production file.
    fitted_in_prod: bool,
    key: SymbolKey,
}

/// What the extraction of one file needs to know about the rest of the program.
pub(crate) struct FileContext<'a> {
    pub(crate) root: &'a str,
    pub(crate) public: &'a BTreeSet<SymbolKey>,
    /// The file is outside `tsconfig.json` and read only because it imports the project.
    pub(crate) outside: bool,
    /// Whether `noUncheckedIndexedAccess` is enabled in the TypeScript compiler options.
    pub(crate) no_unchecked_indexed_access: bool,
    /// Whether types tell `null` and `undefined` apart from other values.
    pub(crate) strict_null_checks: bool,
    /// Keep the trees of functions, for the rule that compares code that differs.
    pub(crate) code: bool,
    /// The project file that a module specifier names from a containing file.
    pub(crate) own_module: &'a (dyn Fn(&str, &str) -> Option<P<SourceFile>> + Sync),
    /// Every file of the program being read.
    pub(crate) files: &'a [P<SourceFile>],
    /// Collected from `files` on the first structural read, for all checkers.
    pub(crate) structural_owners: &'a OnceLock<StructuralOwners>,
}

pub(crate) fn file_facts(
    context: &FileContext<'_>,
    checker: &mut Checker,
    file: P<SourceFile>,
    cache: &mut CheckerCache,
) -> FileFacts {
    let FileContext {
        root,
        public,
        outside,
        no_unchecked_indexed_access,
        strict_null_checks,
        code,
        own_module,
        files,
        structural_owners,
    } = *context;
    let path = relative(root, file.file_name());
    let kind = match classify_path(&path, is_generated(file)) {
        // Code that `tsconfig.json` leaves out is evidence like a test: it varies arguments, but its own bodies,
        // stubs and configuration never make a project file look used or duplicated.
        FileKind::Production if outside => FileKind::Support,
        kind => kind,
    };
    let directives = if matches!(kind, FileKind::Generated | FileKind::Support) {
        Vec::new()
    } else {
        directives::directives(&path, file)
    };
    // Only the blocking-call and clock/wait-helper checks of non-generated files use it.
    let has_aliased_import = kind != FileKind::Generated && has_aliased_import(checker, file);
    let mut extractor = Extractor {
        root,
        file,
        checker,
        public,
        cache,
        own_module,
        files,
        structural_owners,
        path: intern(&path),
        facts: FileFacts {
            kind,
            directives,
            real_services: kind == FileKind::Test && is_integration_test(&path),
            path,
            outside,
            ported: is_ported(file),
            ..FileFacts::default()
        },
        enclosing: None,
        anon_async: None,
        in_async: false,
        has_aliased_import,
        no_unchecked_indexed_access,
        strict_null_checks,
        code,
        in_unnamed: false,
        test_helper_edges: Vec::new(),
    };
    file.as_node().for_each_child(&mut |child| {
        extractor.visit(child);
        false
    });
    extractor.propagate_fake_timer_helpers();
    if code && !extractor.facts.bodies.is_empty() {
        extractor.facts.source = file.text().to_owned();
    }
    extractor.facts.shrink();
    extractor.facts
}

/// Whether a call in `file` may name a lib function by another name: through `import { x as y }`, or through an
/// import of what a module re-exports under another name (`export { readFileSync as read }`).
fn has_aliased_import(checker: &mut Checker, file: P<SourceFile>) -> bool {
    file.statements().nodes().iter().any(|&stmt| {
        if stmt.kind() != Kind::ImportDeclaration {
            return false;
        }
        let Some(clause) = stmt.as_import_declaration().import_clause.map(|clause| clause.as_import_clause()) else {
            return false;
        };
        if clause.name.is_some_and(|name| imports_renamed(checker, name)) {
            return true;
        }
        match clause.named_bindings {
            Some(named) if named.kind() == Kind::NamedImports => {
                named.as_named_imports().elements().nodes().iter().any(|&spec| {
                    spec.as_import_specifier().property_name().is_some()
                        || spec.name().is_some_and(|name| imports_renamed(checker, name))
                })
            }
            // `import * as io`: `io.read()` calls a renamed lib function when the module re-exports one.
            Some(namespace) => {
                let Some(module) = namespace.name().and_then(|name| checker.get_symbol_at_location_exported(name))
                else {
                    return false;
                };
                let module = resolve_alias(checker, module);
                let exports = checker.get_exports_of_module_exported(module);
                exports.into_iter().any(|export| renamed_lib_symbol(checker, export, export.name()))
            }
            None => false,
        }
    })
}

fn imports_renamed(checker: &mut Checker, name: P<Node>) -> bool {
    checker.get_symbol_at_location_exported(name).is_some_and(|symbol| renamed_lib_symbol(checker, symbol, name.text()))
}

/// Whether `symbol` resolves to a lib symbol declared under a name other than `name`.
fn renamed_lib_symbol(checker: &mut Checker, symbol: P<Symbol>, name: &str) -> bool {
    let target = resolve_alias(checker, symbol);
    target.name() != name && declared_in_libs(target)
}

/// `api.integration.test.ts`, `api.servertest.ts`, `test/integration/api.test.ts`.
fn is_integration_test(path: &str) -> bool {
    path.split(['/', '.', '-']).any(|word| matches!(word, "integration" | "servertest"))
}

fn classify_path(path: &str, generated_header: bool) -> FileKind {
    if generated_header {
        return FileKind::Generated;
    }
    let mut in_e2e_dir = false;
    let mut in_test_dir = false;
    let mut in_support_dir = false;
    let mut file_name = path;
    for segment in path.split('/') {
        file_name = segment;
        match segment {
            "vendor" | "third_party" | "third-party" | "generated" | "__generated__" => return FileKind::Generated,
            "e2e" | "__e2e__" => in_e2e_dir = true,
            "__tests__" | "test" | "tests" => in_test_dir = true,
            "storybook" | "stories" | "fixtures" | "__fixtures__" | "__mocks__" | "mocks" | "test-helpers"
            | "test-utils" | "bench" | "benchmarks" | "examples" => in_support_dir = true,
            // `routes/storybook.charts/route.tsx`
            _ if segment.starts_with("storybook.") => in_support_dir = true,
            _ => {}
        }
    }
    // `speed-test.ts` may be a part of the product, `api.integration-test.ts` is not.
    let has_test_marker = [
        ".test.",
        ".spec.",
        ".test-d.",
        ".spec-d.",
        ".smoke.",
        ".vitest.",
        ".jest.",
        ".clienttest.",
        ".servertest.",
        "integration-test.",
        "unit-test.",
    ]
    .iter()
    .any(|marker| file_name.contains(marker));
    let e2e = in_e2e_dir
        || file_name.contains(".e2e.")
        || file_name.contains("-e2e.")
        || file_name.contains(".perf.")
        || file_name.contains(".bench.")
        || file_name.contains(".benchmark.")
        || ((in_test_dir || has_test_marker) && (file_name.starts_with("e2e.") || file_name.starts_with("e2e-")));
    let test_file = !e2e && has_test_marker;
    let support = in_support_dir
        || [".stories.", ".test-helpers.", ".test-utils.", ".testkit.", ".mock.", ".mocks.", ".fixture.", ".fixtures."]
            .iter()
            .any(|marker| file_name.contains(marker));
    if e2e || (!test_file && support) {
        FileKind::Support
    } else if test_file || in_test_dir {
        FileKind::Test
    } else {
        FileKind::Production
    }
}

/// The comments before the first statement.
fn header(file: P<SourceFile>) -> &'static str {
    file.get().text().get(..tsrs_scanner::skip_trivia(file.get().text(), 0) as usize).unwrap_or("")
}

/// Whether the header names the project that the code comes from, as in `Ported from https://...`. Such code stays
/// close to the original.
fn is_ported(file: P<SourceFile>) -> bool {
    const MARKS: &[&str] = &["ported from", " port of ", "adapted from", "based on http", "forked from", "copied from"];
    let header = header(file).to_ascii_lowercase();
    header.contains("http") && MARKS.iter().any(|mark| header.contains(mark))
}

fn is_generated(file: P<SourceFile>) -> bool {
    let header = header(file);
    if header.contains("@generated") || header.contains("@ts-nocheck") {
        return true;
    }
    let header = header.to_ascii_lowercase();
    header.contains("generated")
        && ["do not edit", "do not modify", "don't edit"].iter().any(|ask| header.contains(ask))
}

struct Extractor<'a> {
    root: &'a str,
    file: P<SourceFile>,
    checker: &'a mut Checker,
    public: &'a BTreeSet<SymbolKey>,
    cache: &'a mut CheckerCache,
    own_module: &'a (dyn Fn(&str, &str) -> Option<P<SourceFile>> + Sync),
    files: &'a [P<SourceFile>],
    structural_owners: &'a OnceLock<StructuralOwners>,
    facts: FileFacts,
    path: Arc<str>,
    enclosing: Option<(SymbolKey, Location)>,
    anon_async: Option<(SymbolKey, Location)>,
    in_async: bool,
    has_aliased_import: bool,
    no_unchecked_indexed_access: bool,
    strict_null_checks: bool,
    code: bool,
    /// Inside a function whose tree is recorded, though it has no name of its own.
    in_unnamed: bool,
    /// Direct intra-file `(caller, callee)` edges between named helpers in `Test`/`Support` files,
    /// used to propagate `facts.fake_timer_helpers`.
    test_helper_edges: Vec<(SymbolKey, SymbolKey)>,
}

impl Extractor<'_> {
    pub(super) fn is_production(&self) -> bool {
        self.facts.is_production()
    }

    pub(super) fn enclosing_key(&self) -> Option<&SymbolKey> {
        self.enclosing.as_ref().map(|(key, _)| key)
    }

    pub(super) fn blocking_owner(&self) -> Option<&(SymbolKey, Location)> {
        self.anon_async.as_ref().or(self.enclosing.as_ref())
    }

    pub(super) fn loc(&self, node: P<Node>) -> Location {
        let start = token_pos_in(self.file, node);
        let end = node_end(node).max(start);
        self.span_loc(start, end)
    }

    pub(super) fn tail_loc(&self, after: P<Node>, to: P<Node>) -> Location {
        let start = node_end(after);
        let end = node_end(to).max(start);
        self.span_loc(start, end)
    }

    pub(super) fn name_loc(&self, decl: P<Node>) -> Location {
        self.loc(decl.name().unwrap_or(decl))
    }

    fn span_loc(&self, start: u32, end: u32) -> Location {
        let (line, column) = line_and_column(self.file, start);
        let (end_line, end_column) = line_and_column(self.file, end);
        Location { file: Arc::clone(&self.path), line, column, end_line, end_column }
    }

    pub(super) fn decl_key(&mut self, declaration: P<Node>) -> Option<SymbolKey> {
        let CheckerCache { decl_keys, paths, .. } = &mut *self.cache;
        let own_path = |file| paths.entry(file).or_insert_with(|| own_path(self.root, file)).clone();
        decl_keys.entry(declaration).or_insert_with(|| key_in(own_path, declaration)).clone()
    }

    pub(super) fn resolve(&mut self, node: P<Node>) -> Option<P<Symbol>> {
        let symbol = self.checker.get_symbol_at_location_exported(node)?;
        Some(resolve_alias(self.checker, symbol))
    }

    pub(super) fn resolve_decl(&mut self, node: P<Node>) -> Option<P<Node>> {
        self.resolve(node)?.declarations().first().copied()
    }

    /// If `node` (through parens/`as`/`satisfies`) is an identifier referencing a `const` variable, returns its
    /// initializer expression.
    pub(super) fn resolve_const_initializer(&mut self, node: P<Node>) -> Option<P<Node>> {
        let inner = peel_type_wrappers(node)?;
        if inner.kind() != Kind::Identifier {
            return None;
        }
        let decl = self.resolve_decl(inner)?;
        if decl.kind() != Kind::VariableDeclaration
            || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant)
        {
            return None;
        }
        decl.initializer()
    }

    /// The `const` variable that `node` names.
    pub(super) fn const_key(&mut self, node: P<Node>) -> Option<SymbolKey> {
        self.resolve_const_initializer(node)?;
        let declaration = self.resolve_decl(peel_type_wrappers(node)?)?;
        self.decl_key(declaration)
    }

    /// Reads a string literal directly or through one hop to a `const` variable initializer.
    pub(super) fn const_string_literal(&mut self, node: P<Node>) -> Option<&'static str> {
        string_literal(node).or_else(|| self.resolve_const_initializer(node).and_then(string_literal))
    }

    pub(super) fn symbol_decl_key(&mut self, symbol: P<Symbol>) -> Option<SymbolKey> {
        let &declaration = symbol.declarations().first()?;
        self.decl_key(declaration)
    }

    pub(super) fn push_structural_read(&mut self, name: &str) {
        if !self.facts.structural_reads.contains(name) {
            self.facts.structural_reads.insert(name.to_owned());
        }
    }

    fn visit(&mut self, node: P<Node>) {
        let prod = self.is_production();
        let non_gen = self.facts.kind != FileKind::Generated;
        let mut entered: Option<(SymbolKey, Location)> = None;
        let mut entered_async: Option<bool> = None;
        let mut entered_anon_async: Option<Option<(SymbolKey, Location)>> = None;
        let outer_unnamed = self.in_unnamed;
        match node.kind() {
            Kind::FunctionDeclaration if node.body().is_some() => {
                if non_gen {
                    self.sleep_helper(node, node);
                }
                if prod {
                    entered = self.function(node, node);
                    entered_async = Some(is_async_fn(node));
                    entered_anon_async = Some(None);
                    if let Some((ref key, _)) = entered {
                        self.scan_param_error_checks(node, key);
                    }
                }
            }
            Kind::VariableDeclaration => {
                self.data_var_decl(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                let callee_fn = non_gen.then(|| callee_function(node)).flatten();
                if let Some(function) = callee_fn {
                    self.sleep_helper(node, function);
                }
                if prod {
                    self.config_zod_schema(node);
                    if let Some(function) = callee_fn {
                        entered = self.function(node, function);
                        entered_async = Some(is_async_fn(function));
                        entered_anon_async = Some(None);
                        if let Some((ref key, _)) = entered {
                            self.scan_param_error_checks(function, key);
                        }
                    }
                }
            }
            Kind::ArrowFunction | Kind::FunctionExpression => {
                self.data_callback(node);
                if prod {
                    // Only update async state for anonymous callbacks/closures not already entered via VariableDeclaration.
                    let is_var_init = is_var_initializer(node);
                    if !is_var_init {
                        if self.code && self.enclosing.is_none() && !self.in_unnamed {
                            self.unnamed_shape(node);
                            self.in_unnamed = true;
                        }
                        if is_async_fn(node) {
                            if !self.in_async && !(self.enclosing.is_none() && is_iife(node)) {
                                let (key, at) = self.anon_async_key(node);
                                self.record_async_callable(&key, &at);
                                entered_anon_async = Some(Some((key, at)));
                                entered_async = Some(true);
                            }
                        } else if self.is_event_loop_callback_arg(node) {
                            let (key, at) = self.anon_async_key(node);
                            self.facts.async_callables.push(AsyncCallable {
                                key: key.clone(),
                                at: at.clone(),
                                kind: AsyncCallableKind::EventLoopCallback,
                                is_startup_name: false,
                            });
                            entered_anon_async = Some(Some((key, at)));
                            entered_async = Some(true);
                        } else if self.in_async && !preserves_async_context(node) {
                            entered_async = Some(false);
                            entered_anon_async = Some(None);
                        }
                    }
                }
            }
            Kind::Constructor | Kind::GetAccessor | Kind::SetAccessor if prod => {
                if self.code && node.kind() != Kind::Constructor && self.enclosing.is_none() && !self.in_unnamed {
                    self.unnamed_shape(node);
                    self.in_unnamed = true;
                }
                entered_async = Some(false);
                entered_anon_async = Some(None);
            }
            // Instance initializers run as part of the constructor; static ones run where the class is evaluated.
            Kind::PropertyDeclaration => {
                self.data_var_decl(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                if prod && !ast::is_static(node) {
                    entered_async = Some(false);
                    entered_anon_async = Some(None);
                }
            }
            Kind::CallExpression => {
                self.call(node);
                self.data_call(node);
                self.untyped_require(node);
                if non_gen {
                    self.event_call(node);
                    self.enum_open_origin_expr(node);
                }
                if prod {
                    self.blocking_call(node);
                    self.event_loop_registration(node);
                    self.config_load_call(node);
                    self.promise_reject_call(node);
                    self.dot_catch_call(node);
                    self.null_check(node);
                    if self.code {
                        self.function_as_text(node);
                    }
                }
                if matches!(self.facts.kind, FileKind::Test | FileKind::Support) {
                    self.test_or_support_call(node);
                }
            }
            Kind::NewExpression => {
                self.new_expression(node);
                self.data_call(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                if prod {
                    self.promise_executor(node);
                }
            }
            Kind::MethodDeclaration => {
                self.data_method_override(node);
                if prod {
                    self.body_shape(node, node);
                    if node.body().is_some() {
                        let is_async = is_async_fn(node);
                        entered_async = Some(is_async);
                        entered_anon_async = Some(None);
                        if let Some(key) = self.decl_key(node) {
                            let at = self.name_loc(node);
                            if is_async {
                                self.record_async_callable(&key, &at);
                            }
                            self.scan_param_error_checks(node, &key);
                            entered = Some((key, at));
                        }
                    }
                }
            }
            Kind::PropertyAccessExpression => {
                if prod {
                    self.null_check(node);
                }
                if non_gen {
                    self.event_emitter_fire(node);
                    self.enum_member_ref(node);
                }
            }
            Kind::Identifier | Kind::PrivateIdentifier => {
                self.reference(node);
                if prod && node.kind() == Kind::Identifier {
                    self.truthiness_check(node);
                }
            }
            Kind::ClassDeclaration => {
                self.class(node);
                if prod {
                    self.config_class(node);
                    self.event_class(node);
                }
            }
            Kind::InterfaceDeclaration => {
                self.interface(node);
                if prod {
                    self.config_interface(node);
                    self.type_shape_interface(node);
                }
            }
            Kind::TypeAliasDeclaration if prod => {
                self.config_type_alias(node);
                self.type_shape_alias(node);
            }
            Kind::EnumDeclaration if prod => self.enum_decl(node),
            Kind::AsExpression | Kind::TypeAssertionExpression => {
                self.asserted(node);
                self.data_assertion(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                if prod {
                    self.config_load_assertion(node);
                }
            }
            Kind::ObjectLiteralExpression => {
                self.contextually_typed(node);
                self.data_object_literal(node);
            }
            Kind::JsxOpeningElement | Kind::JsxSelfClosingElement => self.data_jsx_element(node),
            Kind::VariableStatement if prod => self.exported_variables(node),
            Kind::SpreadAssignment | Kind::SpreadElement | Kind::ForInStatement => {
                if let Some(expression) = node.expression() {
                    self.whole_read(expression);
                }
            }
            Kind::ElementAccessExpression => {
                self.element_access(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                if prod {
                    self.null_check(node);
                }
            }
            Kind::BindingElement => self.destructured(node),
            Kind::BinaryExpression => {
                self.name_compare(node);
                self.in_expression(node);
                self.data_assignment(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
                if prod {
                    self.null_check(node);
                }
                if matches!(self.facts.kind, FileKind::Test | FileKind::Support) {
                    self.test_or_support_assignment(node);
                }
                self.assigned_out(node);
            }
            Kind::ReturnStatement => {
                self.data_return(node);
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
            }
            Kind::JsxAttribute => self.jsx_attribute_pass_out(node),
            Kind::JsxSpreadAttribute => {
                if let Some(expr) = node.expression() {
                    self.whole_read(expr);
                }
            }
            Kind::IfStatement if prod => self.null_guard(node),
            Kind::NonNullExpression if prod => self.non_null_assertion(node),
            Kind::ImportDeclaration => self.import_declaration(node),
            Kind::ThrowStatement if prod => self.throw_statement(node),
            Kind::TryStatement if prod => self.try_statement(node),
            Kind::CaseClause => self.name_compare(node),
            Kind::PropertyAssignment => {
                if self.facts.kind == FileKind::Test {
                    self.asserted_property(node);
                }
                if non_gen {
                    self.enum_open_origin_expr(node);
                }
            }
            Kind::ShorthandPropertyAssignment if self.facts.kind == FileKind::Test => self.asserted_property(node),
            Kind::StringLiteral => self.type_name_literal(node),
            Kind::Block if self.facts.kind == FileKind::Test => self.sleeps_before_checks(node.statements()),
            _ => {}
        }
        let outer = entered.map(|entry| self.enclosing.replace(entry));
        let outer_async = entered_async.map(|flag| std::mem::replace(&mut self.in_async, flag));
        let outer_anon_async = entered_anon_async.map(|entry| std::mem::replace(&mut self.anon_async, entry));
        node.for_each_child(&mut |child| {
            self.visit(child);
            false
        });
        self.in_unnamed = outer_unnamed;
        if let Some(outer) = outer {
            self.enclosing = outer;
        }
        if let Some(outer_async) = outer_async {
            self.in_async = outer_async;
        }
        if let Some(outer_anon_async) = outer_anon_async {
            self.anon_async = outer_anon_async;
        }
    }

    fn anon_async_key(&self, node: P<Node>) -> (SymbolKey, Location) {
        let name = self.anon_async_name(node);
        let at = self.name_loc(node);
        let key = SymbolKey::new(Arc::clone(&self.path), token_pos_in(self.file, node), intern(&name));
        (key, at)
    }

    fn anon_async_name(&self, node: P<Node>) -> String {
        if node.kind() == Kind::FunctionExpression
            && let Some(name) = node.name()
        {
            let text = name.text();
            if !text.is_empty() {
                return text.to_owned();
            }
        }
        let mut child = node;
        while let Some(parent) = child.parent() {
            if matches!(parent.kind(), Kind::ParenthesizedExpression | Kind::AsExpression | Kind::SatisfiesExpression) {
                child = parent;
            } else {
                break;
            }
        }
        if let Some(parent) = child.parent() {
            match parent.kind() {
                Kind::PropertyAssignment if parent.initializer() == Some(child) => {
                    if let Some(name) = parent.name() {
                        let text = key_name(name);
                        if !text.is_empty() {
                            return text.to_owned();
                        }
                    }
                }
                Kind::ExportAssignment => return "default".to_owned(),
                Kind::CallExpression if parent.arguments().contains(&child) => {
                    if let Some(callee) = parent.expression().and_then(member_or_ident) {
                        let callee_name = callee.text();
                        if let Some(first_str) = parent.arguments().first().and_then(|&arg| string_literal(arg)) {
                            return format!("{callee_name}({first_str:?})");
                        }
                        return callee_name.to_owned();
                    }
                }
                _ => {}
            }
        }
        match &self.enclosing {
            Some((enclosing, _)) => format!("{} (async callback)", enclosing.name),
            None => "<async callback>".to_owned(),
        }
    }

    /// `expect(error).toMatchObject({ code: "busy" })` reads `code`, of a value that it says nothing about, and one of
    /// `{ name: "busy" }` compares the name of an error.
    fn asserted_property(&mut self, property: P<Node>) {
        let Some(name) = property.name().filter(|name| matches!(name.kind(), Kind::Identifier | Kind::StringLiteral))
        else {
            return;
        };
        let expected = std::iter::successors(property.parent(), |node| node.parent()).find(|node| {
            !matches!(
                node.kind(),
                Kind::ObjectLiteralExpression | Kind::ArrayLiteralExpression | Kind::PropertyAssignment
            )
        });
        let matcher = expected
            .filter(|node| node.kind() == Kind::CallExpression)
            .and_then(|call| member_or_ident(call.expression()?))
            .is_some_and(|callee| {
                matches!(callee.text(), "toMatchObject" | "objectContaining" | "toEqual" | "toStrictEqual")
            });
        if !matcher {
            return;
        }
        if name.text() == "name"
            && property.kind() == Kind::PropertyAssignment
            && let Some(value) = property.initializer().and_then(string_literal)
        {
            self.facts.name_compares.push(value.to_owned());
        }
        if !self.facts.untyped_reads.contains(name.text()) {
            self.facts.untyped_reads.insert(name.text().to_owned());
        }
    }

    /// A string that names a type, such as `"NotFoundError"`, in a test, or in a list of production code. Either is
    /// compared with the `name` of an error somewhere, directly or as a row of a table.
    fn type_name_literal(&mut self, node: P<Node>) {
        let text = node.text();
        let names_type = text.starts_with(|first: char| first.is_ascii_uppercase())
            && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        let Some(parent) = node.parent().filter(|_| names_type) else {
            return;
        };
        let compared = match self.facts.kind {
            // `describe("NotFoundError", ...)` is a title.
            FileKind::Test => {
                parent.kind() != Kind::CallExpression || !parent.expression().is_some_and(clock::is_test_case_callee)
            }
            FileKind::Production => parent.kind() == Kind::ArrayLiteralExpression,
            _ => false,
        };
        if compared {
            self.facts.name_compares.push(text.to_owned());
        }
    }

    pub(super) fn record_async_callable(&mut self, key: &SymbolKey, at: &Location) {
        let is_startup_name =
            ["main", "bootstrap", "init", "start", "run"].iter().any(|name| key.name.eq_ignore_ascii_case(name));
        self.facts.async_callables.push(AsyncCallable {
            key: key.clone(),
            at: at.clone(),
            kind: AsyncCallableKind::Async,
            is_startup_name,
        });
    }

    /// Named `import { ... }` bindings resolving to project declarations, for cleaning up imports of deleted types,
    /// plus detection of Node `worker_threads` worker entry files (`parentPort` / `workerData`).
    fn import_declaration(&mut self, node: P<Node>) {
        let import_data = node.as_import_declaration();
        let module = string_literal(import_data.module_specifier).unwrap_or_default();
        let is_worker_module = matches!(module, "worker_threads" | "node:worker_threads");
        self.facts.real_services |= module.contains("testcontainers");
        let Some(clause) = import_data.import_clause else {
            return;
        };
        let clause_data = clause.as_import_clause();
        let Some(named) = clause_data.named_bindings.filter(|bindings| bindings.kind() == Kind::NamedImports) else {
            return;
        };
        let elements = named.as_named_imports().elements().nodes();
        if is_worker_module
            && elements
                .iter()
                .any(|&spec| spec.name().is_some_and(|name| matches!(name.text(), "parentPort" | "workerData")))
        {
            self.facts.is_worker_thread = true;
        }
        let sole_in_statement = clause_data.name.is_none() && elements.len() == 1;
        let statement = self.loc(node);
        for &specifier in elements {
            let Some(name) = specifier.name() else {
                continue;
            };
            let Some(target) = self.resolve(name).and_then(|sym| self.symbol_decl_key(sym)) else {
                continue;
            };
            self.facts.import_bindings.push(ImportBinding {
                target,
                statement: statement.clone(),
                specifier: self.loc(specifier),
                sole_in_statement,
            });
        }
    }

    /// The key of a function the project declares, or of a class it declares, for `new`.
    pub(super) fn callable_key(&mut self, symbol: P<Symbol>) -> Option<SymbolKey> {
        let &declaration = symbol.declarations().first()?;
        let callable = declaration.kind() == Kind::ClassDeclaration || callee_function(declaration).is_some();
        if callable { self.decl_key(declaration) } else { None }
    }

    /// The key of a project function, class, or class/interface method.
    pub(super) fn callable_or_method_key(&mut self, symbol: P<Symbol>) -> Option<SymbolKey> {
        self.resolve_callable_or_method(symbol).map(|(_, key)| key)
    }

    /// Resolves a project function, class, or class/interface method, unwrapping a single destructured
    /// `const { foo } = await import("./mod")` binding when present.
    pub(super) fn resolve_callable_or_method(&mut self, symbol: P<Symbol>) -> Option<(P<Symbol>, SymbolKey)> {
        let &declaration = symbol.declarations().first()?;
        let (target_sym, declaration) = if declaration.kind() == Kind::BindingElement {
            let resolved = self.resolve_dynamic_import_binding(declaration)?;
            (resolved, *resolved.declarations().first()?)
        } else {
            (symbol, declaration)
        };
        let callable =
            matches!(declaration.kind(), Kind::ClassDeclaration | Kind::MethodDeclaration | Kind::MethodSignature)
                || callee_function(declaration).is_some();
        if callable { Some((target_sym, self.decl_key(declaration)?)) } else { None }
    }

    fn resolve_dynamic_import_binding(&mut self, declaration: P<Node>) -> Option<P<Symbol>> {
        let pattern = declaration.parent().filter(|p| p.kind() == Kind::ObjectBindingPattern)?;
        let var_decl = pattern.parent().filter(|p| p.kind() == Kind::VariableDeclaration)?;
        let mut init = ast::skip_parentheses(var_decl.initializer()?);
        while init.kind() == Kind::AwaitExpression {
            init = ast::skip_parentheses(init.expression()?);
        }
        if init.kind() != Kind::CallExpression
            || init.expression().is_none_or(|callee| callee.kind() != Kind::ImportKeyword)
        {
            return None;
        }
        let binding = declaration.as_binding_element();
        let prop_name = binding.property_name().or(binding.name())?;
        if !matches!(prop_name.kind(), Kind::Identifier | Kind::StringLiteral) {
            return None;
        }
        let pattern_type = self.checker.get_type_at_location(pattern);
        let prop_sym = self.checker.get_property_of_type_exported(pattern_type, prop_name.text())?;
        Some(resolve_alias(self.checker, prop_sym))
    }

    /// Resolves a `TypeFlags::EnumLike` type to the project `SymbolKey` of its enclosing `EnumDeclaration`.
    pub(super) fn enum_type_key(&mut self, t: P<Type>) -> Option<SymbolKey> {
        enum_decl_of_type(t).and_then(|decl| self.decl_key(decl))
    }

    /// The key of an enum member or of a module-level `const` that holds a literal. A `const` that holds an
    /// object is a dependency passed in, not a value.
    pub(super) fn constant_key(&mut self, symbol: P<Symbol>) -> Option<SymbolKey> {
        let &declaration = symbol.declarations().first()?;
        let constant = match declaration.kind() {
            Kind::EnumMember => true,
            Kind::VariableDeclaration => {
                ast::get_combined_node_flags(declaration).contains(NodeFlags::Const)
                    && declaration.initializer().is_some_and(|value| literal(ast::skip_parentheses(value)).is_some())
                    && is_top_level_var(declaration)
            }
            _ => false,
        };
        if constant { self.decl_key(declaration) } else { None }
    }
}

pub(super) fn is_top_level_var(decl: P<Node>) -> bool {
    decl.parent()
        .and_then(|list| list.parent())
        .and_then(|statement| statement.parent())
        .is_some_and(|scope| scope.kind() == Kind::SourceFile)
}

/// The enclosing `VariableStatement` of a single-declarator `VariableDeclaration`.
pub(super) fn single_var_statement(decl: P<Node>) -> Option<P<Node>> {
    if decl.kind() != Kind::VariableDeclaration {
        return None;
    }
    let list = decl.parent().filter(|parent| parent.kind() == Kind::VariableDeclarationList)?;
    if list.as_variable_declaration_list().declarations.nodes().len() != 1 {
        return None;
    }
    list.parent().filter(|parent| parent.kind() == Kind::VariableStatement)
}

pub(super) fn is_statement_list(node: P<Node>) -> bool {
    matches!(node.kind(), Kind::Block | Kind::SourceFile | Kind::CaseClause | Kind::DefaultClause | Kind::ModuleBlock)
}

pub(super) fn is_equality(operator: Kind) -> bool {
    matches!(
        operator,
        Kind::EqualsEqualsToken
            | Kind::EqualsEqualsEqualsToken
            | Kind::ExclamationEqualsToken
            | Kind::ExclamationEqualsEqualsToken
    )
}

/// The `(object, member)` identifier names of a static `Obj.member` property access (skipping parentheses).
pub(super) fn static_member_names(node: P<Node>) -> Option<(&'static str, &'static str)> {
    let node = ast::skip_parentheses(node);
    if node.kind() != Kind::PropertyAccessExpression {
        return None;
    }
    let object = ast::skip_parentheses(node.expression()?);
    if object.kind() != Kind::Identifier {
        return None;
    }
    Some((object.text(), node.name()?.text()))
}

/// The identifier named by `foo` or `obj.foo` (skipping parentheses).
pub(super) fn member_or_ident(node: P<Node>) -> Option<P<Node>> {
    let node = ast::skip_parentheses(node);
    match node.kind() {
        Kind::Identifier => Some(node),
        Kind::PropertyAccessExpression => node.name(),
        _ => None,
    }
}

/// The interface or class that declares a member.
pub(super) fn owner_name(symbol: P<Symbol>) -> Option<&'static str> {
    let owner = symbol.declarations().first()?.parent()?;
    if !matches!(owner.kind(), Kind::InterfaceDeclaration | Kind::ClassDeclaration) {
        return None;
    }
    owner.name().map(|name| name.text())
}

/// The declaration of `symbol` that a call runs: the first with a body, past overload signatures.
pub(super) fn implementation(symbol: P<Symbol>) -> Option<P<Node>> {
    let declarations = symbol.declarations();
    declarations
        .iter()
        .copied()
        .find(|declaration| {
            !matches!(declaration.kind(), Kind::FunctionDeclaration | Kind::MethodDeclaration)
                || declaration.body().is_some()
        })
        .or_else(|| declarations.first().copied())
}

/// The parameters a call passes arguments to: all but a leading `this` parameter.
pub(super) fn own_params(function: P<Node>) -> &'static [P<Node>] {
    let params = function.parameters();
    let has_this = params
        .first()
        .and_then(|param| param.name())
        .is_some_and(|name| name.kind() == Kind::Identifier && name.text() == "this");
    if has_this { &params[1..] } else { params }
}

/// The function a call of the declared name runs: a function declaration, or a variable that holds an arrow
/// function or a function expression.
pub(super) fn callee_function(declaration: P<Node>) -> Option<P<Node>> {
    match declaration.kind() {
        Kind::FunctionDeclaration => Some(declaration),
        Kind::VariableDeclaration => declaration
            .initializer()
            .map(ast::skip_parentheses)
            .filter(|value| matches!(value.kind(), Kind::ArrowFunction | Kind::FunctionExpression)),
        _ => None,
    }
}

pub(super) fn callee_function_or_method(declaration: P<Node>) -> Option<P<Node>> {
    if declaration.kind() == Kind::MethodDeclaration { Some(declaration) } else { callee_function(declaration) }
}

pub(super) fn is_async_fn(node: P<Node>) -> bool {
    ast::get_function_flags(Some(node)).contains(FunctionFlags::Async)
}

/// Walks up past enclosing parentheses, returning `(parent, child_of_parent)`.
pub(super) fn ascend_parens(mut node: P<Node>) -> Option<(P<Node>, P<Node>)> {
    while let Some(parent) = node.parent() {
        if parent.kind() == Kind::ParenthesizedExpression {
            node = parent;
        } else {
            return Some((parent, node));
        }
    }
    None
}

fn is_var_initializer(node: P<Node>) -> bool {
    ascend_parens(node).is_some_and(|(parent, child)| {
        parent.kind() == Kind::VariableDeclaration && parent.initializer() == Some(child)
    })
}

fn is_iife(node: P<Node>) -> bool {
    ascend_parens(node)
        .is_some_and(|(parent, child)| parent.kind() == Kind::CallExpression && parent.expression() == Some(child))
}

/// Whether a synchronous arrow/function expression runs directly within an enclosing `async` execution context:
/// a sync IIFE, a Promise combinator (`.then`/`.catch`/`.finally`/`new Promise`), or a synchronous array/collection
/// iteration callback (`.map`/`.forEach`/`.filter`/etc.).
fn preserves_async_context(node: P<Node>) -> bool {
    let Some((parent, child)) = ascend_parens(node) else {
        return false;
    };
    match parent.kind() {
        Kind::CallExpression => {
            if parent.expression() == Some(child) {
                return true;
            }
            if !parent.arguments().contains(&child) {
                return false;
            }
            let Some(callee) = parent.expression().map(ast::skip_parentheses) else {
                return false;
            };
            callee.kind() == Kind::PropertyAccessExpression
                && callee.name().is_some_and(|name| {
                    matches!(
                        name.text(),
                        "then"
                            | "catch"
                            | "finally"
                            | "forEach"
                            | "map"
                            | "flatMap"
                            | "filter"
                            | "reduce"
                            | "reduceRight"
                            | "some"
                            | "every"
                            | "find"
                            | "findIndex"
                            | "findLast"
                            | "findLastIndex"
                            | "sort"
                    )
                })
        }
        Kind::NewExpression => {
            parent.arguments().first() == Some(&child)
                && parent
                    .expression()
                    .map(ast::skip_parentheses)
                    .is_some_and(|callee| callee.kind() == Kind::Identifier && callee.text() == "Promise")
        }
        _ => false,
    }
}

/// A string, number, bigint, boolean or `null` literal, in canonical form.
pub(super) fn literal(node: P<Node>) -> Option<String> {
    match node.kind() {
        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral => Some(format!("{:?}", node.text())),
        Kind::NumericLiteral | Kind::BigIntLiteral | Kind::TrueKeyword | Kind::FalseKeyword | Kind::NullKeyword => {
            Some(source_text(node).to_string())
        }
        Kind::PrefixUnaryExpression
            if node.as_prefix_unary_expression().operator == Kind::MinusToken
                && matches!(
                    node.as_prefix_unary_expression().operand.kind(),
                    Kind::NumericLiteral | Kind::BigIntLiteral
                ) =>
        {
            Some(source_text(node).to_string())
        }
        _ => None,
    }
}

/// Strips surrounding parentheses, `as`, and `satisfies` wrappers from `node`.
pub(super) fn peel_type_wrappers(mut node: P<Node>) -> Option<P<Node>> {
    node = ast::skip_parentheses(node);
    while matches!(node.kind(), Kind::AsExpression | Kind::SatisfiesExpression) {
        node = ast::skip_parentheses(node.expression()?);
    }
    Some(node)
}

/// The text of a string literal, seen through parentheses and `as` or `satisfies`.
pub(super) fn string_literal(node: P<Node>) -> Option<&'static str> {
    let node = peel_type_wrappers(node)?;
    matches!(node.kind(), Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral).then(|| node.text())
}

/// Whether only declaration files, the lib's and those of packages, declare `symbol`.
pub(super) fn declared_in_libs(symbol: P<Symbol>) -> bool {
    let declarations = symbol.declarations();
    !declarations.is_empty() && declarations.iter().all(|&declaration| in_declaration_file(declaration))
}

pub(super) fn in_declaration_file(node: P<Node>) -> bool {
    ast::get_source_file_of_node(node).is_some_and(|file| file.is_declaration_file())
}

pub(crate) fn resolve_alias(checker: &mut Checker, symbol: P<Symbol>) -> P<Symbol> {
    if symbol.flags().contains(SymbolFlags::Alias) { checker.get_aliased_symbol(symbol) } else { symbol }
}

/// The key of the symbol `declaration` declares, taken from the symbol's first declaration so that every
/// reference to the symbol gets the same key. `None` outside the project's own sources.
pub(crate) fn key_of_declaration(root: &str, declaration: P<Node>) -> Option<SymbolKey> {
    key_in(|file| own_path(root, file), declaration)
}

fn key_in(own_path: impl FnOnce(P<SourceFile>) -> Option<Arc<str>>, declaration: P<Node>) -> Option<SymbolKey> {
    let declaration =
        declaration.symbol().and_then(|symbol| symbol.declarations().first().copied()).unwrap_or(declaration);
    let file = ast::get_source_file_of_node(declaration)?;
    let path = own_path(file)?;
    let name = declaration.name();
    let pos = token_pos_in(file, name.unwrap_or(declaration));
    Some(SymbolKey::new(path, pos, intern(name.map_or("default", key_name))))
}

/// The path of `file` relative to `root`, if it is one of the project's own sources.
fn own_path(root: &str, file: P<SourceFile>) -> Option<Arc<str>> {
    is_own_source(root, file).then(|| intern(crate::under_root(root, file.file_name()).unwrap_or(file.file_name())))
}

thread_local! {
    static INTERNED: RefCell<BTreeSet<Arc<str>>> = const { RefCell::new(BTreeSet::new()) };
}

/// The shared copy of `text`. Facts repeat a few paths and names in every reference, and a copy of each per
/// reference was most of their memory. The set lives as long as its thread and holds only the project's paths and
/// declaration names.
pub(crate) fn intern(text: &str) -> Arc<str> {
    INTERNED.with_borrow_mut(|interned| {
        if let Some(shared) = interned.get(text) {
            return Arc::clone(shared);
        }
        let shared: Arc<str> = Arc::from(text);
        interned.insert(Arc::clone(&shared));
        shared
    })
}

/// The property name a literal name declares, without quotes (`'foo': string` declares `foo`), so that it matches
/// reads of the property. Other names, such as binding patterns and computed names, keep their source text.
pub(super) fn key_name(name: P<Node>) -> &'static str {
    match name.kind() {
        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral | Kind::NumericLiteral => name.text(),
        _ => source_text(name),
    }
}

/// Whether `node` is the `const` type reference of an `as const` / `<const>x` assertion.
pub(super) fn is_const_type_reference(node: P<Node>) -> bool {
    if node.kind() != Kind::TypeReference || !node.type_arguments().is_empty() {
        return false;
    }
    let name = node.as_type_reference_node().type_name;
    name.kind() == Kind::Identifier && name.text() == "const"
}

/// The enclosing `EnumDeclaration` of an `EnumLike` type (canonicalized to the first merged declaration).
pub(crate) fn enum_decl_of_type(t: P<Type>) -> Option<P<Node>> {
    let sym = t.symbol()?;
    let decl = sym
        .declarations()
        .first()
        .copied()
        .and_then(|d| if d.kind() == Kind::EnumMember { d.parent() } else { Some(d) })
        .filter(|d| d.kind() == Kind::EnumDeclaration)?;
    Some(decl.symbol().and_then(|s| s.declarations().first().copied()).unwrap_or(decl))
}

pub(super) fn node_pos(node: P<Node>) -> u32 {
    node.pos().source_offset().unwrap_or(0)
}

pub(super) fn node_end(node: P<Node>) -> u32 {
    node.end().source_offset().unwrap_or(0)
}

pub(super) fn token_pos_in(file: P<SourceFile>, node: P<Node>) -> u32 {
    tsrs_scanner::skip_trivia(file.text(), node_pos(node))
}

/// Whether `haystack` contains the ASCII byte sequence `needle`, matching case-insensitively without allocating.
pub(super) fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    let Some(first) = needle.first() else {
        return true;
    };
    let bytes = haystack.as_bytes();
    bytes.iter().enumerate().any(|(i, byte)| {
        byte.eq_ignore_ascii_case(first)
            && bytes.get(i..i + needle.len()).is_some_and(|window| window.eq_ignore_ascii_case(needle))
    })
}

/// The text of `node`, without the trivia before it.
pub(super) fn source_text(node: P<Node>) -> &'static str {
    let Some(file) = ast::get_source_file_of_node(node) else {
        return "";
    };
    let start = token_pos_in(file, node) as usize;
    let end = (node_end(node) as usize).min(file.text().len());
    file.text().get(start..end).unwrap_or("")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{FileOverride, Options, analyze_overlay};

    pub(super) fn analyze_files(name: &str, files: &[(&str, &str)]) -> crate::facts::ProgramFacts {
        let dir = crate::tests::TempDir::new(name);
        let mut overlay = BTreeMap::new();
        overlay.insert("tsconfig.json".to_owned(), FileOverride::Replace(r#"{ "include": ["src"] }"#.to_owned()));
        for &(path, contents) in files {
            overlay.insert(path.to_owned(), FileOverride::Replace(contents.to_owned()));
        }
        analyze_overlay(dir.path(), &Options { checkers: Some(1), ..Options::default() }, &overlay).unwrap()
    }

    #[test]
    fn classify_path_preserves_role_precedence() {
        assert_eq!(classify_path("src/app.ts", true), FileKind::Generated);
        assert_eq!(classify_path("generated/foo.test.ts", false), FileKind::Generated);
        assert_eq!(classify_path("e2e/login.test.ts", false), FileKind::Support);
        assert_eq!(classify_path("fixtures/helper.test.ts", false), FileKind::Test);
        assert_eq!(classify_path("tests/db.mock.ts", false), FileKind::Support);
        assert_eq!(classify_path("tests/db.ts", false), FileKind::Test);
        assert_eq!(classify_path("src/app.ts", false), FileKind::Production);
        assert_eq!(classify_path("app/routes/storybook.charts/route.tsx", false), FileKind::Support);
        assert_eq!(classify_path("src/types.test-d.ts", false), FileKind::Test);
        assert_eq!(classify_path("src/types.spec-d.ts", false), FileKind::Test);
        assert_eq!(classify_path("tests/e2e.test.ts", false), FileKind::Support);
        assert_eq!(classify_path("tests/e2e-build.test.ts", false), FileKind::Support);
        assert_eq!(classify_path("src/e2e.test.ts", false), FileKind::Support);
        assert_eq!(classify_path("src/e2e-encryption.ts", false), FileKind::Production);
        assert_eq!(classify_path("src/e2e.ts", false), FileKind::Production);
    }

    #[test]
    fn aliased_import_at_bottom_still_detects_hoisted_blocking_call() {
        let facts = analyze_files(
            "aliased-bottom",
            &[
                ("src/node.d.ts", r#"declare module "node:fs" { export function readFileSync(p: string): string; }"#),
                (
                    "src/a.ts",
                    "export async function load() { return r('x'); }\nimport { readFileSync as r } from 'node:fs';\n",
                ),
            ],
        );
        let file = facts.files.iter().find(|f| f.path == "src/a.ts").unwrap();
        assert_eq!(file.blocking_calls.len(), 1);
        assert_eq!(file.blocking_calls[0].call, "fs.readFileSync");
        assert!(file.blocking_calls[0].in_async);
    }

    #[test]
    fn instance_members_inside_async_fn_are_not_async() {
        let facts = analyze_files(
            "async-ctor",
            &[
                ("src/node.d.ts", r#"declare module "node:fs" { export function readFileSync(p: string): string; }"#),
                (
                    "src/a.ts",
                    r#"
                    import { readFileSync } from "node:fs";
                    export async function make() {
                        class Local {
                            field = readFileSync("d");
                            static shared = readFileSync("e");
                            constructor() { readFileSync("a"); }
                            get data() { return readFileSync("b"); }
                            set data(_v: string) { readFileSync("c"); }
                        }
                        return new Local();
                    }
                    "#,
                ),
            ],
        );
        let file = facts.files.iter().find(|f| f.path == "src/a.ts").unwrap();
        assert_eq!(file.blocking_calls.len(), 5);
        let in_async: Vec<_> = file.blocking_calls.iter().filter(|c| c.in_async).collect();
        assert_eq!(in_async.len(), 1);
        assert_eq!(in_async[0].at.line, 6);
    }

    #[test]
    fn stubs_use_scanner_for_body_comments_without_matching_literals() {
        let facts = analyze_files(
            "stub-comments",
            &[(
                "src/a.ts",
                r#"
                export function emptyInline() { /* TODO inline */ }
                export function emptyMultiline() {
                    // TODO multiline
                }
                export function afterReturn() {
                    return null; // TODO trailing
                }
                export function fakeCommentInString() {
                    return "// TODO not a comment";
                }
                "#,
            )],
        );
        let file = facts.files.iter().find(|f| f.path == "src/a.ts").unwrap();
        let names: Vec<_> = file.stubs.iter().map(|s| (&*s.key.name, s.comments.as_slice())).collect();
        assert_eq!(names.len(), 3);
        assert_eq!(names[0].0, "emptyInline");
        assert_eq!(names[0].1, ["TODO inline"]);
        assert_eq!(names[1].0, "emptyMultiline");
        assert_eq!(names[1].1, ["TODO multiline"]);
        assert_eq!(names[2].0, "afterReturn");
        assert_eq!(names[2].1, ["TODO trailing"]);
    }

    #[test]
    fn generic_parse_on_local_variable_records_config_load() {
        let facts = analyze_files(
            "generic-parse",
            &[(
                "src/a.ts",
                r#"
                interface AppConfig { port: number; }
                const parser = { parse<T>(_raw: string): T { return {} as T; } };
                export function load(raw: string) {
                    return parser.parse<AppConfig>(raw);
                }
                "#,
            )],
        );
        let file = facts.files.iter().find(|f| f.path == "src/a.ts").unwrap();
        assert!(file.config_loads.iter().any(|load| &*load.target.name == "AppConfig"));
    }

    #[test]
    fn long_thrown_error_concat_chain_does_not_overflow() {
        let chain = vec![r#""a""#; 5_000].join(" + ");
        let source = format!("export function boom() {{ throw new Error({chain}); }}\n");
        let facts = analyze_files("long-throw", &[("src/a.ts", &source)]);
        let file = facts.files.iter().find(|f| f.path == "src/a.ts").unwrap();
        assert_eq!(file.thrown_errors.len(), 1);
        assert_eq!(file.thrown_errors[0].message.parts().len(), 5_000);
    }
}
