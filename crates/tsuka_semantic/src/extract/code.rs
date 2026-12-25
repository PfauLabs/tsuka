//! The code of a function as a tree with its names resolved.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use tsrs_ast::{self as ast, FunctionFlags, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::{SignatureKind, TypeFlags, TypeFormatFlags};
use tsrs_core::{P, tspath};

use super::{Extractor, intern, is_const_type_reference, key_name, literal, node_end, source_text, token_pos_in};
use crate::code::{AWAIT_USING, CodeKind, CodeNode, CodeTree, ITSELF, Local, USING};
use crate::facts::{BodyShape, Callee, SymbolKey};

/// Symbols that a function body declares and that renaming leaves the same.
const LOCALS: SymbolFlags =
    SymbolFlags::Variable.union(SymbolFlags::Function).union(SymbolFlags::Class).union(SymbolFlags::TypeParameter);

/// Smaller bodies match by chance or are too short to be worth sharing.
const MIN_BODY_SIZE: u32 = 40;
/// Class and object-literal methods have slightly more boilerplate than standalone functions.
const MIN_METHOD_BODY_SIZE: u32 = 45;
/// The smallest function that other code may repeat.
const MIN_TREE_SIZE: u32 = 14;
/// Recursion limit when checking and hashing compile-time primitive constant initializers.
const MAX_CONST_DEPTH: u32 = 16;

impl Extractor<'_> {
    /// Records the code of a function: a hash to find exact copies by, and its tree when a rule compares code that
    /// differs.
    pub(super) fn body_shape(&mut self, declaration: P<Node>, function: P<Node>) {
        let Some(body) = function.body() else {
            return;
        };
        let is_method = declaration.kind() == Kind::MethodDeclaration;
        let min_copy = if is_method { MIN_METHOD_BODY_SIZE } else { MIN_BODY_SIZE };
        let count = body_size(function, body, min_copy);
        if count < if self.code { MIN_TREE_SIZE } else { min_copy } {
            return;
        }
        let Some(key) = self.decl_key(declaration) else {
            return;
        };
        let mut builder = Builder { own: Some(key.clone()), ..Builder::new(function, Vec::new()) };
        self.function_code(&mut builder, function, 0);
        // A variable has one signature, that of the function it holds.
        let symbol = declaration.symbol().filter(|_| declaration.kind() != Kind::VariableDeclaration);
        let declarations = symbol.map_or(&[][..], |symbol| symbol.get().declarations());
        let others: Vec<P<Node>> = declarations.iter().copied().filter(|&other| other != declaration).collect();
        let contract = if others.is_empty() {
            self.contract(declaration, function, body, &builder)
        } else {
            Some(self.signatures_code(&others))
        };
        let statement = declaration.parent().and_then(|list| list.parent());
        let exported = !is_method
            && (ast::has_syntactic_modifier(declaration, ModifierFlags::Export)
                || statement.is_some_and(|stmt| {
                    stmt.kind() == Kind::VariableStatement && ast::has_syntactic_modifier(stmt, ModifierFlags::Export)
                }));
        self.facts.bodies.push(BodyShape {
            key,
            at: self.name_loc(declaration),
            hash: (count >= min_copy).then(|| builder.tree.hash()),
            contract,
            callee: if is_method { Callee::Method } else { Callee::Function },
            exported,
            nested: ast::get_containing_function(declaration).is_some(),
            deprecated: ast::is_deprecated_declaration(declaration),
            is_async: super::is_async_fn(function),
            is_generator: is_generator(function),
            class: None,
            overloaded: !others.is_empty(),
            tree: self.code.then_some(builder.tree),
        });
    }

    /// What the function promises beyond what its code shows: the type of the variable that holds it, or a declared
    /// return type that the body fits without being it, such as `"a" | "b"` or the type for a parsed JSON text.
    fn contract(&mut self, declaration: P<Node>, function: P<Node>, body: P<Node>, builder: &Builder) -> Option<u64> {
        if declaration.kind() == Kind::VariableDeclaration
            && let Some(annotation) = declaration.type_node()
        {
            return Some(self.type_node_code(annotation, function, builder));
        }
        let Some(annotation) = function.type_node() else {
            return self.returns_anything(body).then(|| label(&"any"));
        };
        if annotation.kind() == Kind::TypePredicate || self.returns_anything(body) {
            return Some(self.type_node_code(annotation, function, builder));
        }
        let ty = self.checker.get_type_from_type_node_exported(annotation);
        let arms = if ty.flags().contains(TypeFlags::Union) { ty.types() } else { &[ty][..] };
        let is_primitive = |arm: &P<Type>| !arm.flags().intersects(TypeFlags::Object | TypeFlags::Instantiable);
        // Written out, whatever an alias for it is called.
        let flags = TypeFormatFlags::InTypeAlias | TypeFormatFlags::NoTruncation;
        arms.iter().all(is_primitive).then(|| label(&self.checker.type_to_string_ex_exported(ty, None, flags, None)))
    }

    /// The code of the signatures that a caller sees, or of what else is merged with the function.
    fn signatures_code(&mut self, others: &[P<Node>]) -> u64 {
        let codes: Vec<u64> = others
            .iter()
            .map(|&other| {
                let mut builder = Builder::new(other, Vec::new());
                if ast::is_function_like(other) {
                    self.function_code(&mut builder, other, 4);
                } else {
                    self.code_node(&mut builder, other);
                }
                builder.tree.hash()
            })
            .collect();
        label(&codes)
    }

    fn type_node_code(&mut self, annotation: P<Node>, function: P<Node>, builder: &Builder) -> u64 {
        let mut own = Builder::new(function, builder.locals.clone());
        self.code_node(&mut own, annotation);
        own.tree.hash()
    }

    /// Whether a function returns a value that fits any declared type, such as the result of `JSON.parse`.
    fn returns_anything(&mut self, body: P<Node>) -> bool {
        if body.kind() != Kind::Block {
            let ty = self.checker.get_type_at_location(body);
            return self.opaque(ty, 0);
        }
        ast::for_each_return_statement(body, |statement: P<Node>| {
            statement.expression().is_some_and(|value| {
                let ty = self.checker.get_type_at_location(value);
                self.opaque(ty, 0)
            })
        })
    }

    /// `probe.toString()`, where `probe` may be any of several functions.
    pub(super) fn function_as_text(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().filter(|callee| callee.kind() == Kind::PropertyAccessExpression) else {
            return;
        };
        if callee.name().is_none_or(|name| name.text() != "toString") || !call.arguments().is_empty() {
            return;
        }
        let Some(object) = callee.expression() else {
            return;
        };
        let ty = self.checker.get_type_at_location(object);
        let arms = if ty.flags().contains(TypeFlags::Union) { ty.types() } else { &[ty][..] };
        for &arm in arms.iter().filter(|arm| arm.flags().contains(TypeFlags::Object)) {
            let signatures = self.checker.get_signatures_of_type_exported(arm, SignatureKind::Call);
            let function = signatures.first().and_then(|signature| signature.declaration());
            let holder = function.and_then(|function| {
                let around = super::ascend_parens(function).map(|(parent, _)| parent);
                around.filter(|parent| parent.kind() == Kind::VariableDeclaration).or(Some(function))
            });
            let key = holder.and_then(|holder| self.decl_key(holder));
            self.facts.sent_as_text.extend(key);
        }
    }

    /// Records the tree of a function that code cannot call by a name: a route handler or another callback, the value
    /// of a class field, or an accessor.
    pub(super) fn unnamed_shape(&mut self, function: P<Node>) {
        let Some(body) = function.body() else {
            return;
        };
        if body_size(function, body, MIN_BODY_SIZE) < MIN_BODY_SIZE {
            return;
        }
        let field = super::ascend_parens(function)
            .map(|(parent, _)| parent)
            .filter(|parent| parent.kind() == Kind::PropertyDeclaration)
            .or_else(|| matches!(function.kind(), Kind::GetAccessor | Kind::SetAccessor).then_some(function));
        let (key, at) = match field.and_then(|field| Some((self.decl_key(field)?, self.name_loc(field)))) {
            Some(named) => named,
            None => {
                let (key, at) = self.anon_async_key(function);
                let unknown = (&*key.name == "<async callback>").then_some("callback");
                match wrapped_name(function).or(unknown) {
                    Some(name) => (SymbolKey::new(Arc::clone(&key.file), key.pos, intern(name)), at),
                    None => (key, at),
                }
            }
        };
        let mut builder = Builder::new(function, Vec::new());
        self.function_code(&mut builder, function, 0);
        let class = ast::get_containing_class(function).and_then(|class| self.decl_key(class));
        self.facts.bodies.push(BodyShape {
            key,
            at,
            hash: None,
            contract: None,
            callee: Callee::Unnamed,
            exported: false,
            nested: false,
            deprecated: field.is_some_and(ast::is_deprecated_declaration),
            is_async: super::is_async_fn(function),
            is_generator: is_generator(function),
            class,
            overloaded: false,
            tree: Some(builder.tree),
        });
    }

    /// The function's type parameters, parameters and body. An expression body counts as a block that returns it, so
    /// an arrow function and a function declaration with the same logic match.
    fn function_code(&mut self, builder: &mut Builder, function: P<Node>, role: u8) {
        let at = builder.open(
            CodeKind::Function,
            label(&(role, super::is_async_fn(function), is_generator(function))),
            0,
            function,
        );
        for &part in function.type_parameters().iter().chain(function.parameters()) {
            self.code_node(builder, part);
        }
        // Two guards with the same check stay apart when they prove different types.
        if let Some(annotation) = function.type_node()
            && (role != 0 || annotation.kind() == Kind::TypePredicate)
        {
            self.code_node(builder, annotation);
        }
        if let Some(body) = function.body() {
            if body.kind() == Kind::Block {
                self.code_node(builder, body);
            } else {
                let block = builder.open(CodeKind::Block, 0, 0, body);
                let result = builder.open(CodeKind::Return, 0, 0, body);
                self.code_node(builder, body);
                builder.close(result);
                builder.close(block);
            }
        }
        builder.close(at);
    }

    fn code_node(&mut self, builder: &mut Builder, node: P<Node>) {
        let node = skip_erased(node);
        let kind = node.kind();
        // A path from this file, and a text whose tag sees how it is written.
        if let Some(text) = string_literal(node) {
            let own = if is_module_path(node) {
                label(&module_path(node, text))
            } else if node.parent().is_some_and(|parent| parent.kind() == Kind::TaggedTemplateExpression) {
                label(&source_text(node))
            } else {
                label(&literal(node))
            };
            builder.leaf(CodeKind::Literal, own, label(&Kind::StringLiteral), node);
            return;
        }
        if kind == Kind::ImportType
            && let Some(name) = node.as_import_type_node().qualifier
        {
            // What the project declares goes by itself: the path depends on the file that names it.
            let symbol = self.checker.get_symbol_at_location_exported(name);
            let declaration = symbol.and_then(|symbol| symbol.declarations().first().copied());
            let is_known = declaration.is_some_and(|declaration| self.decl_key(declaration).is_some());
            let own = label(&(kind, node.as_import_type_node().is_type_of));
            let at = builder.open(CodeKind::Type, own, 0, node);
            if !is_known {
                self.code_node(builder, node.as_import_type_node().argument);
            }
            self.code_node(builder, name);
            for &argument in node.type_arguments() {
                self.code_node(builder, argument);
            }
            builder.close(at);
            return;
        }
        if kind == Kind::TypeOperator {
            self.parts(builder, CodeKind::Type, label(&(kind, node.as_type_operator_node().operator)), 0, node);
            return;
        }
        if kind == Kind::TypeParameter {
            let parameter = node.as_type_parameter_declaration();
            let own = label(&(kind, parameter.constraint.is_some(), parameter.default_type.is_some()));
            self.parts(builder, CodeKind::Type, own, 0, node);
            return;
        }
        if kind == Kind::MappedType {
            let mapped = node.as_mapped_type_node();
            let marks = [mapped.readonly_token, mapped.question_token].map(|token| token.map(|token| token.kind()));
            self.parts(builder, CodeKind::Type, label(&(kind, marks)), 0, node);
            return;
        }
        if ast::is_type_node(node) {
            self.parts(builder, CodeKind::Type, label(&kind), 0, node);
            return;
        }
        if let Some(text) = literal(node) {
            builder.leaf(CodeKind::Literal, label(&text), label(&kind), node);
            return;
        }
        match kind {
            Kind::Identifier | Kind::PrivateIdentifier => self.name_code(builder, node),
            Kind::ThisKeyword | Kind::SuperKeyword => builder.leaf(CodeKind::This, label(&kind), label(&kind), node),
            Kind::RegularExpressionLiteral | Kind::TemplateHead | Kind::TemplateMiddle | Kind::TemplateTail => {
                builder.leaf(CodeKind::Literal, label(&source_text(node)), label(&kind), node);
            }
            Kind::JsxText => {
                let text = jsx_text(node.as_jsx_text().text());
                if !text.is_empty() {
                    builder.leaf(CodeKind::Literal, label(&text), label(&kind), node);
                }
            }
            Kind::MetaProperty => {
                let file = file_name(node);
                builder.leaf(CodeKind::Literal, label(&(source_text(node), file)), label(&kind), node);
            }
            Kind::JsxExpression if node.as_jsx_expression().dot_dot_dot_token.is_some() => {
                self.parts(builder, CodeKind::Build, label(&kind), label(&kind), node);
            }
            Kind::JsxClosingElement | Kind::JsxClosingFragment | Kind::EmptyStatement => {}
            Kind::VariableStatement => {
                self.code_node(builder, node.as_variable_statement().declaration_list);
            }
            Kind::VariableDeclarationList | Kind::ExpressionStatement | Kind::JsxExpression | Kind::CaseBlock => {
                self.children(builder, node);
            }
            Kind::HeritageClause => {
                let own = label(&(kind, node.as_heritage_clause().token));
                self.parts(builder, CodeKind::Other, own, own, node);
            }
            Kind::VariableDeclaration => {
                let at = builder.open(CodeKind::Let, declared_with(node), 0, statement_of(node).unwrap_or(node));
                builder.ends_at(at, node);
                for part in node.name().into_iter().chain(node.initializer()) {
                    self.code_node(builder, part);
                }
                // `const user: User = JSON.parse(text)`: nothing else says what it is.
                if let (Some(annotation), Some(value)) = (node.type_node(), node.initializer())
                    && self.checker.get_type_at_location(value).flags().contains(TypeFlags::Any)
                {
                    self.code_node(builder, annotation);
                }
                builder.close(at);
            }
            // Like `const name = function () {}`.
            Kind::FunctionDeclaration => {
                let at = builder.open(CodeKind::Let, 0, 0, node);
                if let Some(name) = node.name() {
                    self.code_node(builder, name);
                }
                self.function_code(builder, node, 1);
                builder.close(at);
            }
            Kind::FunctionExpression => self.function_code(builder, node, 1),
            Kind::ArrowFunction => self.function_code(builder, node, 2),
            Kind::MethodDeclaration | Kind::GetAccessor | Kind::SetAccessor => {
                let mut marks = Vec::new();
                let mut decorators = Vec::new();
                node.for_each_child(&mut |child| {
                    if is_mark(child) {
                        marks.push(child.kind());
                    } else if child.kind() == Kind::Decorator {
                        decorators.push(child);
                    }
                    false
                });
                let own = label(&(kind, marks, node.name().and_then(plain_name)));
                let at = builder.open(CodeKind::Field, own, own, node);
                self.computed_name(builder, node.name());
                for decorator in decorators {
                    self.code_node(builder, decorator);
                }
                self.function_code(builder, node, 3);
                builder.close(at);
            }
            Kind::PropertyAssignment | Kind::ShorthandPropertyAssignment => self.field_code(builder, node),
            Kind::BindingElement => {
                // `{ name }` and `{ title }` read different properties, whatever the locals are called.
                let in_object = node.parent().is_some_and(|parent| parent.kind() == Kind::ObjectBindingPattern);
                let is_rest = node.as_binding_element().dot_dot_dot_token().is_some();
                let name = node.property_name_or_name().filter(|_| in_object && !is_rest);
                let property = name.and_then(plain_name);
                let own = label(&(property, is_rest));
                let at = builder.open(CodeKind::Field, own, own, node);
                self.computed_name(builder, name);
                for part in node.name().into_iter().chain(node.initializer()) {
                    self.code_node(builder, part);
                }
                builder.close(at);
            }
            Kind::JsxAttribute => {
                let own = label(&node.name().map(source_text));
                let at = builder.open(CodeKind::Field, own, own, node);
                if let Some(value) = node.initializer() {
                    self.code_node(builder, value);
                }
                builder.close(at);
            }
            Kind::PropertyAccessExpression => self.member_code(builder, node),
            Kind::ReturnStatement => self.parts(builder, CodeKind::Return, 0, 0, node),
            Kind::BreakStatement | Kind::ContinueStatement => {
                let own = label(&(kind, source_text(node).trim_end_matches(';')));
                builder.leaf(CodeKind::Jump, own, own, node);
            }
            Kind::Block => self.parts(builder, CodeKind::Block, 0, 0, node),
            Kind::CaseClause | Kind::DefaultClause => {
                let at = builder.open(CodeKind::Statement, label(&kind), label(&kind), node);
                if kind == Kind::CaseClause
                    && let Some(expression) = node.expression()
                {
                    self.code_node(builder, expression);
                }
                let block = builder.open(CodeKind::Block, 0, 0, node);
                for &statement in node.statements() {
                    self.code_node(builder, statement);
                }
                builder.close(block);
                builder.close(at);
            }
            Kind::PrefixUnaryExpression | Kind::PostfixUnaryExpression => {
                let operator = if kind == Kind::PrefixUnaryExpression {
                    node.as_prefix_unary_expression().operator
                } else {
                    node.as_postfix_unary_expression().operator
                };
                let writes = matches!(operator, Kind::PlusPlusToken | Kind::MinusMinusToken);
                let role = if writes { CodeKind::Assign } else { CodeKind::Operator };
                self.parts(builder, role, label(&(kind, operator)), 0, node);
            }
            Kind::BinaryExpression => {
                let writes = ast::is_assignment_operator(node.as_binary_expression().operator_token.kind());
                self.parts(builder, if writes { CodeKind::Assign } else { CodeKind::Operator }, label(&kind), 0, node);
            }
            Kind::AsExpression | Kind::TypeAssertionExpression => self.parts(builder, CodeKind::Cast, 0, 0, node),
            Kind::DeleteExpression => self.parts(builder, CodeKind::Assign, label(&kind), 0, node),
            Kind::CallExpression | Kind::NewExpression | Kind::TaggedTemplateExpression => {
                self.parts(builder, CodeKind::Call, label(&kind), label(&kind), node);
            }
            Kind::AwaitExpression => self.parts(builder, CodeKind::Await, 0, 0, node),
            Kind::YieldExpression => self.parts(builder, CodeKind::Yield, 0, 0, node),
            Kind::ObjectLiteralExpression
            | Kind::ArrayLiteralExpression
            | Kind::ObjectBindingPattern
            | Kind::ArrayBindingPattern
            | Kind::TemplateExpression
            | Kind::JsxElement
            | Kind::JsxSelfClosingElement
            | Kind::JsxAttributes
            | Kind::JsxFragment => self.parts(builder, CodeKind::Build, label(&kind), label(&kind), node),
            _ if ast::is_statement(node) => self.parts(builder, CodeKind::Statement, label(&kind), label(&kind), node),
            _ if ast::is_expression(node) => self.parts(builder, CodeKind::Operator, label(&kind), 0, node),
            _ => self.parts(builder, CodeKind::Other, label(&kind), label(&kind), node),
        }
    }

    /// A node with its children below it. Punctuation and keywords, such as an operator or `?.`, are part of the
    /// node's own label.
    fn parts(&mut self, builder: &mut Builder, role: CodeKind, own: u64, loose: u64, node: P<Node>) {
        let mut marks = (own, Vec::new());
        node.for_each_child(&mut |child| {
            if is_mark(child) {
                marks.1.push(child.kind());
            }
            false
        });
        let own = if marks.1.is_empty() { own } else { label(&marks) };
        let at = builder.open(role, own, loose, node);
        self.children(builder, node);
        builder.close(at);
    }

    fn children(&mut self, builder: &mut Builder, node: P<Node>) {
        let has_bodies = matches!(
            node.kind(),
            Kind::IfStatement
                | Kind::ForStatement
                | Kind::ForInStatement
                | Kind::ForOfStatement
                | Kind::WhileStatement
                | Kind::DoStatement
        );
        if node.kind() == Kind::ForStatement {
            // Which of the three parts are there.
            let parts = node.as_for_statement();
            let there = [parts.initializer, parts.condition, parts.incrementor].map(|part| part.is_some());
            builder.leaf(CodeKind::Other, label(&there), 0, node);
        }
        node.for_each_child(&mut |child| {
            if is_mark(child) {
                return false;
            }
            // `for (name of names)` assigns a variable that was there before.
            let is_target = matches!(node.kind(), Kind::ForInStatement | Kind::ForOfStatement)
                && node.as_for_in_or_of_statement().initializer == child
                && child.kind() != Kind::VariableDeclarationList;
            if is_target {
                let at = builder.open(CodeKind::Assign, label(&node.kind()), 0, child);
                self.code_node(builder, child);
                builder.close(at);
                return false;
            }
            // Braces around a single statement make no difference.
            if has_bodies && child.kind() != Kind::Block && ast::is_statement(child) {
                let block = builder.open(CodeKind::Block, 0, 0, child);
                self.code_node(builder, child);
                builder.close(block);
            } else {
                self.code_node(builder, child);
            }
            false
        });
    }

    /// `{ total }` and `{ total: total }` are the same property.
    fn field_code(&mut self, builder: &mut Builder, node: P<Node>) {
        let Some(name) = node.name() else {
            return;
        };
        let own = label(&plain_name(name));
        let at = builder.open(CodeKind::Field, own, own, node);
        self.computed_name(builder, Some(name));
        if node.kind() == Kind::ShorthandPropertyAssignment {
            let symbol = self.checker.get_shorthand_assignment_value_symbol(Some(node));
            self.symbol_code(builder, name, symbol, CodeKind::Local);
            if let Some(default) = node.as_shorthand_property_assignment().object_assignment_initializer.get() {
                self.code_node(builder, default);
            }
        } else if let Some(value) = node.initializer() {
            self.code_node(builder, value);
        }
        builder.close(at);
    }

    fn computed_name(&mut self, builder: &mut Builder, name: Option<P<Node>>) {
        if let Some(name) = name.filter(|name| name.kind() == Kind::ComputedPropertyName) {
            self.children(builder, name);
        }
    }

    /// `object.name`: which property it is depends on what declares it. The fields of two classes that methods read
    /// through `this` are the same when their names and types are. The last bit of the label tells `?.` from `.`.
    fn member_code(&mut self, builder: &mut Builder, node: P<Node>) {
        let (Some(name), Some(object)) = (node.name(), node.expression()) else {
            return;
        };
        let text = name.text();
        let own = self.property(builder, node, name).unwrap_or_else(|| label(&(2u8, text)));
        let optional = u64::from(node.question_dot_token().is_some());
        let at = builder.open(CodeKind::Member, own & !1 | optional, label(&(optional, text)), node);
        // The calls that `repeated-logic` suggests may pass it, unless it is what a call calls.
        let is_callee =
            node.parent().is_some_and(|above| above.kind() == Kind::CallExpression && above.expression() == Some(node));
        if self.code && !is_callee && !builder.is_type {
            // As the checks before it leave it.
            let ty = self.checker.get_type_at_location(node);
            let member = self.value_type(ty);
            builder.tree.members.push((u32::try_from(at).unwrap_or(u32::MAX), member));
        }
        self.code_node(builder, object);
        builder.close(at);
    }

    fn property(&mut self, builder: &Builder, access: P<Node>, name: P<Node>) -> Option<u64> {
        let text = name.text();
        let declaration = self
            .resolve_decl(name)
            .filter(|&found| found == builder.function || !ast::is_node_descendant_of(found, builder.function))?;
        if this_property_access(name).is_some() && is_instance_field_decl(declaration) {
            let field = self.checker.get_type_at_location(access);
            if let Some(ty) = self.type_name(field) {
                return Some(label(&(4u8, text, ty.qualified)));
            }
        }
        let owner = declaration.parent();
        let interface = owner.filter(|owner| owner.kind() == Kind::InterfaceDeclaration);
        if let Some(code) = interface.filter(|_| !builder.is_type).and_then(|interface| self.type_code(interface)) {
            return Some(label(&(5u8, text, code)));
        }
        if let Some(key) = self.decl_key(declaration) {
            return Some(builder.declared(&key));
        }
        // `slice` of a string and `slice` of an array. A read-only list has the same methods as a plain one.
        let owner = owner.and_then(|owner| owner.name()).filter(|name| name.kind() == Kind::Identifier);
        let owner = owner.map_or("", |name| name.text());
        Some(label(&(6u8, text, owner.strip_prefix("Readonly").unwrap_or(owner), file_name(declaration))))
    }

    fn name_code(&mut self, builder: &mut Builder, name: P<Node>) {
        let symbol = self.checker.get_symbol_at_location_exported(name);
        let role = if ast::is_declaration_name(name) { CodeKind::Binding } else { CodeKind::Local };
        self.symbol_code(builder, name, symbol, role);
    }

    /// A local goes by the order it first appears in, a project declaration outside the function by its key, a
    /// constant by its value, an import from a package by the names of both, and anything else, such as a lib global,
    /// by its text.
    fn symbol_code(&mut self, builder: &mut Builder, name: P<Node>, symbol: Option<P<Symbol>>, role: CodeKind) {
        let text = name.text();
        let import = symbol.and_then(imported);
        let loose = label(&import.as_ref().map_or(text, |(_, name)| name));
        let foreign = match (&import, text) {
            (Some(import), _) => label(&(7u8, import)),
            (None, "__dirname" | "__filename") => label(&(7u8, text, file_name(name))),
            _ => label(&(2u8, text)),
        };
        let resolved = symbol.map(|symbol| super::resolve_alias(self.checker, symbol));
        let Some((symbol, declaration)) =
            resolved.and_then(|symbol| Some((symbol, symbol.declarations().first().copied()?)))
        else {
            builder.leaf(CodeKind::Outer, foreign, loose, name);
            return;
        };
        // A type goes by its name inside its own code, a function that calls itself does not.
        let is_itself = declaration == builder.function && !builder.is_type;
        let inside = !is_itself && ast::is_node_descendant_of(declaration, builder.function);
        if inside && symbol.flags().intersects(LOCALS) {
            let known = builder.locals.iter().position(|&local| local == symbol);
            let index = known.unwrap_or(builder.locals.len());
            if known.is_none() {
                builder.locals.push(symbol);
                let local = self.local(name);
                builder.tree.locals.push(local);
            }
            builder.leaf(role, index as u64, 0, name);
            return;
        }
        if inside {
            builder.leaf(CodeKind::Outer, foreign, loose, name);
            return;
        }
        let value = match primitive_const_hash(declaration).filter(|_| !moves_regex(name, declaration)) {
            None if !builder.is_type => self.type_code(declaration),
            value => value,
        };
        let own = match (value, self.decl_key(declaration)) {
            (Some(value), _) => label(&(3u8, value)),
            (None, Some(key)) => builder.declared(&key),
            (None, None) => foreign,
        };
        let variable = ast::get_root_declaration(declaration);
        let is_variable = variable.kind() == Kind::VariableDeclaration
            && !ast::get_combined_node_flags(variable).intersects(NodeFlags::Constant);
        let kind = if symbol.flags().intersects(LOCALS) && is_local_declaration(declaration) {
            CodeKind::Captured
        } else if is_variable {
            CodeKind::State
        } else {
            CodeKind::Outer
        };
        builder.leaf(kind, own, loose, name);
    }

    /// The code of an interface or a type alias, with its name: two files that both declare
    /// `type Kind = "a" | "b"` mean the same type by it. The types it names go by their declarations: following them
    /// would make the code of types that name each other depend on which one is asked for first.
    fn type_code(&mut self, declaration: P<Node>) -> Option<u64> {
        if !matches!(declaration.kind(), Kind::InterfaceDeclaration | Kind::TypeAliasDeclaration)
            || declaration.symbol().is_none_or(|symbol| symbol.declarations().len() != 1)
        {
            return None;
        }
        if let Some(&known) = self.cache.type_codes.get(&declaration) {
            return known;
        }
        let code = self.decl_key(declaration).is_some().then(|| {
            let mut builder = Builder { is_type: true, ..Builder::new(declaration, Vec::new()) };
            // Without the modifiers: whether the type is exported does not matter.
            let at = builder.open(CodeKind::Type, 0, 0, declaration);
            self.children(&mut builder, declaration);
            builder.close(at);
            builder.tree.hash()
        });
        self.cache.type_codes.insert(declaration, code);
        code
    }

    fn local(&mut self, name: P<Node>) -> Local {
        if !self.code {
            return unknown_type();
        }
        let ty = self.checker.get_type_at_location(name);
        self.value_type(ty)
    }

    fn value_type(&mut self, ty: P<Type>) -> Local {
        if let Some(known) = self.cache.value_types.get(&ty) {
            return known.clone();
        }
        let value = self.new_value_type(ty);
        self.cache.value_types.insert(ty, value.clone());
        value
    }

    fn new_value_type(&mut self, ty: P<Type>) -> Local {
        let arms = if ty.flags().contains(TypeFlags::Union) { ty.types() } else { &[ty][..] };
        let mut kinds = BTreeSet::new();
        let (mut nullable, mut literal, mut objects) = (false, false, 0);
        for arm in arms {
            let flags = arm.flags();
            if flags.intersects(TypeFlags::Instantiable | TypeFlags::AnyOrUnknown) {
                return unknown_type();
            }
            nullable |= flags.intersects(TypeFlags::Undefined | TypeFlags::Null);
            literal |= flags.intersects(TypeFlags::StringLiteral | TypeFlags::NumberLiteral);
            let names = [
                (TypeFlags::StringLike, "string"),
                (TypeFlags::NumberLike, "number"),
                (TypeFlags::BooleanLike, "boolean"),
                (TypeFlags::BigIntLike, "bigint"),
                (TypeFlags::ESSymbolLike, "symbol"),
                (TypeFlags::Undefined, "undefined"),
                (TypeFlags::Null, "null"),
            ];
            let kind = names.iter().find(|(kind, _)| flags.intersects(*kind)).map_or("object", |&(_, name)| name);
            objects += usize::from(kind == "object");
            kinds.insert(kind);
        }
        let present = self.checker.get_non_nullable_type(ty);
        let name = self.type_name(present).map(|name| name.qualified);
        let writable = name.as_deref().map(|name| name.strip_prefix("readonly ").unwrap_or(name));
        Local {
            ty: writable.map(label),
            is_union: kinds.len() > 1 || objects > 1,
            kinds: intern(&kinds.into_iter().collect::<Vec<_>>().join(" | ")),
            nullable,
            literal,
            read_only: writable != name.as_deref(),
        }
    }
}

/// Says nothing definite, so anything may fit.
fn unknown_type() -> Local {
    Local { ty: None, kinds: "".into(), nullable: true, is_union: true, literal: false, read_only: false }
}

/// Parentheses, `x!` and `x satisfies T` leave no trace in the running program or in the type of a copy.
fn skip_erased(mut node: P<Node>) -> P<Node> {
    loop {
        let inner = match node.kind() {
            Kind::ParenthesizedExpression | Kind::SatisfiesExpression | Kind::NonNullExpression => node.expression(),
            Kind::ParenthesizedType => node.type_node(),
            _ => None,
        };
        let Some(inner) = inner else {
            return node;
        };
        // `(user?.address).city` fails without a user, and `user?.address.city` does not.
        let ends_chain = || {
            let (mut below, mut above) = (node, node.parent());
            while let Some(erased) =
                above.filter(|above| matches!(above.kind(), Kind::ParenthesizedExpression | Kind::NonNullExpression))
            {
                (below, above) = (erased, erased.parent());
            }
            above.is_some_and(|above| {
                matches!(
                    above.kind(),
                    Kind::PropertyAccessExpression | Kind::ElementAccessExpression | Kind::CallExpression
                ) && above.expression() == Some(below)
            })
        };
        if node.kind() == Kind::ParenthesizedExpression
            && inner.flags().contains(NodeFlags::OptionalChain)
            && ends_chain()
        {
            return node;
        }
        node = inner;
    }
}

/// The text of a string literal itself, not of a constant or an assertion around it.
fn string_literal(node: P<Node>) -> Option<&'static str> {
    matches!(node.kind(), Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral).then(|| node.text())
}

fn file_name(node: P<Node>) -> &'static str {
    ast::get_source_file_of_node(node).map_or("", |file| file.get().file_name())
}

/// Whether a string names a module: in `import("./a")`, `require("./a")` or the type `import("./a")`.
fn is_module_path(literal: P<Node>) -> bool {
    let Some(parent) = literal.parent() else {
        return false;
    };
    match parent.kind() {
        Kind::CallExpression => parent.expression().is_some_and(|callee| {
            callee.kind() == Kind::ImportKeyword || callee.kind() == Kind::Identifier && callee.text() == "require"
        }),
        Kind::LiteralType => parent.parent().is_some_and(|outer| outer.kind() == Kind::ImportType),
        _ => false,
    }
}

/// A module by its path, which for a relative one depends on the file that names it.
fn module_path(node: P<Node>, specifier: &str) -> String {
    if !specifier.starts_with('.') {
        return specifier.strip_prefix("node:").unwrap_or(specifier).to_owned();
    }
    let dir = tspath::get_directory_path(file_name(node));
    tspath::normalize_path(&tspath::combine_paths(&dir, &[specifier]))
}

/// The module and the exported name behind an imported name.
fn imported(symbol: P<Symbol>) -> Option<(String, &'static str)> {
    let &import = symbol.declarations().first()?;
    let name = match import.kind() {
        Kind::ImportSpecifier => import.property_name_or_name()?.text(),
        Kind::ImportClause => "default",
        Kind::NamespaceImport => "*",
        // `import yaml = require("yaml")`.
        Kind::ImportEqualsDeclaration => {
            let reference = import.as_import_equals_declaration().module_reference;
            // And not `import Position = editor.Position`.
            let reference = Some(reference).filter(|node| node.kind() == Kind::ExternalModuleReference)?;
            let specifier = string_literal(reference.expression()?)?;
            return Some((module_path(import, specifier), "="));
        }
        _ => return None,
    };
    let declaration = ast::find_ancestor(import, |node| node.kind() == Kind::ImportDeclaration)?;
    let specifier = string_literal(declaration.as_import_declaration().module_specifier)?;
    Some((module_path(import, specifier), name))
}

/// The name of a property, unless it is computed.
fn plain_name(name: P<Node>) -> Option<&'static str> {
    (name.kind() != Kind::ComputedPropertyName).then(|| key_name(name))
}

/// The text that JSX shows: line breaks and the spaces around them do not count, other spaces do.
fn jsx_text(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let last = lines.len().saturating_sub(1);
    let shown = lines.iter().enumerate().map(|(at, line)| {
        let line = if at == 0 { line } else { line.trim_start() };
        if at == last { line } else { line.trim_end() }
    });
    shown.filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
}

/// How a variable is declared. `let` and `const` do the same in code that compiles.
fn declared_with(declaration: P<Node>) -> u64 {
    let flags = ast::get_combined_node_flags(declaration);
    if flags.contains(NodeFlags::Using) {
        if flags.contains(NodeFlags::AwaitUsing) { AWAIT_USING } else { USING }
    } else {
        u64::from(!flags.intersects(NodeFlags::Let | NodeFlags::Const))
    }
}

/// The statement of a variable that is declared first in it.
fn statement_of(declaration: P<Node>) -> Option<P<Node>> {
    let list = declaration.parent().filter(|list| list.kind() == Kind::VariableDeclarationList)?;
    let first = list.as_variable_declaration_list().declarations.nodes().first().copied();
    list.parent().filter(|statement| statement.kind() == Kind::VariableStatement && first == Some(declaration))
}

/// Whether a child only says what kind of node its parent is.
fn is_mark(node: P<Node>) -> bool {
    let kind = node.kind();
    (ast::is_punctuation_kind(kind) || ast::is_keyword_kind(kind))
        && !ast::is_type_node(node)
        && !matches!(
            kind,
            Kind::ThisKeyword
                | Kind::SuperKeyword
                | Kind::NullKeyword
                | Kind::TrueKeyword
                | Kind::FalseKeyword
                | Kind::ImportKeyword
        )
}

/// Whether only the function around it can name what `declaration` declares.
fn is_local_declaration(declaration: P<Node>) -> bool {
    declaration.kind() == Kind::TypeParameter || ast::get_containing_function(declaration).is_some()
}

fn label(value: &(impl Hash + ?Sized)) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

struct Builder {
    function: P<Node>,
    tree: CodeTree,
    locals: Vec<P<Symbol>>,
    /// The tree is of a type declaration.
    is_type: bool,
    /// The function itself, which may call itself.
    own: Option<SymbolKey>,
}

impl Builder {
    fn new(function: P<Node>, locals: Vec<P<Symbol>>) -> Self {
        Self { function, tree: CodeTree::default(), locals, is_type: false, own: None }
    }

    /// The label of something that the project declares. Two functions that call themselves do the same.
    fn declared(&self, key: &SymbolKey) -> u64 {
        if self.own.as_ref() == Some(key) { ITSELF } else { label(&(1u8, key)) }
    }

    /// Moves the end of an open node to that of another.
    fn ends_at(&mut self, at: usize, node: P<Node>) {
        if let Some(open) = self.tree.nodes.get_mut(at) {
            open.stop = node_end(node);
        }
    }

    fn open(&mut self, kind: CodeKind, label: u64, loose: u64, node: P<Node>) -> usize {
        let start = ast::get_source_file_of_node(node).map_or(0, |file| token_pos_in(file, node));
        self.tree.nodes.push(CodeNode { kind, label, shape: loose, end: 0, start, stop: node_end(node) });
        self.tree.nodes.len() - 1
    }

    fn close(&mut self, at: usize) {
        self.tree.close(at);
    }

    fn leaf(&mut self, kind: CodeKind, label: u64, loose: u64, node: P<Node>) {
        let at = self.open(kind, label, loose, node);
        self.close(at);
    }
}

fn this_property_access(name: P<Node>) -> Option<P<Node>> {
    name.parent().filter(|&parent| {
        parent.kind() == Kind::PropertyAccessExpression
            && parent.name() == Some(name)
            && parent.expression().is_some_and(|obj| ast::skip_parentheses(obj).kind() == Kind::ThisKeyword)
    })
}

fn is_instance_field_decl(declaration: P<Node>) -> bool {
    match declaration.kind() {
        Kind::PropertyDeclaration => !ast::is_static(declaration),
        Kind::Parameter => declaration.parent().is_some_and(|parent| {
            parent.kind() == Kind::Constructor && ast::is_parameter_property_declaration(declaration, parent)
        }),
        _ => false,
    }
}

/// Whether the regular expression remembers where this use of it stopped: `/a/g` in `pattern.exec(text)`.
fn moves_regex(name: P<Node>, declaration: P<Node>) -> bool {
    let access = name.parent().filter(|parent| parent.kind() == Kind::PropertyAccessExpression);
    let is_moved = access.and_then(|access| access.name()).is_some_and(|name| matches!(name.text(), "exec" | "test"));
    let regex = declaration.initializer().filter(|value| value.kind() == Kind::RegularExpressionLiteral);
    let flags = regex.and_then(|regex| source_text(regex).rsplit('/').next());
    is_moved && flags.is_some_and(|flags| flags.contains(['g', 'y']))
}

fn primitive_const_hash(declaration: P<Node>) -> Option<u64> {
    if declaration.kind() != Kind::VariableDeclaration
        || !ast::get_combined_node_flags(declaration).contains(NodeFlags::Const)
    {
        return None;
    }
    let list = declaration.parent().filter(|parent| parent.kind() == Kind::VariableDeclarationList)?;
    let stmt = list.parent().filter(|parent| parent.kind() == Kind::VariableStatement)?;
    if !stmt.parent().is_some_and(|scope| scope.kind() == Kind::SourceFile) {
        return None;
    }
    let init = declaration.initializer()?;
    let mut hasher = DefaultHasher::new();
    try_hash_primitive_const(&mut hasher, init, 0).then(|| hasher.finish())
}

fn try_hash_primitive_const(hasher: &mut DefaultHasher, node: P<Node>, depth: u32) -> bool {
    if depth > MAX_CONST_DEPTH {
        return false;
    }
    let node = ast::skip_parentheses(node);
    if let Some(lit) = literal(node) {
        (0u8, lit).hash(hasher);
        return true;
    }
    match node.kind() {
        Kind::RegularExpressionLiteral => {
            (1u8, source_text(node)).hash(hasher);
            true
        }
        Kind::Identifier if node.text() == "undefined" => {
            2u8.hash(hasher);
            true
        }
        Kind::AsExpression => {
            node.type_node().is_some_and(is_const_type_reference)
                && node.expression().is_some_and(|expr| try_hash_primitive_const(hasher, expr, depth + 1))
        }
        Kind::PrefixUnaryExpression => {
            let data = node.as_prefix_unary_expression();
            if !matches!(data.operator, Kind::PlusToken | Kind::MinusToken | Kind::TildeToken | Kind::ExclamationToken)
            {
                return false;
            }
            (3u8, data.operator).hash(hasher);
            try_hash_primitive_const(hasher, data.operand, depth + 1)
        }
        Kind::BinaryExpression => {
            let data = node.as_binary_expression();
            let op = data.operator_token.kind();
            if ast::is_assignment_operator(op) || op == Kind::CommaToken {
                return false;
            }
            (4u8, op).hash(hasher);
            try_hash_primitive_const(hasher, data.left, depth + 1)
                && try_hash_primitive_const(hasher, data.right.get(), depth + 1)
        }
        _ => false,
    }
}

fn is_generator(function: P<Node>) -> bool {
    ast::get_function_flags(Some(function)).contains(FunctionFlags::Generator)
}

/// `Card` for the function in `const Card = memo(() => ...)`.
fn wrapped_name(function: P<Node>) -> Option<&'static str> {
    let (mut parent, _) = super::ascend_parens(function)?;
    while parent.kind() == Kind::CallExpression {
        (parent, _) = super::ascend_parens(parent)?;
    }
    let name = if parent.kind() == Kind::VariableDeclaration { parent.name() } else { None };
    name.filter(|name| name.kind() == Kind::Identifier).map(|name| name.text())
}

/// The number of nodes in the parameters and the body, up to `limit`.
fn body_size(function: P<Node>, body: P<Node>, limit: u32) -> u32 {
    let predicate = function.type_node().filter(|node| node.kind() == Kind::TypePredicate);
    let mut count = 0;
    for part in function.parameters().iter().copied().chain(predicate).chain([body]) {
        count_nodes_capped(part, limit, &mut count);
    }
    count
}

fn count_nodes_capped(node: P<Node>, limit: u32, count: &mut u32) {
    if node.kind() == Kind::SatisfiesExpression
        && let Some(inner) = node.expression()
    {
        count_nodes_capped(inner, limit, count);
        return;
    }
    *count += 1;
    if *count >= limit {
        return;
    }
    let skip_type = (node.kind() == Kind::VariableDeclaration).then(|| node.type_node()).flatten();
    node.for_each_child(&mut |child| {
        if Some(child) != skip_type {
            count_nodes_capped(child, limit, count);
        }
        *count >= limit
    });
}
