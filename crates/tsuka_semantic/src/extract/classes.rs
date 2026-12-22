use std::borrow::Cow;
use std::collections::BTreeMap;

use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::TypeFlags;
use tsrs_core::P;

use super::refs::COLLECTIONS;
use super::{
    Extractor, declared_in_libs, errors, is_equality, own_params, static_member_names, string_literal, stubs, types,
};
use crate::facts::{
    Class, Function, ImplementsEntry, Interface, Member, MemberKind, MethodForward, SharedObject, SymbolKey, Variable,
    Visibility,
};

#[derive(Clone, Copy)]
enum MemberOwner<'a> {
    Interface,
    Class { node: P<Node>, key: &'a SymbolKey },
}

impl Extractor<'_> {
    pub(super) fn class(&mut self, class: P<Node>) {
        let (Some(key), Some(symbol)) = (self.decl_key(class), class.symbol()) else {
            return;
        };
        let (error, error_names, members, ambient_fields) = if self.is_production() {
            self.class_production_facts(class, symbol, &key)
        } else {
            (false, Vec::new(), Vec::new(), Vec::new())
        };
        let extends = self.extends(class).into_iter().next();
        let implements = self.implements_entries(class);
        self.facts.classes.push(Class {
            at: self.name_loc(class),
            key,
            is_abstract: ast::has_syntactic_modifier(class, ModifierFlags::Abstract),
            module_level: class.parent().is_some_and(|parent| parent.kind() == Kind::SourceFile),
            extends,
            implements,
            error,
            decorated: ast::has_decorators(class),
            error_names,
            message_template: error && passes_own_text(class),
            dynamic_fields: error && has_dynamic_fields(class),
            type_params: types::type_params(class),
            members,
            ambient_fields,
        });
    }

    fn class_production_facts(
        &mut self,
        class: P<Node>,
        symbol: P<Symbol>,
        key: &SymbolKey,
    ) -> (bool, Vec<String>, Vec<Member>, Vec<SymbolKey>) {
        let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
        let base_types = self.checker.get_base_types_exported(declared);
        let supertypes: Cow<'_, [P<Type>]> =
            if let Some(clause) = ast::get_heritage_clause(class, Kind::ImplementsKeyword) {
                let mut all = base_types.to_vec();
                for &implemented in clause.as_heritage_clause().types().nodes() {
                    all.push(self.checker.get_type_from_type_node_exported(implemented));
                }
                Cow::Owned(all)
            } else {
                Cow::Borrowed(base_types)
            };

        let owner = MemberOwner::Class { node: class, key };
        let mut members = Vec::new();
        let mut ambient_fields = Vec::new();
        for &member in class.members() {
            let kind = match member.kind() {
                Kind::PropertyDeclaration if ast::has_syntactic_modifier(member, ModifierFlags::Ambient) => {
                    if !ast::has_syntactic_modifier(member, ModifierFlags::Private | ModifierFlags::Static)
                        && member.name().is_some_and(|name| {
                            !matches!(name.kind(), Kind::PrivateIdentifier | Kind::ComputedPropertyName)
                        })
                        && let Some(field_key) = self.decl_key(member)
                    {
                        ambient_fields.push(field_key);
                    }
                    continue;
                }
                Kind::PropertyDeclaration => MemberKind::Field,
                Kind::MethodDeclaration => MemberKind::Method,
                Kind::GetAccessor | Kind::SetAccessor => MemberKind::Accessor,
                Kind::Constructor => {
                    for &param in member.parameters() {
                        if ast::is_parameter_property_declaration(param, member) {
                            members.extend(self.member(param, MemberKind::Field, &supertypes, owner));
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            members.extend(self.member(member, kind, &supertypes, owner));
        }

        let error = self.extends_error(declared, 0);
        let error_names = if error { self.assigned_names(class) } else { Vec::new() };
        (error, error_names, members, ambient_fields)
    }

    pub(super) fn interface(&mut self, interface: P<Node>) {
        if interface.flags().contains(NodeFlags::Ambient) {
            return;
        }
        let Some(symbol) = interface.symbol() else {
            return;
        };
        if symbol.declarations().len() != 1 {
            let extended = self.extends(interface);
            self.facts.extended_interfaces.extend(extended);
            return;
        }
        let Some(key) = self.decl_key(interface) else {
            return;
        };
        let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
        let supertypes = self.checker.get_base_types_exported(declared);
        let mut members: BTreeMap<SymbolKey, Member> = BTreeMap::new();
        let mut callable = false;
        for &member in interface.members() {
            let kind = match member.kind() {
                Kind::PropertySignature => MemberKind::Field,
                Kind::MethodSignature => MemberKind::Method,
                Kind::GetAccessor | Kind::SetAccessor => MemberKind::Accessor,
                _ => {
                    callable = true;
                    continue;
                }
            };
            if let Some(extracted) = self.member(member, kind, supertypes, MemberOwner::Interface) {
                members
                    .entry(extracted.key.clone())
                    .and_modify(|existing| existing.decl_extent = None)
                    .or_insert(extracted);
            }
        }
        let extends = self.extends(interface);
        let contained_types = self.interface_contained_types(interface);
        self.facts.interfaces.push(Interface {
            at: self.name_loc(interface),
            decl_extent: self.loc(interface),
            key,
            extends,
            callable,
            type_params: types::type_params(interface),
            members: members.into_values().collect(),
            contained_types,
        });
    }

    fn interface_contained_types(&mut self, interface: P<Node>) -> Vec<SymbolKey> {
        let mut out = Vec::new();
        for &member in interface.members() {
            if member.kind() == Kind::PropertySignature
                && let Some(type_node) = member.type_node()
            {
                let t = self.checker.get_type_from_type_node_exported(type_node);
                self.collect_contained_types(t, 0, &mut out);
            }
        }
        out.sort();
        out.dedup();
        out
    }

    fn collect_contained_types(&mut self, t: P<Type>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        if let Some(alias) = t.alias().and_then(|alias| alias.symbol())
            && let Some(key) = self.symbol_decl_key(alias)
        {
            out.push(key);
        }
        if t.flags().intersects(TypeFlags::EnumLike)
            && let Some(sym) = t.symbol()
        {
            let decl = sym
                .declarations()
                .first()
                .copied()
                .and_then(|d| if d.kind() == Kind::EnumMember { d.parent() } else { Some(d) });
            if let Some(key) = decl.and_then(|d| self.decl_key(d)) {
                out.push(key);
            }
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_contained_types(part, depth + 1, out);
            }
            return;
        }
        if !t.flags().contains(TypeFlags::Object) {
            return;
        }
        if let Some(sym) = t.symbol().filter(|s| s.flags().intersects(SymbolFlags::Interface | SymbolFlags::Class))
            && let Some(key) = self.symbol_decl_key(sym)
        {
            out.push(key);
        }
        for &arg in self.reference_arguments(t) {
            self.collect_contained_types(arg, depth + 1, out);
        }
    }

    /// The project declarations a class or an interface names in its `extends` clause.
    fn extends(&mut self, declaration: P<Node>) -> Vec<SymbolKey> {
        let Some(clause) = ast::get_heritage_clause(declaration, Kind::ExtendsKeyword) else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        for &named in clause.as_heritage_clause().types().nodes() {
            keys.extend(self.heritage_target(named));
        }
        keys
    }

    fn implements_entries(&mut self, declaration: P<Node>) -> Vec<ImplementsEntry> {
        let Some(clause) = ast::get_heritage_clause(declaration, Kind::ImplementsKeyword) else {
            return Vec::new();
        };
        let clause_loc = self.loc(clause);
        let types = clause.as_heritage_clause().types().nodes();
        let sole_in_clause = types.len() == 1;
        let mut entries = Vec::new();
        for &named in types {
            if let Some(target) = self.heritage_target(named) {
                entries.push(ImplementsEntry {
                    target,
                    clause: clause_loc.clone(),
                    entry: self.loc(named),
                    sole_in_clause,
                });
            }
        }
        entries
    }

    fn heritage_target(&mut self, named: P<Node>) -> Option<SymbolKey> {
        let name = match named.kind() {
            Kind::TypeReference => Some(named.as_type_reference_node().type_name),
            _ => named.expression(),
        };
        let declared = name.and_then(|name| self.resolve_decl(name))?;
        self.decl_key(declared)
    }

    fn member(
        &mut self,
        member: P<Node>,
        kind: MemberKind,
        supertypes: &[P<Type>],
        owner: MemberOwner<'_>,
    ) -> Option<Member> {
        let name = member.name().filter(|name| name.kind() != Kind::ComputedPropertyName)?;
        let key = self.decl_key(member)?;
        let visibility =
            if name.kind() == Kind::PrivateIdentifier || ast::has_syntactic_modifier(member, ModifierFlags::Private) {
                Visibility::Private
            } else if ast::has_syntactic_modifier(member, ModifierFlags::Protected) {
                Visibility::Protected
            } else {
                Visibility::Public
            };
        let is_static = ast::has_syntactic_modifier(member, ModifierFlags::Static);
        let decorated = ast::has_decorators(member);
        let text = ast::get_property_name_for_property_name_node(name);
        let inherited =
            supertypes.iter().any(|&supertype| self.checker.get_property_of_type_exported(supertype, &text).is_some());
        let returns_field = match kind {
            MemberKind::Method | MemberKind::Accessor => returns_field(member),
            MemberKind::Field => None,
        };
        let is_override = ast::has_syntactic_modifier(member, ModifierFlags::Override);
        let at = self.loc(name);
        if kind == MemberKind::Method
            && let MemberOwner::Class { node: cls, key: cls_key } = owner
        {
            self.stub(member, member, stubs::StubOwner::Method { class: cls, key: cls_key.clone(), inherited });
            self.method_contract(member, cls, cls_key, &key, &at, visibility, decorated, inherited, is_override);
        }
        let delegates_to = if kind == MemberKind::Method
            && visibility == Visibility::Public
            && !is_static
            && !decorated
            && !ast::has_syntactic_modifier(member, ModifierFlags::Abstract)
            && let MemberOwner::Class { key: cls_key, .. } = owner
        {
            self.method_forward(cls_key, member)
        } else {
            None
        };
        let decl_extent = (member.kind() != Kind::Parameter).then(|| self.loc(member));
        let pure_initializer =
            kind != MemberKind::Field || member.initializer().is_none_or(|init| self.is_pure_expr(init));
        let fresh_collection_init = matches!(owner, MemberOwner::Class { .. })
            && kind == MemberKind::Field
            && member.kind() != Kind::Parameter
            && member.initializer().is_none_or(|init| self.is_fresh_collection_or_nullish(init));
        let is_phantom =
            matches!(owner, MemberOwner::Interface) && kind == MemberKind::Field && self.is_phantom_brand(member);
        let is_optional = member.question_token().is_some();
        let deprecated = ast::is_deprecated_declaration(member);
        Some(Member {
            key,
            at,
            kind,
            visibility,
            is_static,
            decorated,
            inherited,
            returns_field,
            delegates_to,
            decl_extent,
            pure_initializer,
            fresh_collection_init,
            is_override,
            is_phantom,
            is_optional,
            deprecated,
            type_params: if kind == MemberKind::Method { types::type_params(member) } else { Vec::new() },
        })
    }

    #[expect(clippy::too_many_arguments, reason = "internal extractor helper forwarding already-computed member flags")]
    fn method_contract(
        &mut self,
        member: P<Node>,
        class: P<Node>,
        class_key: &SymbolKey,
        key: &SymbolKey,
        at: &crate::facts::Location,
        visibility: Visibility,
        decorated: bool,
        inherited: bool,
        is_override: bool,
    ) {
        if member.body().is_none()
            || ast::has_syntactic_modifier(member, ModifierFlags::Abstract)
            || decorated
            || ast::has_decorators(class)
        {
            return;
        }
        let eligible =
            visibility == Visibility::Private || (!self.public.contains(class_key) && !inherited && !is_override);
        if !eligible {
            return;
        }
        let overloaded = member.symbol().is_some_and(|symbol| {
            symbol.declarations().iter().any(|&d| d.kind() == Kind::MethodDeclaration && d.body().is_none())
        });
        if overloaded {
            return;
        }
        let params = own_params(member).iter().map(|&p| self.param(p)).collect();
        let returns = self.returns(member);
        self.facts.functions.push(Function {
            key: key.clone(),
            at: at.clone(),
            decl_extent: None,
            deprecated: ast::is_deprecated_declaration(member),
            exported: false,
            has_var_type_annotation: false,
            type_params: Vec::new(),
            params,
            forward: None,
            returns,
        });
    }

    /// Whether an interface `readonly` property is typed strictly as `undefined`, `never`, or `unique symbol`
    /// (a compile-time phantom brand with no meaningful runtime value).
    fn is_phantom_brand(&mut self, member: P<Node>) -> bool {
        if !ast::has_syntactic_modifier(member, ModifierFlags::Readonly) {
            return false;
        }
        let Some(type_node) = member.type_node() else {
            return false;
        };
        if matches!(type_node.kind(), Kind::UndefinedKeyword | Kind::NeverKeyword)
            || (type_node.kind() == Kind::TypeOperator
                && type_node.as_type_operator_node().operator == Kind::UniqueKeyword)
        {
            return true;
        }
        let flags = self.checker.get_type_from_type_node_exported(type_node).flags();
        flags == TypeFlags::Undefined || flags == TypeFlags::Never || flags == TypeFlags::UniqueESSymbol
    }

    /// Detects a class method whose body is a single call `this.<field>.<method>(...params)` forwarding every
    /// parameter unchanged with identical signature to a method of a project class or interface.
    fn method_forward(&mut self, class_key: &SymbolKey, method: P<Node>) -> Option<MethodForward> {
        let call = self.single_forwarded_call(method)?;
        if call.kind() != Kind::CallExpression {
            return None;
        }
        let callee = ast::skip_parentheses(call.expression()?);
        if callee.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let target_method_node = callee.name()?;
        let field_access = ast::skip_parentheses(callee.expression()?);
        if field_access.kind() != Kind::PropertyAccessExpression
            || field_access.expression().is_none_or(|obj| ast::skip_parentheses(obj).kind() != Kind::ThisKeyword)
        {
            return None;
        }
        let field_name = field_access.name()?;
        let field_decl = self.resolve_decl(field_name)?;
        let field_owner = ast::get_containing_class(field_decl).and_then(|c| self.decl_key(c))?;
        if &field_owner != class_key {
            return None;
        }
        let field = self.decl_key(field_decl)?;
        let target_decl = self.resolve_decl(target_method_node)?;
        let owner_node = target_decl
            .parent()
            .filter(|parent| matches!(parent.kind(), Kind::ClassDeclaration | Kind::InterfaceDeclaration))?;
        let target_owner = self.decl_key(owner_node)?;
        let field_type = self.checker.get_type_at_location(field_access);
        let field_type = self.checker.get_non_nullable_type(field_type);
        if self.reference_arguments(field_type).iter().any(|&arg| !self.opaque(arg, 0)) {
            return None;
        }
        Some(MethodForward { field, target_owner, target_method: target_method_node.text().to_owned() })
    }

    fn extends_error(&mut self, class: P<Type>, depth: u32) -> bool {
        if depth > 32 {
            return false;
        }
        for &base in self.checker.get_base_types_exported(class) {
            let Some(symbol) = base.symbol() else {
                continue;
            };
            if symbol.name() == "Error" && declared_in_libs(symbol) {
                return true;
            }
            let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
            if self.extends_error(declared, depth + 1) {
                return true;
            }
        }
        false
    }

    /// Exported module-level variables that other modules can change: `let` and `var` by assignment, a `const`
    /// object, array or collection through its contents.
    pub(super) fn exported_variables(&mut self, statement: P<Node>) {
        let at_top = statement.parent().is_some_and(|parent| parent.kind() == Kind::SourceFile);
        if !at_top || !ast::has_syntactic_modifier(statement, ModifierFlags::Export) {
            return;
        }
        let list = statement.as_variable_statement().declaration_list.get();
        let declarations = list.as_variable_declaration_list().declarations.nodes();
        let single_decl_extent = (declarations.len() == 1).then(|| self.loc(statement));
        for &declaration in declarations {
            let Some(name) = declaration.name().filter(|name| name.kind() == Kind::Identifier) else {
                continue;
            };
            let Some(key) = self.decl_key(declaration) else {
                continue;
            };
            let at = self.loc(name);
            if !ast::get_combined_node_flags(declaration).intersects(NodeFlags::Constant) {
                let pure_initializer = declaration.initializer().is_none_or(|init| self.is_pure_expr(init));
                let fresh_collection_init =
                    declaration.initializer().is_none_or(|init| self.is_fresh_collection_or_nullish(init));
                self.facts.mutable_exports.push(Variable {
                    key,
                    at,
                    decl_extent: single_decl_extent.clone(),
                    pure_initializer,
                    fresh_collection_init,
                });
                continue;
            }
            let Some(value) = declaration.initializer().map(ast::skip_parentheses) else {
                continue;
            };
            let properties = match value.kind() {
                Kind::ObjectLiteralExpression => value
                    .as_object_literal_expression()
                    .properties
                    .nodes()
                    .iter()
                    .filter(|property| property.kind() == Kind::PropertyAssignment)
                    .filter_map(|&property| self.decl_key(property))
                    .collect(),
                Kind::ArrayLiteralExpression => Vec::new(),
                Kind::NewExpression if constructs_collection(value) => Vec::new(),
                _ => continue,
            };
            self.facts.shared_objects.push(SharedObject { key, at, properties });
        }
    }

    pub(super) fn name_compare(&mut self, node: P<Node>) {
        if let Some(name) = compared_name(node) {
            self.facts.name_compares.push(name.to_owned());
        }
    }

    /// String literals that a class assigns to `name`, in a property initializer or in its constructor,
    /// including one hop through a `const` variable binding.
    fn assigned_names(&mut self, class: P<Node>) -> Vec<String> {
        let mut names = Vec::new();
        for &member in class.members() {
            match member.kind() {
                Kind::PropertyDeclaration
                    if member.name().is_some_and(|name| {
                        matches!(name.kind(), Kind::Identifier | Kind::StringLiteral) && name.text() == "name"
                    }) =>
                {
                    if let Some(init) = member.initializer()
                        && let Some(name) = self.const_string_literal(init)
                    {
                        names.push(name.to_owned());
                    }
                }
                Kind::Constructor => {
                    let statements = member.body().map_or(&[][..], |body| body.statements());
                    for &statement in statements {
                        if let Some(rhs) = assigned_name_rhs(statement)
                            && let Some(name) = self.const_string_literal(rhs)
                        {
                            names.push(name.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
        names
    }
}

/// `new Map()` and the like.
fn constructs_collection(new: P<Node>) -> bool {
    new.expression()
        .map(ast::skip_parentheses)
        .is_some_and(|class| class.kind() == Kind::Identifier && COLLECTIONS.contains(&class.text()))
}

/// If `method` is a single `return this.field;` statement, returns `field`.
fn returns_field(method: P<Node>) -> Option<String> {
    let [statement] = method.body()?.statements() else {
        return None;
    };
    if statement.kind() != Kind::ReturnStatement {
        return None;
    }
    this_member(ast::skip_parentheses(statement.expression()?)).map(str::to_owned)
}

/// The name of the member that `this.name` reads.
fn this_member(node: P<Node>) -> Option<&'static str> {
    let on_this = node.kind() == Kind::PropertyAccessExpression
        && node.expression().is_some_and(|object| object.kind() == Kind::ThisKeyword);
    if !on_this {
        return None;
    }
    node.name().map(|name| name.text())
}

/// Whether a constructor's `super(...)` call passes text of its own, beyond the parameters it forwards.
fn passes_own_text(class: P<Node>) -> bool {
    let has_words = |argument: P<Node>| {
        let mut chunks = Vec::new();
        errors::collect_static_chunks(argument, &mut chunks);
        chunks.iter().any(|chunk| chunk.chars().any(char::is_alphabetic))
    };
    class
        .members()
        .iter()
        .filter(|member| member.kind() == Kind::Constructor)
        .flat_map(|constructor| constructor.body().map_or(&[][..], |body| body.statements()))
        .filter(|statement| statement.kind() == Kind::ExpressionStatement)
        .filter_map(|statement| statement.expression())
        .filter(|call| {
            call.kind() == Kind::CallExpression
                && call.expression().is_some_and(|callee| callee.kind() == Kind::SuperKeyword)
        })
        .any(|call| call.arguments().iter().any(|&argument| has_words(argument)))
}

/// Whether a class declares an index signature or its constructor calls `Object.assign(this, ...)`.
fn has_dynamic_fields(class: P<Node>) -> bool {
    class.members().iter().any(|&member| match member.kind() {
        Kind::IndexSignature => true,
        Kind::Constructor => member.body().is_some_and(assigns_to_this),
        _ => false,
    })
}

/// Whether `node` contains `Object.assign(this, ...)` without crossing into nested functions or classes.
fn assigns_to_this(node: P<Node>) -> bool {
    if node.kind() == Kind::CallExpression
        && node.expression().and_then(static_member_names) == Some(("Object", "assign"))
        && matches!(node.arguments(), [first, _, ..] if ast::skip_parentheses(*first).kind() == Kind::ThisKeyword)
    {
        return true;
    }
    node.for_each_child(&mut |child| {
        if matches!(
            child.kind(),
            Kind::FunctionDeclaration
                | Kind::FunctionExpression
                | Kind::ArrowFunction
                | Kind::ClassDeclaration
                | Kind::ClassExpression
                | Kind::MethodDeclaration
        ) {
            return false;
        }
        assigns_to_this(child)
    })
}

/// The right-hand side of a `this.name = <expr>` statement.
fn assigned_name_rhs(statement: P<Node>) -> Option<P<Node>> {
    if statement.kind() != Kind::ExpressionStatement {
        return None;
    }
    let assignment = statement.expression().filter(|assignment| assignment.kind() == Kind::BinaryExpression)?;
    let data = assignment.as_binary_expression();
    if data.operator_token.kind() != Kind::EqualsToken || this_member(data.left) != Some("name") {
        return None;
    }
    Some(data.right.get())
}

/// The string literal that `node` compares some value's `name` with: `error.name === "NotFound"`,
/// `error["name"] === "NotFound"`, or a `case` of a `switch (error.name)` / `switch (error["name"])`.
fn compared_name(node: P<Node>) -> Option<&'static str> {
    let reads_name = |node: P<Node>| {
        let node = ast::skip_parentheses(node);
        match node.kind() {
            Kind::PropertyAccessExpression => node.name().is_some_and(|name| name.text() == "name"),
            Kind::ElementAccessExpression => {
                string_literal(node.as_element_access_expression().argument_expression) == Some("name")
            }
            _ => false,
        }
    };
    if node.kind() == Kind::CaseClause {
        let switch = node.parent()?.parent()?;
        if !switch.expression().is_some_and(reads_name) {
            return None;
        }
        return node.expression().and_then(string_literal);
    }
    let data = node.as_binary_expression();
    if !is_equality(data.operator_token.kind()) {
        return None;
    }
    let (left, right) = (data.left, data.right.get());
    if reads_name(left) {
        string_literal(right)
    } else if reads_name(right) {
        string_literal(left)
    } else {
        None
    }
}
