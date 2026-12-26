use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::{Deref, RangeInclusive};
use std::sync::Arc;

use crate::code::CodeTree;

/// A declaration, identified by where its name is written. Paths are relative to the project root.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Symbol {
    pub file: Arc<str>,
    pub pos: u32,
    pub name: Arc<str>,
}

/// A shared [`Symbol`], compared by value. The facts of a large project name the same declarations millions of times.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SymbolKey(Arc<Symbol>);

impl SymbolKey {
    pub(crate) fn new(file: Arc<str>, pos: u32, name: Arc<str>) -> Self {
        Self(Arc::new(Symbol { file, pos, name }))
    }
}

impl Deref for SymbolKey {
    type Target = Symbol;

    fn deref(&self) -> &Symbol {
        &self.0
    }
}

impl Ord for SymbolKey {
    /// By file, position and name, without comparing the texts that both share.
    fn cmp(&self, other: &Self) -> Ordering {
        if Arc::ptr_eq(&self.0, &other.0) {
            return Ordering::Equal;
        }
        let file = if Arc::ptr_eq(&self.file, &other.file) { Ordering::Equal } else { self.file.cmp(&other.file) };
        file.then_with(|| self.pos.cmp(&other.pos)).then_with(|| self.name.cmp(&other.name))
    }
}

impl PartialOrd for SymbolKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A node's span: 1-based lines, and 1-based columns in UTF-16 code units. The end column is the one after the node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Location {
    pub file: Arc<str>,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_column: u32,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

#[derive(Debug)]
pub struct ProgramFacts {
    pub files: Vec<FileFacts>,
    /// Declarations reachable from the package's entry points (covariant / output positions).
    pub public: BTreeSet<SymbolKey>,
    /// Project types appearing in input (contravariant) positions of public entry-point APIs.
    pub public_inputs: BTreeSet<SymbolKey>,
    /// The Jest configuration turns fake timers on for every test.
    pub fake_timers_everywhere: bool,
    /// Relative directory paths of packages whose `package.json` declares `"bin"` and has no server/HTTP/realtime
    /// dependencies (`""` for the project root).
    pub cli_only_packages: BTreeSet<String>,
    /// The packages of the project's files, by directory relative to the project root.
    pub packages: BTreeMap<String, Package>,
}

#[derive(Debug, Default)]
pub struct Package {
    pub name: String,
    /// The names of all packages that `package.json` lists as dependencies.
    pub dependencies: BTreeSet<String>,
}

/// What role a source file plays in the project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    #[default]
    Production,
    Test,
    /// Non-production files that are not unit tests: Storybook stories, fixtures, mocks, benchmarks and examples.
    Support,
    /// The header marks the file `@generated` or `@ts-nocheck`, or its path sits in a generated/vendored directory.
    Generated,
}

#[derive(Debug, Default)]
pub struct FileFacts {
    pub path: String,
    pub kind: FileKind,
    /// A test that runs a real database or server, as its name or its import of testcontainers tells.
    pub real_services: bool,
    /// `tsconfig.json` leaves the file out; it is read only because it imports the project, so its uses are
    /// evidence, but nothing in it is checked or fixed.
    pub outside: bool,
    pub functions: Vec<Function>,
    pub calls: Vec<Call>,
    pub classes: Vec<Class>,
    pub interfaces: Vec<Interface>,
    /// Project interfaces extended by merged/ambient declarations not emitted into `interfaces`.
    pub extended_interfaces: Vec<SymbolKey>,
    /// Exported module-level `let` and `var` variables.
    pub mutable_exports: Vec<Variable>,
    /// Exported module-level `const` objects, arrays and collections, which other modules can change.
    pub shared_objects: Vec<SharedObject>,
    /// References to project declarations. Of the parameters and variables of functions, only writes and null checks,
    /// and every reference to a variable that holds a function.
    pub refs: Vec<Ref>,
    /// Names of properties read where no class member can be named: through `any`, an interface, a type literal
    /// or destructuring.
    pub structural_reads: BTreeSet<String>,
    /// Class fields that a structural read may reach: the property is read through an interface or a type literal
    /// that the class's instances fit. Read all files' sets together: once a production file has reached a field, or
    /// has read its name through a type that says nothing about its classes, later files may leave the field out.
    pub fitted_reads: BTreeSet<SymbolKey>,
    /// Names of properties read through a type that says nothing about which classes it holds: `any`, a type
    /// parameter, or code outside `tsconfig.json`.
    pub untyped_reads: BTreeSet<String>,
    /// Classes and interfaces whose values are read as a whole: spread, iterated over by key, serialized or handed
    /// to code outside the project.
    pub whole_reads: BTreeSet<SymbolKey>,
    /// String literals compared with some value's `name` property.
    pub name_compares: Vec<String>,
    /// Uses of project generics with their type arguments, outside the generic's own declaration.
    pub instantiations: Vec<Instantiation>,
    /// The code of functions and methods, for finding copies.
    pub bodies: Vec<BodyShape>,
    /// The text of the file, when its functions carry trees.
    pub source: String,
    /// In a test file: calls that read the real clock or wait for real time.
    pub clock_reads: Vec<ClockRead>,
    /// Project functions whose body sleeps via `new Promise(r => setTimeout(r, param))` or `timers/promises`.
    pub wait_helpers: Vec<WaitHelper>,
    /// In a test file: calls passing a positive numeric delay to a project function (matched against `wait_helpers`).
    pub test_delay_calls: Vec<TestDelayCall>,
    /// In a test file: a call of `useFakeTimers`.
    pub fake_timers: bool,
    /// Functions in test/support files that install fake timers directly or via another helper in the same file.
    pub fake_timer_helpers: BTreeSet<SymbolKey>,
    /// In a test file: a call of `spyOn(Date, "now")` or `setSystemTime`, mocking `Date.now` without fake timers.
    pub date_mocked: bool,
    /// In a test file: a call of `it` or `test`, so the file holds test cases rather than only setup.
    pub test_cases: bool,
    pub directives: Vec<Directive>,
    /// The header says which project the code was ported from.
    pub ported: bool,
    /// Functions that code turns into text with `toString()`, to run them in a browser or another process.
    pub sent_as_text: Vec<SymbolKey>,
    /// Dead null-handling sites on parameters (`x?.y`, `x ?? fallback`, `x!`, `if (x == null) ...`, `x && y`, ...).
    pub null_cleanups: Vec<NullCleanup>,
    /// Parameters reassigned to a potentially nullish value inside their function body.
    pub reassigned_nullish: BTreeSet<SymbolKey>,
    /// Named `import { ... }` specifiers pointing to project declarations.
    pub import_bindings: Vec<ImportBinding>,
    /// File imports `parentPort` or `workerData` from `worker_threads` / `node:worker_threads`.
    pub is_worker_thread: bool,
    /// Direct calls from a project function or class method to another project function or class method.
    pub call_edges: Vec<CallEdge>,
    /// Async functions and async methods in this file.
    pub async_callables: Vec<AsyncCallable>,
    /// Named synchronous functions or methods registered as event-loop callbacks (e.g. `http.createServer(fn)`,
    /// `setInterval(fn, ms)`).
    pub event_loop_roots: Vec<SymbolKey>,
    /// Blocking Node.js / lib synchronous calls (`fs.readFileSync`, `execSync`, etc.).
    pub blocking_calls: Vec<BlockingCall>,
    /// Functions or methods whose body returns a constant/empty stub and carries nearby comments.
    pub stubs: Vec<Stub>,
    /// Configuration interfaces, type aliases, classes, and Zod schemas.
    pub config_types: Vec<ConfigType>,
    /// Production sites that parse or load a configuration type.
    pub config_loads: Vec<ConfigLoad>,
    /// `throw` and `Promise.reject` sites with static string message chunks.
    pub thrown_errors: Vec<ThrownError>,
    /// `catch` / `.catch` and catch-helper branches matching an error's message text against string literals.
    pub error_text_checks: Vec<ErrorTextCheck>,
    /// Calls from `catch` / `.catch` blocks that pass the caught error object directly to a project helper.
    pub catch_helper_calls: Vec<CatchHelperCall>,
    /// Normalized structural fingerprints of module-level interfaces and object-literal type aliases (`type-clone`).
    pub type_shapes: Vec<TypeShape>,
    /// Sites where a property of a project interface is supplied via an object literal or JSX attribute/children.
    pub supplied_props: Vec<SuppliedProp>,
    /// Project interfaces constructed via non-default production object literals or JSX elements (`unsupplied-option`).
    pub constructed_interfaces: Vec<SymbolKey>,
    /// Project interfaces or enums populated from dynamic/untracked sources (spread, computed keys, `as`, `any`,
    /// `Object.assign`, external returns, reverse-mapping, etc.).
    pub open_origin: BTreeSet<SymbolKey>,
    /// Class `Emitter<T>` backing field + exposed `onDid*` event property pairs (`unpaired-event`).
    pub event_emitters: Vec<EventEmitterField>,
    /// Calls/reads of `.fire` / `.fireAsync` on a project `Emitter<T>` field (`unpaired-event`).
    pub emitter_fires: Vec<EmitterFire>,
    /// Project classes/interfaces participating in string-keyed `EventEmitter` `.on`/`.emit` checks.
    pub string_emitter_types: Vec<StringEmitterType>,
    /// String-keyed `.on`/`.once`/`.addListener`/`.emit` or dynamic event operations on project emitters.
    pub string_events: Vec<StringEventOp>,
    /// Project `enum` declarations (`unproduced-variant`).
    pub enums: Vec<EnumDecl>,
    /// Value and branch/comparison uses of project `enum` members (`unproduced-variant`).
    pub enum_member_uses: Vec<EnumMemberUse>,
    /// Generic declarations whose type parameter `param_index` receives an open-origin cast (`as T` / `any -> T`).
    pub generic_open_origin: BTreeSet<(SymbolKey, usize)>,
    /// Project enums/interfaces reachable from concrete type arguments passed to generic declarations.
    pub type_arg_targets: Vec<TypeArgTarget>,
}

impl FileFacts {
    /// Gives back what the longest lists reserved to grow: the facts of all files live until the rules have run.
    pub(crate) fn shrink(&mut self) {
        self.refs.shrink_to_fit();
        self.calls.shrink_to_fit();
        self.supplied_props.shrink_to_fit();
        self.call_edges.shrink_to_fit();
        self.import_bindings.shrink_to_fit();
        self.functions.shrink_to_fit();
        self.instantiations.shrink_to_fit();
        self.enum_member_uses.shrink_to_fit();
    }

    pub fn is_production(&self) -> bool {
        self.kind == FileKind::Production
    }
}

/// A call edge between two project callables (functions or class methods).
#[derive(Debug)]
pub struct CallEdge {
    pub from: SymbolKey,
    pub to: SymbolKey,
    /// True when the call site executes synchronously inside an `async` body (not deferred in a sync callback).
    pub in_async: bool,
    /// True when `to` is declared `async`.
    pub to_async: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncCallableKind {
    Async,
    EventLoopCallback,
}

#[derive(Debug)]
pub struct AsyncCallable {
    pub key: SymbolKey,
    pub at: Location,
    pub kind: AsyncCallableKind,
    /// Function/method named `main`, `bootstrap`, `init`, `start`, or `run`.
    pub is_startup_name: bool,
}

#[derive(Debug)]
pub struct WaitHelper {
    pub key: SymbolKey,
    pub delay_param: usize,
}

#[derive(Debug)]
pub struct DelayArg {
    pub param: usize,
    pub raced_long: bool,
}

#[derive(Debug)]
pub struct TestDelayCall {
    pub callee: SymbolKey,
    pub at: Location,
    pub args: Vec<DelayArg>,
}

#[derive(Debug)]
pub struct BlockingCall {
    pub from: SymbolKey,
    pub from_at: Location,
    pub in_async: bool,
    pub call: &'static str,
    pub async_alt: &'static str,
    pub at: Location,
}

/// Enclosing class metadata for a method stub.
#[derive(Debug)]
pub struct MethodOwner {
    pub class: SymbolKey,
    pub inherited: bool,
    pub class_comments: Vec<String>,
}

#[derive(Debug)]
pub struct Stub {
    pub key: SymbolKey,
    pub at: Location,
    pub owner: Option<MethodOwner>,
    /// Short summary of the constant returned, or `None` for a bare `void` body.
    pub returns: Option<String>,
    pub unused_params: Vec<String>,
    pub param_count: usize,
    pub comments: Vec<String>,
    pub is_default_or_route_export: bool,
}

#[derive(Debug)]
pub struct ConfigType {
    pub key: SymbolKey,
    /// True when the type's name carries a configuration suffix (`*Config`, `*Settings`, `*Options`, etc.).
    pub config_named: bool,
    pub fields: Vec<ConfigField>,
}

#[derive(Debug)]
pub struct ConfigField {
    pub key: SymbolKey,
    pub at: Location,
    pub deprecated: bool,
    /// Nested config types referenced by this field's type.
    pub nested: Vec<SymbolKey>,
}

#[derive(Debug)]
pub struct ConfigLoad {
    pub target: SymbolKey,
    pub at: Location,
    /// Loaded from a dedicated config/env source (e.g., Zod `.parse(process.env)`, `toml.parse`, `cosmiconfig`).
    pub strong_source: bool,
}

/// Static message text carried by a `throw` or `Promise.reject`.
#[derive(Debug, Clone)]
pub enum ErrorMessage {
    /// A single static string literal, and the `const` that holds it, if the message is one.
    Exact { text: String, constant: Option<SymbolKey> },
    /// Static literal chunks of a template literal or `+` concatenation.
    Parts(Vec<String>),
}

impl ErrorMessage {
    pub fn parts(&self) -> &[String] {
        match self {
            Self::Exact { text, .. } => std::slice::from_ref(text),
            Self::Parts(parts) => parts,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ThrownError {
    pub from: Option<SymbolKey>,
    pub at: Location,
    pub message: ErrorMessage,
    pub error_class: Option<SymbolKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMatchMethod {
    Includes,
    StartsWith,
    EndsWith,
    Equals,
    RegexTest,
}

impl TextMatchMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Includes => "includes",
            Self::StartsWith => "startsWith",
            Self::EndsWith => "endsWith",
            Self::Equals => "===",
            Self::RegexTest => "RegExp.test",
        }
    }
}

#[derive(Debug)]
pub struct ErrorTextCheck {
    pub at: Location,
    pub method: TextMatchMethod,
    pub needles: Vec<String>,
    /// The `const` that holds the needle.
    pub constant: Option<SymbolKey>,
    pub case_insensitive: bool,
    pub source: ErrorCheckSource,
    pub holder: Option<SymbolKey>,
}

#[derive(Debug)]
pub enum ErrorCheckSource {
    /// A `catch` / `.catch` branch whose thrown candidates come from its enclosing `try` block or promise chain.
    Catch {
        /// Project functions/methods called in the `try` block or `.catch` promise chain.
        try_callees: Vec<SymbolKey>,
        /// Direct `throw` statements written inside the `try` block itself.
        inline_throws: Vec<ThrownError>,
    },
    /// A project helper function/method matching on parameter `param_index`, fed by `CatchHelperCall`s.
    Param { param_index: usize },
}

#[derive(Debug)]
pub struct CatchHelperCall {
    pub helper: SymbolKey,
    pub param_index: usize,
    pub try_callees: Vec<SymbolKey>,
    pub inline_throws: Vec<ThrownError>,
}

/// A compiler error reported by TypeScript (`tsrs`) for a project source file.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeError {
    pub at: Location,
    pub code: i32,
    pub message: String,
}

/// A null-handling expression or guard on a parameter that becomes dead if the parameter is non-nullish.
#[derive(Debug)]
pub struct NullCleanup {
    pub param: SymbolKey,
    pub kind: NullCleanupKind,
    pub at: Location,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NullCleanupKind {
    /// Replace `?.` with `.` (for `x?.prop`).
    OptionalDot,
    /// Delete the span directly (`?.` on `x?.[k]`/`x?.()`, `!` on `x!`, ` ?? fallback`, or `x && ` and
    /// `x == null || ` before the live operand).
    DeleteSpan,
    /// Delete an `if (x == null) ...` or `if (!x) ...` statement without an `else` branch.
    DeleteNullGuard,
    /// Replace the span with the text: the live branch of `x ? a : b`, or the constant result of a check used as a
    /// value.
    Replace(String),
    /// No mechanical edit removes the check, such as `if (x) { ... }`; the fix leaves the parameter as it is.
    Manual,
}

/// A named `import { ... }` specifier that resolves to a project declaration.
#[derive(Debug, Clone)]
pub struct ImportBinding {
    pub target: SymbolKey,
    /// The full `import ...;` statement.
    pub statement: Location,
    /// The `ImportSpecifier` itself (`Foo`, `type Foo`, or `Foo as Bar`).
    pub specifier: Location,
    /// True when this specifier is the only binding in the import statement (no default import and no other named
    /// specifiers).
    pub sole_in_statement: bool,
}

/// One entry in a class's `implements` clause that targets a project interface.
#[derive(Debug, Clone)]
pub struct ImplementsEntry {
    pub target: SymbolKey,
    /// The full `implements ...` heritage clause.
    pub clause: Location,
    /// This specific entry (`Plugin` or `Plugin<T>`).
    pub entry: Location,
    /// True when this entry is the only one in the `implements` clause.
    pub sole_in_clause: bool,
}

/// Which lines a `tsuka-ignore` directive covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectiveScope {
    File,
    /// Its own line when code comes before it, otherwise the next line of code and, below decorator lines, the
    /// declaration they decorate.
    Lines(RangeInclusive<u32>),
}

impl DirectiveScope {
    pub fn covers(&self, line: u32) -> bool {
        match self {
            Self::File => true,
            Self::Lines(range) => range.contains(&line),
        }
    }
}

/// A `// tsuka-ignore[<rule>,...]: <reason>` comment, or `tsuka-ignore-file` for the whole file.
#[derive(Debug)]
pub struct Directive {
    pub at: Location,
    pub scope: DirectiveScope,
    /// Sorted; empty when the brackets are missing or empty.
    pub rules: Vec<String>,
    pub reason: Option<String>,
}

/// `Date.now()`, `process.hrtime()`, or `setTimeout` and `setInterval` with a delay, resolved to the lib or Node
/// declarations. `new Date()` is left out: tests use it for any date at all.
#[derive(Debug)]
pub struct ClockRead {
    pub call: ClockCall,
    pub at: Location,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockCall {
    DateNow,
    Hrtime,
    SetTimeout,
    SetInterval,
}

impl ClockCall {
    pub fn label(self) -> &'static str {
        match self {
            Self::DateNow => "Date.now",
            Self::Hrtime => "process.hrtime",
            Self::SetTimeout => "setTimeout",
            Self::SetInterval => "setInterval",
        }
    }
}

/// Extra metadata recorded for `RefKind::Write` and `RefKind::Mutate` references.
#[derive(Debug, Default, Clone)]
pub struct WriteMeta {
    /// For a member write or mutation, the declared symbol of the receiver expression (`obj` in `obj.prop = x`
    /// or `ns.obj` in `ns.obj.prop = x`).
    pub receiver: Option<SymbolKey>,
    /// A member is written or changed on an object that the enclosing function, or the module, has just created
    /// with `new` or an object literal and holds in a variable.
    pub fresh: bool,
    /// A member is written or changed on a value whose type is a mapped type (such as `Partial<T>`, `Pick<T, ...>`,
    /// or `{ [K in keyof T]: ... }`), which borrows property declarations from `T` without being an instance of it.
    pub mapped_receiver: bool,
    /// For a standalone `RefKind::Write` expression statement whose receiver and assigned value are pure (effect-free),
    /// the span of the entire statement.
    pub statement: Option<Location>,
    /// For a `RefKind::Write`, true when the assigned value is a freshly constructed collection (`[]`, `new Array`,
    /// `new Map`, `new Set`) or `null`/`undefined`, rather than an aliased collection passed in from outside.
    pub fresh_collection_rhs: bool,
}

/// A use of a project declaration by name.
#[derive(Debug)]
pub struct Ref {
    pub to: SymbolKey,
    pub kind: RefKind,
    /// Whether this reference reaches its target through a static `import` in the current file.
    pub import: Import,
    pub at: Location,
    /// For a member reference, the innermost class whose body the reference is written in.
    pub from_class: Option<SymbolKey>,
    /// Extra metadata for `RefKind::Write` and `RefKind::Mutate` references.
    pub write: Option<Box<WriteMeta>>,
    /// True when the reference is written as a plain identifier (`foo`), not as a member access (`ns.foo`).
    pub direct_ident: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Import {
    #[default]
    None,
    Type,
    Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// Any use of the value that the other kinds do not describe.
    Read,
    /// Assignment. `x++` and `x += 1` whose result is unused are writes only.
    Write,
    /// The callee of a call or a `new` expression.
    Call,
    /// A type position, `typeof` in a type included.
    Type,
    /// A type position that reads the type's member names: `keyof`, an indexed access, or a type argument of a
    /// type alias such as `Partial` or `Pick`. `safe` is true for wrappers (`Partial`, `Readonly`, `Required`) that
    /// preserve individual property reads rather than iterating all keys.
    Keys {
        safe: bool,
    },
    InstanceOf,
    Extends,
    /// A class names the type in `implements`, or an object of the type is made without a class of its own: an
    /// object literal that its context types with it, an `as` assertion to it, or a type argument of a call, as in
    /// `mock<T>()`.
    Implements,
    /// A method of `Array`, `Map`, `Set`, `WeakMap` or `WeakSet` that changes the collection is called on the value.
    Mutate,
    /// The value escapes into a value that the checker cannot follow, such as the untyped result of
    /// `require("./module")` in TypeScript, so its uses are unknown.
    Escape,
    /// A parameter is checked for `null` or `undefined`: `x == null`, `x === undefined`, `x?.y`, `x ?? y`, or a
    /// truth test such as `!x` or `x && y` on an object type.
    NullCheck,
}

impl RefKind {
    /// A use of the value rather than of the type: the kinds that order module loading.
    pub fn by_value(self) -> bool {
        !matches!(self, RefKind::Type | RefKind::Keys { .. } | RefKind::Implements | RefKind::Escape)
    }
}

#[derive(Debug)]
pub struct Class {
    pub key: SymbolKey,
    pub at: Location,
    pub is_abstract: bool,
    pub module_level: bool,
    /// The project class it extends.
    pub extends: Option<SymbolKey>,
    /// The project interfaces and classes it implements, with source spans for removing unused entries.
    pub implements: Vec<ImplementsEntry>,
    /// `Error` is among its base types.
    pub error: bool,
    pub decorated: bool,
    /// String literals the class assigns to its `name`.
    pub error_names: Vec<String>,
    /// An error whose constructor hands `super(...)` wording of its own, as in `super(cause, "Check the network.")`.
    pub message_template: bool,
    /// An error subclass that declares an index signature or copies dynamic properties onto `this` (`Object.assign(this, ...)`).
    pub dynamic_fields: bool,
    pub type_params: Vec<TypeParam>,
    pub members: Vec<Member>,
    /// Non-private, non-static `declare` property redeclarations on the class (type-narrowing inherited fields).
    pub ambient_fields: Vec<SymbolKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

#[derive(Debug)]
pub struct Member {
    pub key: SymbolKey,
    pub at: Location,
    pub kind: MemberKind,
    pub visibility: Visibility,
    pub is_static: bool,
    pub decorated: bool,
    /// A base type declares a member with the same name, so the member can be read through that type.
    pub inherited: bool,
    /// For a single-statement `return this.field` method or getter, the name of that field.
    pub returns_field: Option<String>,
    /// For a single-call method forwarding every parameter unchanged to `this.<field>.<method>(...)` on a project type.
    pub delegates_to: Option<MethodForward>,
    /// Full span of the member declaration, or `None` for constructor parameter properties.
    pub decl_extent: Option<Location>,
    /// True when a field has no initializer or a pure (effect-free) initializer (always true for methods/accessors).
    pub pure_initializer: bool,
    /// True when a field's initializer is absent or creates a fresh `Array`/`Map`/`Set` (not aliased from a caller).
    pub fresh_collection_init: bool,
    /// True when the member carries the `override` modifier.
    pub is_override: bool,
    /// True for `readonly` interface properties typed strictly as `undefined`, `never`, or `unique symbol`.
    pub is_phantom: bool,
    /// True when the member carries a `?` optional modifier (`PropertySignature` / `PropertyDeclaration`).
    pub is_optional: bool,
    /// Marked `@deprecated` in JSDoc.
    pub deprecated: bool,
    /// The type parameters of a method.
    pub type_params: Vec<TypeParam>,
}

#[derive(Debug)]
pub struct MethodForward {
    pub field: SymbolKey,
    pub target_owner: SymbolKey,
    pub target_method: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Field,
    Method,
    Accessor,
}

/// An interface declared once. A merged interface is left out: its members have more than one home.
#[derive(Debug)]
pub struct Interface {
    pub key: SymbolKey,
    pub at: Location,
    /// Full span of the `interface` declaration.
    pub decl_extent: Location,
    /// The project interfaces it extends.
    pub extends: Vec<SymbolKey>,
    /// Has a call, construct or index signature, so functions or dictionaries implement it rather than classes.
    pub callable: bool,
    pub type_params: Vec<TypeParam>,
    pub members: Vec<Member>,
    /// Project interfaces, enums, or type aliases referenced in this interface's property types (for transitive
    /// `whole_reads` and `open_origin` propagation).
    pub contained_types: Vec<SymbolKey>,
}

#[derive(Debug)]
pub struct SharedObject {
    pub key: SymbolKey,
    pub at: Location,
    /// The properties of an object literal.
    pub properties: Vec<SymbolKey>,
}

#[derive(Debug)]
pub struct Variable {
    pub key: SymbolKey,
    pub at: Location,
    /// Full span of a single-declarator `export let`/`var` statement, or `None` if multi-declarator.
    pub decl_extent: Option<Location>,
    /// True when the initializer is absent or pure (effect-free).
    pub pure_initializer: bool,
    /// True when the initializer is absent or creates a fresh `Array`/`Map`/`Set`.
    pub fresh_collection_init: bool,
}

#[derive(Debug)]
pub struct Function {
    pub key: SymbolKey,
    pub at: Location,
    /// Full span of a standalone `function` declaration or single-declarator `const` variable statement, or `None`
    /// for `export default` or multi-declarator statements.
    pub decl_extent: Option<Location>,
    /// Marked `@deprecated` in JSDoc.
    pub deprecated: bool,
    /// Carries an `export` modifier on its declaration or enclosing variable statement.
    pub exported: bool,
    /// True for a `VariableDeclaration` arrow/function expression whose variable has an explicit type annotation
    /// (e.g. `const f: Handler = (x: A | B) => ...`), which constrains parameter types externally.
    pub has_var_type_annotation: bool,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<Param>,
    pub forward: Option<Forward>,
    pub returns: Option<Returns>,
}

#[derive(Debug)]
pub struct TypeParam {
    pub name: String,
    pub constrained: bool,
    pub has_default: bool,
}

/// A parameter's default initializer (`= expr`).
#[derive(Debug)]
pub struct ParamDefault {
    pub text: String,
    /// The default expression computes a runtime value or references an injected/ambient dependency rather than a
    /// static constant.
    pub ambient: bool,
    /// For a parameter with both an explicit type annotation and a default initializer (`unit: string = "ms"`), the
    /// span from the end of the type annotation to the end of the initializer (` = "ms"`).
    pub tail: Option<Location>,
}

/// A source span and the replacement type text with `null` and `undefined` stripped.
#[derive(Debug)]
pub struct TypeReplacement {
    pub at: Location,
    pub text: String,
}

#[derive(Debug)]
pub struct Param {
    /// `None` for a destructuring pattern.
    pub key: Option<SymbolKey>,
    pub at: Location,
    pub default: Option<ParamDefault>,
    /// True when an optional (`?`) parameter is typed as a dependency-injection bag whose fields hold injected
    /// functions or modules.
    pub di_bag: bool,
    /// An optional (`?`) parameter whose type is an object that has only optional members: to leave it out says the same
    /// as to pass `{}`.
    pub all_optional: bool,
    pub rest: bool,
    /// Its declared type admits `null` or `undefined`, `?` included.
    pub nullable: bool,
    /// Exact span of the `?` token on an optional parameter (`Some` iff the parameter is optional).
    pub question: Option<Location>,
    /// The type annotation of an optional (`?`) parameter, as written.
    pub optional_type: Option<String>,
    /// When the explicit type annotation contains `null`/`undefined` in a union and has remaining non-nullish
    /// members, the annotation span and the replacement type text with `null` and `undefined` stripped.
    pub non_nullish_type: Option<TypeReplacement>,
    /// Non-nullish arm texts of an explicit `UnionType` parameter annotation eligible for `overwide-union-param`.
    pub union_arms: Vec<String>,
    /// Bitmask of `union_arms` matched by the parameter's default initializer, or `u32::MAX` if opaque.
    pub default_arm_mask: u32,
    /// True when the callable body narrows or discriminates on this union parameter (`typeof`, `instanceof`,
    /// `Array.isArray`, `'prop' in param`, equality check, or type-guard call).
    pub union_narrowed: bool,
}

#[derive(Debug)]
pub struct TypeShape {
    pub key: SymbolKey,
    pub at: Location,
    /// Deterministic hash of sorted `(prop_name, optional, readonly, canonical_type)`.
    pub hash: u64,
    pub field_count: usize,
    pub exported: bool,
    pub deprecated: bool,
}

#[derive(Debug)]
pub struct SuppliedProp {
    pub prop: SymbolKey,
    pub at: Location,
    pub in_default_init: bool,
}

#[derive(Debug)]
pub struct EventEmitterField {
    pub class: SymbolKey,
    pub emitter_field: SymbolKey,
    pub event_field: SymbolKey,
    pub at: Location,
    pub emitter_escaped: bool,
    pub direct_event_reads: u32,
}

#[derive(Debug)]
pub struct EmitterFire {
    pub emitter_field: SymbolKey,
    pub at: Location,
}

#[derive(Debug)]
pub struct StringEmitterType {
    pub key: SymbolKey,
    /// True when the class extends an external class other than plain `EventEmitter` (e.g. `Transform`, `WebSocket`,
    /// `http.Server`, `EventTarget`) whose runtime emits events outside project code.
    pub has_non_emitter_external_base: bool,
    /// True when the class inherits from a known in-process `EventEmitter` or declares both `on` and `emit`.
    pub is_emitter: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOpKind {
    Emit,
    Listen,
    DynamicEmit,
    DynamicListen,
    DynamicBoth,
}

#[derive(Debug)]
pub struct StringEventOp {
    pub owner: SymbolKey,
    pub kind: EventOpKind,
    pub event: Option<String>,
    pub at: Location,
}

#[derive(Debug)]
pub struct EnumDecl {
    pub key: SymbolKey,
    pub is_bitflag: bool,
    pub members: Vec<EnumMember>,
}

#[derive(Debug)]
pub struct EnumMember {
    pub key: SymbolKey,
    pub at: Location,
    pub deprecated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnumUseKind {
    Branch,
    Produce,
}

#[derive(Debug)]
pub struct EnumMemberUse {
    pub enum_key: SymbolKey,
    pub member_key: SymbolKey,
    pub kind: EnumUseKind,
    pub at: Location,
}

#[derive(Debug)]
pub struct TypeArgTarget {
    pub target: SymbolKey,
    pub param_index: usize,
    pub reached: Vec<SymbolKey>,
}

/// A return type that the function declares and that admits `null` or `undefined`.
#[derive(Debug)]
pub struct Returns {
    /// The annotation as written.
    pub declared: String,
    pub at: Location,
    /// Replacement type span and text with `null` and `undefined` stripped, if any non-nullish union members remain.
    pub non_nullish_type: Option<TypeReplacement>,
    /// A `return` may give `null` or `undefined`, or the end of the body is reachable.
    pub nullish: bool,
}

#[derive(Debug)]
pub struct Instantiation {
    pub target: SymbolKey,
    pub at: Location,
    /// Whether the use wrote explicit type arguments (`fn<T>(...)` or `Box<T>`).
    pub explicit: bool,
    /// One per type parameter: the type, or `None` when it involves a type parameter.
    pub args: Vec<Option<TypeName>>,
}

#[derive(Debug, Clone)]
pub struct TypeName {
    /// Fully qualified, so that two types with the same name differ.
    pub qualified: String,
    pub shown: String,
}

impl PartialEq for TypeName {
    fn eq(&self, other: &Self) -> bool {
        self.qualified == other.qualified
    }
}

impl Eq for TypeName {}

/// How other code calls a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callee {
    /// By its name.
    Function,
    /// On an object or a class.
    Method,
    /// Not at all: it is a callback, or the value of a class field.
    Unnamed,
}

#[derive(Debug)]
pub struct BodyShape {
    pub key: SymbolKey,
    pub at: Location,
    /// Equal for functions with the same code, or `None` for one too small to be reported as a copy.
    pub hash: Option<u64>,
    /// What the function promises beyond what its code shows. Two loaders that both `return JSON.parse(text)` differ
    /// only here.
    pub contract: Option<u64>,
    pub callee: Callee,
    pub exported: bool,
    /// Declared inside another function, so code elsewhere cannot name it.
    pub nested: bool,
    pub deprecated: bool,
    /// A call gives a promise.
    pub is_async: bool,
    /// A call gives an iterator.
    pub is_generator: bool,
    /// The class around it, for a function that is no member itself, such as a callback in a field.
    pub class: Option<SymbolKey>,
    /// It has several signatures, or other declarations are merged with it.
    pub overloaded: bool,
    /// It is what a call such as `describe(...)` or `it.each(rows)(...)` runs.
    pub in_test: bool,
    pub tree: Option<CodeTree>,
}

/// The function's body is a single call that passes its parameters on, unchanged and in order, to a function
/// with the same parameter and return types, named directly or through a namespace import. A method called on
/// a value is not a forward, and neither is a call that fixes a generic callee's type arguments to concrete types.
#[derive(Debug)]
pub struct Forward {
    pub target: Target,
    /// The call is a `new` expression.
    pub construct: bool,
    /// Exact source text of the forwarded callee expression (e.g. `findUser`, `console.log`, `Cache`).
    pub callee_text: String,
    /// True when the callee expression is a plain identifier (`findUser`), not a namespace property (`ns.findUser`).
    pub plain_identifier: bool,
}

#[derive(Debug)]
pub enum Target {
    Workspace(SymbolKey),
    /// A declaration outside the project, named as the call writes it.
    External(String),
}

#[derive(Debug)]
pub struct Call {
    pub callee: SymbolKey,
    /// The function the call is written in, if the extractor records that function.
    pub from: Option<SymbolKey>,
    pub at: Location,
    /// Arguments up to the first spread; with a spread, the arguments after it are unknown.
    pub args: Vec<Arg>,
    pub spread: bool,
}

#[derive(Debug)]
pub struct Arg {
    pub value: ArgValue,
    /// The parameter admits `null` or `undefined`, and so may the argument's type.
    pub maybe_nullish: bool,
    /// The parameter has a default value, and the argument may be `undefined` at run time.
    pub maybe_undefined: bool,
    /// Bitmask of the parameter's `union_arms` matched by this argument's non-nullish type, or `None` if the
    /// parameter has no eligible union arms or this argument is opaque/bails out.
    pub union_arms_mask: Option<u32>,
}

#[derive(Debug)]
pub enum ArgValue {
    /// A literal, as written.
    Literal(String),
    /// A module-level `const` or an enum member, and how the call writes it.
    Constant {
        key: SymbolKey,
        written: String,
    },
    Other,
}

/// Two constants are equal if they are the same declaration, however the calls write them.
impl PartialEq for ArgValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (ArgValue::Literal(a), ArgValue::Literal(b)) => a == b,
            (ArgValue::Constant { key: a, .. }, ArgValue::Constant { key: b, .. }) => a == b,
            (ArgValue::Other, ArgValue::Other) => true,
            _ => false,
        }
    }
}

impl Eq for ArgValue {}
