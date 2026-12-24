//! The code of a function as a tree with its names resolved.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use tsrs_ast::{self as ast, FunctionFlags, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::types::TypeFlags;
use tsrs_core::P;

use super::{Extractor, intern, is_const_type_reference, key_name, literal, node_end, source_text, token_pos_in};
use crate::code::{CodeKind, CodeNode, CodeTree, Local};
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
        let mut builder = Builder::new(function, Vec::new());
        self.function_code(&mut builder, function, 0);
        let returns = if self.returns_anything(body) { self.declared_result(function, &builder) } else { None };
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
            returns,
            callee: if is_method { Callee::Method } else { Callee::Function },
            exported,
            nested: ast::get_containing_function(declaration).is_some(),
            deprecated: ast::is_deprecated_declaration(declaration),
            is_async: super::is_async_fn(function),
            is_generator: is_generator(function),
            tree: self.code.then_some(builder.tree),
        });
    }

    /// The code of the declared return type, unless it is a type guard, which the tree of the function holds.
    fn declared_result(&mut self, function: P<Node>, builder: &Builder) -> Option<u64> {
        let annotation = function.type_node().filter(|node| node.kind() != Kind::TypePredicate)?;
        let mut own = Builder::new(function, builder.locals.clone());
        self.code_node(&mut own, annotation);
        Some(own.tree.hash())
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

    /// Records the tree of a function that code cannot call by a name: a route handler or another callback, or the
    /// value of a class field.
    pub(super) fn unnamed_shape(&mut self, function: P<Node>) {
        let Some(body) = function.body() else {
            return;
        };
        if body_size(function, body, MIN_BODY_SIZE) < MIN_BODY_SIZE {
            return;
        }
        let field = super::ascend_parens(function)
            .map(|(parent, _)| parent)
            .filter(|parent| parent.kind() == Kind::PropertyDeclaration);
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
        self.facts.bodies.push(BodyShape {
            key,
            at,
            hash: None,
            returns: None,
            callee: Callee::Unnamed,
            exported: false,
            nested: false,
            deprecated: false,
            is_async: super::is_async_fn(function),
            is_generator: is_generator(function),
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
        if kind == Kind::ImportType
            && let Some(name) = node.as_import_type_node().qualifier
        {
            // The path of the module depends on the file that names it.
            let at = builder.open(CodeKind::Type, label(&kind), 0, node);
            self.code_node(builder, name);
            for &argument in node.type_arguments() {
                self.code_node(builder, argument);
            }
            builder.close(at);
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
            // By words, so that reflowing the text does not tell two copies apart.
            Kind::JsxText => {
                let words: Vec<_> = node.as_jsx_text().text().split_whitespace().collect();
                if !words.is_empty() {
                    builder.leaf(CodeKind::Literal, label(&words), label(&kind), node);
                }
            }
            Kind::JsxClosingElement | Kind::JsxClosingFragment | Kind::EmptyStatement => {}
            Kind::VariableStatement => {
                self.code_node(builder, node.as_variable_statement().declaration_list);
            }
            Kind::VariableDeclarationList | Kind::ExpressionStatement | Kind::JsxExpression | Kind::CaseBlock => {
                self.children(builder, node);
            }
            Kind::VariableDeclaration => {
                let at = builder.open(CodeKind::Let, 0, 0, node);
                for part in node.name().into_iter().chain(node.initializer()) {
                    self.code_node(builder, part);
                }
                builder.close(at);
            }
            Kind::FunctionDeclaration | Kind::FunctionExpression => {
                self.function_code(builder, node, 1);
            }
            Kind::ArrowFunction => self.function_code(builder, node, 2),
            Kind::MethodDeclaration | Kind::GetAccessor | Kind::SetAccessor => {
                let name = node.name().map_or("", key_name);
                let at = builder.open(CodeKind::Field, label(&(kind, name)), label(&(kind, name)), node);
                self.function_code(builder, node, 3);
                builder.close(at);
            }
            Kind::PropertyAssignment | Kind::ShorthandPropertyAssignment => self.field_code(builder, node),
            Kind::BindingElement => {
                // `{ name }` and `{ title }` read different properties, whatever the locals are called.
                let in_object = node.parent().is_some_and(|parent| parent.kind() == Kind::ObjectBindingPattern);
                let property = in_object.then(|| node.property_name_or_name().map_or("", key_name));
                let own = label(&(property, node.as_binding_element().dot_dot_dot_token().is_some()));
                let at = builder.open(CodeKind::Field, own, own, node);
                for part in node.name().into_iter().chain(node.initializer()) {
                    self.code_node(builder, part);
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
        node.for_each_child(&mut |child| {
            if is_mark(child) {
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
        let computed = name.kind() == Kind::ComputedPropertyName;
        let own = if computed { label(&name.kind()) } else { label(&key_name(name)) };
        let at = builder.open(CodeKind::Field, own, own, node);
        if computed {
            self.children(builder, name);
        }
        if node.kind() == Kind::ShorthandPropertyAssignment {
            let symbol = self.checker.get_shorthand_assignment_value_symbol(Some(node));
            let symbol = symbol.map(|symbol| super::resolve_alias(self.checker, symbol));
            self.symbol_code(builder, name, symbol, CodeKind::Local);
        } else if let Some(value) = node.initializer() {
            self.code_node(builder, value);
        }
        builder.close(at);
    }

    /// `object.name`: which property it is depends on what declares it. The fields of two classes that methods read
    /// through `this` are the same when their names and types are.
    fn member_code(&mut self, builder: &mut Builder, node: P<Node>) {
        let (Some(name), Some(object)) = (node.name(), node.expression()) else {
            return;
        };
        let optional = node.question_dot_token().is_some();
        let text = name.text();
        let declaration = self.resolve_decl(name).filter(|&found| !ast::is_node_descendant_of(found, builder.function));
        let own = declaration.and_then(|declaration| {
            if this_property_access(name).is_some() && is_instance_field_decl(declaration) {
                let field = self.checker.get_type_at_location(node);
                if let Some(ty) = self.type_name(field) {
                    return Some(label(&(4u8, optional, text, ty.qualified)));
                }
            }
            let owner = declaration.parent().filter(|owner| owner.kind() == Kind::InterfaceDeclaration);
            if let Some(owner) = owner.and_then(|owner| self.type_code(owner)) {
                return Some(label(&(5u8, optional, text, owner)));
            }
            Some(label(&(1u8, optional, self.decl_key(declaration)?)))
        });
        let own = own.unwrap_or_else(|| label(&(2u8, optional, text)));
        let at = builder.open(CodeKind::Member, own, label(&(optional, text)), node);
        self.code_node(builder, object);
        builder.close(at);
    }

    fn name_code(&mut self, builder: &mut Builder, name: P<Node>) {
        let symbol = self.resolve(name);
        let role = if ast::is_declaration_name(name) { CodeKind::Binding } else { CodeKind::Local };
        self.symbol_code(builder, name, symbol, role);
    }

    /// A local goes by the order it first appears in, a project declaration outside the function by its key, a
    /// constant by its value, and anything else, such as a lib global, by its text.
    fn symbol_code(&mut self, builder: &mut Builder, name: P<Node>, symbol: Option<P<Symbol>>, role: CodeKind) {
        let text = name.text();
        let loose = label(&text);
        let Some((symbol, declaration)) =
            symbol.and_then(|symbol| Some((symbol, symbol.declarations().first().copied()?)))
        else {
            builder.leaf(CodeKind::Outer, label(&(2u8, text)), loose, name);
            return;
        };
        let inside = ast::is_node_descendant_of(declaration, builder.function);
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
        let key: Option<SymbolKey> = if inside { None } else { self.decl_key(declaration) };
        let captured = !inside && symbol.flags().intersects(LOCALS) && is_local_declaration(declaration);
        let value = match primitive_const_hash(declaration).filter(|_| !inside) {
            None if !inside && !builder.is_type => self.type_code(declaration),
            value => value,
        };
        let own = match (value, key) {
            (Some(value), _) => label(&(3u8, value)),
            (None, Some(key)) => label(&(1u8, key)),
            (None, None) => label(&(2u8, text)),
        };
        builder.leaf(if captured { CodeKind::Captured } else { CodeKind::Outer }, own, loose, name);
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
            return Local { primitives: None, nullable: false };
        }
        let ty = self.checker.get_type_at_location(name);
        let arms = if ty.flags().contains(TypeFlags::Union) { ty.types() } else { &[ty][..] };
        let mut primitives = BTreeSet::new();
        let mut nullable = false;
        for arm in arms {
            let flags = arm.flags();
            nullable |= flags.intersects(TypeFlags::Undefined | TypeFlags::Null);
            if flags.intersects(TypeFlags::Instantiable | TypeFlags::AnyOrUnknown) {
                return Local { primitives: None, nullable: true };
            }
            let names = [
                (TypeFlags::StringLike, "string"),
                (TypeFlags::NumberLike, "number"),
                (TypeFlags::BooleanLike, "boolean"),
                (TypeFlags::BigIntLike, "bigint"),
                (TypeFlags::ESSymbolLike, "symbol"),
                (TypeFlags::Object | TypeFlags::Intersection, ""),
            ];
            primitives.extend(names.iter().filter(|(kind, _)| flags.intersects(*kind)).map(|&(_, name)| name));
        }
        Local { primitives: Some(intern(&primitives.into_iter().collect::<Vec<_>>().join(" | "))), nullable }
    }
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
        node = inner;
    }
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
}

impl Builder {
    fn new(function: P<Node>, locals: Vec<P<Symbol>>) -> Self {
        Self { function, tree: CodeTree::default(), locals, is_type: false }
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
