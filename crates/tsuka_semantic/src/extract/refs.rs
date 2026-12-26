use std::collections::{BTreeMap, BTreeSet};

use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, SourceFile, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::{ContextFlags, ObjectFlags, SignatureKind, TypeFlags};
use tsrs_core::P;

use super::{
    ClassField, Extractor, KEYED_COLLECTIONS, NamedFields, PRIMITIVE_TYPES, callee_function, declared_in_libs,
    in_declaration_file, is_statement_list, is_top_level_var, member_or_ident, peel_type_wrappers, resolve_alias,
    string_literal,
};
use crate::facts::{Import, Location, Ref, RefKind, SymbolKey, WriteMeta};

/// Methods of the lib collections that change the collection they are called on.
const MUTATORS: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "sort",
    "reverse",
    "fill",
    "copyWithin",
    "set",
    "add",
    "delete",
    "clear",
];
pub(super) const COLLECTIONS: &[&str] = &["Array", "Map", "Set", "WeakMap", "WeakSet"];

#[derive(Clone, Copy)]
enum ImportAccess {
    Direct(Option<P<Symbol>>),
    Member(P<Node>),
}
/// Lib collections whose unused-result mutator calls (`push`, `set`, `add`, ...) do not count as reads for
/// `write-only-state`. `WeakMap` and `WeakSet` are excluded because write-only weak collections are used to pin GC
/// lifetimes.
const WRITE_ONLY_COLLECTIONS: &[&str] = &["Array", "Map", "Set"];

#[derive(Clone, Default)]
struct RefMeta {
    import: Import,
    from_class: Option<SymbolKey>,
    write: Option<WriteMeta>,
    direct_ident: bool,
}

enum SymbolKeys {
    Empty,
    One(SymbolKey),
    Many(Vec<SymbolKey>),
}

impl SymbolKeys {
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

impl Extractor<'_> {
    pub(super) fn reference(&mut self, identifier: P<Node>) {
        let Some(parent) = identifier.parent() else {
            return;
        };
        let shorthand = parent.kind() == Kind::ShorthandPropertyAssignment && parent.name() == Some(identifier);
        if (ast::is_declaration_name(identifier) && !shorthand) || parent.kind() == Kind::ExportAssignment {
            return;
        }
        let member = parent.kind() == Kind::PropertyAccessExpression && parent.name() == Some(identifier);
        let reference = if member { parent } else { identifier };
        let mut kinds = ref_kinds(identifier, reference);
        if kinds == [RefKind::Type] {
            kinds = self.type_use(identifier);
        }
        let raw_symbol = if shorthand {
            self.checker.get_shorthand_assignment_value_symbol(Some(parent))
        } else {
            self.checker.get_symbol_at_location_exported(identifier)
        };
        if !member && !kinds.contains(&RefKind::Write) && raw_symbol.is_some_and(is_local_value) {
            return;
        }
        let import =
            self.import_kind(if member { ImportAccess::Member(parent) } else { ImportAccess::Direct(raw_symbol) });
        if import == Import::Type && kinds.iter().any(|kind| kind.by_value()) {
            kinds = &[RefKind::Type];
        }
        if kinds == [RefKind::Read] && self.is_unused_collection_mutator_receiver(reference) {
            return;
        }
        let symbol = raw_symbol.map(|symbol| resolve_alias(self.checker, symbol));
        let member_read = member && kinds.iter().any(|kind| matches!(kind, RefKind::Read | RefKind::Call));
        if member_read
            && symbol.is_none_or(|symbol| self.is_structural(symbol))
            && let Some(object) = parent.expression()
        {
            self.structural_read(object, identifier.text(), symbol.is_some());
        }
        let Some(symbol) = symbol else {
            return;
        };
        let keys = self.keys(symbol);
        if keys.is_empty() {
            return;
        }
        if matches!(kinds, [RefKind::Type | RefKind::Keys { .. } | RefKind::Implements | RefKind::Extends]) {
            self.type_instantiation(identifier, symbol);
        }
        let mut meta = if member && kinds.contains(&RefKind::Write) {
            parent.expression().map_or_default(|object| self.member_write_meta(identifier, object))
        } else {
            let from_class = if member_read { self.class_around(identifier) } else { None };
            RefMeta { from_class, ..RefMeta::default() }
        };
        if kinds == [RefKind::Write]
            && let Some(statement) = self.pure_write_statement(reference, member)
        {
            meta.write.get_or_insert_with(WriteMeta::default).statement = Some(statement);
        }
        if kinds.contains(&RefKind::Write) && self.has_fresh_collection_rhs(reference) {
            meta.write.get_or_insert_with(WriteMeta::default).fresh_collection_rhs = true;
        }
        meta.import = import;
        meta.direct_ident = !member && !shorthand;
        self.push_refs(keys, kinds, identifier, meta);
    }

    /// Whether the reference reaches its target through a static `import` in this file, and whether that import is
    /// type-only. Instance property/method accesses (`obj.prop`) return `Import::None` unless `obj` is a static
    /// namespace import (`import * as ns from "..."`).
    fn import_kind(&mut self, access: ImportAccess) -> Import {
        let binding = match access {
            ImportAccess::Member(parent) => {
                let Some(object) = parent.expression().map(ast::skip_parentheses) else {
                    return Import::None;
                };
                if object.kind() != Kind::Identifier {
                    return Import::None;
                }
                let Some(namespace) = self.checker.get_symbol_at_location_exported(object) else {
                    return Import::None;
                };
                namespace
                    .declarations()
                    .first()
                    .copied()
                    .filter(|declaration| declaration.kind() == Kind::NamespaceImport)
            }
            ImportAccess::Direct(raw_symbol) => {
                raw_symbol.and_then(|symbol| symbol.declarations().first().copied()).filter(|declaration| {
                    matches!(
                        declaration.kind(),
                        Kind::ImportSpecifier
                            | Kind::NamespaceImport
                            | Kind::ImportClause
                            | Kind::ImportEqualsDeclaration
                    )
                })
            }
        };
        match binding {
            Some(declaration) if ast::is_type_only_import_declaration(declaration) => Import::Type,
            Some(_) => Import::Value,
            None => Import::None,
        }
    }

    fn member_write_meta(&mut self, site: P<Node>, object: P<Node>) -> RefMeta {
        let receiver = self.receiver(object);
        let fresh = self.fresh(object);
        let mapped_receiver = self.is_mapped_receiver(object);
        let write = (receiver.is_some() || fresh || mapped_receiver).then_some(WriteMeta {
            receiver,
            fresh,
            mapped_receiver,
            statement: None,
            fresh_collection_rhs: false,
        });
        RefMeta { import: Import::None, from_class: self.class_around(site), write, direct_ident: false }
    }

    /// `require("./x")` with an untyped result, as in a TypeScript file without `import x = require("./x")`, or
    /// `jest.requireActual("./x")`. Every export of the project module escapes into a value that the checker cannot
    /// follow, so its calls cannot be counted.
    pub(super) fn untyped_require(&mut self, call: P<Node>) {
        let loader = member_or_ident(call.as_call_expression().expression).map(|name| name.text());
        if !matches!(loader, Some("require" | "requireActual" | "requireMock")) {
            return;
        }
        let Some(specifier) = call.arguments().first().and_then(|&argument| string_literal(argument)) else {
            return;
        };
        if !self.checker.get_type_at_location(call).flags().intersects(TypeFlags::AnyOrUnknown) {
            return;
        }
        let Some(module) = (self.own_module)(specifier, self.file.file_name()).and_then(|file| file.symbol()) else {
            return;
        };
        let at = self.loc(call);
        for export in self.checker.get_exports_of_module_exported(module) {
            let target = resolve_alias(self.checker, export);
            if let Some(key) = self.symbol_decl_key(target) {
                self.push_single_ref(key, RefKind::Escape, at.clone(), RefMeta::default());
            }
        }
    }

    pub(super) fn push_null_check_ref(&mut self, to: SymbolKey, at: Location) {
        self.push_single_ref(to, RefKind::NullCheck, at, RefMeta::default());
    }

    fn push_single_ref(&mut self, to: SymbolKey, kind: RefKind, at: Location, meta: RefMeta) {
        let write = matches!(kind, RefKind::Write | RefKind::Mutate).then(|| meta.write.map(Box::new)).flatten();
        self.facts.refs.push(Ref {
            to,
            kind,
            import: meta.import,
            at,
            from_class: meta.from_class,
            write,
            direct_ident: meta.direct_ident,
        });
    }

    fn push_refs(&mut self, keys: SymbolKeys, kinds: &[RefKind], node: P<Node>, meta: RefMeta) {
        let Some((&last_kind, rest_kinds)) = kinds.split_last() else {
            return;
        };
        match keys {
            SymbolKeys::Empty => {}
            SymbolKeys::One(to) => {
                let at = self.loc(node);
                for &kind in rest_kinds {
                    self.push_single_ref(to.clone(), kind, at.clone(), meta.clone());
                }
                self.push_single_ref(to, last_kind, at, meta);
            }
            SymbolKeys::Many(keys) => {
                let at = self.loc(node);
                for to in keys {
                    for &kind in rest_kinds {
                        self.push_single_ref(to.clone(), kind, at.clone(), meta.clone());
                    }
                    self.push_single_ref(to, last_kind, at.clone(), meta.clone());
                }
            }
        }
    }

    /// If `reference` is the target of a standalone pure write statement (`this.count++`, `this.x = 0`, etc.) in a
    /// statement list, returns the span of that `ExpressionStatement`.
    fn pure_write_statement(&mut self, reference: P<Node>, member: bool) -> Option<Location> {
        if member
            && let Some(receiver) = reference.expression()
            && !self.is_pure_expr(receiver)
        {
            return None;
        }
        let target = skip_parenthesized_ancestors(reference);
        let write_expr = target.parent()?;
        match write_expr.kind() {
            Kind::BinaryExpression => {
                let data = write_expr.as_binary_expression();
                if data.left != target || !ast::is_assignment_operator(data.operator_token.kind()) {
                    return None;
                }
                if !self.is_pure_expr(data.right.get()) {
                    return None;
                }
            }
            Kind::PrefixUnaryExpression => {
                let data = write_expr.as_prefix_unary_expression();
                if !matches!(data.operator, Kind::PlusPlusToken | Kind::MinusMinusToken) {
                    return None;
                }
            }
            Kind::PostfixUnaryExpression => {
                let data = write_expr.as_postfix_unary_expression();
                if !matches!(data.operator, Kind::PlusPlusToken | Kind::MinusMinusToken) {
                    return None;
                }
            }
            _ => return None,
        }
        let stmt = write_expr.parent().filter(|parent| parent.kind() == Kind::ExpressionStatement)?;
        stmt.parent().is_some_and(is_statement_list).then(|| self.loc(stmt))
    }

    /// Whether evaluating `node` has no observable side effects (literals, names, simple non-getter property reads,
    /// pure containers and operators — never arbitrary calls).
    pub(super) fn is_pure_expr(&mut self, node: P<Node>) -> bool {
        self.pure_expr(node, 0)
    }

    fn pure_expr(&mut self, node: P<Node>, depth: u32) -> bool {
        const MAX_DEPTH: u32 = 16;
        if depth > MAX_DEPTH {
            return false;
        }
        let node = ast::skip_parentheses(node);
        match node.kind() {
            Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::NumericLiteral
            | Kind::BigIntLiteral
            | Kind::TrueKeyword
            | Kind::FalseKeyword
            | Kind::NullKeyword
            | Kind::RegularExpressionLiteral
            | Kind::ThisKeyword
            | Kind::Identifier => true,
            Kind::PropertyAccessExpression => {
                let Some(object) = node.expression() else {
                    return false;
                };
                if !self.pure_expr(object, depth + 1) {
                    return false;
                }
                let is_getter = node
                    .name()
                    .and_then(|name| self.checker.get_symbol_at_location_exported(name))
                    .is_some_and(|symbol| symbol.flags().contains(SymbolFlags::GetAccessor));
                !is_getter
            }
            Kind::PrefixUnaryExpression => {
                let data = node.as_prefix_unary_expression();
                matches!(data.operator, Kind::PlusToken | Kind::MinusToken | Kind::TildeToken | Kind::ExclamationToken)
                    && self.pure_expr(data.operand, depth + 1)
            }
            Kind::TypeOfExpression | Kind::VoidExpression | Kind::AsExpression | Kind::SatisfiesExpression => {
                node.expression().is_some_and(|expr| self.pure_expr(expr, depth + 1))
            }
            Kind::NonNullExpression => self.pure_expr(node.as_non_null_expression().expression(), depth + 1),
            Kind::BinaryExpression => {
                let data = node.as_binary_expression();
                !ast::is_assignment_operator(data.operator_token.kind())
                    && data.operator_token.kind() != Kind::CommaToken
                    && self.pure_expr(data.left, depth + 1)
                    && self.pure_expr(data.right.get(), depth + 1)
            }
            Kind::ConditionalExpression => {
                let data = node.as_conditional_expression();
                self.pure_expr(data.condition, depth + 1)
                    && self.pure_expr(data.when_true, depth + 1)
                    && self.pure_expr(data.when_false, depth + 1)
            }
            Kind::ArrayLiteralExpression => node
                .as_array_literal_expression()
                .elements
                .nodes()
                .iter()
                .all(|&el| el.kind() != Kind::SpreadElement && self.pure_expr(el, depth + 1)),
            Kind::ObjectLiteralExpression => {
                node.as_object_literal_expression().properties.nodes().iter().all(|&prop| match prop.kind() {
                    Kind::PropertyAssignment => prop.initializer().is_some_and(|v| self.pure_expr(v, depth + 1)),
                    Kind::ShorthandPropertyAssignment => true,
                    _ => false,
                })
            }
            Kind::TemplateExpression => node
                .as_template_expression()
                .template_spans()
                .nodes()
                .iter()
                .all(|&span| span.expression().is_some_and(|expr| self.pure_expr(expr, depth + 1))),
            Kind::NewExpression => {
                node.arguments().is_empty()
                    && node.expression().map(ast::skip_parentheses).is_some_and(|callee| {
                        callee.kind() == Kind::Identifier && KEYED_COLLECTIONS.contains(&callee.text())
                    })
            }
            _ => false,
        }
    }

    /// The keys of a symbol's declarations. A property of a union type stands for the property of every member,
    /// so it has a key for each declaration.
    fn keys(&mut self, symbol: P<Symbol>) -> SymbolKeys {
        match symbol.declarations() {
            [] => SymbolKeys::Empty,
            [only] => match self.decl_key(*only) {
                Some(key) => SymbolKeys::One(key),
                None => SymbolKeys::Empty,
            },
            declarations => {
                let mut keys: Vec<_> =
                    declarations.iter().filter_map(|&declaration| self.decl_key(declaration)).collect();
                keys.sort();
                keys.dedup();
                if keys.len() <= 1 {
                    keys.pop().map_or(SymbolKeys::Empty, SymbolKeys::One)
                } else {
                    SymbolKeys::Many(keys)
                }
            }
        }
    }

    fn class_around(&mut self, node: P<Node>) -> Option<SymbolKey> {
        ast::get_containing_class(node).and_then(|class| self.decl_key(class))
    }

    /// The declared symbol of a property access receiver (`obj` in `obj.prop` or `ns.obj` in `ns.obj.prop`).
    fn receiver(&mut self, object: P<Node>) -> Option<SymbolKey> {
        let target = member_or_ident(object)?;
        let declaration = self.resolve_decl(target)?;
        self.decl_key(declaration)
    }

    /// Whether `object`'s non-nullable type is a mapped type (or a union of mapped types). Properties of mapped
    /// types inherit declarations from their source object or class without referring to an instance of it.
    fn is_mapped_receiver(&mut self, object: P<Node>) -> bool {
        let is_mapped = |t: P<Type>| {
            t.flags().intersects(TypeFlags::Object)
                && t.object_flags().intersects(ObjectFlags::Mapped | ObjectFlags::ReverseMapped)
        };
        let t = self.checker.get_type_at_location(object);
        let t = self.checker.get_non_nullable_type(t);
        if is_mapped(t) {
            return true;
        }
        if t.flags().intersects(TypeFlags::Union) {
            let constituents = t.types();
            return !constituents.is_empty() && constituents.iter().all(|&member| is_mapped(member));
        }
        false
    }

    /// Whether `object` is a variable that the code around it has just set to a new object.
    fn fresh(&mut self, object: P<Node>) -> bool {
        let object = ast::skip_parentheses(object);
        if object.kind() != Kind::Identifier {
            return false;
        }
        let Some(&declaration) =
            self.checker.get_symbol_at_location_exported(object).and_then(|symbol| symbol.declarations().first())
        else {
            return false;
        };
        declaration.kind() == Kind::VariableDeclaration
            && declaration
                .initializer()
                .map(ast::skip_parentheses)
                .is_some_and(|value| matches!(value.kind(), Kind::NewExpression | Kind::ObjectLiteralExpression))
            && ast::get_containing_function(declaration) == ast::get_containing_function(object)
    }

    /// Refines a use in a type position: whether it reads the type's member names or makes an object of the type.
    fn type_use(&mut self, identifier: P<Node>) -> &'static [RefKind] {
        let mut named = identifier;
        while let Some(parent) = named.parent()
            && parent.kind() == Kind::QualifiedName
            && parent.as_qualified_name().right == named
        {
            named = parent;
        }
        let Some(reference) = named.parent().filter(|parent| parent.kind() == Kind::TypeReference) else {
            return &[RefKind::Type];
        };
        let mut outer = reference;
        while let Some(parent) = outer.parent()
            && parent.kind() == Kind::ParenthesizedType
        {
            outer = parent;
        }
        let Some(context) = outer.parent() else {
            return &[RefKind::Type];
        };
        match context.kind() {
            Kind::TypeOperator if context.as_type_operator_node().operator == Kind::KeyOfKeyword => {
                &[RefKind::Keys { safe: false }]
            }
            Kind::IndexedAccessType if context.as_indexed_access_type_node().object_type == outer => {
                &[RefKind::Keys { safe: false }]
            }
            Kind::TypeReference => {
                let alias = context.as_type_reference_node().type_name;
                let sym = self.checker.get_symbol_at_location_exported(alias);
                if let Some(symbol) = sym
                    && symbol.flags().contains(SymbolFlags::TypeAlias)
                {
                    let safe = matches!(symbol.name(), "Partial" | "Readonly" | "Required") && declared_in_libs(symbol);
                    if safe { &[RefKind::Keys { safe: true }] } else { &[RefKind::Keys { safe: false }] }
                } else {
                    &[RefKind::Type]
                }
            }
            Kind::AsExpression | Kind::TypeAssertionExpression
                if context
                    .expression()
                    .is_some_and(|value| ast::skip_parentheses(value).kind() != Kind::ObjectLiteralExpression) =>
            {
                &[RefKind::Implements]
            }
            Kind::CallExpression | Kind::NewExpression if context.type_arguments().contains(&outer) => {
                &[RefKind::Implements]
            }
            _ => &[RefKind::Type],
        }
    }

    /// An object literal that its context types with a project interface or class implements that type.
    pub(super) fn contextually_typed(&mut self, literal: P<Node>) {
        let Some(contextual) = self.checker.get_contextual_type_exported(literal, ContextFlags::None) else {
            return;
        };
        let contextual = self.checker.get_non_nullable_type(contextual);
        let Some(symbol) =
            contextual.symbol().filter(|symbol| symbol.flags().intersects(SymbolFlags::Interface | SymbolFlags::Class))
        else {
            return;
        };
        let keys = self.keys(symbol);
        self.push_refs(keys, &[RefKind::Implements], literal, RefMeta::default());
    }

    /// Whether `reference` is the receiver of a call to a lib `Array`/`Map`/`Set` mutator (`push`, `set`, `add`, ...)
    /// whose return value is unused. `mutation()` records `RefKind::Mutate` for these calls; suppressing
    /// `RefKind::Read` lets `write-only-state` spot collections that code only mutates and never reads.
    fn is_unused_collection_mutator_receiver(&mut self, reference: P<Node>) -> bool {
        let receiver = skip_parenthesized_ancestors(reference);
        let Some(callee) = receiver
            .parent()
            .filter(|parent| parent.kind() == Kind::PropertyAccessExpression && parent.expression() == Some(receiver))
        else {
            return false;
        };
        let callee_outer = skip_parenthesized_ancestors(callee);
        let Some(call) = callee_outer
            .parent()
            .filter(|parent| parent.kind() == Kind::CallExpression && parent.expression() == Some(callee_outer))
        else {
            return false;
        };
        if !expr_result_unused(call) {
            return false;
        }
        let Some(method) = callee.name().filter(|name| MUTATORS.contains(&name.text())) else {
            return false;
        };
        self.checker.get_symbol_at_location_exported(method).is_some_and(|symbol| {
            let decls = symbol.declarations();
            !decls.is_empty()
                && decls.iter().all(|&declaration| {
                    declaration.parent().is_some_and(|owner| {
                        owner.kind() == Kind::InterfaceDeclaration
                            && owner.name().is_some_and(|owner_name| is_mutator_of(owner_name.text(), method.text()))
                            && in_declaration_file(owner)
                    })
                })
        })
    }

    fn has_fresh_collection_rhs(&mut self, reference: P<Node>) -> bool {
        let target = skip_parenthesized_ancestors(reference);
        let Some(assign) = target.parent().filter(|parent| parent.kind() == Kind::BinaryExpression) else {
            return false;
        };
        let data = assign.as_binary_expression();
        if data.left != target
            || !matches!(
                data.operator_token.kind(),
                Kind::EqualsToken
                    | Kind::QuestionQuestionEqualsToken
                    | Kind::BarBarEqualsToken
                    | Kind::AmpersandAmpersandEqualsToken
            )
        {
            return false;
        }
        self.is_fresh_collection_or_nullish(data.right.get())
    }

    pub(super) fn is_fresh_collection_or_nullish(&mut self, rhs: P<Node>) -> bool {
        let Some(node) = peel_type_wrappers(rhs) else {
            return false;
        };
        match node.kind() {
            Kind::ArrayLiteralExpression | Kind::NullKeyword => true,
            Kind::Identifier => node.text() == "undefined",
            Kind::NewExpression => node
                .expression()
                .and_then(member_or_ident)
                .filter(|name| name.kind() == Kind::Identifier)
                .and_then(|name| self.resolve(name))
                .is_some_and(|sym| declared_in_libs(sym) && WRITE_ONLY_COLLECTIONS.contains(&sym.name())),
            _ => false,
        }
    }

    /// A call of a collection method that changes the collection: `a.items.push(x)` changes `items`,
    /// `a.list().push(x)` changes what `list` returns, and `cache.set(k, v)` changes `cache`.
    pub(super) fn mutation(&mut self, callee: P<Node>) {
        if callee.kind() != Kind::PropertyAccessExpression {
            return;
        }
        let Some(method) = callee.name().filter(|name| MUTATORS.contains(&name.text())) else {
            return;
        };
        let collection_method = self.checker.get_symbol_at_location_exported(method).is_some_and(|symbol| {
            symbol.declarations().iter().any(|&declaration| {
                declaration.parent().is_some_and(|owner| {
                    owner.kind() == Kind::InterfaceDeclaration
                        && owner.name().is_some_and(|name| COLLECTIONS.contains(&name.text()))
                        && in_declaration_file(owner)
                })
            })
        });
        if !collection_method {
            return;
        }
        let Some(receiver) = callee.expression().map(ast::skip_parentheses) else {
            return;
        };
        let access = match receiver.kind() {
            Kind::PropertyAccessExpression => receiver,
            Kind::CallExpression => match receiver.expression().map(ast::skip_parentheses) {
                Some(method) if method.kind() == Kind::PropertyAccessExpression => method,
                _ => return,
            },
            Kind::Identifier => {
                let Some(raw_symbol) = self.checker.get_symbol_at_location_exported(receiver) else {
                    return;
                };
                if is_local_value(raw_symbol) {
                    return;
                }
                let import = self.import_kind(ImportAccess::Direct(Some(raw_symbol)));
                let symbol = resolve_alias(self.checker, raw_symbol);
                let keys = self.keys(symbol);
                let meta = RefMeta { import, direct_ident: true, ..RefMeta::default() };
                self.push_refs(keys, &[RefKind::Mutate], receiver, meta);
                return;
            }
            _ => return,
        };
        let (Some(holder), Some(object)) = (access.name(), access.expression()) else {
            return;
        };
        let Some(symbol) = self.resolve(holder) else {
            return;
        };
        let keys = self.keys(symbol);
        if keys.is_empty() {
            return;
        }
        let mut meta = self.member_write_meta(access, object);
        meta.import = self.import_kind(ImportAccess::Member(access));
        self.push_refs(keys, &[RefKind::Mutate], holder, meta);
    }

    fn read_named_property(&mut self, container_node: P<Node>, prop_name: &str, site: P<Node>) {
        let container = self.checker.get_type_at_location(container_node);
        let container = self.checker.get_non_nullable_type(container);
        let prop = self.checker.get_property_of_type_exported(container, prop_name);
        if prop.is_none_or(|prop| self.is_structural(prop)) {
            self.structural_read(container_node, prop_name, prop.is_some());
        } else {
            self.push_structural_read(prop_name);
        }
        if let Some(prop) = prop {
            let keys = self.keys(prop);
            self.push_refs(keys, &[RefKind::Read], site, RefMeta::default());
        }
    }

    /// Records a read of the property `name` of `object` that names no class member. Through an interface or a
    /// type literal (`declared`), it reaches the fields `name` of the classes whose instances fit `object`'s type.
    /// Through anything else, it may reach any field `name`.
    ///
    /// A class's own constructor reading its parameter, as in `this.path = details.path`, copies a value into the
    /// field rather than reading the field, so that class is left out.
    fn structural_read(&mut self, object: P<Node>, name: &str, declared: bool) {
        self.push_structural_read(name);
        if self.cache.untyped_in_prod.contains(name) {
            return;
        }
        let target = self.checker.get_type_at_location(object);
        let target = self.checker.get_non_nullable_type(target);
        if !declared
            || self.facts.outside
            || target.flags().intersects(TypeFlags::Instantiable | TypeFlags::AnyOrUnknown)
        {
            if !self.facts.untyped_reads.contains(name) {
                self.facts.untyped_reads.insert(name.to_owned());
            }
            if self.is_production() {
                self.cache.untyped_in_prod.insert(name.to_owned());
            }
            return;
        }
        let constructing = self.constructor_parameter_class(object);
        let anon_literal = target.flags().contains(TypeFlags::Object)
            && target.object_flags().contains(ObjectFlags::Anonymous)
            && target.symbol().is_none_or(|sym| sym.flags().contains(SymbolFlags::ObjectLiteral));
        let in_prod = self.is_production();
        if self.cache.class_fields.is_none() {
            let fields = self.collect_class_fields();
            self.cache.class_fields = Some(fields);
        }
        let Self { cache, checker, facts, .. } = self;
        let Some(NamedFields { fields, fitting }) = cache.class_fields.as_mut().and_then(|all| all.get_mut(name))
        else {
            return;
        };
        let fitting = fitting.entry(target).or_insert_with(|| {
            fields
                .iter()
                .enumerate()
                .filter(|(_, field)| {
                    !field.fitted_in_prod
                        && (field.generic
                            || checker.is_type_assignable_to_exported(field.instance, target)
                            || (anon_literal
                                && field.class.kind() == Kind::InterfaceDeclaration
                                && checker.is_type_assignable_to_exported(target, field.instance)))
                })
                .map(|(index, _)| index)
                .collect()
        });
        for &index in fitting.iter() {
            if let Some(field) = fields.get_mut(index)
                && Some(field.class) != constructing
                && !field.fitted_in_prod
            {
                field.fitted_in_prod = in_prod;
                facts.fitted_reads.insert(field.key.clone());
            }
        }
    }

    /// The class whose constructor declares `object` as a parameter, directly or by destructuring it.
    fn constructor_parameter_class(&mut self, object: P<Node>) -> Option<P<Node>> {
        let object = ast::skip_parentheses(object);
        let parameter = match object.kind() {
            Kind::Identifier => self.resolve_decl(object)?,
            Kind::ObjectBindingPattern => object.parent()?,
            _ => return None,
        };
        let constructor = parameter.parent().filter(|_| parameter.kind() == Kind::Parameter)?;
        if constructor.kind() != Kind::Constructor {
            return None;
        }
        constructor.parent()
    }

    fn collect_class_fields(&mut self) -> BTreeMap<String, NamedFields> {
        let StructuralOwners { classes, interfaces, type_aliases, zod_vars } =
            self.structural_owners.get_or_init(|| StructuralOwners::of(self.files));
        let mut implementing_classes: BTreeSet<P<Node>> = BTreeSet::new();
        let mut implemented_ifaces: BTreeSet<P<Node>> = BTreeSet::new();
        let mut worklist: Vec<P<Node>> = Vec::new();
        for &class in classes {
            let Some(clause) = ast::get_heritage_clause(class, Kind::ImplementsKeyword) else {
                continue;
            };
            for &named in clause.as_heritage_clause().types().nodes() {
                if let Some(iface) = self.heritage_interface(named) {
                    implementing_classes.insert(class);
                    if implemented_ifaces.insert(iface) {
                        worklist.push(iface);
                    }
                }
            }
        }
        while let Some(iface) = worklist.pop() {
            let Some(clause) = ast::get_heritage_clause(iface, Kind::ExtendsKeyword) else {
                continue;
            };
            for &named in clause.as_heritage_clause().types().nodes() {
                if let Some(base) = self.heritage_interface(named)
                    && implemented_ifaces.insert(base)
                {
                    worklist.push(base);
                }
            }
        }

        let mut fields: BTreeMap<String, NamedFields> = BTreeMap::new();
        for &class in classes {
            let Some(symbol) = class.symbol() else {
                continue;
            };
            let instance = self.checker.get_declared_type_of_symbol_exported(symbol);
            let generic = !class.type_parameters().is_empty();
            let include_methods = implementing_classes.contains(&class);
            for field in structural_class_members(class, include_methods) {
                let Some(name) = field.name() else {
                    continue;
                };
                let name = ast::get_property_name_for_property_name_node(name);
                if let Some(key) = self.decl_key(field) {
                    fields.entry(name.to_string()).or_default().fields.push(ClassField {
                        class,
                        instance,
                        generic,
                        fitted_in_prod: false,
                        key,
                    });
                }
            }
        }
        for &iface in interfaces {
            if iface.flags().contains(NodeFlags::Ambient) {
                continue;
            }
            let Some(symbol) = iface.symbol().filter(|symbol| symbol.declarations().len() == 1) else {
                continue;
            };
            let Some(iface_key) = self.decl_key(iface) else {
                continue;
            };
            if self.public.contains(&iface_key) {
                continue;
            }
            let is_implemented = implemented_ifaces.contains(&iface);
            let members = iface.members();
            let callable = members.iter().any(|&member| {
                !matches!(
                    member.kind(),
                    Kind::PropertySignature | Kind::MethodSignature | Kind::GetAccessor | Kind::SetAccessor
                )
            });
            if callable {
                continue;
            }
            let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
            let owner =
                StructuralOwner { node: iface, instance: declared, generic: !iface.type_parameters().is_empty() };
            for &member in members {
                if is_implemented || member.kind() == Kind::PropertySignature {
                    self.push_structural_field(&mut fields, &owner, member);
                }
            }
        }
        for &(alias, type_node) in type_aliases {
            if alias.flags().contains(NodeFlags::Ambient)
                || self.decl_key(alias).is_none_or(|key| self.public.contains(&key))
            {
                continue;
            }
            let declared = self.checker.get_type_from_type_node_exported(type_node);
            let owner =
                StructuralOwner { node: alias, instance: declared, generic: !alias.type_parameters().is_empty() };
            for &member in type_node.members() {
                if member.kind() == Kind::PropertySignature {
                    self.push_structural_field(&mut fields, &owner, member);
                }
            }
        }
        for &(var, init) in zod_vars {
            let Some(shape) = self.zod_object_shape(init) else {
                continue;
            };
            if self.decl_key(var).is_none_or(|key| self.public.contains(&key)) {
                continue;
            }
            let Some(output_type) = self.zod_output_type(init) else {
                continue;
            };
            let owner = StructuralOwner { node: var, instance: output_type, generic: false };
            for &prop in shape.properties() {
                if prop.kind() == Kind::PropertyAssignment {
                    self.push_structural_field(&mut fields, &owner, prop);
                }
            }
        }
        fields
    }

    fn push_structural_field(
        &mut self,
        fields: &mut BTreeMap<String, NamedFields>,
        owner: &StructuralOwner,
        member: P<Node>,
    ) {
        let Some(name) = member.name().filter(|name| name.kind() != Kind::ComputedPropertyName) else {
            return;
        };
        let prop_name = ast::get_property_name_for_property_name_node(name);
        if let Some(key) = self.decl_key(member) {
            fields.entry(prop_name.to_string()).or_default().fields.push(ClassField {
                class: owner.node,
                instance: owner.instance,
                generic: owner.generic,
                fitted_in_prod: false,
                key,
            });
        }
    }

    /// Resolves the parsed output object type of a `z.object({ ... })` schema expression (stripping optionality).
    fn zod_output_type(&mut self, init: P<Node>) -> Option<P<Type>> {
        let schema_type = self.checker.get_type_at_location(init);
        if let Some(parse_prop) = self.checker.get_property_of_type_exported(schema_type, "parse") {
            let parse_type = self.checker.get_type_of_symbol_exported(parse_prop);
            if let Some(&sig) =
                self.checker.get_signatures_of_type_exported(parse_type, tsrs_checker::SignatureKind::Call).first()
            {
                let ret = self.checker.get_return_type_of_signature_exported(sig);
                let ret = self.checker.get_non_nullable_type(ret);
                if !ret.flags().intersects(TypeFlags::AnyOrUnknown) {
                    return Some(ret);
                }
            }
        }
        self.reference_arguments(schema_type).first().map(|&t| self.checker.get_non_nullable_type(t))
    }

    fn heritage_interface(&mut self, named: P<Node>) -> Option<P<Node>> {
        let name = match named.kind() {
            Kind::TypeReference => Some(named.as_type_reference_node().type_name),
            _ => named.expression(),
        }?;
        let decl = self.resolve_decl(name)?;
        if decl.kind() == Kind::InterfaceDeclaration && self.decl_key(decl).is_some() { Some(decl) } else { None }
    }

    pub(super) fn destructured(&mut self, element: P<Node>) {
        let Some(pattern) = element.parent().filter(|pattern| pattern.kind() == Kind::ObjectBindingPattern) else {
            return;
        };
        let data = element.as_binding_element();
        // `{ a, ...rest }` copies every other property, like a spread; `rest` names no property.
        if data.dot_dot_dot_token().is_some() {
            self.whole_read(pattern);
            return;
        }
        if let Some(name) = data.property_name().or(data.name())
            && matches!(name.kind(), Kind::Identifier | Kind::StringLiteral)
        {
            self.read_named_property(pattern, name.text(), name);
        }
    }

    pub(super) fn element_access(&mut self, access: P<Node>) {
        let data = access.as_element_access_expression();
        if let Some(name) = string_literal(data.argument_expression) {
            self.read_named_property(data.expression, name, data.argument_expression);
        } else {
            self.whole_read(data.expression);
        }
    }

    /// Hands every argument of a call to code outside the project, which may read all of it.
    pub(super) fn pass_out(&mut self, call: P<Node>) {
        for &arg in call.arguments() {
            self.passed_out(arg);
        }
    }

    /// Hands a value to code outside the project by assigning it to a property of an object the project does
    /// not declare: `ctx.body = { data: present(user) }`.
    pub(super) fn assigned_out(&mut self, assignment: P<Node>) {
        let data = assignment.as_binary_expression();
        let target = ast::skip_parentheses(data.left);
        if data.operator_token.kind() != Kind::EqualsToken
            || !matches!(target.kind(), Kind::PropertyAccessExpression | Kind::ElementAccessExpression)
        {
            return;
        }
        let Some(object) = target.expression() else {
            return;
        };
        let owner = self.checker.get_type_at_location(object);
        let declared_here = owner.symbol().and_then(|symbol| self.symbol_decl_key(symbol)).is_some();
        if !declared_here {
            self.passed_out(data.right.get());
        }
    }

    pub(super) fn passed_out(&mut self, value: P<Node>) {
        let value = ast::skip_parentheses(value);
        match value.kind() {
            Kind::ObjectLiteralExpression => {
                if let Some(contextual) = self.checker.get_contextual_type_exported(value, ContextFlags::None)
                    && (contextual.alias().is_some()
                        || contextual.flags().intersects(TypeFlags::UnionOrIntersection)
                        || contextual
                            .symbol()
                            .is_some_and(|sym| sym.flags().intersects(SymbolFlags::Interface | SymbolFlags::Class)))
                {
                    self.handed_out(contextual);
                }
                for &property in value.as_object_literal_expression().properties.nodes() {
                    match property.kind() {
                        Kind::PropertyAssignment => {
                            if let Some(initializer) = property.initializer() {
                                self.passed_out(initializer);
                            }
                        }
                        Kind::ShorthandPropertyAssignment => {
                            if let Some(name) = property.name() {
                                self.passed_out(name);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Kind::ArrayLiteralExpression => {
                for &element in value.as_array_literal_expression().elements.nodes() {
                    self.passed_out(element);
                }
            }
            Kind::SpreadElement => {
                if let Some(expression) = value.expression() {
                    self.passed_out(expression);
                }
            }
            Kind::ConditionalExpression => {
                let data = value.as_conditional_expression();
                self.passed_out(data.when_true);
                self.passed_out(data.when_false);
            }
            Kind::BinaryExpression => {
                let data = value.as_binary_expression();
                if matches!(
                    data.operator_token.kind(),
                    Kind::QuestionQuestionToken | Kind::BarBarToken | Kind::AmpersandAmpersandToken
                ) {
                    self.passed_out(data.left);
                    self.passed_out(data.right.get());
                }
            }
            Kind::AsExpression | Kind::TypeAssertionExpression | Kind::SatisfiesExpression => {
                let target = self.checker.get_type_at_location(value);
                self.handed_out(target);
                if let Some(operand) = value.expression() {
                    self.passed_out(operand);
                }
            }
            Kind::AwaitExpression => {
                if let Some(operand) = value.expression() {
                    self.passed_out(operand);
                }
            }
            Kind::NonNullExpression => {
                self.passed_out(value.as_non_null_expression().expression());
            }
            Kind::ArrowFunction | Kind::FunctionExpression => {
                let fn_type = self.checker.get_type_at_location(value);
                for &sig in self.checker.get_signatures_of_type_exported(fn_type, SignatureKind::Call) {
                    let returned = self.checker.get_return_type_of_signature(sig);
                    self.handed_out(returned);
                }
                self.handed_out(fn_type);
            }
            Kind::Identifier
            | Kind::ThisKeyword
            | Kind::PropertyAccessExpression
            | Kind::ElementAccessExpression
            | Kind::NewExpression
            | Kind::CallExpression => {
                let handed = self.checker.get_type_at_location(value);
                self.handed_out(handed);
            }
            _ => {}
        }
    }

    /// Code outside the project may read all of a value of type `t`, and of the values it holds: the members of a
    /// union and the elements of an array, a tuple, a collection or a promise. Callbacks handed to external code
    /// may also be invoked with external data, marking project types in their parameters as `open_origin`.
    fn handed_out(&mut self, t: P<Type>) {
        if let Some((whole, open)) = self.cache.handed_out.get(&t) {
            self.facts.whole_reads.extend(whole.iter().cloned());
            self.facts.open_origin.extend(open.iter().cloned());
            return;
        }
        let mut whole = Vec::new();
        let mut open = Vec::new();
        self.collect_handed_out(t, 0, &mut whole, &mut open);
        whole.sort();
        whole.dedup();
        open.sort();
        open.dedup();
        self.facts.whole_reads.extend(whole.iter().cloned());
        self.facts.open_origin.extend(open.iter().cloned());
        self.cache.handed_out.insert(t, (whole, open));
    }

    fn collect_handed_out(&mut self, t: P<Type>, depth: u32, out: &mut Vec<SymbolKey>, open_out: &mut Vec<SymbolKey>) {
        const DEEPEST: u32 = 4;
        if depth > DEEPEST {
            return;
        }
        let flags = t.flags();
        if flags.intersects(PRIMITIVE_TYPES) && !flags.intersects(TypeFlags::UnionOrIntersection | TypeFlags::Object) {
            return;
        }
        let parts = if flags.intersects(TypeFlags::UnionOrIntersection) {
            t.types()
        } else {
            self.collect_whole_read_type(t, out);
            // Passing a Zod schema builder (e.g. `z.array(SubSchema)`) does not hand out a parsed value of its
            // inferred object type.
            if t.symbol().is_some_and(super::config::is_zod_symbol) {
                &[]
            } else {
                if let Some(alias) = t.alias() {
                    for &arg in alias.type_arguments() {
                        self.collect_handed_out(arg, depth + 1, out, open_out);
                    }
                }
                if flags.contains(TypeFlags::Object)
                    && t.object_flags().contains(ObjectFlags::Anonymous)
                    && !t
                        .symbol()
                        .is_some_and(|sym| sym.flags().intersects(SymbolFlags::Class | SymbolFlags::Interface))
                {
                    let sigs = self.checker.get_signatures_of_type_exported(t, SignatureKind::Call);
                    if !sigs.is_empty() && depth <= 3 {
                        for &sig in sigs {
                            for &param in sig.parameters() {
                                let param_ty = self.checker.get_type_of_symbol_exported(param);
                                self.collect_callback_param_types(param_ty, 0, open_out);
                            }
                        }
                    }
                    for info in self.checker.get_index_infos_of_type_exported(t) {
                        self.collect_handed_out(info.value_type(), depth + 1, out, open_out);
                    }
                    if depth <= 2 {
                        for &prop in self.checker.get_properties_of_type_exported(t) {
                            let prop_ty = self.checker.get_type_of_symbol_exported(prop);
                            self.collect_handed_out(prop_ty, depth + 1, out, open_out);
                        }
                    }
                }
                self.reference_arguments(t)
            }
        };
        for &part in parts {
            self.collect_handed_out(part, depth + 1, out, open_out);
        }
    }

    /// Collects project interface and enum keys reachable from a parameter type of a callback handed to external code.
    fn collect_callback_param_types(&mut self, t: P<Type>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        let flags = t.flags();
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_callback_param_types(part, depth + 1, out);
            }
            return;
        }
        if flags.intersects(TypeFlags::EnumLike) {
            if let Some(key) = self.enum_type_key(t) {
                out.push(key);
            }
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        if let Some(sym) = t.symbol().filter(|s| s.flags().contains(SymbolFlags::Interface))
            && let Some(key) = self.symbol_decl_key(sym)
        {
            out.push(key);
            return;
        }
        if let Some(alias) = t.alias() {
            for &arg in alias.type_arguments() {
                self.collect_callback_param_types(arg, depth + 1, out);
            }
        }
        for &arg in self.reference_arguments(t) {
            self.collect_callback_param_types(arg, depth + 1, out);
        }
        if t.object_flags().contains(ObjectFlags::Anonymous) && depth <= 2 {
            for &prop in self.checker.get_properties_of_type_exported(t) {
                let prop_ty = self.checker.get_type_of_symbol_exported(prop);
                self.collect_callback_param_types(prop_ty, depth + 1, out);
            }
        }
    }

    /// `value as T` passes a class instance off as another type, as in `new Http2Request() as unknown as
    /// ClientRequest`: code then reads its fields through `T`, which names none of them. A union such as
    /// `ChildProcess | Launched` passes off each of its classes.
    pub(super) fn asserted(&mut self, assertion: P<Node>) {
        let Some(operand) = assertion.expression() else {
            return;
        };
        let value = self.checker.get_type_at_location(operand);
        let value = self.checker.get_non_nullable_type(value);
        let target = self.checker.get_type_at_location(assertion);
        if value == target {
            return;
        }
        let parts = if value.flags().intersects(TypeFlags::UnionOrIntersection) {
            value.types()
        } else {
            std::slice::from_ref(&value)
        };
        let mut keys = Vec::new();
        for &part in parts {
            if part.alias().is_some() {
                self.collect_whole_read_type(part, &mut keys);
                continue;
            }
            let Some(symbol) = part.symbol() else {
                continue;
            };
            let is_instance = (symbol.flags().contains(SymbolFlags::Class)
                && part.object_flags().intersects(ObjectFlags::Class | ObjectFlags::Reference))
                || symbol.flags().contains(SymbolFlags::Interface);
            if is_instance {
                self.collect_whole_read_type(part, &mut keys);
            }
        }
        self.facts.whole_reads.extend(keys);
    }

    /// `"prop" in obj` reads `prop` on `obj` (or reads `obj` whole for a dynamic LHS).
    pub(super) fn in_expression(&mut self, binary: P<Node>) {
        let data = binary.as_binary_expression();
        if data.operator_token.kind() != Kind::InKeyword {
            return;
        }
        if let Some(name) = string_literal(data.left) {
            self.read_named_property(data.right.get(), name, data.left);
        } else {
            self.whole_read(data.right.get());
        }
    }

    /// JSX attribute passed to an intrinsic element or external component may read the whole value.
    pub(super) fn jsx_attribute_pass_out(&mut self, attr: P<Node>) {
        let Some(init) = attr.as_jsx_attribute().initializer else {
            return;
        };
        if init.kind() != Kind::JsxExpression {
            return;
        }
        let Some(expr) = init.expression() else {
            return;
        };
        let Some(attrs) = attr.parent().filter(|p| p.kind() == Kind::JsxAttributes) else {
            return;
        };
        let Some(opening) =
            attrs.parent().filter(|p| matches!(p.kind(), Kind::JsxOpeningElement | Kind::JsxSelfClosingElement))
        else {
            return;
        };
        let tag = match opening.kind() {
            Kind::JsxOpeningElement => opening.as_jsx_opening_element().tag_name,
            _ => opening.as_jsx_self_closing_element().tag_name,
        };
        let is_project_component = match tag.kind() {
            Kind::Identifier => {
                tag.text().chars().next().is_some_and(char::is_uppercase)
                    && self.resolve_decl(tag).and_then(|d| self.decl_key(d)).is_some()
            }
            Kind::PropertyAccessExpression => {
                member_or_ident(tag).and_then(|name| self.resolve_decl(name)).and_then(|d| self.decl_key(d)).is_some()
            }
            _ => false,
        };
        if !is_project_component {
            self.passed_out(expr);
        }
    }

    pub(super) fn whole_read(&mut self, expression: P<Node>) {
        let t = self.checker.get_type_at_location(expression);
        let t = self.checker.get_non_nullable_type(t);
        let mut keys = Vec::new();
        self.collect_whole_read_type(t, &mut keys);
        self.facts.whole_reads.extend(keys);
    }

    fn collect_whole_read_type(&mut self, t: P<Type>, out: &mut Vec<SymbolKey>) {
        if let Some(alias) = t.alias().and_then(|alias| alias.symbol())
            && let Some(key) = self.symbol_decl_key(alias)
        {
            out.push(key);
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_whole_read_type(part, out);
            }
            return;
        }
        if let Some(symbol) =
            t.symbol().filter(|symbol| symbol.flags().intersects(SymbolFlags::Class | SymbolFlags::Interface))
        {
            // `typeof C`, the class itself as in `expect(f).toThrow(C)`, holds no instance whose fields are read.
            let constructor = symbol.flags().contains(SymbolFlags::Class)
                && !t.object_flags().intersects(ObjectFlags::Class | ObjectFlags::Reference);
            if !constructor && let Some(key) = self.symbol_decl_key(symbol) {
                out.push(key);
            }
            return;
        }
        // A type made from another carries the declarations of its properties. `Readonly<Props>` has those of `Props`,
        // and an inferred Zod schema output type (`z.infer<typeof ConfigSchema>`) has the `PropertyAssignment`s inside
        // the schema's object literal, which stand for the schema variable.
        if t.flags().contains(TypeFlags::Object) {
            for &prop in self.checker.get_properties_of_type_exported(t) {
                let Some(&decl) = prop.declarations().first() else {
                    continue;
                };
                let owner = match decl.kind() {
                    Kind::PropertyAssignment => enclosing_top_level_var(decl),
                    Kind::PropertySignature => {
                        decl.parent().filter(|parent| parent.kind() == Kind::InterfaceDeclaration)
                    }
                    _ => None,
                };
                if let Some(key) = owner.and_then(|owner| self.decl_key(owner))
                    && !out.contains(&key)
                {
                    out.push(key);
                }
            }
        }
    }

    /// A project interface, type literal, or project-owned ambient declaration (such as a local API `.d.ts`) may
    /// describe a class's instances, so a member read through one, or through no declaration at all, may read a class
    /// member without naming it. External `.d.ts` files (libs and `node_modules`) describe external objects.
    fn is_structural(&self, symbol: P<Symbol>) -> bool {
        symbol.declarations().is_empty()
            || symbol.declarations().iter().any(|&declaration| {
                if let Some(file) = ast::get_source_file_of_node(declaration).filter(|file| file.is_declaration_file())
                {
                    if !crate::is_own_path(self.root, file.file_name()) {
                        return false;
                    }
                    match declaration.kind() {
                        Kind::PropertySignature | Kind::MethodSignature => true,
                        Kind::GetAccessor | Kind::PropertyDeclaration | Kind::MethodDeclaration => {
                            !ast::has_syntactic_modifier(declaration, ModifierFlags::Private | ModifierFlags::Static)
                                && declaration.name().is_some_and(|name| name.kind() != Kind::PrivateIdentifier)
                        }
                        _ => false,
                    }
                } else {
                    matches!(declaration.kind(), Kind::PropertySignature | Kind::MethodSignature)
                        || (matches!(declaration.kind(), Kind::PropertyAssignment | Kind::ShorthandPropertyAssignment)
                            && declaration
                                .parent()
                                .is_some_and(|parent| parent.kind() == Kind::ObjectLiteralExpression))
                        || (declaration.kind() == Kind::GetAccessor
                            && declaration.parent().is_some_and(|parent| {
                                matches!(parent.kind(), Kind::InterfaceDeclaration | Kind::TypeLiteral)
                            }))
                }
            })
    }
}

/// Whether `symbol` is a parameter or a variable of a function that holds no function itself. Rules ask nothing about
/// these but the writes and null checks of parameters, and they are most of what identifiers name.
fn is_local_value(symbol: P<Symbol>) -> bool {
    symbol.flags().intersects(SymbolFlags::Variable)
        && symbol.declarations().iter().all(|&declaration| match declaration.kind() {
            Kind::Parameter => {
                declaration.parent().is_none_or(|owner| !ast::is_parameter_property_declaration(declaration, owner))
            }
            Kind::VariableDeclaration | Kind::BindingElement => {
                callee_function(declaration).is_none() && ast::get_containing_function(declaration).is_some()
            }
            _ => false,
        })
}

struct StructuralOwner {
    node: P<Node>,
    instance: P<Type>,
    generic: bool,
}

/// The declarations of a program whose members a structural read may reach.
#[derive(Default)]
pub(crate) struct StructuralOwners {
    classes: Vec<P<Node>>,
    interfaces: Vec<P<Node>>,
    /// The aliases of type literals, with the literal.
    type_aliases: Vec<(P<Node>, P<Node>)>,
    /// The module-level variables that may hold a Zod schema, with their initializer.
    zod_vars: Vec<(P<Node>, P<Node>)>,
}

impl StructuralOwners {
    fn of(files: &[P<SourceFile>]) -> Self {
        let mut owners = Self::default();
        for file in files {
            owners.collect(file.as_node());
        }
        owners
    }

    fn collect(&mut self, node: P<Node>) {
        node.for_each_child(&mut |child| {
            match child.kind() {
                Kind::ClassDeclaration => self.classes.push(child),
                Kind::InterfaceDeclaration => self.interfaces.push(child),
                Kind::TypeAliasDeclaration => {
                    if let Some(type_node) = child.type_node().filter(|node| node.kind() == Kind::TypeLiteral) {
                        self.type_aliases.push((child, type_node));
                    }
                }
                Kind::VariableDeclaration if child.type_node().is_none() && is_top_level_var(child) => {
                    if let Some(init) = child.initializer() {
                        self.zod_vars.push((child, init));
                    }
                }
                _ => {}
            }
            self.collect(child);
            false
        });
    }
}

/// The non-private instance fields of a class (parameter properties included), plus non-private instance methods and
/// accessors when `include_methods` is set (for classes implementing a project interface).
fn structural_class_members(class: P<Node>, include_methods: bool) -> Vec<P<Node>> {
    let visible = |node: P<Node>| {
        !ast::has_syntactic_modifier(node, ModifierFlags::Private | ModifierFlags::Static)
            && node.name().is_some_and(|name| name.kind() != Kind::PrivateIdentifier)
    };
    let mut members = Vec::new();
    for &member in class.members() {
        match member.kind() {
            Kind::PropertyDeclaration if visible(member) => members.push(member),
            Kind::MethodDeclaration | Kind::GetAccessor | Kind::SetAccessor
                if include_methods
                    && visible(member)
                    && member.name().is_some_and(|name| name.kind() != Kind::ComputedPropertyName) =>
            {
                members.push(member);
            }
            Kind::Constructor => members.extend(
                member
                    .parameters()
                    .iter()
                    .copied()
                    .filter(|&param| ast::is_parameter_property_declaration(param, member) && visible(param)),
            ),
            _ => {}
        }
    }
    members
}

fn enclosing_top_level_var(mut node: P<Node>) -> Option<P<Node>> {
    while let Some(parent) = node.parent() {
        if parent.kind() == Kind::VariableDeclaration {
            return is_top_level_var(parent).then_some(parent);
        }
        node = parent;
    }
    None
}

fn skip_parenthesized_ancestors(mut node: P<Node>) -> P<Node> {
    while let Some(parent) = node.parent()
        && parent.kind() == Kind::ParenthesizedExpression
    {
        node = parent;
    }
    node
}

/// How `identifier` uses what it names. `reference` is the expression that names it: the identifier itself, or
/// the property access it ends.
fn ref_kinds(identifier: P<Node>, reference: P<Node>) -> &'static [RefKind] {
    let mut target = reference;
    while let Some(parent) = target.parent()
        && parent.kind() == Kind::QualifiedName
        && parent.as_qualified_name().right == target
    {
        target = parent;
    }
    let parent = reference.parent();
    // `extends` names an expression, `implements` a type.
    if let Some(clause) = target
        .parent()
        .filter(|parent| matches!(parent.kind(), Kind::ExpressionWithTypeArguments | Kind::TypeReference))
        .and_then(|parent| parent.parent())
        .filter(|clause| clause.kind() == Kind::HeritageClause)
        && clause.parent().is_some_and(|class| matches!(class.kind(), Kind::ClassDeclaration | Kind::ClassExpression))
    {
        return if clause.as_heritage_clause().token == Kind::ExtendsKeyword {
            &[RefKind::Extends]
        } else {
            &[RefKind::Implements]
        };
    }
    let mut top_qname = identifier;
    while let Some(parent) = top_qname.parent()
        && parent.kind() == Kind::QualifiedName
    {
        top_qname = parent;
    }
    if ast::is_part_of_type_node(top_qname)
        || ast::is_part_of_type_query(top_qname)
        || in_type_computed_property_name(identifier)
    {
        return &[RefKind::Type];
    }
    let Some(parent) = parent else {
        return &[RefKind::Read];
    };
    match parent.kind() {
        Kind::BinaryExpression
            if parent.as_binary_expression().operator_token.kind() == Kind::InstanceOfKeyword
                && parent.as_binary_expression().right.get() == reference =>
        {
            return &[RefKind::InstanceOf];
        }
        Kind::CallExpression | Kind::NewExpression if parent.expression() == Some(reference) => {
            return &[RefKind::Call];
        }
        Kind::TaggedTemplateExpression if parent.as_tagged_template_expression().tag == reference => {
            return &[RefKind::Call];
        }
        _ => {}
    }
    if ast::is_write_only_access(identifier) {
        &[RefKind::Write]
    } else if ast::is_write_access(identifier) {
        if result_unused(reference) { &[RefKind::Write] } else { &[RefKind::Read, RefKind::Write] }
    } else {
        &[RefKind::Read]
    }
}

/// Whether `identifier` sits inside a computed property name (`[SYM]`, `[ns.SYM]`, `[(SYM)]`) on a type-level
/// member signature (`PropertySignature`, `MethodSignature`, or `GetAccessor`/`SetAccessor` inside an interface or
/// type literal). TypeScript erases these at emit time, so they are type-only references.
fn in_type_computed_property_name(mut node: P<Node>) -> bool {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            Kind::ComputedPropertyName => {
                return parent.parent().is_some_and(|owner| match owner.kind() {
                    Kind::PropertySignature | Kind::MethodSignature => true,
                    Kind::GetAccessor | Kind::SetAccessor => owner.parent().is_some_and(|container| {
                        matches!(container.kind(), Kind::InterfaceDeclaration | Kind::TypeLiteral)
                    }),
                    _ => false,
                });
            }
            Kind::PropertyAccessExpression
            | Kind::ParenthesizedExpression
            | Kind::ElementAccessExpression
            | Kind::AsExpression
            | Kind::SatisfiesExpression
            | Kind::TypeAssertionExpression
            | Kind::NonNullExpression
            | Kind::PrefixUnaryExpression
            | Kind::BinaryExpression
            | Kind::ConditionalExpression
            | Kind::TemplateExpression
            | Kind::TemplateSpan => {
                node = parent;
            }
            _ => return false,
        }
    }
    false
}

fn is_mutator_of(owner: &str, method: &str) -> bool {
    match owner {
        "Array" => matches!(
            method,
            "push" | "pop" | "shift" | "unshift" | "splice" | "sort" | "reverse" | "fill" | "copyWithin"
        ),
        "Map" => matches!(method, "set" | "delete" | "clear"),
        "Set" => matches!(method, "add" | "delete" | "clear"),
        _ => false,
    }
}

/// Whether the update or compound assignment that `reference` is the target of stands where its value is unused.
fn result_unused(reference: P<Node>) -> bool {
    let target = skip_parenthesized_ancestors(reference);
    target.parent().is_some_and(expr_result_unused)
}

/// Whether `expr` stands in a position where its value is unused.
fn expr_result_unused(expr: P<Node>) -> bool {
    let expr = skip_parenthesized_ancestors(expr);
    let Some(context) = expr.parent() else {
        return false;
    };
    match context.kind() {
        Kind::ExpressionStatement | Kind::VoidExpression => true,
        Kind::ForStatement => context.as_for_statement().incrementor == Some(expr),
        Kind::BinaryExpression => {
            let data = context.as_binary_expression();
            data.operator_token.kind() == Kind::CommaToken && data.left == expr
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::facts::{Import, RefKind};

    #[test]
    fn collection_mutator_suppresses_read_preserves_import_and_tracks_fresh_rhs() {
        let facts = super::super::tests::analyze_files(
            "collection-mutator-refs",
            &[
                (
                    "src/store.ts",
                    r#"
                    export const items: string[] = [];
                    export const cache = new Map<string, number>();
                    export const seen = new Set<string>();
                    export const pins = new WeakMap<object, string>();
                    "#,
                ),
                (
                    "src/use.ts",
                    r#"
                    import { items } from "./store.js";
                    import * as store from "./store.js";

                    export function mutate(obj: object): boolean {
                        items.push("a");
                        store.cache.set("k", 1);
                        store.pins.set(obj, "v");
                        return store.seen.delete("x");
                    }

                    export function usedResult(): number {
                        return items.push("b");
                    }

                    export class Box {
                        a: string[] = [];
                        b: Map<string, number> | null = null;
                        c: Set<string> | undefined;
                        d: number[] = [];
                        e: string[];

                        constructor(ext: string[]) {
                            this.a = [] as string[];
                            this.b = new Map<string, number>();
                            this.b = null;
                            this.c = new Set<string>();
                            this.c = undefined;
                            this.d = new Array<number>(2);
                            this.e = ext;
                        }
                    }
                    "#,
                ),
            ],
        );

        let file = facts.files.iter().find(|f| f.path == "src/use.ts").unwrap();

        // Unused-result `items.push("a")` emits only Mutate with Import::Value; `return items.push("b")` also emits Read.
        let items_refs: Vec<_> = file.refs.iter().filter(|r| r.to.name.as_ref() == "items").collect();
        let items_mutates: Vec<_> = items_refs.iter().filter(|r| r.kind == RefKind::Mutate).collect();
        let items_reads: Vec<_> = items_refs.iter().filter(|r| r.kind == RefKind::Read).collect();
        assert_eq!(items_mutates.len(), 2, "expected 2 Mutate refs for items: {items_refs:?}");
        assert!(
            items_mutates.iter().all(|r| r.import == Import::Value),
            "Mutate refs on imported `items` must preserve Import::Value: {items_mutates:?}"
        );
        assert_eq!(items_reads.len(), 1, "only used-result `return items.push(...)` should Read: {items_refs:?}");

        // Namespace `store.cache.set("k", 1)` emits only Mutate with Import::Value (no Read).
        let cache_refs: Vec<_> = file.refs.iter().filter(|r| r.to.name.as_ref() == "cache").collect();
        assert_eq!(cache_refs.len(), 1, "expected only Mutate ref for store.cache: {cache_refs:?}");
        assert_eq!(cache_refs[0].kind, RefKind::Mutate);
        assert_eq!(cache_refs[0].import, Import::Value);

        // WeakMap `store.pins.set(...)` keeps Read alongside Mutate.
        let pins_kinds: Vec<_> = file.refs.iter().filter(|r| r.to.name.as_ref() == "pins").map(|r| r.kind).collect();
        assert!(pins_kinds.contains(&RefKind::Read), "WeakMap mutator must not suppress Read: {pins_kinds:?}");
        assert!(pins_kinds.contains(&RefKind::Mutate), "WeakMap mutator must emit Mutate: {pins_kinds:?}");

        // Used-result `return store.seen.delete("x")` keeps Read alongside Mutate.
        let seen_kinds: Vec<_> = file.refs.iter().filter(|r| r.to.name.as_ref() == "seen").map(|r| r.kind).collect();
        assert!(seen_kinds.contains(&RefKind::Read), "used-result delete must keep Read: {seen_kinds:?}");
        assert!(seen_kinds.contains(&RefKind::Mutate), "used-result delete must emit Mutate: {seen_kinds:?}");

        // WriteMeta.fresh_collection_rhs checks.
        let fresh_writes = |field: &str| -> Vec<bool> {
            file.refs
                .iter()
                .filter(|r| r.to.name.as_ref() == field && r.kind == RefKind::Write)
                .map(|r| r.write.as_deref().is_some_and(|w| w.fresh_collection_rhs))
                .collect()
        };
        assert_eq!(fresh_writes("a"), vec![true], "[] as string[] must be fresh");
        assert_eq!(fresh_writes("b"), vec![true, true], "new Map() and null must be fresh");
        assert_eq!(fresh_writes("c"), vec![true, true], "new Set() and undefined must be fresh");
        assert_eq!(fresh_writes("d"), vec![true], "new Array(2) must be fresh");
        assert_eq!(fresh_writes("e"), vec![false], "external parameter assignment must not be fresh");
    }

    #[test]
    fn of_function_locals_only_writes_and_functions_are_referenced() {
        let facts = super::super::tests::analyze_files(
            "local-refs",
            &[(
                "src/a.ts",
                r#"
                export const shared = [1];
                export class Box {
                    constructor(public held: number) {
                        void held;
                    }
                }
                export function run(input: number, written?: number) {
                    const local = input + shared.length;
                    const helper = () => local;
                    written = local;
                    return helper();
                }
                "#,
            )],
        );
        let refs = &facts.files[0].refs;
        let kinds = |name: &str| refs.iter().filter(|r| &*r.to.name == name).map(|r| r.kind).collect::<Vec<_>>();
        assert_eq!(kinds("input"), []);
        assert_eq!(kinds("local"), []);
        assert_eq!(kinds("written"), [RefKind::Write]);
        assert_eq!(kinds("helper"), [RefKind::Call]);
        assert_eq!(kinds("held"), [RefKind::Read]);
        assert_eq!(kinds("shared"), [RefKind::Read]);
    }

    #[test]
    fn computed_property_names_in_type_positions_are_type_only() {
        let facts = super::super::tests::analyze_files(
            "computed-prop-types",
            &[
                ("src/sym.ts", "export const DRAFT: unique symbol = Symbol('draft');\n"),
                (
                    "src/type-only.ts",
                    r#"
                    import { DRAFT } from "./sym.js";
                    import * as ns from "./sym.js";
                    export interface Box {
                        [DRAFT]: string;
                        [(DRAFT)](): void;
                        get [ns.DRAFT](): number;
                    }
                    export type Alias = {
                        [DRAFT]: boolean;
                        [ns.DRAFT]: number;
                    };
                    "#,
                ),
                (
                    "src/runtime.ts",
                    r#"
                    import { DRAFT } from "./sym.js";
                    export const obj = { [DRAFT]: 1 };
                    export class Holder {
                        [DRAFT] = 2;
                        [DRAFT]() {}
                    }
                    "#,
                ),
            ],
        );

        let type_only = facts.files.iter().find(|f| f.path == "src/type-only.ts").unwrap();
        let type_refs: Vec<_> = type_only.refs.iter().filter(|r| r.to.name.as_ref() == "DRAFT").collect();
        assert!(!type_refs.is_empty());
        assert!(type_refs.iter().all(|r| r.kind == RefKind::Type), "expected only Type refs: {type_refs:?}");

        let runtime = facts.files.iter().find(|f| f.path == "src/runtime.ts").unwrap();
        let runtime_refs: Vec<_> = runtime.refs.iter().filter(|r| r.to.name.as_ref() == "DRAFT").collect();
        assert_eq!(runtime_refs.len(), 3, "expected 3 runtime refs: {runtime_refs:?}");
        assert!(runtime_refs.iter().all(|r| r.kind == RefKind::Read), "expected Read refs: {runtime_refs:?}");
    }

    #[test]
    fn own_dts_declare_class_triggers_structural_read_but_external_dts_does_not() {
        let facts = super::super::tests::analyze_files(
            "own-dts-structural",
            &[
                (
                    "src/api.d.ts",
                    r#"
                    declare namespace api {
                        export class TreeItem {
                            label: string;
                            get tooltip(): string;
                            static kind: string;
                        }
                        export interface Badge {
                            count: number;
                        }
                    }
                    "#,
                ),
                (
                    "node_modules/@types/ext/index.d.ts",
                    r#"
                    export declare class ExtItem {
                        extField: string;
                    }
                    "#,
                ),
                (
                    "src/impl.ts",
                    r#"
                    import type { ExtItem } from "ext";

                    export class MyItem {
                        label = "hello";
                        tooltip = "tip";
                        kind = "k";
                        extField = "ext";
                        count = 1;
                    }

                    export function render(item: api.TreeItem, badge: api.Badge, ext: ExtItem) {
                        return [item.label, item.tooltip, badge.count, ext.extField, api.TreeItem.kind];
                    }
                    "#,
                ),
            ],
        );

        let file = facts.files.iter().find(|f| f.path == "src/impl.ts").unwrap();
        let fitted: Vec<&str> = file.fitted_reads.iter().map(|k| k.name.as_ref()).collect();
        assert!(fitted.contains(&"label"), "expected own .d.ts declare class field to fit: {fitted:?}");
        assert!(fitted.contains(&"tooltip"), "expected own .d.ts declare class getter to fit: {fitted:?}");
        assert!(fitted.contains(&"count"), "expected own .d.ts interface property to fit: {fitted:?}");
        assert!(!fitted.contains(&"extField"), "node_modules .d.ts must not trigger structural read: {fitted:?}");
        assert!(!fitted.contains(&"kind"), "static field in own .d.ts must not trigger structural read: {fitted:?}");
    }

    #[test]
    fn qualified_type_lhs_is_type_only_and_qualified_implements_is_implements() {
        let facts = super::super::tests::analyze_files(
            "qualified-refs",
            &[
                (
                    "src/types.ts",
                    r#"
                    export interface Task {
                        run(): void;
                    }
                    export namespace Deep {
                        export interface Spec {
                            id: string;
                        }
                    }
                    export const VALUE = 1;
                    "#,
                ),
                (
                    "src/use.ts",
                    r#"
                    import * as T from "./types.js";

                    export function accept(a: T.Task, b: T.Deep.Spec, c: typeof T.VALUE): keyof T.Task {
                        const x = a as T.Task;
                        void [b, c, x];
                        return "run";
                    }

                    export class Worker implements T.Task {
                        run(): void {}
                    }

                    export class DeepWorker implements T.Deep.Spec {
                        id = "1";
                    }
                    "#,
                ),
            ],
        );

        let file = facts.files.iter().find(|f| f.path == "src/use.ts").unwrap();
        let by_value: Vec<_> =
            file.refs.iter().filter(|r| r.to.file.as_ref() == "src/types.ts" && r.kind.by_value()).collect();
        assert!(by_value.is_empty(), "expected zero by-value refs to src/types.ts: {by_value:?}");

        let task_refs: Vec<RefKind> =
            file.refs.iter().filter(|r| r.to.name.as_ref() == "Task").map(|r| r.kind).collect();
        assert!(task_refs.contains(&RefKind::Type), "expected Type ref for Task: {task_refs:?}");
        assert!(task_refs.contains(&RefKind::Keys { safe: false }), "expected Keys ref for Task: {task_refs:?}");
        assert_eq!(
            task_refs.iter().filter(|&&k| k == RefKind::Implements).count(),
            2,
            "expected 2 Implements refs for Task (`as T.Task` and `implements T.Task`): {task_refs:?}"
        );

        let spec_refs: Vec<RefKind> =
            file.refs.iter().filter(|r| r.to.name.as_ref() == "Spec").map(|r| r.kind).collect();
        assert!(spec_refs.contains(&RefKind::Type), "expected Type ref for Spec: {spec_refs:?}");
        assert!(spec_refs.contains(&RefKind::Implements), "expected Implements ref for Spec: {spec_refs:?}");

        let deep_refs: Vec<RefKind> =
            file.refs.iter().filter(|r| r.to.name.as_ref() == "Deep").map(|r| r.kind).collect();
        assert!(
            deep_refs.iter().all(|&k| k == RefKind::Type),
            "expected namespace Deep to only have Type refs (never Keys/Implements): {deep_refs:?}"
        );
    }
}
