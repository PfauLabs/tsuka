use tsrs_ast::{self as ast, CheckFlags, FunctionFlags, Kind, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::{ObjectFlags, SignatureKind, TypeFlags, TypeFormatFlags};
use tsrs_core::P;

use super::{
    Extractor, callee_function, declared_in_libs, is_equality, is_statement_list, source_text, string_literal,
};
use crate::facts::{
    Instantiation, NullCleanup, NullCleanupKind, Returns, SymbolKey, TypeName, TypeParam, TypeReplacement,
};

impl Extractor<'_> {
    /// Whether a parameter is optional or explicitly annotated with a type that admits `null` or `undefined`.
    /// Named aliases such as `ReactNode` or `JsonValue` are left out: callers cannot strip `null` from them.
    pub(super) fn nullable_param(&mut self, param: P<Node>) -> bool {
        let checker = &mut *self.checker;
        *self.cache.nullable_param.entry(param).or_insert_with(|| {
            if param.as_parameter_declaration().question_token().is_some() {
                return true;
            }
            let Some(annotation) = param.type_node().filter(|&annotation| explicit_nullish_annotation(annotation))
            else {
                return false;
            };
            let declared = checker.get_type_from_type_node_exported(annotation);
            admits_nullish(declared)
        })
    }

    /// Whether an expression may give `null` or `undefined`, by its type or by a value the type hides: an element
    /// access or a read through an index signature (including through a local variable), an optional chain, or an
    /// `as` assertion that drops `null`.
    pub(super) fn may_be_nullish(&mut self, expression: P<Node>) -> bool {
        self.expr_may_be_nullish(expression, TypeFlags::Nullable, 0)
    }

    /// Whether an expression may give `undefined` at run time (triggering a parameter default).
    pub(super) fn may_be_undefined(&mut self, expression: P<Node>) -> bool {
        self.expr_may_be_nullish(expression, TypeFlags::Undefined, 0)
    }

    fn expr_may_be_nullish(&mut self, expression: P<Node>, nullish: TypeFlags, depth: u32) -> bool {
        let value = self.checker.get_type_at_location(expression);
        type_may_be_nullish(value, nullish) || self.hidden_nullish(expression, nullish, depth)
    }

    /// Nullishness hidden from the static type (e.g. unchecked index access without `noUncheckedIndexedAccess`,
    /// or `as` assertions), following local variable initializers up to 2 hops without overriding control-flow
    /// narrowing of types that already declared `null`/`undefined`.
    fn hidden_nullish(&mut self, expression: P<Node>, nullish: TypeFlags, depth: u32) -> bool {
        let expression = ast::skip_parentheses(expression);
        if ast::is_optional_chain(expression) {
            return true;
        }
        match expression.kind() {
            Kind::ElementAccessExpression => true,
            // A name that resolves to no property, or to a synthetic index-signature symbol, is read through an
            // index signature (`record.key` / `groups.foo`), which may be `undefined` when `noUncheckedIndexedAccess`
            // is off.
            Kind::PropertyAccessExpression if !self.no_unchecked_indexed_access => {
                expression.name().is_some_and(|name| {
                    self.checker
                        .get_symbol_at_location_exported(name)
                        .is_none_or(|sym| sym.check_flags().contains(CheckFlags::IndexSymbol))
                })
            }
            Kind::Identifier if depth < 2 => {
                let Some(&declaration) = self
                    .checker
                    .get_symbol_at_location_exported(expression)
                    .and_then(|symbol| symbol.declarations().first())
                else {
                    return false;
                };
                if ast::get_containing_function(declaration) != ast::get_containing_function(expression) {
                    return false;
                }
                // `const [row] = await db.select()...` on an array (not a tuple) may be `undefined` when
                // `noUncheckedIndexedAccess` is off.
                if declaration.kind() == Kind::BindingElement
                    && declaration.initializer().is_none()
                    && let Some(pattern) =
                        declaration.parent().filter(|parent| parent.kind() == Kind::ArrayBindingPattern)
                {
                    let container = self.checker.get_type_at_location(pattern);
                    return !container.is_tuple_type();
                }
                if declaration.kind() != Kind::VariableDeclaration {
                    return false;
                }
                let Some(init) = declaration.initializer() else {
                    return false;
                };
                // Only inspect the initializer for hidden nullishness; if the initializer's own type was already
                // nullable, TS control-flow narrowing proved it non-nullish at `expression`.
                self.hidden_nullish(init, nullish, depth + 1)
            }
            Kind::BinaryExpression => {
                let data = expression.as_binary_expression();
                match data.operator_token.kind() {
                    // Both `null` and `undefined` are nullish and falsy, so `left ?? right` and `left || right`
                    // never evaluate to a nullish value from `left` — only `right` can produce one.
                    Kind::QuestionQuestionToken | Kind::BarBarToken => {
                        self.expr_may_be_nullish(data.right.get(), nullish, depth)
                    }
                    Kind::AmpersandAmpersandToken => {
                        self.expr_may_be_nullish(data.left, nullish, depth)
                            || self.expr_may_be_nullish(data.right.get(), nullish, depth)
                    }
                    _ => false,
                }
            }
            Kind::ConditionalExpression => {
                let data = expression.as_conditional_expression();
                self.expr_may_be_nullish(data.when_true, nullish, depth)
                    || self.expr_may_be_nullish(data.when_false, nullish, depth)
            }
            Kind::AsExpression | Kind::TypeAssertionExpression => {
                expression.expression().is_some_and(|operand| self.expr_may_be_nullish(operand, nullish, depth))
            }
            Kind::AwaitExpression => {
                expression.expression().is_some_and(|operand| self.hidden_nullish(operand, nullish, depth))
            }
            _ => false,
        }
    }

    /// The declared return type, if it explicitly writes `null` or `undefined` in a union (directly for sync
    /// functions, or inside `Promise<...>` for `async` functions), and whether the body can give either.
    /// Generators are left out.
    pub(super) fn returns(&mut self, function: P<Node>) -> Option<Returns> {
        let annotation = function.type_node()?;
        let flags = ast::get_function_flags(Some(function));
        let is_async = if flags.is_empty() {
            false
        } else if flags == FunctionFlags::Async {
            true
        } else {
            return None;
        };
        let target = if is_async { self.unwrap_promise_type_node(annotation)? } else { annotation };
        if !explicit_nullish_annotation(target) {
            return None;
        }
        let declared = self.checker.get_type_from_type_node_exported(target);
        if !admits_nullish(declared) {
            return None;
        }
        let body = function.body()?;
        let expr_nullish = |this: &mut Self, value: P<Node>| {
            if is_async {
                let expr_ty = this.checker.get_type_at_location(value);
                this.checker
                    .get_awaited_type_exported(expr_ty)
                    .is_none_or(|t| type_may_be_nullish(t, TypeFlags::Nullable))
                    || this.hidden_nullish(value, TypeFlags::Nullable, 0)
            } else {
                this.may_be_nullish(value)
            }
        };
        let nullish = if body.kind() == Kind::Block {
            let mut returns = Vec::new();
            collect_returns(body, &mut returns);
            returns.is_empty()
                || function.flags().contains(NodeFlags::HasImplicitReturn)
                || returns
                    .into_iter()
                    .any(|statement| statement.expression().is_none_or(|value| expr_nullish(self, value)))
        } else {
            expr_nullish(self, body)
        };
        Some(Returns {
            declared: source_text(annotation).to_string(),
            at: self.loc(annotation),
            non_nullish_type: strip_nullish_type_text(target)
                .map(|text| TypeReplacement { at: self.loc(target), text }),
            nullish,
        })
    }

    fn unwrap_promise_type_node(&mut self, annotation: P<Node>) -> Option<P<Node>> {
        let annotation = ast::skip_type_parentheses(annotation);
        if annotation.kind() != Kind::TypeReference {
            return None;
        }
        let &[inner] = annotation.type_arguments() else {
            return None;
        };
        let type_name = annotation.as_type_reference_node().type_name;
        let sym = self.resolve(type_name)?;
        (declared_in_libs(sym) && sym.name() == "Promise").then_some(inner)
    }

    /// `x == null`, `x === undefined`, `typeof x === "undefined"`, `x ?? y`, `x?.y`, `x?.[y]` or `x?.()` on a
    /// parameter, plus assignments (`x = rhs` / `x &&= rhs`) that may store a nullish value back into a parameter.
    pub(super) fn null_check(&mut self, node: P<Node>) {
        if node.kind() == Kind::BinaryExpression {
            let data = node.as_binary_expression();
            if matches!(data.operator_token.kind(), Kind::EqualsToken | Kind::AmpersandAmpersandEqualsToken) {
                let lhs = ast::skip_parentheses(data.left);
                if lhs.kind() == Kind::Identifier
                    && let Some(param_key) = self.param_key(lhs)
                    && self.may_be_nullish(data.right.get())
                {
                    self.facts.reassigned_nullish.insert(param_key);
                }
                return;
            }
        }
        let Some(checked) =
            null_checked(node).map(ast::skip_parentheses).filter(|checked| checked.kind() == Kind::Identifier)
        else {
            return;
        };
        let Some(to) = self.param_key(checked) else {
            return;
        };
        let at = self.loc(node);
        self.push_null_check_ref(to.clone(), at);
        self.record_null_cleanup(node, to);
    }

    /// `if (x == null) ...` or `if (!x) ...` (without an `else`) on a parameter: dead once `x` is non-nullish.
    pub(super) fn null_guard(&mut self, node: P<Node>) {
        let Some(param) = self.guarded_param(node) else {
            return;
        };
        self.facts.null_cleanups.push(NullCleanup {
            param,
            kind: NullCleanupKind::DeleteNullGuard,
            at: self.loc(node),
        });
    }

    /// The parameter whose null guard the `if` statement `node` is: it has no `else`, sits in a statement list and
    /// tests nothing but that parameter.
    fn guarded_param(&mut self, node: P<Node>) -> Option<SymbolKey> {
        let data = node.as_if_statement();
        if data.else_statement.is_some() || !node.parent().is_some_and(is_statement_list) {
            return None;
        }
        self.null_guard_param(data.expression)
    }

    /// `x`, `!x` or `!!x` tested for truth on a parameter whose type makes only `null` and `undefined` falsy: the
    /// left operand of `&&` or `||`, the condition of `?:`, `if`, `while` or `do`, or a negation used as a value.
    pub(super) fn truthiness_check(&mut self, identifier: P<Node>) {
        let mut test = identifier;
        let mut value = true;
        while let Some(parent) = test.parent() {
            match parent.kind() {
                Kind::ParenthesizedExpression => {}
                Kind::PrefixUnaryExpression
                    if parent.as_prefix_unary_expression().operator == Kind::ExclamationToken =>
                {
                    value = !value;
                }
                _ => break,
            }
            test = parent;
        }
        let Some(parent) = test.parent() else {
            return;
        };
        let tested = match parent.kind() {
            Kind::BinaryExpression => {
                let data = parent.as_binary_expression();
                (data.left == test || test != identifier)
                    && matches!(data.operator_token.kind(), Kind::AmpersandAmpersandToken | Kind::BarBarToken)
            }
            Kind::ConditionalExpression => parent.as_conditional_expression().condition == test,
            Kind::IfStatement | Kind::WhileStatement | Kind::DoStatement => parent.expression() == Some(test),
            _ => test != identifier,
        };
        if !tested {
            return;
        }
        let Some(param) = self.truthy_param_key(identifier) else {
            return;
        };
        let at = self.loc(test);
        self.push_null_check_ref(param.clone(), at);
        self.dead_test(test, param, value);
    }

    /// The key of the parameter that `identifier` names, when a truth test on it is a null check.
    fn truthy_param_key(&mut self, identifier: P<Node>) -> Option<SymbolKey> {
        let declaration = self.param_declaration(identifier).filter(|&param| self.truthy_unless_nullish(param))?;
        self.decl_key(declaration)
    }

    /// Whether every value of the parameter's declared type other than `null` and `undefined` is an object that no
    /// string, number or boolean is assignable to, so a truth test on it is a null check.
    fn truthy_unless_nullish(&mut self, param: P<Node>) -> bool {
        if !self.nullable_param(param) {
            return false;
        }
        let Some(annotation) = param.type_node() else {
            return false;
        };
        let declared = self.checker.get_type_from_type_node_exported(annotation);
        let parts: &[P<Type>] = if declared.flags().contains(TypeFlags::Union) {
            declared.types()
        } else {
            std::slice::from_ref(&declared)
        };
        let primitives =
            [self.checker.get_string_type(), self.checker.get_number_type(), self.checker.get_boolean_type()];
        parts.iter().all(|&part| {
            part.flags().intersects(TypeFlags::Nullable | TypeFlags::Void)
                || (is_object(part)
                    && !primitives
                        .iter()
                        .any(|&primitive| self.checker.is_type_assignable_to_exported(primitive, part)))
        })
    }

    /// Records how to remove `test`, a check of `param` whose result is `value` once `param` is non-nullish. A
    /// check without a safe mechanical edit is recorded as manual, so the fix leaves the parameter as it is.
    fn dead_test(&mut self, test: P<Node>, param: SymbolKey, value: bool) {
        if self.in_null_guard(test, &param) {
            return;
        }
        let mut outer = test;
        while let Some(parent) = outer.parent().filter(|parent| parent.kind() == Kind::ParenthesizedExpression) {
            outer = parent;
        }
        let parent = outer.parent();
        let (kind, at) = match parent.map(|parent| (parent, parent.kind())) {
            Some((parent, Kind::ConditionalExpression)) if parent.as_conditional_expression().condition == outer => {
                let data = parent.as_conditional_expression();
                let live = if value { data.when_true } else { data.when_false };
                (NullCleanupKind::Replace(source_text(live).to_owned()), self.loc(parent))
            }
            Some((parent, Kind::BinaryExpression)) => {
                let data = parent.as_binary_expression();
                let (left, right) = (data.left, data.right.get());
                let identity = match data.operator_token.kind() {
                    Kind::AmpersandAmpersandToken => Some(true),
                    Kind::BarBarToken => Some(false),
                    _ => None,
                };
                if identity != Some(value) {
                    (NullCleanupKind::Manual, self.loc(outer))
                } else if left == outer {
                    let start = super::token_pos_in(self.file, outer);
                    (NullCleanupKind::DeleteSpan, self.span_loc(start, super::token_pos_in(self.file, right)))
                } else {
                    (NullCleanupKind::DeleteSpan, self.tail_loc(left, outer))
                }
            }
            Some((
                _,
                Kind::VariableDeclaration
                | Kind::ReturnStatement
                | Kind::PropertyAssignment
                | Kind::ArrowFunction
                | Kind::CallExpression
                | Kind::JsxExpression,
            )) => (NullCleanupKind::Replace(value.to_string()), self.loc(outer)),
            _ => (NullCleanupKind::Manual, self.loc(outer)),
        };
        self.facts.null_cleanups.push(NullCleanup { param, kind, at });
    }

    /// Whether `test` sits in the condition of an `if` statement that is a null guard of `param`, which the guard's
    /// own cleanup deletes as a whole.
    fn in_null_guard(&mut self, test: P<Node>, param: &SymbolKey) -> bool {
        let mut condition = test;
        while let Some(parent) = condition.parent() {
            let widens = match parent.kind() {
                Kind::ParenthesizedExpression => true,
                Kind::BinaryExpression => parent.as_binary_expression().operator_token.kind() == Kind::BarBarToken,
                _ => false,
            };
            if !widens {
                break;
            }
            condition = parent;
        }
        condition
            .parent()
            .filter(|parent| parent.kind() == Kind::IfStatement && parent.as_if_statement().expression == condition)
            .is_some_and(|statement| self.guarded_param(statement).as_ref() == Some(param))
    }

    /// `x!` directly on a parameter identifier.
    pub(super) fn non_null_assertion(&mut self, node: P<Node>) {
        let operand = node.as_non_null_expression().expression();
        let inner = ast::skip_parentheses(operand);
        if inner.kind() != Kind::Identifier {
            return;
        }
        let Some(param) = self.param_key(inner) else {
            return;
        };
        self.facts.null_cleanups.push(NullCleanup {
            param,
            kind: NullCleanupKind::DeleteSpan,
            at: self.tail_loc(operand, node),
        });
    }

    fn record_null_cleanup(&mut self, node: P<Node>, param: SymbolKey) {
        match node.kind() {
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression | Kind::CallExpression => {
                if let Some(qdot) = node.question_dot_token() {
                    let kind = if node.kind() == Kind::PropertyAccessExpression {
                        NullCleanupKind::OptionalDot
                    } else {
                        NullCleanupKind::DeleteSpan
                    };
                    self.facts.null_cleanups.push(NullCleanup { param, kind, at: self.loc(qdot) });
                }
            }
            Kind::BinaryExpression => {
                let data = node.as_binary_expression();
                match data.operator_token.kind() {
                    Kind::QuestionQuestionToken => self.facts.null_cleanups.push(NullCleanup {
                        param,
                        kind: NullCleanupKind::DeleteSpan,
                        at: self.tail_loc(data.left, node),
                    }),
                    operator if is_equality(operator) => {
                        let value =
                            matches!(operator, Kind::ExclamationEqualsToken | Kind::ExclamationEqualsEqualsToken);
                        self.dead_test(node, param, value);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn param_key(&mut self, identifier: P<Node>) -> Option<SymbolKey> {
        let declaration = self.param_declaration(identifier)?;
        self.decl_key(declaration)
    }

    fn param_declaration(&mut self, identifier: P<Node>) -> Option<P<Node>> {
        let &declaration = self
            .checker
            .get_symbol_at_location_exported(identifier)?
            .declarations()
            .first()
            .filter(|declaration| declaration.kind() == Kind::Parameter)?;
        Some(declaration)
    }

    /// If `expr` is strictly a nullish test of one parameter (`x == null`, `x === undefined`, `typeof x === "undefined"`,
    /// `!x` on an object type, or `||` of such tests on the same parameter), returns that parameter's key.
    fn null_guard_param(&mut self, expr: P<Node>) -> Option<SymbolKey> {
        let expr = ast::skip_parentheses(expr);
        if expr.kind() == Kind::PrefixUnaryExpression {
            let data = expr.as_prefix_unary_expression();
            let operand = ast::skip_parentheses(data.operand);
            if data.operator != Kind::ExclamationToken || operand.kind() != Kind::Identifier {
                return None;
            }
            return self.truthy_param_key(operand);
        }
        if expr.kind() != Kind::BinaryExpression {
            return None;
        }
        let data = expr.as_binary_expression();
        let (left, right) = (data.left, data.right.get());
        match data.operator_token.kind() {
            Kind::BarBarToken => {
                let a = self.null_guard_param(left)?;
                let b = self.null_guard_param(right)?;
                (a == b).then_some(a)
            }
            Kind::EqualsEqualsToken | Kind::EqualsEqualsEqualsToken => {
                let target = ast::skip_parentheses(nullish_compared(left, right)?);
                if target.kind() != Kind::Identifier {
                    return None;
                }
                self.param_key(target)
            }
            _ => None,
        }
    }

    /// `Box<string>`, `ns.Box<string>` in a type, or `Base<string>` / `ns.Base<string>` after `extends`, instantiates
    /// a project generic.
    pub(super) fn type_instantiation(&mut self, identifier: P<Node>, symbol: P<Symbol>) {
        let mut named = identifier;
        while let Some(parent) = named.parent()
            && ((parent.kind() == Kind::QualifiedName && parent.as_qualified_name().right == named)
                || (parent.kind() == Kind::PropertyAccessExpression && parent.name() == Some(named)))
        {
            named = parent;
        }
        let Some(reference) = named.parent().filter(|parent| match parent.kind() {
            Kind::TypeReference => parent.as_type_reference_node().type_name == named,
            Kind::ExpressionWithTypeArguments => parent.expression() == Some(named),
            _ => false,
        }) else {
            return;
        };
        let Some(&declaration) = symbol
            .declarations()
            .first()
            .filter(|declaration| matches!(declaration.kind(), Kind::ClassDeclaration | Kind::InterfaceDeclaration))
        else {
            return;
        };
        let Some(generic) = generic_declaration(declaration) else {
            return;
        };
        let Some(target) = self.instantiation_target(reference, declaration, generic) else {
            return;
        };
        let instance = self.checker.get_type_from_type_node_exported(reference);
        let arguments = self.checker.get_type_arguments_exported(instance);
        self.instantiation(reference, target, generic, arguments);
    }

    /// Returns the declaration's key when `used` is an external instantiation of a non-public project generic.
    pub(super) fn instantiation_target(
        &mut self,
        used: P<Node>,
        declaration: P<Node>,
        generic: P<Node>,
    ) -> Option<SymbolKey> {
        if ast::is_node_descendant_of(used, generic) {
            return None;
        }
        self.decl_key(declaration).filter(|key| !self.public.contains(key))
    }

    /// Records the type arguments of a call, a `new` or a type reference to a non-public project generic.
    pub(super) fn instantiation(&mut self, used: P<Node>, target: SymbolKey, generic: P<Node>, arguments: &[P<Type>]) {
        let explicit = !used.type_arguments().is_empty();
        let count = generic.type_parameters().len();
        let args = arguments.iter().take(count).map(|&argument| self.type_name(argument)).collect();
        self.facts.instantiations.push(Instantiation { target, at: self.loc(used), explicit, args });
    }

    pub(super) fn type_name(&mut self, t: P<Type>) -> Option<TypeName> {
        if let Some(cached) = self.cache.type_names.get(&t) {
            return cached.clone();
        }
        // A bare `unknown` is a definite answer: it is what a defaulted `T = unknown` gives every use that does not
        // set it. Only `unknown` nested in another type, as in `Box<unknown>`, stays opaque like `any`.
        let result = if !t.flags().contains(TypeFlags::Unknown) && self.opaque(t, 0) {
            None
        } else {
            let flags = TypeFormatFlags::UseFullyQualifiedType | TypeFormatFlags::NoTruncation;
            Some(TypeName {
                qualified: self.checker.type_to_string_ex_exported(t, None, flags, None),
                shown: self.checker.type_to_string_exported(t),
            })
        };
        self.cache.type_names.insert(t, result.clone());
        result
    }

    /// Whether a type says nothing definite: it involves a type parameter, `any` or `unknown`, also as a type
    /// argument, as in `Box<any>`.
    pub(super) fn opaque(&mut self, t: P<Type>, depth: u32) -> bool {
        const DEEPEST: u32 = 8;
        let flags = t.flags();
        if depth > DEEPEST || flags.intersects(TypeFlags::Instantiable | TypeFlags::AnyOrUnknown) {
            return true;
        }
        let parts =
            if flags.intersects(TypeFlags::UnionOrIntersection) { t.types() } else { self.reference_arguments(t) };
        parts.iter().any(|&part| self.opaque(part, depth + 1))
    }

    /// The type arguments of an instantiated generic object type, such as `T` in `Array<T>` or `Promise<T>`.
    pub(super) fn reference_arguments(&mut self, t: P<Type>) -> &'static [P<Type>] {
        if t.flags().contains(TypeFlags::Object) && t.object_flags().intersects(ObjectFlags::Reference) {
            self.checker.get_type_arguments_exported(t)
        } else {
            &[]
        }
    }

    /// Whether an optional or `= {}` parameter's type is a dependency-injection bag whose fields hold injected
    /// functions or modules (e.g. `{ fs?: typeof fs; now?: () => number }`).
    pub(super) fn is_di_bag(&mut self, param: P<Node>) -> bool {
        let Some(annotation) = param.type_node() else {
            return false;
        };
        let declared = self.checker.get_type_from_type_node_exported(annotation);
        let object = self.checker.get_non_nullable_type(declared);
        if !object.flags().contains(TypeFlags::Object) {
            return false;
        }
        let properties = self.checker.get_properties_of_type_exported(object);
        properties.iter().any(|&prop| {
            let prop_type = self.checker.get_type_of_symbol_exported(prop);
            let prop_type = self.checker.get_non_nullable_type(prop_type);
            !self.checker.get_signatures_of_type_exported(prop_type, SignatureKind::Call).is_empty()
                || prop_type.symbol().is_some_and(|symbol| {
                    symbol.flags().intersects(SymbolFlags::ValueModule | SymbolFlags::NamespaceModule)
                })
        })
    }
}

/// The generic function, class or interface that `declaration` declares, if it has type parameters.
pub(super) fn generic_declaration(declaration: P<Node>) -> Option<P<Node>> {
    let generic = match declaration.kind() {
        Kind::ClassDeclaration | Kind::InterfaceDeclaration => declaration,
        _ => callee_function(declaration)?,
    };
    (!generic.type_parameters().is_empty()).then_some(generic)
}

pub(super) fn type_params(declaration: P<Node>) -> Vec<TypeParam> {
    declaration
        .type_parameters()
        .iter()
        .map(|&param| {
            let data = param.as_type_parameter_declaration();
            TypeParam {
                name: data.name().text().to_string(),
                constrained: data.constraint().is_some(),
                has_default: data.default_type().is_some(),
            }
        })
        .collect()
}

fn explicit_nullish_annotation(annotation: P<Node>) -> bool {
    let annotation = ast::skip_type_parentheses(annotation);
    is_nullish_type_node(annotation)
        || (annotation.kind() == Kind::UnionType
            && annotation.as_union_type_node().types().nodes().iter().any(|&member| is_nullish_type_node(member)))
}

/// If `annotation` explicitly names `null` or `undefined` in a union and has at least one non-nullish member left,
/// returns the source text of the remaining members joined by ` | `.
pub(super) fn strip_nullish_type_text(annotation: P<Node>) -> Option<String> {
    if !explicit_nullish_annotation(annotation) {
        return None;
    }
    let mut kept = Vec::new();
    collect_non_nullish_members(annotation, &mut kept);
    (!kept.is_empty()).then(|| kept.join(" | "))
}

fn collect_non_nullish_members(node: P<Node>, kept: &mut Vec<&'static str>) {
    let inner = ast::skip_type_parentheses(node);
    if is_nullish_type_node(inner) {
        return;
    }
    if inner.kind() == Kind::UnionType {
        for &member in inner.as_union_type_node().types().nodes() {
            collect_non_nullish_members(member, kept);
        }
        return;
    }
    // Keep outer parentheses on e.g. `(() => void)` when it sits inside a union, or unwrap only if the whole
    // annotation was parenthesized around a single non-union type.
    kept.push(source_text(node));
}

fn is_nullish_type_node(node: P<Node>) -> bool {
    let node = ast::skip_type_parentheses(node);
    match node.kind() {
        Kind::NullKeyword | Kind::UndefinedKeyword => true,
        Kind::LiteralType => node.as_literal_type_node().literal.kind() == Kind::NullKeyword,
        _ => false,
    }
}

fn admits_nullish(t: P<Type>) -> bool {
    t.flags().intersects(TypeFlags::Nullable)
        || (t.flags().contains(TypeFlags::Union)
            && t.types().iter().any(|part| part.flags().intersects(TypeFlags::Nullable)))
}

/// Whether a value of type `t` may be `null` or `undefined` (`nullish` is `TypeFlags::Nullable`), or `undefined`
/// (`TypeFlags::Undefined`), as far as the type tells: `any`, `unknown` and type parameters may be anything, and
/// `never` means the checker believes the code unreachable when it is not.
fn type_may_be_nullish(t: P<Type>, nullish: TypeFlags) -> bool {
    let flags = t.flags();
    flags.intersects(TypeFlags::AnyOrUnknown | nullish | TypeFlags::Void | TypeFlags::Never | TypeFlags::Instantiable)
        || (flags.intersects(TypeFlags::UnionOrIntersection)
            && t.types().iter().any(|&part| type_may_be_nullish(part, nullish)))
}

/// An object, array, function or `object`, or an intersection of them. A primitive may still be assignable to it, as
/// `""` is to `{}`.
fn is_object(t: P<Type>) -> bool {
    let flags = t.flags();
    if flags.contains(TypeFlags::Intersection) {
        return t.types().iter().all(|&part| is_object(part));
    }
    flags.intersects(TypeFlags::Object | TypeFlags::NonPrimitive)
}

/// The `return` statements of a function body, without those of nested functions and classes.
fn collect_returns(node: P<Node>, returns: &mut Vec<P<Node>>) {
    node.for_each_child(&mut |child| {
        if child.kind() == Kind::ReturnStatement {
            returns.push(child);
        }
        if !ast::is_function_like(child) && !ast::is_class_like(child) {
            collect_returns(child, returns);
        }
        false
    });
}

/// The operand that `node` checks for `null` or `undefined`.
fn null_checked(node: P<Node>) -> Option<P<Node>> {
    if node.kind() != Kind::BinaryExpression {
        return node.question_dot_token().and(node.expression());
    }
    let data = node.as_binary_expression();
    let (left, right) = (data.left, data.right.get());
    match data.operator_token.kind() {
        Kind::QuestionQuestionToken => Some(left),
        operator if is_equality(operator) => nullish_compared(left, right),
        _ => None,
    }
}

fn nullish_compared(left: P<Node>, right: P<Node>) -> Option<P<Node>> {
    if is_nullish(right) {
        Some(left)
    } else if is_nullish(left) {
        Some(right)
    } else {
        typeof_undefined(left, right).or_else(|| typeof_undefined(right, left))
    }
}

/// `x` in `typeof x === "undefined"`.
fn typeof_undefined(typeof_side: P<Node>, other: P<Node>) -> Option<P<Node>> {
    let typeof_side = ast::skip_parentheses(typeof_side);
    if typeof_side.kind() != Kind::TypeOfExpression || string_literal(other) != Some("undefined") {
        return None;
    }
    typeof_side.expression()
}

fn is_nullish(node: P<Node>) -> bool {
    let node = ast::skip_parentheses(node);
    match node.kind() {
        Kind::NullKeyword | Kind::VoidExpression => true,
        Kind::Identifier => node.text() == "undefined",
        _ => false,
    }
}
