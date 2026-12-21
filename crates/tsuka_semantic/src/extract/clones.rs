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
        node.for_each_child(&mut |child| {
            self.hash(shape, child);
            false
        });
        // Delimit child lists so `f(g(a), b)` and `f(g(a, b))` do not produce the same stream.
        0u8.hash(&mut shape.hasher);
    }

    /// A local is hashed by the order it first appears in, a project declaration outside the function by its
    /// key, and anything else, such as a property of an object literal or a lib global, by its text.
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
                if let Some(init) = primitive_const_initializer(declaration) {
                    3u8.hash(&mut shape.hasher);
                    hash_primitive_const(&mut shape.hasher, init);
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

fn primitive_const_initializer(declaration: P<Node>) -> Option<P<Node>> {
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
    is_primitive_const(init, 0).then_some(init)
}

fn is_const_type_reference(node: P<Node>) -> bool {
    if node.kind() != Kind::TypeReference || !node.type_arguments().is_empty() {
        return false;
    }
    let name = node.as_type_reference_node().type_name;
    name.kind() == Kind::Identifier && name.text() == "const"
}

fn is_primitive_const(node: P<Node>, depth: u32) -> bool {
    if depth > MAX_CONST_DEPTH {
        return false;
    }
    let node = ast::skip_parentheses(node);
    if literal(node).is_some() {
        return true;
    }
    match node.kind() {
        Kind::RegularExpressionLiteral => true,
        Kind::Identifier => node.text() == "undefined",
        Kind::AsExpression => {
            node.type_node().is_some_and(is_const_type_reference)
                && node.expression().is_some_and(|expr| is_primitive_const(expr, depth + 1))
        }
        Kind::PrefixUnaryExpression => {
            let data = node.as_prefix_unary_expression();
            matches!(data.operator, Kind::PlusToken | Kind::MinusToken | Kind::TildeToken | Kind::ExclamationToken)
                && is_primitive_const(data.operand, depth + 1)
        }
        Kind::BinaryExpression => {
            let data = node.as_binary_expression();
            !ast::is_assignment_operator(data.operator_token.kind())
                && data.operator_token.kind() != Kind::CommaToken
                && is_primitive_const(data.left, depth + 1)
                && is_primitive_const(data.right.get(), depth + 1)
        }
        _ => false,
    }
}

fn unwrap_const_wrappers(mut node: P<Node>) -> P<Node> {
    loop {
        node = ast::skip_parentheses(node);
        if node.kind() == Kind::AsExpression
            && node.type_node().is_some_and(is_const_type_reference)
            && let Some(expr) = node.expression()
        {
            node = expr;
            continue;
        }
        return node;
    }
}

fn hash_primitive_const(hasher: &mut DefaultHasher, node: P<Node>) {
    let node = unwrap_const_wrappers(node);
    if let Some(lit) = literal(node) {
        0u8.hash(hasher);
        lit.hash(hasher);
        return;
    }
    match node.kind() {
        Kind::RegularExpressionLiteral => {
            1u8.hash(hasher);
            source_text(node).hash(hasher);
        }
        Kind::Identifier => 2u8.hash(hasher),
        Kind::PrefixUnaryExpression => {
            let data = node.as_prefix_unary_expression();
            3u8.hash(hasher);
            data.operator.hash(hasher);
            hash_primitive_const(hasher, data.operand);
        }
        Kind::BinaryExpression => {
            let data = node.as_binary_expression();
            4u8.hash(hasher);
            data.operator_token.kind().hash(hasher);
            hash_primitive_const(hasher, data.left);
            hash_primitive_const(hasher, data.right.get());
        }
        _ => {}
    }
}

fn count_nodes_capped(node: P<Node>, limit: u32, count: &mut u32) {
    *count += 1;
    if *count >= limit {
        return;
    }
    node.for_each_child(&mut |child| {
        count_nodes_capped(child, limit, count);
        *count >= limit
    });
}

struct Shape {
    function: P<Node>,
    hasher: DefaultHasher,
    locals: Vec<P<Symbol>>,
}
