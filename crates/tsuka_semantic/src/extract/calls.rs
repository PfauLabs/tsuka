use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::{ObjectFlags, SignatureKind, TypeFlags};
use tsrs_core::P;

use super::{
    Extractor, ascend_parens, callee_function, callee_function_or_method, implementation, is_async_fn, is_equality,
    literal, own_params, single_var_statement, source_text, static_member_names, string_literal, stubs, types,
};
use crate::facts::{
    Arg, ArgValue, Call, CallEdge, Forward, Function, Location, Param, ParamDefault, SymbolKey, Target, TypeReplacement,
};

impl Extractor<'_> {
    pub(super) fn function(&mut self, declaration: P<Node>, function: P<Node>) -> Option<(SymbolKey, Location)> {
        let key = self.decl_key(declaration)?;
        let at = self.name_loc(declaration);
        let is_pub = self.public.contains(&key);
        let skip_contract = is_pub
            || (declaration.kind() == Kind::FunctionDeclaration
                && declaration.symbol().is_some_and(|symbol| {
                    symbol.declarations().iter().any(|&d| d.kind() == Kind::FunctionDeclaration && d.body().is_none())
                }))
            || (declaration.kind() == Kind::VariableDeclaration
                && declaration.type_node().is_some_and(|type_node| {
                    let t = self.checker.get_type_from_type_node_exported(type_node);
                    self.checker.get_signatures_of_type_exported(t, SignatureKind::Call).len() > 1
                }));
        let params = if skip_contract {
            Vec::new()
        } else {
            own_params(function).iter().map(|&param| self.param(param)).collect()
        };
        let forward = self.forward(declaration, function);
        let returns = if skip_contract { None } else { self.returns(function) };
        self.body_shape(declaration, function);
        self.stub(declaration, function, stubs::StubOwner::Free);
        if is_async_fn(function) {
            self.record_async_callable(&key, &at);
        }
        let decl_extent = (!is_pub || forward.is_some()).then(|| self.function_decl_extent(declaration)).flatten();
        let type_params = if is_pub { Vec::new() } else { types::type_params(function) };
        self.facts.functions.push(Function {
            at: at.clone(),
            decl_extent,
            key: key.clone(),
            deprecated: ast::is_deprecated_declaration(declaration),
            exported: ast::has_syntactic_modifier(
                single_var_statement(declaration).unwrap_or(declaration),
                ModifierFlags::Export,
            ),
            has_var_type_annotation: declaration.kind() == Kind::VariableDeclaration
                && declaration.type_node().is_some(),
            type_params,
            forward,
            params,
            returns,
        });
        Some((key, at))
    }

    pub(super) fn param(&mut self, param: P<Node>) -> Param {
        let data = param.as_parameter_declaration();
        let question_token = data.question_token();
        let initializer = data.initializer();
        let type_node = param.type_node();
        let empty_default = initializer.and_then(empty_literal);
        let empty_object_default = empty_default == Some("{}");
        let di_bag = (question_token.is_some() || empty_object_default) && self.is_di_bag(param);
        let default = initializer.map(|init| {
            let text = empty_default.map_or_else(|| source_text(init).to_string(), str::to_owned);
            let ambient = !self.is_static_default(init, 0) || (empty_object_default && di_bag);
            let tail = type_node.map(|type_node| self.tail_loc(type_node, init));
            ParamDefault { text, ambient, tail }
        });
        let named = param.name().is_some_and(|name| name.kind() == Kind::Identifier);
        let non_nullish_type = type_node.and_then(|node| {
            types::strip_nullish_type_text(node).map(|text| TypeReplacement { at: self.loc(node), text })
        });
        let (union_arms, default_arm_mask) = if let Some(arm_types) = self.union_param_arms(param)
            && let Some(type_node) = type_node
            && let Some(arm_nodes) = types::collect_union_arm_nodes(type_node)
        {
            let arms = arm_nodes.into_iter().map(|arm| source_text(arm).trim().to_owned()).collect();
            let default_mask =
                initializer.map_or(0, |init| self.match_union_arms(init, &arm_types).unwrap_or(u32::MAX));
            (arms, default_mask)
        } else {
            (Vec::new(), 0)
        };
        let union_narrowed = !union_arms.is_empty()
            && param.symbol().is_some_and(|param_sym| {
                param
                    .parent()
                    .and_then(|function| function.body())
                    .is_some_and(|body| self.subtree_narrows_param(body, param_sym))
            });
        Param {
            key: if named { self.decl_key(param) } else { None },
            at: self.loc(param),
            default,
            di_bag: question_token.is_some() && di_bag,
            all_optional: question_token.is_some() && self.has_only_optional_members(param),
            rest: data.dot_dot_dot_token().is_some(),
            nullable: self.nullable_param(param),
            question: question_token.map(|token| self.loc(token)),
            optional_type: question_token.and(type_node).map(|node| source_text(node).to_string()),
            non_nullish_type,
            union_arms,
            default_arm_mask,
            union_narrowed,
        }
    }

    fn has_only_optional_members(&mut self, param: P<Node>) -> bool {
        let declared = self.checker.get_type_at_location(param);
        let declared = self.checker.get_non_nullable_type(declared);
        let members = self.checker.get_properties_of_type_exported(declared);
        declared.flags().contains(TypeFlags::Object)
            && !members.is_empty()
            && members.iter().all(|member| member.flags().contains(SymbolFlags::Optional))
    }

    fn subtree_narrows_param(&mut self, node: P<Node>, param_sym: P<Symbol>) -> bool {
        if self.node_narrows_param(node, param_sym) {
            return true;
        }
        node.for_each_child(&mut |child| self.subtree_narrows_param(child, param_sym))
    }

    fn node_narrows_param(&mut self, node: P<Node>, param_sym: P<Symbol>) -> bool {
        match node.kind() {
            Kind::TypeOfExpression => {
                node.expression().is_some_and(|expr| self.is_param_ident(expr, param_sym)) && !is_typeof_undefined(node)
            }
            Kind::BinaryExpression => {
                let data = node.as_binary_expression();
                let (left, right) = (data.left, data.right.get());
                match data.operator_token.kind() {
                    Kind::InstanceOfKeyword => self.is_param_ident(left, param_sym),
                    Kind::InKeyword => self.is_param_ident(right, param_sym),
                    op if is_equality(op) => {
                        let strict = matches!(op, Kind::EqualsEqualsEqualsToken | Kind::ExclamationEqualsEqualsToken);
                        (self.is_param_ident(left, param_sym) && !types::is_nullish(right))
                            || (self.is_param_ident(right, param_sym) && !types::is_nullish(left))
                            || (strict
                                && ((self.is_param_prop_access(left, param_sym) && !types::is_nullish(right))
                                    || (self.is_param_prop_access(right, param_sym) && !types::is_nullish(left))))
                    }
                    _ => false,
                }
            }
            Kind::SwitchStatement => node
                .expression()
                .is_some_and(|expr| self.is_param_ident(expr, param_sym) || self.is_param_prop_access(expr, param_sym)),
            Kind::CallExpression => {
                let args = node.arguments();
                if !args.iter().any(|&arg| self.is_param_ident(arg, param_sym)) {
                    return false;
                }
                if node.expression().is_some_and(|callee| static_member_names(callee) == Some(("Array", "isArray")))
                    && args.first().is_some_and(|&arg| self.is_param_ident(arg, param_sym))
                {
                    return true;
                }
                let sig = self.checker.get_resolved_signature_exported(node);
                self.checker.get_type_predicate_of_signature_exported(sig).is_some_and(|pred| {
                    pred.parameter_index()
                        .and_then(|idx| args.get(idx))
                        .is_some_and(|&arg| self.is_param_ident(arg, param_sym))
                })
            }
            _ => false,
        }
    }

    fn is_param_ident(&mut self, node: P<Node>, param_sym: P<Symbol>) -> bool {
        let node = ast::skip_parentheses(node);
        node.kind() == Kind::Identifier && self.checker.get_symbol_at_location_exported(node) == Some(param_sym)
    }

    fn is_param_prop_access(&mut self, node: P<Node>, param_sym: P<Symbol>) -> bool {
        let node = ast::skip_parentheses(node);
        node.kind() == Kind::PropertyAccessExpression
            && node.expression().is_some_and(|obj| self.is_param_ident(obj, param_sym))
    }

    /// Full declaration span of a standalone function declaration or single-declarator variable statement.
    fn function_decl_extent(&self, declaration: P<Node>) -> Option<Location> {
        match declaration.kind() {
            Kind::FunctionDeclaration => {
                (!ast::has_syntactic_modifier(declaration, ModifierFlags::Default)).then(|| self.loc(declaration))
            }
            Kind::VariableDeclaration => single_var_statement(declaration).map(|stmt| self.loc(stmt)),
            _ => None,
        }
    }

    /// The call this function's body consists of, if it passes every parameter on, unchanged and in order.
    /// Nested/local closures (such as DOM event listeners or React `useEffectEvent` wrappers) are left out.
    fn forward(&mut self, declaration: P<Node>, function: P<Node>) -> Option<Forward> {
        if ast::get_containing_function(declaration).is_some()
            || declaration.symbol().is_some_and(|symbol| symbol.declarations().len() > 1)
        {
            return None;
        }
        let call = self.single_forwarded_call_for(declaration, function)?;
        let callee = ast::skip_parentheses(call.expression()?);
        if !self.names_function(callee) {
            return None;
        }
        let callee_symbol = self.resolve(callee);
        if let Some(&decl) = callee_symbol.and_then(|symbol| symbol.declarations().first())
            && decl.kind() == Kind::VariableDeclaration
            && !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant)
        {
            return None;
        }
        let callee_text = source_text(callee).to_string();
        let plain_identifier = callee.kind() == Kind::Identifier;
        let target = match callee_symbol.and_then(|symbol| self.callable_key(symbol)) {
            Some(key) => Target::Workspace(key),
            // Nothing is known of a function from a module that was not found.
            None if self.checker.get_type_at_location(callee).flags().contains(TypeFlags::Any) => return None,
            None => Target::External(callee_text.clone()),
        };
        Some(Forward { target, construct: call.kind() == Kind::NewExpression, callee_text, plain_identifier })
    }

    /// The single call or `new` expression that `function`'s body consists of (unwrapping `return` and `await`),
    /// if every parameter is passed unchanged and in order and the callee has an identical signature.
    pub(super) fn single_forwarded_call(&mut self, function: P<Node>) -> Option<P<Node>> {
        self.single_forwarded_call_for(function, function)
    }

    fn single_forwarded_call_for(&mut self, declaration: P<Node>, function: P<Node>) -> Option<P<Node>> {
        let body = function.body()?;
        let returned = if body.kind() == Kind::Block {
            let [statement] = body.statements() else {
                return None;
            };
            if !matches!(statement.kind(), Kind::ReturnStatement | Kind::ExpressionStatement) {
                return None;
            }
            statement.expression()?
        } else {
            body
        };
        let mut call = ast::skip_parentheses(returned);
        if call.kind() == Kind::AwaitExpression {
            call = ast::skip_parentheses(call.expression()?);
        }
        if !matches!(call.kind(), Kind::CallExpression | Kind::NewExpression) {
            return None;
        }
        if !self.params_match_args(function, call) {
            return None;
        }
        (self.same_signature(declaration, function, call) && !self.specializes(call)).then_some(call)
    }

    fn params_match_args(&mut self, function: P<Node>, call: P<Node>) -> bool {
        let params = own_params(function);
        let args = call.arguments();
        if params.len() != args.len() {
            return false;
        }
        let mut callee_params: Option<Option<&'static [P<Node>]>> = None;
        for (index, (&param, &arg)) in params.iter().zip(args).enumerate() {
            let data = param.as_parameter_declaration();
            if param.name().is_none_or(|name| name.kind() != Kind::Identifier) {
                return false;
            }
            if let Some(wrapper_init) = data.initializer() {
                let target_params = *callee_params.get_or_insert_with(|| self.callee_params(call));
                let Some(callee_init) = target_params
                    .and_then(|list| list.get(index))
                    .and_then(|callee_param| callee_param.as_parameter_declaration().initializer())
                else {
                    return false;
                };
                if !self.same_static_default(wrapper_init, callee_init) {
                    return false;
                }
            }
            let passed = if data.dot_dot_dot_token().is_some() {
                if arg.kind() != Kind::SpreadElement {
                    return false;
                }
                let Some(inner) = arg.expression() else {
                    return false;
                };
                inner
            } else {
                arg
            };
            let passed = ast::skip_parentheses(passed);
            if passed.kind() != Kind::Identifier
                || self.checker.get_symbol_at_location_exported(passed) != param.symbol()
            {
                return false;
            }
        }
        true
    }

    fn callee_params(&mut self, call: P<Node>) -> Option<&'static [P<Node>]> {
        let callee = ast::skip_parentheses(call.expression()?);
        let symbol = self.resolve(callee)?;
        let decl = implementation(symbol)?;
        if call.kind() == Kind::NewExpression && decl.kind() == Kind::ClassDeclaration {
            let ctor = decl
                .members()
                .iter()
                .copied()
                .find(|member| member.kind() == Kind::Constructor && member.body().is_some())?;
            return Some(own_params(ctor));
        }
        callee_function_or_method(decl).map(own_params)
    }

    fn same_static_default(&mut self, a: P<Node>, b: P<Node>) -> bool {
        let a = ast::skip_parentheses(a);
        let b = ast::skip_parentheses(b);
        match (self.arg_value(a), self.arg_value(b)) {
            (ArgValue::Other, ArgValue::Other) => {
                matches!((empty_literal(a), empty_literal(b)), (Some(ea), Some(eb)) if ea == eb)
            }
            (va, vb) => va == vb,
        }
    }

    /// Whether the call fixes a type argument of a generic callee to a concrete type, as typed hooks such as
    /// `useAppDispatch = () => useDispatch<AppDispatch>()` do: a direct call of the callee would not get that type.
    fn specializes(&mut self, call: P<Node>) -> bool {
        let signature = self.checker.get_resolved_signature_exported(call);
        let arguments = self.checker.get_type_arguments_for_resolved_signature(signature);
        arguments.into_iter().any(|argument| !self.opaque(argument, 0))
    }

    /// Whether `callee` is a plain name or a member of a namespace import, as opposed to a method of some value.
    fn names_function(&mut self, callee: P<Node>) -> bool {
        match callee.kind() {
            Kind::Identifier => true,
            Kind::PropertyAccessExpression => {
                callee.expression().and_then(|object| self.resolve(object)).is_some_and(|symbol| {
                    symbol.flags().intersects(SymbolFlags::ValueModule | SymbolFlags::NamespaceModule)
                })
            }
            _ => false,
        }
    }

    fn same_signature(&mut self, declaration: P<Node>, function: P<Node>, call: P<Node>) -> bool {
        let checker = &mut *self.checker;
        let own = if declaration.kind() == Kind::VariableDeclaration
            && let Some(type_node) = declaration.type_node()
        {
            let decl_type = checker.get_type_from_type_node_exported(type_node);
            let &[own] = checker.get_signatures_of_type_exported(decl_type, SignatureKind::Call) else {
                return false;
            };
            own
        } else {
            checker.get_signature_from_declaration_exported(function)
        };
        let called = checker.get_resolved_signature_exported(call);
        if own.parameters().len() != called.parameters().len()
            || own.min_argument_count() != called.min_argument_count()
            || own.has_rest_parameter() != called.has_rest_parameter()
        {
            return false;
        }
        for (&a, &b) in own.parameters().iter().zip(called.parameters()) {
            let a = checker.get_type_of_symbol_exported(a);
            let b = checker.get_type_of_symbol_exported(b);
            if !checker.is_type_identical_to(a, b) {
                return false;
            }
        }
        match (
            checker.get_type_predicate_of_signature_exported(own),
            checker.get_type_predicate_of_signature_exported(called),
        ) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                if a.kind() != b.kind() || a.parameter_index() != b.parameter_index() {
                    return false;
                }
                match (a.type_(), b.type_()) {
                    (None, None) => {}
                    (Some(ta), Some(tb)) if checker.is_type_identical_to(ta, tb) => {}
                    _ => return false,
                }
            }
            (Some(_), None) | (None, Some(_)) => return false,
        }
        let a = checker.get_return_type_of_signature(own);
        let b = checker.get_return_type_of_signature(called);
        checker.is_type_identical_to(a, b)
    }

    pub(super) fn call(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        self.mutation(callee);
        let is_prop_access = callee.kind() == Kind::PropertyAccessExpression;
        let target_sym =
            if is_prop_access { callee.name().and_then(|name| self.resolve(name)) } else { self.resolve(callee) };
        let resolved_callable = target_sym.and_then(|sym| self.resolve_callable_or_method(sym));
        if (self.enclosing.is_some() || self.anon_async.is_some())
            && let Some((resolved_sym, ref to)) = resolved_callable
        {
            let to_async = implementation(resolved_sym).and_then(callee_function_or_method).is_some_and(is_async_fn);
            if let Some((from, _)) = &self.enclosing {
                self.facts.call_edges.push(CallEdge {
                    from: from.clone(),
                    to: to.clone(),
                    in_async: self.in_async,
                    to_async,
                });
            }
            if !to_async && let Some((from, _)) = &self.anon_async {
                self.facts.call_edges.push(CallEdge {
                    from: from.clone(),
                    to: to.clone(),
                    in_async: self.in_async,
                    to_async: false,
                });
            }
        }
        if let Some(&[method]) = target_sym.as_ref().map(|symbol| symbol.declarations())
            && method.kind() == Kind::MethodDeclaration
            && !method.type_parameters().is_empty()
        {
            self.instantiate(call, method, method);
        }
        if let Some(symbol) = target_sym
            && let Some(key) = self.callable_key(symbol)
        {
            let declaration = implementation(symbol);
            self.record_call(call, key, declaration);
            if let Some(declaration) = declaration
                && let Some(generic) = types::generic_declaration(declaration)
            {
                self.instantiate(call, declaration, generic);
            }
            match self.concrete_call_target(resolved_callable) {
                Some(target) => self.pass_out_against_params(call, own_params(target)),
                None => self.pass_out(call),
            }
            return;
        }
        if is_prop_access
            && let Some(symbol) = target_sym
            && let &[method] = symbol.declarations()
            && method.kind() == Kind::MethodDeclaration
            && method.body().is_some()
            && let Some(key) = self.decl_key(method)
        {
            self.record_call(call, key, Some(method));
        }
        match self.concrete_call_target(resolved_callable) {
            Some(target) => self.pass_out_against_params(call, own_params(target)),
            None => self.pass_out(call),
        }
    }

    fn record_call(&mut self, call: P<Node>, key: SymbolKey, target: Option<P<Node>>) {
        if self.public.contains(&key) {
            self.facts.calls.push(Call {
                callee: key,
                from: self.enclosing_key().cloned(),
                at: self.loc(call),
                args: Vec::new(),
                spread: false,
            });
            return;
        }
        let params = target.and_then(callee_function_or_method).map_or(&[][..], own_params);
        let mut args = Vec::with_capacity(call.arguments().len());
        let mut spread = false;
        for (position, &arg) in call.arguments().iter().enumerate() {
            if arg.kind() == Kind::SpreadElement {
                spread = true;
                break;
            }
            args.push(self.argument(arg, params.get(position).copied()));
        }
        self.facts.calls.push(Call {
            callee: key,
            from: self.enclosing_key().cloned(),
            at: self.loc(call),
            args,
            spread,
        });
    }

    fn concrete_call_target(&mut self, resolved_callable: Option<(P<Symbol>, SymbolKey)>) -> Option<P<Node>> {
        let (target_sym, _) = resolved_callable?;
        let decl = implementation(target_sym)?;
        if decl.flags().contains(NodeFlags::Ambient) {
            return None;
        }
        if decl.kind() == Kind::MethodDeclaration {
            let owner = decl.parent().filter(|parent| parent.kind() == Kind::ClassDeclaration)?;
            if !target_sym
                .declarations()
                .iter()
                .all(|&d| d.kind() == Kind::MethodDeclaration && d.parent() == Some(owner))
            {
                return None;
            }
            if decl.body().is_none()
                || ast::has_syntactic_modifier(decl, ModifierFlags::Abstract)
                || owner.flags().contains(NodeFlags::Ambient)
            {
                return None;
            }
            let class_key = self.decl_key(owner)?;
            return (!self.public.contains(&class_key)).then_some(decl);
        }
        let func = callee_function(decl)?;
        func.body().is_some().then_some(func)
    }

    fn concrete_constructor(&mut self, class: P<Node>) -> Option<P<Node>> {
        if class.flags().contains(NodeFlags::Ambient) {
            return None;
        }
        let class_key = self.decl_key(class)?;
        if self.public.contains(&class_key) {
            return None;
        }
        class.members().iter().copied().find(|member| member.kind() == Kind::Constructor && member.body().is_some())
    }

    fn pass_out_against_params(&mut self, call: P<Node>, params: &[P<Node>]) {
        let mut saw_spread = false;
        for (i, &arg) in call.arguments().iter().enumerate() {
            if saw_spread || arg.kind() == Kind::SpreadElement {
                saw_spread = true;
                self.passed_out(arg);
                continue;
            }
            if self.arg_escapes_to_param(arg, params.get(i).copied()) {
                self.passed_out(arg);
            }
        }
    }

    fn arg_escapes_to_param(&mut self, arg: P<Node>, param: Option<P<Node>>) -> bool {
        let Some(param) = param else {
            return true;
        };
        if param.as_parameter_declaration().dot_dot_dot_token().is_some() {
            return true;
        }
        let param_ty = if let Some(sym) = param.symbol() {
            self.checker.get_type_of_symbol_exported(sym)
        } else if let Some(type_node) = param.type_node() {
            self.checker.get_type_from_type_node_exported(type_node)
        } else {
            return true;
        };
        if param_ty.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable) {
            return true;
        }
        let arg_ty = self.checker.get_type_at_location(arg);
        let param_nn = self.checker.get_non_nullable_type(param_ty);
        let arg_nn = self.checker.get_non_nullable_type(arg_ty);
        if self.checker.is_type_identical_to(param_nn, arg_nn) {
            return false;
        }
        self.param_type_hides_reads(param_nn)
    }

    fn param_type_hides_reads(&mut self, t: P<Type>) -> bool {
        let flags = t.flags();
        if flags.intersects(TypeFlags::AnyOrUnknown | TypeFlags::NonPrimitive | TypeFlags::Instantiable) {
            return true;
        }
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            return t.types().iter().any(|&part| self.param_type_hides_reads(part));
        }
        if !flags.contains(TypeFlags::Object) {
            return false;
        }
        if !self.checker.get_index_infos_of_type_exported(t).is_empty() {
            return true;
        }
        match t.symbol() {
            Some(sym) if sym.flags().intersects(SymbolFlags::Interface | SymbolFlags::Class) => {
                self.symbol_decl_key(sym).is_none()
            }
            _ => {
                t.object_flags().contains(ObjectFlags::Anonymous)
                    && self.checker.get_properties_of_type_exported(t).is_empty()
            }
        }
    }

    fn argument(&mut self, arg: P<Node>, param: Option<P<Node>>) -> Arg {
        let value = self.arg_value(arg);
        let nullable = param.is_some_and(|param| self.nullable_param(param));
        let maybe_nullish = nullable && self.may_be_nullish(arg);
        let has_default = param.is_some_and(|param| param.as_parameter_declaration().initializer().is_some());
        let maybe_undefined = has_default && self.may_be_undefined(arg);
        let union_arms_mask = param
            .filter(|p| p.type_node().map(ast::skip_type_parentheses).is_some_and(|t| t.kind() == Kind::UnionType))
            .and_then(|p| self.union_param_arms(p))
            .and_then(|arms| self.match_union_arms(arg, &arms));
        Arg { value, maybe_nullish, maybe_undefined, union_arms_mask }
    }

    pub(super) fn new_expression(&mut self, new: P<Node>) {
        let class = new
            .expression()
            .map(ast::skip_parentheses)
            .and_then(|class| self.resolve_decl(class))
            .filter(|declaration| declaration.kind() == Kind::ClassDeclaration);
        match class.and_then(|class| self.concrete_constructor(class)) {
            Some(ctor) => self.pass_out_against_params(new, own_params(ctor)),
            None => self.pass_out(new),
        }
        let Some(class) = class else {
            return;
        };
        if let Some(generic) = types::generic_declaration(class) {
            self.instantiate(new, class, generic);
        }
    }

    /// Records the type arguments a call or `new` resolves to, inferred ones included.
    fn instantiate(&mut self, call: P<Node>, declaration: P<Node>, generic: P<Node>) {
        let Some(target) = self.instantiation_target(call, declaration, generic) else {
            return;
        };
        // Inference from a value of an unknown type, as when a dependency is not installed, falls back to the constraint.
        let guessed = call.type_arguments().is_empty()
            && call.arguments().iter().any(|&argument| {
                let argument = self.checker.get_type_at_location(argument);
                self.gives_any(argument, 0)
            });
        if guessed {
            return self.instantiation(call, target, generic, &[]);
        }
        let signature = self.checker.get_resolved_signature_exported(call);
        let arguments = self.checker.get_type_arguments_for_resolved_signature(signature);
        self.instantiation(call, target, generic, &arguments);
    }

    fn arg_value(&mut self, arg: P<Node>) -> ArgValue {
        let arg = ast::skip_parentheses(arg);
        if let Some(literal) = literal(arg) {
            return ArgValue::Literal(literal);
        }
        match arg.kind() {
            Kind::Identifier if arg.text() == "undefined" => ArgValue::Literal("undefined".into()),
            Kind::Identifier | Kind::PropertyAccessExpression => {
                match self.resolve(arg).and_then(|symbol| self.constant_key(symbol)) {
                    Some(key) => ArgValue::Constant { key, written: source_text(arg).to_string() },
                    None => ArgValue::Other,
                }
            }
            _ => ArgValue::Other,
        }
    }

    fn is_static_default(&mut self, node: P<Node>, depth: u32) -> bool {
        const MAX_DEPTH: u32 = 32;
        if depth > MAX_DEPTH {
            return false;
        }
        let node = ast::skip_parentheses(node);
        if literal(node).is_some() {
            return true;
        }
        match node.kind() {
            Kind::Identifier if node.text() == "undefined" => true,
            Kind::Identifier | Kind::PropertyAccessExpression => {
                self.resolve(node).and_then(|symbol| self.constant_key(symbol)).is_some()
            }
            Kind::PrefixUnaryExpression => self.is_static_default(node.as_prefix_unary_expression().operand, depth + 1),
            Kind::BinaryExpression => {
                let data = node.as_binary_expression();
                self.is_static_default(data.left, depth + 1) && self.is_static_default(data.right.get(), depth + 1)
            }
            Kind::AsExpression | Kind::SatisfiesExpression => {
                node.expression().is_some_and(|operand| self.is_static_default(operand, depth + 1))
            }
            Kind::ArrayLiteralExpression => node
                .as_array_literal_expression()
                .elements
                .nodes()
                .iter()
                .all(|&element| element.kind() != Kind::SpreadElement && self.is_static_default(element, depth + 1)),
            Kind::ObjectLiteralExpression => {
                node.as_object_literal_expression().properties.nodes().iter().all(|&property| {
                    property.kind() == Kind::PropertyAssignment
                        && property.initializer().is_some_and(|value| self.is_static_default(value, depth + 1))
                })
            }
            _ => false,
        }
    }
}

fn is_typeof_undefined(typeof_node: P<Node>) -> bool {
    let Some((parent, current)) = ascend_parens(typeof_node).filter(|(p, _)| p.kind() == Kind::BinaryExpression) else {
        return false;
    };
    let data = parent.as_binary_expression();
    if !is_equality(data.operator_token.kind()) {
        return false;
    }
    let other = if data.left == current {
        data.right.get()
    } else if data.right.get() == current {
        data.left
    } else {
        return false;
    };
    string_literal(other) == Some("undefined")
}

/// `{}` or `[]` for an empty object or array literal, however it is spaced, commented or parenthesized. Rules match
/// a parameter default's text against these two.
fn empty_literal(node: P<Node>) -> Option<&'static str> {
    let node = ast::skip_parentheses(node);
    match node.kind() {
        Kind::ObjectLiteralExpression => {
            node.as_object_literal_expression().properties.nodes().is_empty().then_some("{}")
        }
        Kind::ArrayLiteralExpression => node.as_array_literal_expression().elements.nodes().is_empty().then_some("[]"),
        _ => None,
    }
}
