use std::hash::{DefaultHasher, Hash, Hasher};

use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_core::P;

use super::{Extractor, literal, source_text};
use crate::facts::BodyShape;

/// Symbols that a function body declares and that renaming leaves the same.
const LOCALS: SymbolFlags = SymbolFlags::Variable.union(SymbolFlags::Function).union(SymbolFlags::Class);

/// Smaller bodies match by chance or are too short to be worth sharing.
const MIN_BODY_SIZE: u32 = 40;
/// Class and object-literal methods have slightly more boilerplate than standalone functions.
const MIN_METHOD_BODY_SIZE: u32 = 45;
/// Recursion limit when checking and hashing compile-time primitive constant initializers.
const MAX_CONST_DEPTH: u32 = 16;

impl Extractor<'_> {
    /// Hashes a function's parameters and body. An expression body counts as a block that returns it, so an arrow
    /// function and a function declaration with the same logic match. Type guards (`x is Foo`) also hash their
    /// predicate target type so two branded guards with identical runtime checks never collide.
    pub(super) fn body_shape(&mut self, declaration: P<Node>, function: P<Node>) {
        let Some(body) = function.body() else {
            return;
        };
        let is_method = declaration.kind() == Kind::MethodDeclaration;
        let min_size = if is_method { MIN_METHOD_BODY_SIZE } else { MIN_BODY_SIZE };
        let predicate = function.type_node().filter(|node| node.kind() == Kind::TypePredicate);
        let predicate_target = predicate.and_then(|node| node.as_type_predicate_node().type_());
        let mut count = 0u32;
        for &param in function.parameters() {
            count_nodes_capped(param, min_size, &mut count);
            if count >= min_size {
                break;
            }
        }
        if count < min_size
            && let Some(target) = predicate_target
        {
            count_nodes_capped(target, min_size, &mut count);
        }
        if count < min_size {
            count_nodes_capped(body, min_size, &mut count);
        }
        if count < min_size {
            return;
        }
        let Some(key) = self.decl_key(declaration) else {
            return;
        };
        let mut shape = Shape { function, hasher: DefaultHasher::new(), locals: Vec::new() };
        for &param in function.parameters() {
            self.hash(&mut shape, param);
        }
        if predicate.is_some() {
            Kind::TypePredicate.hash(&mut shape.hasher);
            if let Some(target) = predicate_target {
                self.hash(&mut shape, target);
            }
        }
        if body.kind() == Kind::Block {
            self.hash(&mut shape, body);
        } else {
            Kind::Block.hash(&mut shape.hasher);
            Kind::ReturnStatement.hash(&mut shape.hasher);
            self.hash(&mut shape, body);
        }
        let exported = !is_method
            && (ast::has_syntactic_modifier(declaration, ModifierFlags::Export)
                || declaration.parent().and_then(|list| list.parent()).is_some_and(|stmt| {
                    stmt.kind() == Kind::VariableStatement && ast::has_syntactic_modifier(stmt, ModifierFlags::Export)
                }));
        self.facts.bodies.push(BodyShape {
            key,
            at: self.name_loc(declaration),
            hash: shape.hasher.finish(),
            is_method,
            exported,
        });
    }

    fn hash(&mut self, shape: &mut Shape, node: P<Node>) {
        if let Some(only) = unwrap_control_flow_block(node) {
            self.hash(shape, only);
            return;
        }
        if node.kind() == Kind::SatisfiesExpression
            && let Some(inner) = node.expression()
        {
            self.hash(shape, inner);
            return;
        }
        node.kind().hash(&mut shape.hasher);
        match node.kind() {
            Kind::Identifier | Kind::PrivateIdentifier => self.hash_name(shape, node),
            Kind::PrefixUnaryExpression => node.as_prefix_unary_expression().operator.hash(&mut shape.hasher),
            Kind::PostfixUnaryExpression => node.as_postfix_unary_expression().operator.hash(&mut shape.hasher),
            Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::NumericLiteral
            | Kind::BigIntLiteral
            | Kind::RegularExpressionLiteral
            | Kind::TemplateHead
            | Kind::TemplateMiddle
            | Kind::TemplateTail => source_text(node).hash(&mut shape.hasher),
            // By words, so that reflowing the text does not tell two copies apart.
            Kind::JsxText => {
                for word in node.as_jsx_text().text().split_whitespace() {
                    word.hash(&mut shape.hasher);
                }
            }
            _ => {}
        }
        let skip_type = (node.kind() == Kind::VariableDeclaration).then(|| node.type_node()).flatten();
        node.for_each_child(&mut |child| {
            if Some(child) != skip_type {
                self.hash(shape, child);
            }
            false
        });
        // Delimit child lists so `f(g(a), b)` and `f(g(a, b))` do not produce the same stream.
        0u8.hash(&mut shape.hasher);
    }

    /// A local is hashed by the order it first appears in, a project declaration outside the function by its
    /// key (except `this.<field>` instance properties, which are normalized by name and qualified field type),
    /// and anything else, such as a property of an object literal or a lib global, by its text.
    fn hash_name(&mut self, shape: &mut Shape, name: P<Node>) {
        if let Some(symbol) = self.resolve(name)
            && let Some(&declaration) = symbol.declarations().first()
        {
            let declared_inside = ast::is_node_descendant_of(declaration, shape.function);
            if declared_inside && symbol.flags().intersects(LOCALS) {
                let index = if let Some(index) = shape.locals.iter().position(|&local| local == symbol) {
                    index
                } else {
                    shape.locals.push(symbol);
                    shape.locals.len() - 1
                };
                0u8.hash(&mut shape.hasher);
                index.hash(&mut shape.hasher);
                return;
            }
            if !declared_inside {
                if let Some(access) = this_property_access(name)
                    && is_instance_field_decl(declaration)
                {
                    let field_ty = self.checker.get_type_at_location(access);
                    if let Some(tn) = self.type_name(field_ty) {
                        (4u8, name.text(), tn.qualified).hash(&mut shape.hasher);
                        return;
                    }
                }
                if let Some(hash) = primitive_const_hash(declaration) {
                    (3u8, hash).hash(&mut shape.hasher);
                    return;
                }
                if let Some(key) = self.decl_key(declaration) {
                    1u8.hash(&mut shape.hasher);
                    key.hash(&mut shape.hasher);
                    return;
                }
            }
        }
        2u8.hash(&mut shape.hasher);
        name.text().hash(&mut shape.hasher);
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

fn unwrap_control_flow_block(node: P<Node>) -> Option<P<Node>> {
    if node.kind() != Kind::Block {
        return None;
    }
    let parent = node.parent()?;
    if !matches!(
        parent.kind(),
        Kind::IfStatement
            | Kind::ForStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::WhileStatement
            | Kind::DoStatement
    ) {
        return None;
    }
    let &[only] = node.statements() else {
        return None;
    };
    (!is_lexical_declaration(only)).then_some(only)
}

fn is_lexical_declaration(statement: P<Node>) -> bool {
    match statement.kind() {
        Kind::ClassDeclaration | Kind::FunctionDeclaration => true,
        Kind::VariableStatement => {
            let list = statement.as_variable_statement().declaration_list.get();
            list.flags().intersects(NodeFlags::Let | NodeFlags::Constant)
        }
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

fn is_const_type_reference(node: P<Node>) -> bool {
    if node.kind() != Kind::TypeReference || !node.type_arguments().is_empty() {
        return false;
    }
    let name = node.as_type_reference_node().type_name;
    name.kind() == Kind::Identifier && name.text() == "const"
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

struct Shape {
    function: P<Node>,
    hasher: DefaultHasher,
    locals: Vec<P<Symbol>>,
}
