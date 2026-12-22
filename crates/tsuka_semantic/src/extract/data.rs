use std::collections::BTreeSet;

use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, Symbol, SymbolFlags};
use tsrs_checker::types::{ContextFlags, MappedType, ObjectFlags, SignatureKind, TypeFlags};
use tsrs_checker::{Signature, Type};
use tsrs_core::P;

use super::{
    Extractor, declared_in_libs, in_declaration_file, is_async_fn, member_or_ident, own_params, static_member_names,
    string_literal,
};
use crate::facts::{ConstructedInterface, Import, Location, Ref, RefKind, SuppliedProp, SymbolKey};

const PRIMITIVE_OR_EMPTY: TypeFlags = TypeFlags::StringLike
    .union(TypeFlags::NumberLike)
    .union(TypeFlags::BooleanLike)
    .union(TypeFlags::BigIntLike)
    .union(TypeFlags::ESSymbolLike)
    .union(TypeFlags::Void)
    .union(TypeFlags::Undefined)
    .union(TypeFlags::Null)
    .union(TypeFlags::Never)
    .union(TypeFlags::AnyOrUnknown);

const TRANSPARENT_CONTAINERS: &[&str] = &[
    "Array",
    "ReadonlyArray",
    "Map",
    "ReadonlyMap",
    "WeakMap",
    "Set",
    "ReadonlySet",
    "Promise",
    "PromiseLike",
    "Iterable",
    "Iterator",
    "AsyncIterable",
    "AsyncIterator",
    "Generator",
    "AsyncGenerator",
];

#[derive(Clone, Copy)]
enum InitContext {
    Normal,
    ParamDefault,
}

impl InitContext {
    fn is_default(self) -> bool {
        matches!(self, Self::ParamDefault)
    }
}

#[derive(Clone, Copy)]
enum InterfaceWalk {
    Nominal,
    WithAnonymousProps,
}

struct TargetInterface {
    key: SymbolKey,
    declared_type: P<Type>,
}

impl Extractor<'_> {
    /// Tracks object literals contextually typed as a project interface (or `Partial`/`Readonly`/`Required` of one):
    /// records `ConstructedInterface`, `SuppliedProp` for static properties, `open_origin` for spreads or computed
    /// property names, and checks nested property initializers for non-literal inflows.
    pub(super) fn data_object_literal(&mut self, literal: P<Node>) {
        let Some(contextual) = self.checker.get_contextual_type_exported(literal, ContextFlags::None) else {
            return;
        };
        let targets = self.literal_target_interfaces(literal, contextual);
        if targets.is_empty() {
            return;
        }
        let init_ctx = if is_parameter_default_init(literal) { InitContext::ParamDefault } else { InitContext::Normal };
        let at = self.loc(literal);
        for target in &targets {
            self.facts.constructed_interfaces.push(ConstructedInterface {
                interface: target.key.clone(),
                at: at.clone(),
                in_default_init: init_ctx.is_default(),
            });
        }
        for &prop in literal.as_object_literal_expression().properties.nodes() {
            match prop.kind() {
                Kind::SpreadAssignment => self.mark_targets_open(&targets),
                Kind::SetAccessor => {
                    let Some(name) = prop.name() else {
                        continue;
                    };
                    if name.kind() == Kind::ComputedPropertyName {
                        self.mark_targets_open(&targets);
                        continue;
                    }
                    let prop_name = ast::get_property_name_for_property_name_node(name);
                    let prop_at = self.loc(prop);
                    self.record_setter_read(contextual, &targets, &prop_name, &prop_at);
                }
                Kind::PropertyAssignment
                | Kind::ShorthandPropertyAssignment
                | Kind::MethodDeclaration
                | Kind::GetAccessor => {
                    let Some(name) = prop.name() else {
                        continue;
                    };
                    if name.kind() == Kind::ComputedPropertyName {
                        self.mark_targets_open(&targets);
                        continue;
                    }
                    let prop_name = ast::get_property_name_for_property_name_node(name);
                    let prop_at = self.loc(prop);
                    self.record_supplied_prop(contextual, &targets, &prop_name, &prop_at, init_ctx);
                    self.check_object_prop_inflow(prop, contextual, &targets, &prop_name);
                }
                _ => {}
            }
        }
    }

    /// Tracks JSX elements (`<Comp ...>` / `<Comp ... />`) whose component props type is a project interface:
    /// records `ConstructedInterface`, `SuppliedProp` for each attribute and non-whitespace children, `open_origin`
    /// for spread attributes, and checks attribute expression inflows.
    pub(super) fn data_jsx_element(&mut self, node: P<Node>) {
        let (tag_name, attributes) = match node.kind() {
            Kind::JsxOpeningElement => {
                let el = node.as_jsx_opening_element();
                (el.tag_name, el.attributes)
            }
            Kind::JsxSelfClosingElement => {
                let el = node.as_jsx_self_closing_element();
                (el.tag_name, el.attributes)
            }
            _ => return,
        };
        if is_intrinsic_jsx_tag(tag_name) {
            return;
        }
        let Some(props_ty) = self.component_props_type(tag_name) else {
            return;
        };
        let targets = self.target_interfaces(props_ty);
        if targets.is_empty() {
            return;
        }
        let at = self.loc(node);
        for target in &targets {
            self.facts.constructed_interfaces.push(ConstructedInterface {
                interface: target.key.clone(),
                at: at.clone(),
                in_default_init: false,
            });
        }
        for &attr in attributes.as_jsx_attributes().properties().nodes() {
            match attr.kind() {
                Kind::JsxSpreadAttribute => self.mark_targets_open(&targets),
                Kind::JsxAttribute => {
                    let data = attr.as_jsx_attribute();
                    let name = data.name();
                    if name.kind() != Kind::Identifier {
                        continue;
                    }
                    let prop_name = name.text();
                    let attr_at = self.loc(attr);
                    self.record_supplied_prop(props_ty, &targets, prop_name, &attr_at, InitContext::Normal);
                    if let Some(init) = data.initializer()
                        && init.kind() == Kind::JsxExpression
                        && let Some(expr) = init.expression()
                        && let Some(prop_ty) = self.resolved_prop_type(props_ty, &targets, prop_name)
                    {
                        self.check_inflow(expr, prop_ty, 0);
                    }
                }
                _ => {}
            }
        }
        if node.kind() == Kind::JsxOpeningElement
            && let Some(parent) = node.parent().filter(|p| p.kind() == Kind::JsxElement)
            && has_meaningful_jsx_children(parent)
        {
            self.record_supplied_prop(props_ty, &targets, "children", &at, InitContext::Normal);
        }
    }

    /// Marks project interfaces and enums targeted by `x as T` / `<T>x` assertions as `open_origin` (skipping
    /// `as const` and pure non-null narrowings where the non-nullable operand type is already identical to the target),
    /// and marks source return interfaces open on function-type assertions that change the return interface.
    pub(super) fn data_assertion(&mut self, node: P<Node>) {
        if is_const_assertion(node) {
            return;
        }
        let target_ty = self.checker.get_type_at_location(node);
        let dst_nn = self.checker.get_non_nullable_type(target_ty);
        let src_nn = node.expression().map(|operand| {
            let src = self.checker.get_type_at_location(operand);
            self.checker.get_non_nullable_type(src)
        });
        if let Some(src_nn) = src_nn {
            self.check_fn_assertion(src_nn, dst_nn);
        }
        let mut keys = Vec::new();
        self.collect_assertion_targets(target_ty, 0, &mut keys);
        if keys.is_empty() {
            return;
        }
        if let Some(src_nn) = src_nn
            && src_nn.symbol() == dst_nn.symbol()
            && self.checker.is_type_identical_to(src_nn, dst_nn)
        {
            return;
        }
        self.facts.open_origin.extend(keys);
    }

    fn check_fn_assertion(&mut self, src_nn: P<Type>, dst_nn: P<Type>) {
        let dst_sigs = self.call_signatures_of(dst_nn);
        if dst_sigs.is_empty() {
            return;
        }
        let src_sigs = self.call_signatures_of(src_nn);
        if src_sigs.is_empty() {
            return;
        }
        let mut dst_ret_ifaces = BTreeSet::new();
        for &sig in &dst_sigs {
            let ret = self.checker.get_return_type_of_signature_exported(sig);
            self.collect_reachable_interfaces(ret, 0, InterfaceWalk::Nominal, &mut dst_ret_ifaces);
        }
        let mut src_ret_ifaces = BTreeSet::new();
        for &sig in &src_sigs {
            let ret = self.checker.get_return_type_of_signature_exported(sig);
            self.collect_reachable_interfaces(ret, 0, InterfaceWalk::Nominal, &mut src_ret_ifaces);
        }
        for key in &src_ret_ifaces {
            if !dst_ret_ifaces.contains(key) {
                self.facts.open_origin.insert(key.clone());
            }
        }
        for key in &dst_ret_ifaces {
            if !src_ret_ifaces.contains(key) {
                self.facts.open_origin.insert(key.clone());
            }
        }
    }

    /// Handles dynamic-mutation calls (`Object.assign`, `Object.defineProperty`, `Reflect.set`,
    /// `React.createElement`/`cloneElement`), project-ambient calls returning project interfaces, generic
    /// deserializer calls whose callback returns `any`/`unknown`, and non-literal argument inflows.
    pub(super) fn data_call(&mut self, call: P<Node>) {
        let args = call.arguments();
        let mut resolved_sig: Option<P<Signature>> = None;
        if call.kind() == Kind::CallExpression {
            if !args.is_empty() {
                self.check_dynamic_call(call, args);
            }
            self.check_ambient_return_call(call, &mut resolved_sig);
        }
        if args.is_empty() {
            return;
        }
        self.check_generic_deserializer_call(call, args, &mut resolved_sig);
        let needs_inflow_check =
            args.iter().any(|&arg| arg.kind() == Kind::SpreadElement || may_be_non_literal_inflow(arg));
        if !needs_inflow_check {
            return;
        }
        let sig = resolved_sig.unwrap_or_else(|| self.checker.get_resolved_signature_exported(call));
        let params = sig.parameters();
        if params.is_empty() {
            return;
        }
        for (idx, &arg) in args.iter().enumerate() {
            if arg.kind() == Kind::SpreadElement {
                for p_idx in idx..params.len() {
                    let param_ty = self.checker.get_type_at_position_exported(sig, p_idx);
                    self.mark_type_interfaces_open(param_ty);
                }
                break;
            }
            if !may_be_non_literal_inflow(arg) {
                continue;
            }
            let param_ty = self.checker.get_type_at_position_exported(sig, idx);
            self.check_inflow(arg, param_ty, 0);
        }
    }

    /// Marks project interfaces reachable from callback parameters as `open_origin` when the callback narrows an
    /// untyped (`any`/`unknown`/`object`/index-signature) contextual parameter or sits inside an external/ambient
    /// dispatch or `any`-typed property.
    pub(super) fn data_callback(&mut self, func: P<Node>) {
        let params = own_params(func);
        if !has_non_primitive_param_annotation(params) {
            return;
        }
        if let Some(ctx) = self.checker.get_contextual_type_exported(func, ContextFlags::None) {
            let ctx_nn = self.checker.get_non_nullable_type(ctx);
            if ctx.flags().intersects(TypeFlags::AnyOrUnknown)
                || ctx_nn.flags().intersects(TypeFlags::AnyOrUnknown)
                || is_lib_function_type(ctx_nn)
            {
                self.mark_annotated_params_open(params);
                return;
            }
            let sigs = self.call_signatures_of(ctx_nn);
            if !sigs.is_empty() {
                self.mark_narrowed_params_open(params, &sigs);
                return;
            }
        }
        if self.is_in_external_or_untyped_dispatch(func) {
            self.mark_annotated_params_open(params);
        }
    }

    /// Marks project interfaces reachable from overriding method parameters as `open_origin` when a base class or
    /// implemented interface declares that parameter (or rest parameter) as `any`/`unknown`, or when an
    /// object-literal method narrows an untyped contextual property or sits inside external/untyped dispatch.
    pub(super) fn data_method_override(&mut self, method: P<Node>) {
        let Some(parent) = method.parent() else {
            return;
        };
        let params = own_params(method);
        if !has_non_primitive_param_annotation(params) {
            return;
        }
        if parent.kind() == Kind::ObjectLiteralExpression {
            self.data_object_method_callback(method, parent, params);
            return;
        }
        if !matches!(parent.kind(), Kind::ClassDeclaration | Kind::ClassExpression)
            || ast::has_syntactic_modifier(method, ModifierFlags::Static)
        {
            return;
        }
        let has_extends = ast::get_heritage_clause(parent, Kind::ExtendsKeyword).is_some();
        let implements_clause = ast::get_heritage_clause(parent, Kind::ImplementsKeyword);
        if !has_extends && implements_clause.is_none() {
            return;
        }
        let Some(name) = method.name().filter(|n| n.kind() != Kind::ComputedPropertyName) else {
            return;
        };
        let method_name = ast::get_property_name_for_property_name_node(name);
        let Some(class_sym) = parent.symbol() else {
            return;
        };
        let declared = self.checker.get_declared_type_of_symbol_exported(class_sym);
        let mut supertypes: Vec<P<Type>> = self.checker.get_base_types_exported(declared).to_vec();
        if let Some(clause) = implements_clause {
            for &implemented in clause.as_heritage_clause().types().nodes() {
                supertypes.push(self.checker.get_type_from_type_node_exported(implemented));
            }
        }
        for supertype in supertypes {
            let Some(base_prop) = self.checker.get_property_of_type_exported(supertype, &method_name) else {
                continue;
            };
            let base_ty = self.checker.get_type_of_symbol_exported(base_prop);
            let base_sigs = self.call_signatures_of(base_ty);
            if !base_sigs.is_empty() {
                self.mark_narrowed_params_open(params, &base_sigs);
            }
        }
    }

    fn data_object_method_callback(&mut self, method: P<Node>, literal: P<Node>, params: &[P<Node>]) {
        if let Some(ctx_obj) = self.checker.get_contextual_type_exported(literal, ContextFlags::None)
            && let Some(name) = method.name().filter(|n| n.kind() != Kind::ComputedPropertyName)
        {
            let ctx_nn = self.checker.get_non_nullable_type(ctx_obj);
            if ctx_obj.flags().intersects(TypeFlags::AnyOrUnknown) || ctx_nn.flags().intersects(TypeFlags::AnyOrUnknown)
            {
                self.mark_annotated_params_open(params);
                return;
            }
            let prop_name = ast::get_property_name_for_property_name_node(name);
            if let Some(prop_sym) = self.checker.get_property_of_type_exported(ctx_nn, &prop_name) {
                let prop_ty = self.checker.get_type_of_symbol_exported(prop_sym);
                let prop_nn = self.checker.get_non_nullable_type(prop_ty);
                if prop_ty.flags().intersects(TypeFlags::AnyOrUnknown)
                    || prop_nn.flags().intersects(TypeFlags::AnyOrUnknown)
                    || is_lib_function_type(prop_nn)
                {
                    self.mark_annotated_params_open(params);
                    return;
                }
                let sigs = self.call_signatures_of(prop_nn);
                if !sigs.is_empty() {
                    self.mark_narrowed_params_open(params, &sigs);
                    return;
                }
            }
        }
        if self.is_in_external_or_untyped_dispatch(method) {
            self.mark_annotated_params_open(params);
        }
    }

    fn mark_annotated_params_open(&mut self, params: &[P<Node>]) {
        let mut keys = BTreeSet::new();
        for &param in params {
            let Some(type_node) = param.type_node().filter(|&tn| !is_primitive_type_node(tn)) else {
                continue;
            };
            let param_ty = self.checker.get_type_from_type_node_exported(type_node);
            self.collect_reachable_interfaces(param_ty, 0, InterfaceWalk::WithAnonymousProps, &mut keys);
        }
        self.facts.open_origin.extend(keys);
    }

    fn mark_narrowed_params_open(&mut self, params: &[P<Node>], sigs: &[P<Signature>]) {
        let mut keys = BTreeSet::new();
        for (idx, &param) in params.iter().enumerate() {
            let Some(type_node) = param.type_node().filter(|&tn| !is_primitive_type_node(tn)) else {
                continue;
            };
            if sigs.iter().any(|&sig| self.sig_param_is_untyped(sig, idx)) {
                let param_ty = self.checker.get_type_from_type_node_exported(type_node);
                self.collect_reachable_interfaces(param_ty, 0, InterfaceWalk::WithAnonymousProps, &mut keys);
            }
        }
        self.facts.open_origin.extend(keys);
    }

    fn is_in_external_or_untyped_dispatch(&mut self, func: P<Node>) -> bool {
        let mut child = func;
        for _ in 0..10 {
            let Some(parent) = child.parent() else {
                return false;
            };
            match parent.kind() {
                Kind::ParenthesizedExpression
                | Kind::AsExpression
                | Kind::SatisfiesExpression
                | Kind::TypeAssertionExpression
                | Kind::PropertyAssignment
                | Kind::ArrayLiteralExpression
                | Kind::ConditionalExpression => {
                    child = parent;
                }
                Kind::ObjectLiteralExpression => {
                    if let Some(ctx) = self.checker.get_contextual_type_exported(parent, ContextFlags::None)
                        && self.is_untyped_param_type(ctx)
                    {
                        return true;
                    }
                    child = parent;
                }
                Kind::CallExpression | Kind::NewExpression => {
                    let args = parent.arguments();
                    let Some(arg_idx) = args.iter().position(|&arg| arg == child) else {
                        return false;
                    };
                    let sig = self.checker.get_resolved_signature_exported(parent);
                    if let Some(decl) = sig.declaration()
                        && is_external_decl(decl)
                        && !is_transparent_container_member(decl)
                    {
                        return true;
                    }
                    return self.sig_param_is_untyped(sig, arg_idx);
                }
                Kind::BinaryExpression => {
                    let data = parent.as_binary_expression();
                    if ast::is_assignment_operator(data.operator_token.kind()) && data.right.get() == child {
                        let lhs = ast::skip_parentheses(data.left);
                        let lhs_ty = self.checker.get_type_at_location(lhs);
                        if self.is_untyped_param_type(lhs_ty) {
                            return true;
                        }
                        if let Some(target) = member_or_ident(lhs)
                            && self.resolve_decl(target).is_some_and(is_external_decl)
                        {
                            return true;
                        }
                    }
                    return false;
                }
                _ => return false,
            }
        }
        false
    }

    fn check_ambient_return_call(&mut self, call: P<Node>, resolved_sig: &mut Option<P<Signature>>) {
        let Some(callee) = call.expression().and_then(member_or_ident) else {
            return;
        };
        let Some(callee_decl) = self.resolve_decl(callee) else {
            return;
        };
        if !is_external_decl(callee_decl)
            || !ast::get_source_file_of_node(callee_decl).is_some_and(|f| crate::is_own_path(self.root, f.file_name()))
        {
            return;
        }
        let sig = *resolved_sig.get_or_insert_with(|| self.checker.get_resolved_signature_exported(call));
        let Some(sig_decl) = sig.declaration() else {
            return;
        };
        if !is_external_decl(sig_decl) || is_transparent_container_member(sig_decl) {
            return;
        }
        let Some(ret_node) = sig_decl.type_node().filter(|&tn| !is_primitive_type_node(tn)) else {
            return;
        };
        let ret_ty = self.checker.get_type_from_type_node_exported(ret_node);
        let mut keys = BTreeSet::new();
        self.collect_reachable_interfaces(ret_ty, 0, InterfaceWalk::Nominal, &mut keys);
        self.facts.open_origin.extend(keys);
    }

    fn check_generic_deserializer_call(
        &mut self,
        call: P<Node>,
        args: &[P<Node>],
        resolved_sig: &mut Option<P<Signature>>,
    ) {
        if !args.iter().any(|&arg| may_be_callback_arg(arg)) {
            return;
        }
        let type_args = call.type_arguments();
        if type_args.is_empty() {
            let Some(callee) = call.expression().and_then(member_or_ident) else {
                return;
            };
            if !self.resolve_decl(callee).is_some_and(is_external_decl) {
                return;
            }
            let sig = *resolved_sig.get_or_insert_with(|| self.checker.get_resolved_signature_exported(call));
            if !sig.declaration().is_some_and(|decl| is_external_decl(decl) && !decl.type_parameters().is_empty()) {
                return;
            }
        }
        let has_any_returning_fn = args.iter().any(|&arg| {
            if !may_be_callback_arg(arg) {
                return false;
            }
            let arg_ty = self.checker.get_type_at_location(arg);
            let sigs = self.call_signatures_of(arg_ty);
            sigs.iter().any(|&fn_sig| {
                let ret = self.checker.get_return_type_of_signature_exported(fn_sig);
                self.type_contains_any_or_unknown(ret, 0)
            })
        });
        if !has_any_returning_fn {
            return;
        }
        let mut keys = BTreeSet::new();
        for &ta in type_args {
            if !is_primitive_type_node(ta) {
                let ta_ty = self.checker.get_type_from_type_node_exported(ta);
                self.collect_reachable_interfaces(ta_ty, 0, InterfaceWalk::Nominal, &mut keys);
            }
        }
        let call_ty = self.checker.get_type_at_location(call);
        self.collect_reachable_interfaces(call_ty, 0, InterfaceWalk::Nominal, &mut keys);
        self.facts.open_origin.extend(keys);
    }

    /// Handles dynamic computed-key writes (`obj[k] = v`), static bracket writes (`obj["k"] = v`), and non-literal
    /// assignment inflows into interface-typed targets.
    pub(super) fn data_assignment(&mut self, binary: P<Node>) {
        let data = binary.as_binary_expression();
        let op = data.operator_token.kind();
        if !ast::is_assignment_operator(op) {
            return;
        }
        let lhs = ast::skip_parentheses(data.left);
        if lhs.kind() == Kind::ElementAccessExpression {
            let elem = lhs.as_element_access_expression();
            let obj_ty = self.checker.get_type_at_location(elem.expression);
            let targets = self.target_interfaces(obj_ty);
            if targets.is_empty() {
                return;
            }
            if let Some(prop_name) = string_literal(elem.argument_expression) {
                let at = self.loc(binary);
                self.record_supplied_prop(obj_ty, &targets, prop_name, &at, InitContext::Normal);
                if let Some(prop_ty) = self.resolved_prop_type(obj_ty, &targets, prop_name) {
                    self.check_inflow(data.right.get(), prop_ty, 0);
                }
            } else {
                self.mark_targets_open(&targets);
            }
            return;
        }
        if !matches!(
            op,
            Kind::EqualsToken
                | Kind::QuestionQuestionEqualsToken
                | Kind::BarBarEqualsToken
                | Kind::AmpersandAmpersandEqualsToken
        ) {
            return;
        }
        let rhs = data.right.get();
        if !may_be_non_literal_inflow(rhs) {
            return;
        }
        let lhs_ty = self.checker.get_type_at_location(lhs);
        self.check_inflow(rhs, lhs_ty, 0);
    }

    /// Checks non-literal inflows into explicitly type-annotated variable declarations (`const x: Opts = expr`).
    pub(super) fn data_var_decl(&mut self, decl: P<Node>) {
        let (Some(type_node), Some(init)) = (decl.type_node(), decl.initializer()) else {
            return;
        };
        if is_primitive_type_node(type_node) || !may_be_non_literal_inflow(init) {
            return;
        }
        let target_ty = self.checker.get_type_from_type_node_exported(type_node);
        self.check_inflow(init, target_ty, 0);
    }

    /// Checks non-literal inflows returned from functions with an explicit return type annotation.
    pub(super) fn data_return(&mut self, ret: P<Node>) {
        let Some(expr) = ret.expression() else {
            return;
        };
        if !may_be_non_literal_inflow(expr) {
            return;
        }
        let Some(func) = ast::get_containing_function(ret) else {
            return;
        };
        let Some(type_node) = func.type_node() else {
            return;
        };
        if is_primitive_type_node(type_node) {
            return;
        }
        let mut target_ty = self.checker.get_type_from_type_node_exported(type_node);
        if is_async_fn(func)
            && let Some(awaited) = self.checker.get_awaited_type_exported(target_ty)
        {
            target_ty = awaited;
        }
        self.check_inflow(expr, target_ty, 0);
    }

    fn check_dynamic_call(&mut self, call: P<Node>, args: &[P<Node>]) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        if let Some((obj, method)) = static_member_names(callee) {
            match (obj, method) {
                ("Object", "assign" | "defineProperty" | "defineProperties") | ("Reflect", "set") => {
                    if let Some(&first) = args.first() {
                        let target_ty = self.checker.get_type_at_location(first);
                        self.mark_type_interfaces_open(target_ty);
                    }
                    return;
                }
                ("React", "createElement") => {
                    if let Some(&first) = args.first() {
                        self.mark_react_component_open(first);
                    }
                    return;
                }
                ("React", "cloneElement") => {
                    if let Some(&first) = args.first() {
                        self.mark_react_element_open(first);
                    }
                    return;
                }
                _ => {}
            }
        }
        if callee.kind() == Kind::Identifier {
            match callee.text() {
                "createElement" if self.resolve(callee).is_some_and(declared_in_libs) => {
                    if let Some(&first) = args.first() {
                        self.mark_react_component_open(first);
                    }
                }
                "cloneElement" if self.resolve(callee).is_some_and(declared_in_libs) => {
                    if let Some(&first) = args.first() {
                        self.mark_react_element_open(first);
                    }
                }
                _ => {}
            }
        }
    }

    fn mark_react_component_open(&mut self, component: P<Node>) {
        if string_literal(component).is_some() {
            return;
        }
        if let Some(props_ty) = self.component_props_type(component) {
            self.mark_type_interfaces_open(props_ty);
        }
    }

    fn mark_react_element_open(&mut self, element: P<Node>) {
        let ty = self.checker.get_type_at_location(element);
        let ty = self.checker.get_non_nullable_type(ty);
        for &arg in self.reference_arguments(ty) {
            self.mark_type_interfaces_open(arg);
        }
    }

    fn component_props_type(&mut self, tag: P<Node>) -> Option<P<Type>> {
        let tag_ty = self.checker.get_type_at_location(tag);
        let sig = self.checker.get_signatures_of_type_exported(tag_ty, SignatureKind::Call).first().copied().or_else(
            || self.checker.get_signatures_of_type_exported(tag_ty, SignatureKind::Construct).first().copied(),
        )?;
        let &first_param = sig.parameters().first()?;
        Some(self.checker.get_type_of_symbol_exported(first_param))
    }

    fn check_object_prop_inflow(
        &mut self,
        prop: P<Node>,
        contextual: P<Type>,
        targets: &[TargetInterface],
        prop_name: &str,
    ) {
        match prop.kind() {
            Kind::PropertyAssignment => {
                let Some(init) = prop.initializer() else {
                    return;
                };
                if !may_be_non_literal_inflow(init) {
                    return;
                }
                if let Some(prop_ty) = self.resolved_prop_type(contextual, targets, prop_name) {
                    self.check_inflow(init, prop_ty, 0);
                }
            }
            Kind::ShorthandPropertyAssignment => {
                let Some(prop_ty) = self.resolved_prop_type(contextual, targets, prop_name) else {
                    return;
                };
                let nested_targets = self.target_interfaces(prop_ty);
                if nested_targets.is_empty() {
                    return;
                }
                let Some(val_sym) = self.checker.get_shorthand_assignment_value_symbol(Some(prop)) else {
                    self.mark_targets_open(&nested_targets);
                    return;
                };
                let src_ty = self.checker.get_type_of_symbol_exported(val_sym);
                let src_nn = self.checker.get_non_nullable_type(src_ty);
                let target_nn = self.checker.get_non_nullable_type(prop_ty);
                if src_ty.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
                    || src_nn.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
                    || val_sym.declarations().iter().any(|&d| is_external_decl(d))
                {
                    self.mark_targets_open(&nested_targets);
                    return;
                }
                if !self.is_same_interface_flow(src_nn, &nested_targets) {
                    let at = self.loc(prop);
                    if let Some(lit) = val_sym
                        .declarations()
                        .first()
                        .copied()
                        .and_then(|decl| self.closed_const_object_literal(decl, prop, src_nn))
                    {
                        self.record_closed_const_object(lit, target_nn, src_nn, &nested_targets, &at);
                    } else {
                        self.record_anonymous_props(src_nn, &nested_targets, &at);
                        self.mark_targets_open(&nested_targets);
                    }
                }
            }
            _ => {}
        }
    }

    fn check_inflow(&mut self, value_expr: P<Node>, target_ty: P<Type>, depth: u32) {
        if depth > 6 {
            return;
        }
        let expr = peel_inflow_wrappers(value_expr);
        if !may_be_non_literal_inflow(expr) {
            return;
        }
        // Unwrap branching expressions so idiomatic `cond ? { a: 1 } : { b: 2 }` and `opts ?? {}` inspect each
        // arm instead of comparing their combined structural union against the interface.
        match expr.kind() {
            Kind::ConditionalExpression => {
                let data = expr.as_conditional_expression();
                self.check_inflow(data.when_true, target_ty, depth + 1);
                self.check_inflow(data.when_false, target_ty, depth + 1);
                return;
            }
            Kind::BinaryExpression => {
                let data = expr.as_binary_expression();
                if matches!(
                    data.operator_token.kind(),
                    Kind::QuestionQuestionToken | Kind::BarBarToken | Kind::AmpersandAmpersandToken
                ) {
                    self.check_inflow(data.left, target_ty, depth + 1);
                    self.check_inflow(data.right.get(), target_ty, depth + 1);
                    return;
                }
            }
            _ => {}
        }
        let targets = self.target_interfaces(target_ty);
        let target_nn = self.checker.get_non_nullable_type(target_ty);
        self.check_container_inflow(expr, target_nn, depth);
        if targets.is_empty() {
            return;
        }
        let src_ty = self.checker.get_type_at_location(expr);
        let src_nn = self.checker.get_non_nullable_type(src_ty);
        if src_ty.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
            || src_nn.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
        {
            self.mark_targets_open(&targets);
            return;
        }
        if self.is_external_value_source(expr) {
            self.mark_targets_open(&targets);
            return;
        }
        if self.is_same_interface_flow(src_nn, &targets) {
            return;
        }
        let at = self.loc(expr);
        if expr.kind() == Kind::Identifier
            && let Some(decl) = self.resolve_decl(expr)
            && let Some(lit) = self.closed_const_object_literal(decl, expr, src_nn)
        {
            self.record_closed_const_object(lit, target_nn, src_nn, &targets, &at);
            return;
        }
        self.record_anonymous_props(src_nn, &targets, &at);
        self.mark_targets_open(&targets);
    }

    fn check_container_inflow(&mut self, expr: P<Node>, target_nn: P<Type>, depth: u32) {
        if !self.has_container_interface_args(target_nn, 0) {
            return;
        }
        let src_ty = self.checker.get_type_at_location(expr);
        let src_nn = self.checker.get_non_nullable_type(src_ty);
        if src_ty.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
            || src_nn.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
            || self.is_external_value_source(expr)
        {
            self.mark_container_interface_args_open(target_nn, 0);
            return;
        }
        self.check_container_types(src_nn, target_nn, depth);
    }

    fn has_container_interface_args(&mut self, t: P<Type>, depth: u32) -> bool {
        if depth > 3 {
            return false;
        }
        let parts = if t.flags().contains(TypeFlags::Union) { t.types() } else { std::slice::from_ref(&t) };
        parts.iter().any(|&part| {
            let Some((_, args)) = self.container_parts(part) else {
                return false;
            };
            args.iter().any(|&arg| {
                if !self.target_interfaces(arg).is_empty() {
                    return true;
                }
                let arg_nn = self.checker.get_non_nullable_type(arg);
                self.has_container_interface_args(arg_nn, depth + 1)
            })
        })
    }

    fn mark_container_interface_args_open(&mut self, t: P<Type>, depth: u32) {
        if depth > 3 {
            return;
        }
        let parts = if t.flags().contains(TypeFlags::Union) { t.types() } else { std::slice::from_ref(&t) };
        for &part in parts {
            let Some((_, args)) = self.container_parts(part) else {
                continue;
            };
            for &arg in args {
                let targets = self.target_interfaces(arg);
                self.mark_targets_open(&targets);
                let arg_nn = self.checker.get_non_nullable_type(arg);
                self.mark_container_interface_args_open(arg_nn, depth + 1);
            }
        }
    }

    fn check_container_types(&mut self, src_nn: P<Type>, target_nn: P<Type>, depth: u32) {
        if depth > 4 {
            return;
        }
        let target_parts = if target_nn.flags().contains(TypeFlags::Union) {
            target_nn.types()
        } else {
            std::slice::from_ref(&target_nn)
        };
        let src_parts =
            if src_nn.flags().contains(TypeFlags::Union) { src_nn.types() } else { std::slice::from_ref(&src_nn) };
        for &target_part in target_parts {
            let Some((target_sym, target_args)) = self.container_parts(target_part) else {
                continue;
            };
            for &src_part in src_parts {
                if src_part.flags().contains(TypeFlags::Never) {
                    continue;
                }
                if src_part.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable) {
                    self.mark_container_interface_args_open(target_part, 0);
                    continue;
                }
                let Some((src_sym, src_args)) = self.container_parts(src_part) else {
                    continue;
                };
                if !containers_compatible(src_sym, target_sym) || src_args.len() != target_args.len() {
                    continue;
                }
                for (&src_arg, &dst_arg) in src_args.iter().zip(target_args.iter()) {
                    let src_arg_nn = self.checker.get_non_nullable_type(src_arg);
                    if src_arg_nn.flags().contains(TypeFlags::Never) {
                        continue;
                    }
                    let arg_targets = self.target_interfaces(dst_arg);
                    if !arg_targets.is_empty()
                        && (src_arg.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
                            || src_arg_nn.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::Instantiable)
                            || !self.is_same_interface_flow(src_arg_nn, &arg_targets))
                    {
                        self.mark_targets_open(&arg_targets);
                    }
                    let dst_arg_nn = self.checker.get_non_nullable_type(dst_arg);
                    self.check_container_types(src_arg_nn, dst_arg_nn, depth + 1);
                }
            }
        }
    }

    fn container_parts(&mut self, t: P<Type>) -> Option<(P<Symbol>, &'static [P<Type>])> {
        if !t.flags().contains(TypeFlags::Object) || unwrap_safe_utility_alias(t).is_some() {
            return None;
        }
        let ref_args = self.reference_arguments(t);
        if !ref_args.is_empty()
            && let Some(sym) = t.symbol()
        {
            return Some((sym, ref_args));
        }
        if let Some(alias) = t.alias()
            && !alias.type_arguments().is_empty()
            && let Some(sym) = alias.symbol()
        {
            return Some((sym, alias.type_arguments()));
        }
        None
    }

    fn closed_const_object_literal(&mut self, decl: P<Node>, site: P<Node>, src_nn: P<Type>) -> Option<P<Node>> {
        if decl.kind() != Kind::VariableDeclaration
            || !ast::get_combined_node_flags(decl).intersects(NodeFlags::Constant)
            || ast::get_containing_function(decl).is_none()
            || ast::get_containing_function(decl) != ast::get_containing_function(site)
        {
            return None;
        }
        let init = decl.initializer().map(ast::skip_parentheses)?;
        if init.kind() != Kind::ObjectLiteralExpression {
            return None;
        }
        let closed = init.as_object_literal_expression().properties.nodes().iter().all(|&prop| {
            prop.kind() != Kind::SpreadAssignment
                && prop.name().is_some_and(|name| name.kind() != Kind::ComputedPropertyName)
        });
        if !closed {
            return None;
        }
        let closed_type = src_nn.flags().contains(TypeFlags::Object)
            && src_nn.object_flags().contains(ObjectFlags::Anonymous)
            && !src_nn
                .object_flags()
                .intersects(ObjectFlags::ClassOrInterface | ObjectFlags::Mapped | ObjectFlags::ReverseMapped)
            && self.checker.get_index_infos_of_type_exported(src_nn).is_empty();
        closed_type.then_some(init)
    }

    fn record_closed_const_object(
        &mut self,
        literal: P<Node>,
        target_nn: P<Type>,
        src_nn: P<Type>,
        targets: &[TargetInterface],
        at: &Location,
    ) {
        for target in targets {
            self.facts.constructed_interfaces.push(ConstructedInterface {
                interface: target.key.clone(),
                at: at.clone(),
                in_default_init: false,
            });
        }
        self.record_anonymous_props(src_nn, targets, at);
        for &prop in literal.as_object_literal_expression().properties.nodes() {
            if let Some(name) = prop.name().filter(|n| n.kind() != Kind::ComputedPropertyName) {
                let prop_name = ast::get_property_name_for_property_name_node(name);
                self.check_object_prop_inflow(prop, target_nn, targets, &prop_name);
            }
        }
    }

    fn is_same_interface_flow(&mut self, src_nn: P<Type>, targets: &[TargetInterface]) -> bool {
        let parts =
            if src_nn.flags().contains(TypeFlags::Union) { src_nn.types() } else { std::slice::from_ref(&src_nn) };
        !parts.is_empty()
            && parts.iter().all(|&part| {
                let unwrapped = self.unwrap_utility_alias(part);
                self.interface_decl_key(unwrapped).is_some_and(|key| targets.iter().any(|target| target.key == key))
            })
    }

    fn interface_decl_key(&mut self, t: P<Type>) -> Option<SymbolKey> {
        let sym = t.symbol().filter(|s| s.flags().contains(SymbolFlags::Interface))?;
        let [decl] = sym.declarations() else {
            return None;
        };
        if decl.kind() != Kind::InterfaceDeclaration || decl.flags().contains(NodeFlags::Ambient) {
            return None;
        }
        self.decl_key(*decl)
    }

    /// Records properties of an anonymous object type (e.g. `const raw = { a: 1 }; run(raw);`) as `SuppliedProp`
    /// on matching target interfaces when `src_nn` has no index signatures.
    fn record_anonymous_props(&mut self, src_nn: P<Type>, targets: &[TargetInterface], at: &Location) {
        if !src_nn.flags().contains(TypeFlags::Object)
            || !src_nn.object_flags().contains(ObjectFlags::Anonymous)
            || src_nn
                .object_flags()
                .intersects(ObjectFlags::ClassOrInterface | ObjectFlags::Mapped | ObjectFlags::ReverseMapped)
            || !self.checker.get_index_infos_of_type_exported(src_nn).is_empty()
        {
            return;
        }
        let props = self.checker.get_properties_of_type_exported(src_nn);
        let mut keys: BTreeSet<SymbolKey> = BTreeSet::new();
        for &prop in props {
            let name = prop.name();
            for target in targets {
                self.collect_prop_keys(target.declared_type, name, &mut keys);
            }
        }
        for prop in keys {
            self.facts.supplied_props.push(SuppliedProp { prop, at: at.clone(), in_default_init: false });
        }
    }

    /// Whether `expr` obtains its value directly from an external / ambient declaration (such as a `.d.ts` loader
    /// function or ambient global variable) rather than a generic standard container like `Array`/`Map`/`Promise`.
    fn is_external_value_source(&mut self, mut expr: P<Node>) -> bool {
        loop {
            expr = ast::skip_parentheses(expr);
            match expr.kind() {
                Kind::AwaitExpression => {
                    let Some(inner) = expr.expression() else {
                        return false;
                    };
                    expr = inner;
                }
                Kind::NonNullExpression => expr = expr.as_non_null_expression().expression(),
                _ => break,
            }
        }
        match expr.kind() {
            Kind::CallExpression | Kind::NewExpression => {
                let sig = self.checker.get_resolved_signature_exported(expr);
                let Some(decl) = sig.declaration() else {
                    return false;
                };
                if !is_external_decl(decl) {
                    return false;
                }
                !is_transparent_container_member(decl)
            }
            Kind::Identifier => self.resolve_decl(expr).is_some_and(is_external_decl),
            Kind::PropertyAccessExpression => expr
                .name()
                .and_then(|name| self.resolve_decl(name))
                .is_some_and(|decl| is_external_decl(decl) && decl.kind() != Kind::PropertySignature),
            _ => false,
        }
    }

    fn record_setter_read(&mut self, container: P<Type>, targets: &[TargetInterface], prop_name: &str, at: &Location) {
        let mut keys: BTreeSet<SymbolKey> = BTreeSet::new();
        self.collect_prop_keys(container, prop_name, &mut keys);
        for target in targets {
            self.collect_prop_keys(target.declared_type, prop_name, &mut keys);
        }
        for to in keys {
            self.facts.refs.push(Ref {
                to,
                kind: RefKind::Read,
                import: Import::None,
                at: at.clone(),
                from_class: None,
                write: None,
                direct_ident: false,
            });
        }
    }

    fn record_supplied_prop(
        &mut self,
        container: P<Type>,
        targets: &[TargetInterface],
        prop_name: &str,
        at: &Location,
        init_ctx: InitContext,
    ) {
        let mut keys: BTreeSet<SymbolKey> = BTreeSet::new();
        self.collect_prop_keys(container, prop_name, &mut keys);
        for target in targets {
            self.collect_prop_keys(target.declared_type, prop_name, &mut keys);
        }
        let in_default_init = init_ctx.is_default();
        for prop in keys {
            self.facts.supplied_props.push(SuppliedProp { prop, at: at.clone(), in_default_init });
        }
    }

    fn collect_prop_keys(&mut self, t: P<Type>, prop_name: &str, out: &mut BTreeSet<SymbolKey>) {
        if let Some(prop_sym) = self.checker.get_property_of_type_exported(t, prop_name) {
            for &decl in prop_sym.declarations() {
                if decl.kind() == Kind::PropertySignature
                    && let Some(key) = self.decl_key(decl)
                {
                    out.insert(key);
                }
            }
        }
    }

    fn resolved_prop_type(
        &mut self,
        container: P<Type>,
        targets: &[TargetInterface],
        prop_name: &str,
    ) -> Option<P<Type>> {
        if let Some(sym) = self.checker.get_property_of_type_exported(container, prop_name) {
            return Some(self.checker.get_type_of_symbol_exported(sym));
        }
        for target in targets {
            if let Some(sym) = self.checker.get_property_of_type_exported(target.declared_type, prop_name) {
                return Some(self.checker.get_type_of_symbol_exported(sym));
            }
        }
        None
    }

    /// Resolves target project interfaces for an object literal, filtering union contextual types (such as
    /// discriminated unions `A | B`) to the arms assignable from the literal itself.
    fn literal_target_interfaces(&mut self, literal: P<Node>, contextual: P<Type>) -> Vec<TargetInterface> {
        let non_null = self.checker.get_non_nullable_type(contextual);
        if non_null.flags().contains(TypeFlags::Union) {
            let lit_ty = self.checker.get_type_at_location(literal);
            let mut targets = Vec::new();
            let mut seen = BTreeSet::new();
            for &arm in non_null.types() {
                if self.checker.is_type_assignable_to_exported(lit_ty, arm) {
                    self.collect_target_interfaces(arm, 0, &mut seen, &mut targets);
                }
            }
            if !targets.is_empty() {
                return targets;
            }
        }
        self.target_interfaces(non_null)
    }

    fn target_interfaces(&mut self, t: P<Type>) -> Vec<TargetInterface> {
        let mut targets = Vec::new();
        let mut seen = BTreeSet::new();
        self.collect_target_interfaces(t, 0, &mut seen, &mut targets);
        targets
    }

    fn collect_target_interfaces(
        &mut self,
        t: P<Type>,
        depth: u32,
        seen: &mut BTreeSet<SymbolKey>,
        out: &mut Vec<TargetInterface>,
    ) {
        if depth > 4 {
            return;
        }
        let flags = t.flags();
        if flags.intersects(PRIMITIVE_OR_EMPTY) && !flags.intersects(TypeFlags::UnionOrIntersection | TypeFlags::Object)
        {
            return;
        }
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_target_interfaces(part, depth + 1, seen, out);
            }
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        if let Some(inner) = unwrap_safe_utility_alias(t) {
            self.collect_target_interfaces(inner, depth + 1, seen, out);
            return;
        }
        if let Some(symbol) = t.symbol().filter(|sym| sym.flags().contains(SymbolFlags::Interface)) {
            self.push_project_interface(t, symbol, seen, out);
            return;
        }
        if t.object_flags().contains(ObjectFlags::Mapped) {
            self.collect_mapped_target_interfaces(t, depth + 1, seen, out);
        }
    }

    fn collect_mapped_target_interfaces(
        &mut self,
        t: P<Type>,
        depth: u32,
        seen: &mut BTreeSet<SymbolKey>,
        out: &mut Vec<TargetInterface>,
    ) {
        MappedType::resolve_components(self.checker, t);
        if let Some(constraint) = t.as_mapped_type().constraint_type()
            && constraint.flags().contains(TypeFlags::Index)
            && let Some(target) = constraint.as_index_type().target()
        {
            self.collect_target_interfaces(target, depth, seen, out);
            return;
        }
        // Fallback for aliased homomorphic mapped types (e.g. `type MyPatch = Partial<Opts>`) whose constraint
        // was eagerly evaluated to a string-literal union: properties inherit declarations from the source interface.
        for &prop in self.checker.get_properties_of_type_exported(t) {
            for &decl in prop.declarations() {
                if decl.kind() == Kind::PropertySignature
                    && let Some(owner) = decl.parent().filter(|p| p.kind() == Kind::InterfaceDeclaration)
                    && let Some(sym) = owner.symbol()
                {
                    let declared = self.checker.get_declared_type_of_symbol_exported(sym);
                    self.push_project_interface(declared, sym, seen, out);
                }
            }
        }
    }

    fn push_project_interface(
        &mut self,
        ty: P<Type>,
        symbol: P<Symbol>,
        seen: &mut BTreeSet<SymbolKey>,
        out: &mut Vec<TargetInterface>,
    ) {
        let [decl] = symbol.declarations() else {
            return;
        };
        if decl.kind() != Kind::InterfaceDeclaration || decl.flags().contains(NodeFlags::Ambient) {
            return;
        }
        let Some(key) = self.decl_key(*decl) else {
            return;
        };
        if seen.insert(key.clone()) {
            out.push(TargetInterface { key, declared_type: ty });
        }
    }

    fn collect_assertion_targets(&mut self, t: P<Type>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        let flags = t.flags();
        if flags.intersects(TypeFlags::EnumLike)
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
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_assertion_targets(part, depth + 1, out);
            }
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        if let Some(inner) = unwrap_safe_utility_alias(t) {
            self.collect_assertion_targets(inner, depth + 1, out);
            return;
        }
        if let Some(sym) = t.symbol().filter(|s| s.flags().contains(SymbolFlags::Interface)) {
            if let [decl] = sym.declarations()
                && decl.kind() == Kind::InterfaceDeclaration
                && !decl.flags().contains(NodeFlags::Ambient)
                && let Some(key) = self.decl_key(*decl)
            {
                out.push(key);
            }
        } else if t.object_flags().contains(ObjectFlags::Mapped) {
            let mut seen = BTreeSet::new();
            let mut targets = Vec::new();
            self.collect_mapped_target_interfaces(t, depth + 1, &mut seen, &mut targets);
            out.extend(targets.into_iter().map(|target| target.key));
        }
        for &arg in self.reference_arguments(t) {
            self.collect_assertion_targets(arg, depth + 1, out);
        }
    }

    fn unwrap_utility_alias(&mut self, mut t: P<Type>) -> P<Type> {
        for _ in 0..4 {
            let Some(inner) = unwrap_safe_utility_alias(t) else {
                break;
            };
            t = self.checker.get_non_nullable_type(inner);
        }
        t
    }

    fn mark_type_interfaces_open(&mut self, t: P<Type>) {
        let targets = self.target_interfaces(t);
        self.mark_targets_open(&targets);
    }

    fn mark_targets_open(&mut self, targets: &[TargetInterface]) {
        for target in targets {
            self.facts.open_origin.insert(target.key.clone());
        }
    }

    fn call_signatures_of(&mut self, t: P<Type>) -> Vec<P<Signature>> {
        let nn = self.checker.get_non_nullable_type(t);
        let direct = self.checker.get_signatures_of_type_exported(nn, SignatureKind::Call);
        if !direct.is_empty() {
            return direct.to_vec();
        }
        if nn.flags().contains(TypeFlags::Union) {
            let mut sigs = Vec::new();
            for &arm in nn.types() {
                sigs.extend(self.checker.get_signatures_of_type_exported(arm, SignatureKind::Call));
            }
            return sigs;
        }
        Vec::new()
    }

    fn sig_param_is_untyped(&mut self, sig: P<Signature>, pos: usize) -> bool {
        if pos >= sig.parameters().len() && !sig.has_rest_parameter() {
            return false;
        }
        let param_ty = self.checker.get_type_at_position_exported(sig, pos);
        self.is_untyped_param_type(param_ty)
    }

    fn is_untyped_param_type(&mut self, ty: P<Type>) -> bool {
        let nn = self.checker.get_non_nullable_type(ty);
        if ty.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::NonPrimitive)
            || nn.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::NonPrimitive)
        {
            return true;
        }
        if nn.flags().contains(TypeFlags::Object) {
            let index_infos = self.checker.get_index_infos_of_type_exported(nn);
            if !index_infos.is_empty()
                && index_infos.iter().any(|info| info.value_type().flags().intersects(TypeFlags::AnyOrUnknown))
                && self.checker.get_properties_of_type_exported(nn).is_empty()
            {
                return true;
            }
        }
        false
    }

    fn type_contains_any_or_unknown(&mut self, t: P<Type>, depth: u32) -> bool {
        if depth > 3 {
            return false;
        }
        if t.flags().intersects(TypeFlags::AnyOrUnknown) {
            return true;
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            return t.types().iter().any(|&part| self.type_contains_any_or_unknown(part, depth + 1));
        }
        if t.flags().contains(TypeFlags::Object) {
            return self.reference_arguments(t).iter().any(|&arg| self.type_contains_any_or_unknown(arg, depth + 1));
        }
        false
    }

    fn collect_reachable_interfaces(
        &mut self,
        t: P<Type>,
        depth: u32,
        walk: InterfaceWalk,
        out: &mut BTreeSet<SymbolKey>,
    ) {
        if depth > 4 {
            return;
        }
        let flags = t.flags();
        if flags.intersects(PRIMITIVE_OR_EMPTY) && !flags.intersects(TypeFlags::UnionOrIntersection | TypeFlags::Object)
        {
            return;
        }
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_reachable_interfaces(part, depth + 1, walk, out);
            }
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        if let Some(inner) = unwrap_safe_utility_alias(t) {
            self.collect_reachable_interfaces(inner, depth + 1, walk, out);
            return;
        }
        if let Some(key) = self.interface_decl_key(t) {
            out.insert(key);
        } else if t.object_flags().contains(ObjectFlags::Mapped) {
            let mut seen = BTreeSet::new();
            let mut targets = Vec::new();
            self.collect_mapped_target_interfaces(t, depth + 1, &mut seen, &mut targets);
            out.extend(targets.into_iter().map(|target| target.key));
        } else if matches!(walk, InterfaceWalk::WithAnonymousProps)
            && t.object_flags().contains(ObjectFlags::Anonymous)
            && !t.symbol().is_some_and(|s| s.flags().intersects(SymbolFlags::Class | SymbolFlags::Interface))
            && self.checker.get_signatures_of_type_exported(t, SignatureKind::Call).is_empty()
        {
            for &prop in self.checker.get_properties_of_type_exported(t) {
                let prop_ty = self.checker.get_type_of_symbol_exported(prop);
                self.collect_reachable_interfaces(prop_ty, depth + 1, walk, out);
            }
            for info in self.checker.get_index_infos_of_type_exported(t) {
                self.collect_reachable_interfaces(info.value_type(), depth + 1, walk, out);
            }
        }
        for &arg in self.reference_arguments(t) {
            self.collect_reachable_interfaces(arg, depth + 1, walk, out);
        }
        if let Some(alias) = t.alias() {
            for &arg in alias.type_arguments() {
                self.collect_reachable_interfaces(arg, depth + 1, walk, out);
            }
        }
    }
}

fn is_external_decl(decl: P<Node>) -> bool {
    in_declaration_file(decl) || decl.flags().contains(NodeFlags::Ambient)
}

fn is_transparent_container_member(decl: P<Node>) -> bool {
    decl.parent().is_some_and(|owner| {
        owner.kind() == Kind::InterfaceDeclaration
            && owner.name().is_some_and(|name| {
                let text = name.text();
                let base = text.strip_suffix("Constructor").unwrap_or(text);
                TRANSPARENT_CONTAINERS.contains(&base)
            })
    })
}

fn containers_compatible(src_sym: P<Symbol>, dst_sym: P<Symbol>) -> bool {
    if src_sym == dst_sym {
        return true;
    }
    if !declared_in_libs(src_sym) || !declared_in_libs(dst_sym) {
        return false;
    }
    let family = |name: &str| match name {
        "Array" | "ReadonlyArray" | "Iterable" | "IterableIterator" => Some(0u8),
        "Set" | "ReadonlySet" => Some(1),
        "Map" | "ReadonlyMap" => Some(2),
        "Promise" | "PromiseLike" => Some(3),
        _ => None,
    };
    family(src_sym.name()).is_some_and(|f| family(dst_sym.name()) == Some(f))
}

fn has_non_primitive_param_annotation(params: &[P<Node>]) -> bool {
    params.iter().any(|&p| p.type_node().is_some_and(|tn| !is_primitive_type_node(tn)))
}

fn is_lib_function_type(t: P<Type>) -> bool {
    t.symbol().is_some_and(|sym| sym.name() == "Function" && declared_in_libs(sym))
}

fn may_be_callback_arg(node: P<Node>) -> bool {
    let node = peel_inflow_wrappers(node);
    match node.kind() {
        Kind::ArrowFunction
        | Kind::FunctionExpression
        | Kind::PropertyAccessExpression
        | Kind::ElementAccessExpression
        | Kind::CallExpression
        | Kind::ConditionalExpression
        | Kind::BinaryExpression => true,
        Kind::Identifier => node.text() != "undefined",
        _ => false,
    }
}

fn unwrap_safe_utility_alias(t: P<Type>) -> Option<P<Type>> {
    let alias = t.alias()?;
    let sym = alias.symbol()?;
    if declared_in_libs(sym) && matches!(sym.name(), "Partial" | "Readonly" | "Required") {
        alias.type_arguments().first().copied()
    } else {
        None
    }
}

fn is_parameter_default_init(mut node: P<Node>) -> bool {
    while let Some(parent) = node.parent() {
        if matches!(
            parent.kind(),
            Kind::ParenthesizedExpression
                | Kind::AsExpression
                | Kind::SatisfiesExpression
                | Kind::TypeAssertionExpression
        ) {
            node = parent;
        } else {
            return parent.kind() == Kind::Parameter && parent.as_parameter_declaration().initializer() == Some(node);
        }
    }
    false
}

fn is_intrinsic_jsx_tag(tag: P<Node>) -> bool {
    match tag.kind() {
        Kind::Identifier => tag.text().chars().next().is_some_and(char::is_lowercase),
        Kind::JsxNamespacedName => true,
        _ => false,
    }
}

fn has_meaningful_jsx_children(jsx_element: P<Node>) -> bool {
    jsx_element.as_jsx_element().children().nodes().iter().any(|&child| match child.kind() {
        Kind::JsxText => !child.as_jsx_text().text().trim().is_empty(),
        Kind::JsxExpression => child.expression().is_some(),
        _ => true,
    })
}

fn is_const_assertion(node: P<Node>) -> bool {
    let Some(type_node) = node.type_node() else {
        return false;
    };
    type_node.kind() == Kind::TypeReference && {
        let name = type_node.as_type_reference_node().type_name;
        name.kind() == Kind::Identifier && name.text() == "const"
    }
}

fn peel_inflow_wrappers(mut node: P<Node>) -> P<Node> {
    loop {
        node = ast::skip_parentheses(node);
        match node.kind() {
            Kind::SatisfiesExpression => {
                let Some(inner) = node.expression() else {
                    return node;
                };
                node = inner;
            }
            Kind::NonNullExpression => node = node.as_non_null_expression().expression(),
            _ => return node,
        }
    }
}

fn may_be_non_literal_inflow(node: P<Node>) -> bool {
    let node = peel_inflow_wrappers(node);
    match node.kind() {
        Kind::ObjectLiteralExpression
        | Kind::ArrayLiteralExpression
        | Kind::ArrowFunction
        | Kind::FunctionExpression
        | Kind::ClassExpression
        | Kind::NullKeyword
        | Kind::TrueKeyword
        | Kind::FalseKeyword
        | Kind::NumericLiteral
        | Kind::BigIntLiteral
        | Kind::StringLiteral
        | Kind::NoSubstitutionTemplateLiteral
        | Kind::TemplateExpression
        | Kind::RegularExpressionLiteral
        | Kind::JsxElement
        | Kind::JsxSelfClosingElement
        | Kind::JsxFragment => false,
        Kind::Identifier => node.text() != "undefined",
        _ => true,
    }
}

fn is_primitive_type_node(node: P<Node>) -> bool {
    matches!(
        ast::skip_type_parentheses(node).kind(),
        Kind::StringKeyword
            | Kind::NumberKeyword
            | Kind::BooleanKeyword
            | Kind::BigIntKeyword
            | Kind::SymbolKeyword
            | Kind::VoidKeyword
            | Kind::UndefinedKeyword
            | Kind::NullKeyword
            | Kind::NeverKeyword
            | Kind::AnyKeyword
            | Kind::UnknownKeyword
            | Kind::LiteralType
            | Kind::TemplateLiteralType
            | Kind::FunctionType
    )
}
