use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, NodeFlags, SymbolFlags};
use tsrs_checker::types::{ContextFlags, ObjectFlags, SignatureKind, TypeFlags};
use tsrs_checker::{Signature, Type};
use tsrs_core::P;

use super::{
    Extractor, ascend_parens, callee_function, declared_in_libs, in_declaration_file, is_async_fn, is_equality,
    member_or_ident, peel_type_wrappers, static_member_names, string_literal,
};
use crate::facts::{EnumDecl, EnumMember, EnumMemberUse, EnumUseKind, SymbolKey, TypeArgTarget};

struct EnumTarget {
    key: SymbolKey,
    decl: P<Node>,
    is_numeric: bool,
}

#[derive(Default)]
struct InflowTargets {
    enums: Vec<EnumTarget>,
    interfaces: Vec<SymbolKey>,
}

#[derive(Default)]
struct InflowSummary {
    has_any_or_unknown: bool,
    has_plain_number: bool,
    enum_decls: Vec<P<Node>>,
}

impl Extractor<'_> {
    /// Extracts a non-ambient, non-merged production `enum` declaration with at least 2 members.
    pub(super) fn enum_decl(&mut self, node: P<Node>) {
        if node.flags().contains(NodeFlags::Ambient) {
            return;
        }
        let Some(symbol) = node.symbol() else {
            return;
        };
        if symbol.declarations().len() != 1 {
            return;
        }
        let Some(key) = self.decl_key(node) else {
            return;
        };
        let raw_members = node.as_enum_declaration().members().nodes();
        if raw_members.len() < 2 {
            return;
        }
        let is_const = ast::has_syntactic_modifier(node, ModifierFlags::Const);
        let mut is_numeric = false;
        let mut is_bitflag = false;
        let mut members = Vec::with_capacity(raw_members.len());
        for &member in raw_members {
            let Some(member_key) = self.decl_key(member) else {
                continue;
            };
            match member.initializer() {
                None => is_numeric = true,
                Some(init) => {
                    if string_literal(init).is_none() {
                        is_numeric = true;
                    }
                    if contains_bitwise_op(init) {
                        is_bitflag = true;
                    }
                }
            }
            members.push(EnumMember {
                key: member_key,
                at: self.name_loc(member),
                deprecated: ast::is_deprecated_declaration(member),
            });
        }
        if members.len() < 2 {
            return;
        }
        self.facts.enums.push(EnumDecl { key, at: self.name_loc(node), is_const, is_numeric, is_bitflag, members });
    }

    /// Classifies `E.Member` property accesses as `Branch` (typed `switch` `case` or equality comparison against
    /// `E`), bitflag bailout (`open_origin`), or `Produce` (every other runtime value use).
    pub(super) fn enum_member_ref(&mut self, node: P<Node>) {
        if node.question_dot_token().is_some()
            || node.expression().is_some_and(|expr| ast::skip_parentheses(expr).kind() == Kind::ThisKeyword)
            || ast::is_part_of_type_node(node)
            || ast::is_part_of_type_query(node)
        {
            return;
        }
        let Some(name) = node.name().filter(|n| n.kind() == Kind::Identifier) else {
            return;
        };
        let Some(decl) = self.resolve_decl(name) else {
            return;
        };
        if decl.kind() != Kind::EnumMember {
            return;
        }
        let Some(enum_decl) = decl.parent().filter(|p| p.kind() == Kind::EnumDeclaration) else {
            return;
        };
        let (Some(enum_key), Some(member_key)) = (self.decl_key(enum_decl), self.decl_key(decl)) else {
            return;
        };
        if ast::is_node_descendant_of(node, enum_decl) {
            return;
        }
        if let Some((parent, child)) = ascend_parens(node) {
            if is_bitwise_context(parent) {
                self.facts.open_origin.insert(enum_key);
                return;
            }
            let is_branch = match parent.kind() {
                Kind::CaseClause if parent.expression() == Some(child) => parent
                    .parent()
                    .and_then(|block| block.parent())
                    .filter(|switch| switch.kind() == Kind::SwitchStatement)
                    .and_then(|switch| switch.expression())
                    .is_some_and(|expr| self.type_references_enum(expr, enum_decl)),
                Kind::BinaryExpression => {
                    let data = parent.as_binary_expression();
                    if is_equality(data.operator_token.kind()) {
                        let other = if data.left == child {
                            Some(data.right.get())
                        } else if data.right.get() == child {
                            Some(data.left)
                        } else {
                            None
                        };
                        other.is_some_and(|expr| self.type_references_enum(expr, enum_decl))
                    } else {
                        false
                    }
                }
                _ => false,
            };
            let kind = if is_branch { EnumUseKind::Branch } else { EnumUseKind::Produce };
            self.facts.enum_member_uses.push(EnumMemberUse { enum_key, member_key, kind, at: self.loc(node) });
        } else {
            self.facts.enum_member_uses.push(EnumMemberUse {
                enum_key,
                member_key,
                kind: EnumUseKind::Produce,
                at: self.loc(node),
            });
        }
    }

    /// Marks project enums (and containing interfaces) as `open_origin` when populated via type assertions,
    /// dynamic reverse-mapping (`E[k]`), `Object.values/keys/entries(E)`, `Object.assign`, ambient declarations,
    /// type-erased generic casts (`as T`), or `any`/`unknown` / plain `number` / foreign-enum inflows.
    pub(super) fn enum_open_origin_expr(&mut self, node: P<Node>) {
        match node.kind() {
            Kind::AsExpression | Kind::TypeAssertionExpression => self.enum_open_origin_assertion(node),
            Kind::ElementAccessExpression => self.enum_open_origin_element_access(node),
            Kind::CallExpression => self.enum_open_origin_call(node),
            Kind::NewExpression => self.enum_open_origin_new(node),
            Kind::VariableDeclaration | Kind::PropertyDeclaration => self.enum_open_origin_typed_decl(node),
            Kind::BinaryExpression => self.enum_open_origin_assignment(node),
            Kind::ReturnStatement => self.enum_open_origin_return(node),
            Kind::PropertyAssignment => self.enum_open_origin_prop_assignment(node),
            _ => {}
        }
    }

    fn enum_open_origin_assertion(&mut self, node: P<Node>) {
        let Some(operand) = node.expression() else {
            return;
        };
        let target = self.checker.get_type_at_location(node);
        let operand_type = self.checker.get_type_at_location(operand);
        if target == operand_type {
            return;
        }
        let src_nn = self.checker.get_non_nullable_type(operand_type);
        let dst_nn = self.checker.get_non_nullable_type(target);
        if self.checker.is_type_identical_to(src_nn, dst_nn) {
            return;
        }
        self.mark_generic_type_params_open(target);
        if let Some(sym) = target.symbol()
            && sym.flags().intersects(SymbolFlags::ValueModule | SymbolFlags::NamespaceModule)
            && sym.declarations().iter().any(|&decl| is_ambient_decl(decl))
        {
            self.mark_ambient_module_exports_open(target);
        }
        let direct_member_enum = self.direct_enum_member_owner(operand);
        let operand_is_object_literal = ast::skip_parentheses(operand).kind() == Kind::ObjectLiteralExpression;
        if operand_is_object_literal {
            return;
        }
        let mut targets = InflowTargets::default();
        let mut seen = Vec::new();
        self.collect_inflow_targets(target, 0, &mut seen, &mut targets);
        for target_enum in targets.enums {
            if direct_member_enum.as_ref() != Some(&target_enum.key) {
                self.facts.open_origin.insert(target_enum.key);
            }
        }
        for iface_key in targets.interfaces {
            self.facts.open_origin.insert(iface_key);
        }
    }

    fn mark_ambient_module_exports_open(&mut self, module_ty: P<Type>) {
        for &prop in self.checker.get_properties_of_type_exported(module_ty) {
            let prop_ty = self.checker.get_type_of_symbol_exported(prop);
            self.mark_all_inflow_targets_open(prop_ty);
            for &sig in self.checker.get_signatures_of_type_exported(prop_ty, SignatureKind::Call) {
                let ret_ty = self.checker.get_return_type_of_signature_exported(sig);
                self.mark_all_inflow_targets_open(ret_ty);
            }
        }
    }

    fn enum_open_origin_element_access(&mut self, node: P<Node>) {
        let expr = ast::skip_parentheses(node.as_element_access_expression().expression);
        if let Some(key) = self.project_enum_object_key(expr) {
            self.facts.open_origin.insert(key);
        }
    }

    fn enum_open_origin_call(&mut self, call: P<Node>) {
        if let Some(("Object", method)) = call.expression().and_then(static_member_names) {
            match method {
                "values" | "keys" | "entries" => {
                    if let Some(&first) = call.arguments().first()
                        && let Some(key) = self.project_enum_object_key(ast::skip_parentheses(first))
                    {
                        self.facts.open_origin.insert(key);
                    }
                    return;
                }
                "assign" => {
                    if let Some(&first) = call.arguments().first() {
                        let target = self.checker.get_type_at_location(first);
                        self.mark_all_inflow_targets_open(target);
                    }
                    return;
                }
                _ => {}
            }
        }
        let sig = self.checker.get_resolved_signature_exported(call);
        if let Some(decl) = sig.declaration() {
            if is_ambient_decl(decl)
                && let Some(ret_node) = decl.type_node()
            {
                let declared_ret = self.checker.get_type_from_type_node_exported(ret_node);
                self.mark_all_inflow_targets_open(declared_ret);
            }
            self.record_signature_type_arg_targets(decl, sig);
        }
        let call_ret = self.checker.get_type_at_location(call);
        self.record_generic_object_type_args(call_ret, 0);
        for &arg in call.arguments() {
            if arg.kind() == Kind::SpreadElement {
                break;
            }
            if is_trivial_inflow_literal(arg) {
                continue;
            }
            if let Some(target) = self.checker.get_contextual_type_exported(arg, ContextFlags::None) {
                self.check_enum_inflow(arg, target);
            }
        }
    }

    fn enum_open_origin_new(&mut self, new_expr: P<Node>) {
        let instance_ty = self.checker.get_type_at_location(new_expr);
        self.record_generic_object_type_args(instance_ty, 0);
        for &arg in new_expr.arguments() {
            if arg.kind() == Kind::SpreadElement {
                break;
            }
            if is_trivial_inflow_literal(arg) {
                continue;
            }
            if let Some(target) = self.checker.get_contextual_type_exported(arg, ContextFlags::None) {
                self.check_enum_inflow(arg, target);
            }
        }
    }

    fn enum_open_origin_typed_decl(&mut self, decl: P<Node>) {
        if let Some(type_node) = decl.type_node() {
            let target = self.checker.get_type_from_type_node_exported(type_node);
            self.record_generic_object_type_args(target, 0);
            if let Some(init) = decl.initializer() {
                self.check_enum_inflow(init, target);
            }
        } else if let Some(init) = decl.initializer()
            && ast::skip_parentheses(init).kind() == Kind::NewExpression
        {
            let init_ty = self.checker.get_type_at_location(init);
            self.record_generic_object_type_args(init_ty, 0);
        }
    }

    fn enum_open_origin_assignment(&mut self, binary: P<Node>) {
        let data = binary.as_binary_expression();
        if data.operator_token.kind() != Kind::EqualsToken {
            return;
        }
        let rhs = data.right.get();
        if is_trivial_inflow_literal(rhs) {
            return;
        }
        let target = self.checker.get_type_at_location(data.left);
        self.check_enum_inflow(rhs, target);
    }

    fn enum_open_origin_return(&mut self, stmt: P<Node>) {
        let Some(expr) = stmt.expression() else {
            return;
        };
        if is_trivial_inflow_literal(expr) {
            return;
        }
        let target = self
            .checker
            .get_contextual_type_exported(expr, ContextFlags::None)
            .or_else(|| self.containing_fn_return_type(stmt));
        if let Some(target) = target {
            self.check_enum_inflow(expr, target);
        }
    }

    fn enum_open_origin_prop_assignment(&mut self, prop: P<Node>) {
        let Some(init) = prop.initializer() else {
            return;
        };
        if is_trivial_inflow_literal(init) {
            return;
        }
        if let Some(target) = self.checker.get_contextual_type_exported(init, ContextFlags::None) {
            self.check_enum_inflow(init, target);
        }
    }

    fn containing_fn_return_type(&mut self, node: P<Node>) -> Option<P<Type>> {
        let func = ast::get_containing_function(node)?;
        let type_node = func.type_node()?;
        let mut target = self.checker.get_type_from_type_node_exported(type_node);
        if is_async_fn(func)
            && let Some(awaited) = self.checker.get_awaited_type_exported(target)
        {
            target = awaited;
        }
        Some(target)
    }

    fn check_enum_inflow(&mut self, expr: P<Node>, target: P<Type>) {
        if is_trivial_inflow_literal(expr) {
            return;
        }
        let src_ty = self.checker.get_type_at_location(expr);
        let mut inflow = InflowSummary::default();
        self.classify_inflow(src_ty, 0, &mut inflow);
        if !inflow.has_any_or_unknown && !inflow.has_plain_number && inflow.enum_decls.is_empty() {
            return;
        }
        if inflow.has_any_or_unknown {
            self.mark_generic_type_params_open(target);
        }
        let mut targets = InflowTargets::default();
        let mut seen = Vec::new();
        self.collect_inflow_targets(target, 0, &mut seen, &mut targets);
        if targets.enums.is_empty() && targets.interfaces.is_empty() {
            return;
        }
        if inflow.has_any_or_unknown {
            for target_enum in &targets.enums {
                self.facts.open_origin.insert(target_enum.key.clone());
            }
            for iface_key in targets.interfaces {
                self.facts.open_origin.insert(iface_key);
            }
            return;
        }
        if inflow.has_plain_number {
            for target_enum in &targets.enums {
                if target_enum.is_numeric {
                    self.facts.open_origin.insert(target_enum.key.clone());
                }
            }
        }
        if !inflow.enum_decls.is_empty() && !targets.enums.is_empty() {
            let target_has_string = type_contains_string(target);
            for &src_decl in &inflow.enum_decls {
                if targets.enums.iter().any(|te| te.decl == src_decl) {
                    continue;
                }
                let src_numeric = is_numeric_enum_decl(src_decl);
                for target_enum in &targets.enums {
                    if (target_enum.is_numeric && src_numeric)
                        || (!target_enum.is_numeric && !src_numeric && !target_has_string)
                    {
                        self.facts.open_origin.insert(target_enum.key.clone());
                    }
                }
            }
        }
    }

    fn classify_inflow(&mut self, t: P<Type>, depth: u32, out: &mut InflowSummary) {
        if depth > 4 {
            return;
        }
        let t = self.checker.get_non_nullable_type(t);
        let flags = t.flags();
        if flags.intersects(TypeFlags::AnyOrUnknown) {
            out.has_any_or_unknown = true;
            return;
        }
        if flags.intersects(TypeFlags::EnumLike)
            && let Some(decl) = enum_decl_of_type(t)
        {
            if !out.enum_decls.contains(&decl) {
                out.enum_decls.push(decl);
            }
            return;
        }
        if flags.intersects(TypeFlags::NumberLike) && !flags.intersects(TypeFlags::EnumLike) {
            out.has_plain_number = true;
            return;
        }
        if flags.contains(TypeFlags::Union) {
            for &part in t.types() {
                self.classify_inflow(part, depth + 1, out);
            }
            return;
        }
        if is_promise_like_type(t) {
            let args = self.reference_arguments(t);
            if !args.is_empty() {
                for &arg in args {
                    self.classify_inflow(arg, depth + 1, out);
                }
            } else if let Some(awaited) = self.checker.get_awaited_type_exported(t)
                && awaited != t
            {
                self.classify_inflow(awaited, depth + 1, out);
            }
        }
    }

    fn mark_all_inflow_targets_open(&mut self, target: P<Type>) {
        let mut targets = InflowTargets::default();
        let mut seen = Vec::new();
        self.collect_inflow_targets(target, 0, &mut seen, &mut targets);
        for target_enum in targets.enums {
            self.facts.open_origin.insert(target_enum.key);
        }
        for iface_key in targets.interfaces {
            self.facts.open_origin.insert(iface_key);
        }
    }

    fn collect_inflow_targets(&mut self, t: P<Type>, depth: u32, seen: &mut Vec<P<Type>>, out: &mut InflowTargets) {
        if depth > 4 || seen.contains(&t) {
            return;
        }
        let flags = t.flags();
        if flags.intersects(TypeFlags::EnumLike)
            && let Some(decl) = enum_decl_of_type(t)
        {
            if let Some(key) = self.decl_key(decl) {
                out.enums.push(EnumTarget { key, decl, is_numeric: is_numeric_enum_decl(decl) });
            }
            return;
        }
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            seen.push(t);
            for &part in t.types() {
                self.collect_inflow_targets(part, depth + 1, seen, out);
            }
            seen.pop();
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        seen.push(t);
        let mut is_project_interface = false;
        if let Some(sym) = t.symbol().filter(|s| s.flags().contains(SymbolFlags::Interface))
            && let Some(key) = self.symbol_decl_key(sym)
        {
            out.interfaces.push(key);
            is_project_interface = true;
        }
        for &arg in self.reference_arguments(t) {
            self.collect_inflow_targets(arg, depth + 1, seen, out);
        }
        let walk_props = !is_project_interface
            && !t.is_tuple_type()
            && !t.symbol().is_some_and(declared_in_libs)
            && !t.object_flags().contains(ObjectFlags::Class)
            && self.checker.get_signatures_of_type_exported(t, SignatureKind::Call).is_empty()
            && self.checker.get_signatures_of_type_exported(t, SignatureKind::Construct).is_empty();
        if walk_props {
            let props = self.checker.get_properties_of_type_exported(t);
            if props.len() <= 128 {
                for &prop in props {
                    if prop.flags().contains(SymbolFlags::Method) {
                        continue;
                    }
                    let prop_ty = self.checker.get_type_of_symbol_exported(prop);
                    self.collect_inflow_targets(prop_ty, depth + 1, seen, out);
                }
            }
            for &info in self.checker.get_index_infos_of_type_exported(t) {
                self.collect_inflow_targets(info.value_type(), depth + 1, seen, out);
            }
        }
        seen.pop();
    }

    fn mark_generic_type_params_open(&mut self, target: P<Type>) {
        let mut params = Vec::new();
        let mut seen = Vec::new();
        self.collect_type_parameters(target, 0, &mut seen, &mut params);
        for tp in params {
            let Some(tp_sym) = tp.symbol() else {
                continue;
            };
            let Some(&tp_decl) = tp_sym.declarations().first() else {
                continue;
            };
            if tp_decl.kind() != Kind::TypeParameter {
                continue;
            }
            let Some(owner) = tp_decl.parent() else {
                continue;
            };
            let Some(param_index) = owner.type_parameters().iter().position(|&p| p == tp_decl) else {
                continue;
            };
            if let Some(generic_key) = self.generic_owner_key(owner) {
                self.facts.generic_open_origin.insert((generic_key, param_index));
            }
            if owner.kind() == Kind::ClassDeclaration {
                self.mark_class_heritage_type_param_open(owner, tp);
            }
        }
    }

    fn mark_class_heritage_type_param_open(&mut self, class: P<Node>, tp: P<Type>) {
        for clause_kind in [Kind::ImplementsKeyword, Kind::ExtendsKeyword] {
            let Some(clause) = ast::get_heritage_clause(class, clause_kind) else {
                continue;
            };
            for &named in clause.as_heritage_clause().types().nodes() {
                let type_args = named.type_arguments();
                if type_args.is_empty() {
                    continue;
                }
                let name = match named.kind() {
                    Kind::TypeReference => Some(named.as_type_reference_node().type_name),
                    _ => named.expression(),
                };
                let Some(target_decl) = name.and_then(|n| self.resolve_decl(n)) else {
                    continue;
                };
                let Some(target_key) = self.decl_key(target_decl) else {
                    continue;
                };
                for (iface_idx, &arg_node) in type_args.iter().enumerate() {
                    let arg_ty = self.checker.get_type_from_type_node_exported(arg_node);
                    let mut nested = Vec::new();
                    let mut seen = Vec::new();
                    self.collect_type_parameters(arg_ty, 0, &mut seen, &mut nested);
                    if nested.contains(&tp) {
                        self.facts.generic_open_origin.insert((target_key.clone(), iface_idx));
                    }
                }
            }
        }
    }

    fn collect_type_parameters(&mut self, t: P<Type>, depth: u32, seen: &mut Vec<P<Type>>, out: &mut Vec<P<Type>>) {
        if depth > 4 || seen.contains(&t) {
            return;
        }
        let flags = t.flags();
        if flags.contains(TypeFlags::TypeParameter) {
            if !out.contains(&t) {
                out.push(t);
            }
            return;
        }
        if flags.intersects(TypeFlags::UnionOrIntersection) {
            seen.push(t);
            for &part in t.types() {
                self.collect_type_parameters(part, depth + 1, seen, out);
            }
            seen.pop();
            return;
        }
        if !flags.contains(TypeFlags::Object) {
            return;
        }
        seen.push(t);
        for &arg in self.reference_arguments(t) {
            self.collect_type_parameters(arg, depth + 1, seen, out);
        }
        seen.pop();
    }

    fn generic_owner_key(&mut self, owner: P<Node>) -> Option<SymbolKey> {
        match owner.kind() {
            Kind::ClassDeclaration
            | Kind::InterfaceDeclaration
            | Kind::FunctionDeclaration
            | Kind::MethodDeclaration => self.decl_key(owner),
            Kind::ArrowFunction | Kind::FunctionExpression => {
                let (parent, child) = ascend_parens(owner)?;
                (parent.kind() == Kind::VariableDeclaration && parent.initializer() == Some(child))
                    .then(|| self.decl_key(parent))
                    .flatten()
            }
            Kind::VariableDeclaration => self.decl_key(owner),
            _ => None,
        }
    }

    fn record_signature_type_arg_targets(&mut self, decl: P<Node>, sig: P<Signature>) {
        let generic_node = if !decl.type_parameters().is_empty() {
            Some(decl)
        } else {
            callee_function(decl).filter(|f| !f.type_parameters().is_empty())
        };
        let Some(generic_node) = generic_node else {
            return;
        };
        let Some(generic_key) = self.generic_owner_key(generic_node) else {
            return;
        };
        let type_args = self.checker.get_type_arguments_for_resolved_signature(sig);
        for (param_index, &arg_ty) in type_args.iter().enumerate() {
            self.push_type_arg_target(&generic_key, param_index, arg_ty);
        }
    }

    fn record_generic_object_type_args(&mut self, t: P<Type>, depth: u32) {
        if depth > 2 {
            return;
        }
        let t = self.checker.get_non_nullable_type(t);
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.record_generic_object_type_args(part, depth + 1);
            }
            return;
        }
        if !t.flags().contains(TypeFlags::Object) {
            return;
        }
        let type_args = self.reference_arguments(t);
        if type_args.is_empty() {
            return;
        }
        if let Some(sym) = t.symbol().filter(|s| s.flags().intersects(SymbolFlags::Class | SymbolFlags::Interface))
            && let Some(generic_key) = self.symbol_decl_key(sym)
        {
            for (param_index, &arg_ty) in type_args.iter().enumerate() {
                self.push_type_arg_target(&generic_key, param_index, arg_ty);
            }
        } else if is_promise_like_type(t) {
            for &arg_ty in type_args {
                self.record_generic_object_type_args(arg_ty, depth + 1);
            }
        }
    }

    fn push_type_arg_target(&mut self, generic_key: &SymbolKey, param_index: usize, arg_ty: P<Type>) {
        let mut targets = InflowTargets::default();
        let mut seen = Vec::new();
        self.collect_inflow_targets(arg_ty, 0, &mut seen, &mut targets);
        let mut reached: Vec<SymbolKey> = targets.enums.into_iter().map(|e| e.key).chain(targets.interfaces).collect();
        if reached.is_empty() {
            return;
        }
        reached.sort();
        reached.dedup();
        self.facts.type_arg_targets.push(TypeArgTarget { target: generic_key.clone(), param_index, reached });
    }

    fn project_enum_object_key(&mut self, expr: P<Node>) -> Option<SymbolKey> {
        let target = member_or_ident(expr)?;
        let sym = self.resolve(target)?;
        if !sym.flags().intersects(SymbolFlags::Enum) {
            return None;
        }
        let &decl = sym.declarations().first()?;
        if decl.kind() != Kind::EnumDeclaration {
            return None;
        }
        self.decl_key(decl)
    }

    fn direct_enum_member_owner(&mut self, expr: P<Node>) -> Option<SymbolKey> {
        let inner = peel_type_wrappers(expr)?;
        if inner.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let name = inner.name().filter(|n| n.kind() == Kind::Identifier)?;
        let decl = self.resolve_decl(name)?;
        if decl.kind() != Kind::EnumMember {
            return None;
        }
        let enum_decl = decl.parent().filter(|p| p.kind() == Kind::EnumDeclaration)?;
        self.decl_key(enum_decl)
    }

    /// True when `expr`'s static non-nullable type references `enum_decl` and does NOT widen to
    /// `any`, `unknown`, `string`, or `number`.
    fn type_references_enum(&mut self, expr: P<Node>, enum_decl: P<Node>) -> bool {
        let t = self.checker.get_type_at_location(expr);
        let t = self.checker.get_non_nullable_type(t);
        if t.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::String | TypeFlags::Number) {
            return false;
        }
        let parts: &[P<Type>] = if t.flags().contains(TypeFlags::Union) { t.types() } else { std::slice::from_ref(&t) };
        let mut saw_enum = false;
        for &part in parts {
            if part.flags().intersects(TypeFlags::AnyOrUnknown | TypeFlags::String | TypeFlags::Number) {
                return false;
            }
            if part.flags().intersects(TypeFlags::EnumLike)
                && let Some(sym) = part.symbol()
                && sym
                    .declarations()
                    .iter()
                    .any(|&d| d == enum_decl || (d.kind() == Kind::EnumMember && d.parent() == Some(enum_decl)))
            {
                saw_enum = true;
            }
        }
        saw_enum
    }
}

fn is_trivial_inflow_literal(expr: P<Node>) -> bool {
    let inner = ast::skip_parentheses(expr);
    matches!(
        inner.kind(),
        Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::TemplateExpression
            | Kind::TrueKeyword
            | Kind::FalseKeyword
            | Kind::NullKeyword
            | Kind::RegularExpressionLiteral
            | Kind::ThisKeyword
            | Kind::ArrowFunction
            | Kind::FunctionExpression
            | Kind::ObjectLiteralExpression
            | Kind::ArrayLiteralExpression
    )
}

fn enum_decl_of_type(t: P<Type>) -> Option<P<Node>> {
    let sym = t.symbol()?;
    let decl = sym
        .declarations()
        .first()
        .copied()
        .and_then(|d| if d.kind() == Kind::EnumMember { d.parent() } else { Some(d) })
        .filter(|d| d.kind() == Kind::EnumDeclaration)?;
    Some(decl.symbol().and_then(|s| s.declarations().first().copied()).unwrap_or(decl))
}

fn is_promise_like_type(t: P<Type>) -> bool {
    t.flags().contains(TypeFlags::Object)
        && t.symbol().is_some_and(|s| matches!(s.name(), "Promise" | "PromiseLike" | "Thenable"))
}

fn is_ambient_decl(mut node: P<Node>) -> bool {
    if in_declaration_file(node) {
        return true;
    }
    loop {
        if node.flags().contains(NodeFlags::Ambient) || ast::has_syntactic_modifier(node, ModifierFlags::Ambient) {
            return true;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        if parent.kind() == Kind::SourceFile {
            return false;
        }
        node = parent;
    }
}

fn type_contains_string(t: P<Type>) -> bool {
    let flags = t.flags();
    if flags.contains(TypeFlags::String) {
        return true;
    }
    flags.contains(TypeFlags::Union) && t.types().iter().any(|&part| type_contains_string(part))
}

fn is_numeric_enum_decl(enum_decl: P<Node>) -> bool {
    enum_decl
        .as_enum_declaration()
        .members()
        .nodes()
        .iter()
        .any(|&member| member.initializer().is_none_or(|init| string_literal(init).is_none()))
}

fn is_bitwise_context(parent: P<Node>) -> bool {
    match parent.kind() {
        Kind::BinaryExpression => matches!(
            parent.as_binary_expression().operator_token.kind(),
            Kind::AmpersandToken
                | Kind::BarToken
                | Kind::CaretToken
                | Kind::AmpersandEqualsToken
                | Kind::BarEqualsToken
                | Kind::CaretEqualsToken
                | Kind::LessThanLessThanToken
                | Kind::GreaterThanGreaterThanToken
                | Kind::GreaterThanGreaterThanGreaterThanToken
        ),
        Kind::PrefixUnaryExpression => parent.as_prefix_unary_expression().operator == Kind::TildeToken,
        _ => false,
    }
}

fn contains_bitwise_op(node: P<Node>) -> bool {
    if is_bitwise_context(node) {
        return true;
    }
    node.for_each_child(&mut contains_bitwise_op)
}
