use std::collections::{BTreeMap, BTreeSet};

use tsrs_ast::{self as ast, Kind, ModifierFlags, Node, Symbol, SymbolFlags};
use tsrs_checker::Type;
use tsrs_checker::types::{LiteralValue, ObjectFlags, TypeFlags};
use tsrs_core::P;

use super::blocking::declared_in_module;
use super::{
    Extractor, ascend_parens, declared_in_libs, member_or_ident, owner_name, peel_type_wrappers, string_literal,
};
use crate::facts::{EmitterFire, EventEmitterField, EventOpKind, StringEmitterType, StringEventOp, SymbolKey};

#[derive(Default)]
struct EmitterUsage {
    escaped: bool,
    direct_event_reads: u32,
}

struct PendingEmitterPair {
    emitter_name: &'static str,
    emitter_field: SymbolKey,
    event_field: SymbolKey,
    event_prop: P<Node>,
}

impl Extractor<'_> {
    /// Extracts typed `Emitter<T>` field + `onDid*` event property pairs (Form b) and string-keyed
    /// `EventEmitter` class metadata (Form a) from a production `ClassDeclaration`.
    pub(super) fn event_class(&mut self, class: P<Node>) {
        let (Some(class_key), Some(symbol)) = (self.decl_key(class), class.symbol()) else {
            return;
        };
        self.extract_emitter_fields(class, &class_key);
        self.extract_string_emitter_class(class, symbol, class_key);
    }

    /// Captures `.fire` / `.fireAsync` calls or value reads on project `Emitter<T>` fields, plus non-call value
    /// reads of `.emit` / `.on` / etc. on project string-keyed emitters (marking them dynamic).
    pub(super) fn event_emitter_fire(&mut self, access: P<Node>) {
        let Some(prop_name) = access.name() else {
            return;
        };
        let text = prop_name.text();
        if matches!(text, "fire" | "fireAsync") {
            let Some(receiver) = access.expression().and_then(peel_wrappers) else {
                return;
            };
            if receiver.kind() != Kind::PropertyAccessExpression {
                return;
            }
            let Some(field_name) = receiver.name() else {
                return;
            };
            let Some(decl) = self.resolve_decl(field_name) else {
                return;
            };
            if decl.kind() != Kind::PropertyDeclaration {
                return;
            }
            if let Some(emitter_field) = self.decl_key(decl) {
                self.facts.emitter_fires.push(EmitterFire { emitter_field, at: self.loc(access) });
            }
            return;
        }
        let dynamic_kind = match text {
            "emit" => EventOpKind::DynamicEmit,
            "on" | "once" | "addListener" | "prependListener" | "prependOnceListener" => EventOpKind::DynamicListen,
            _ => return,
        };
        let is_call_callee = ascend_parens(access)
            .is_some_and(|(parent, child)| parent.kind() == Kind::CallExpression && parent.expression() == Some(child));
        if is_call_callee {
            return;
        }
        let Some(receiver) = access.expression() else {
            return;
        };
        let owners = self.project_event_owners(receiver);
        if owners.is_empty() {
            return;
        }
        let at = self.loc(access);
        for owner in owners {
            self.facts.string_events.push(StringEventOp { owner, kind: dynamic_kind, event: None, at: at.clone() });
        }
    }

    /// Records string-keyed `.emit` / `.on` / `.once` / `.addListener` / static `events.once(...)` calls and
    /// dynamic event operations on project classes and interfaces.
    pub(super) fn event_call(&mut self, call: P<Node>) {
        let Some(callee) = call.expression().map(ast::skip_parentheses) else {
            return;
        };
        if callee.kind() != Kind::PropertyAccessExpression {
            return;
        }
        let Some(method_node) = callee.name() else {
            return;
        };
        let method = method_node.text();
        let kind = match method {
            "emit" => EventOpKind::Emit,
            "on"
            | "once"
            | "addListener"
            | "prependListener"
            | "prependOnceListener"
            | "listenerCount"
            | "listeners"
            | "rawListeners" => EventOpKind::Listen,
            "eventNames" => EventOpKind::DynamicBoth,
            _ => return,
        };
        let Some(callee_obj) = callee.expression() else {
            return;
        };
        let args = call.arguments();
        let mut owners = self.project_event_owners(callee_obj);
        let mut event_arg = args.first().copied();
        if owners.is_empty()
            && matches!(method, "once" | "on")
            && let [first, second, ..] = args
            && first.kind() != Kind::SpreadElement
            && self.is_static_events_call(callee_obj, method_node)
        {
            owners = self.project_event_owners(*first);
            event_arg = Some(*second);
        }
        if owners.is_empty() {
            return;
        }
        let at = self.loc(call);
        if kind == EventOpKind::DynamicBoth {
            for owner in owners {
                self.facts.string_events.push(StringEventOp {
                    owner,
                    kind: EventOpKind::DynamicBoth,
                    event: None,
                    at: at.clone(),
                });
            }
            return;
        }
        let events =
            event_arg.filter(|arg| arg.kind() != Kind::SpreadElement).and_then(|arg| self.static_event_names(arg));
        if let Some(names) = events {
            for owner in owners {
                for ev in &names {
                    self.facts.string_events.push(StringEventOp {
                        owner: owner.clone(),
                        kind,
                        event: Some(ev.clone()),
                        at: at.clone(),
                    });
                }
            }
        } else {
            let dynamic_kind = match kind {
                EventOpKind::Emit => EventOpKind::DynamicEmit,
                EventOpKind::Listen => EventOpKind::DynamicListen,
                other => other,
            };
            for owner in owners {
                self.facts.string_events.push(StringEventOp { owner, kind: dynamic_kind, event: None, at: at.clone() });
            }
        }
    }

    fn extract_emitter_fields(&mut self, class: P<Node>, class_key: &SymbolKey) {
        let mut emitter_fields: BTreeMap<&'static str, SymbolKey> = BTreeMap::new();
        for &member in class.members() {
            if member.kind() != Kind::PropertyDeclaration || ast::is_static(member) {
                continue;
            }
            let Some(name) = member.name().filter(|n| matches!(n.kind(), Kind::Identifier | Kind::PrivateIdentifier))
            else {
                continue;
            };
            let is_private_or_protected = name.kind() == Kind::PrivateIdentifier
                || ast::has_syntactic_modifier(member, ModifierFlags::Private | ModifierFlags::Protected);
            if !is_private_or_protected {
                continue;
            }
            let Some(init) = member.initializer() else {
                continue;
            };
            if !is_emitter_init(init) {
                continue;
            }
            if let Some(key) = self.decl_key(member) {
                emitter_fields.insert(name.text(), key);
            }
        }
        if emitter_fields.is_empty() {
            return;
        }
        let mut pairs = Vec::new();
        let mut paired_inits: BTreeSet<P<Node>> = BTreeSet::new();
        for &member in class.members() {
            if member.kind() != Kind::PropertyDeclaration || ast::is_static(member) {
                continue;
            }
            let Some(init) = member.initializer() else {
                continue;
            };
            let Some((emitter_name, event_access)) = emitter_event_init(init) else {
                continue;
            };
            let Some(emitter_field) = emitter_fields.get(emitter_name).cloned() else {
                continue;
            };
            let Some(event_field) = self.decl_key(member) else {
                continue;
            };
            paired_inits.insert(event_access);
            pairs.push(PendingEmitterPair { emitter_name, emitter_field, event_field, event_prop: member });
        }
        if pairs.is_empty() {
            return;
        }
        let mut usage: BTreeMap<&'static str, EmitterUsage> =
            pairs.iter().map(|pair| (pair.emitter_name, EmitterUsage::default())).collect();
        scan_emitter_usage(class, &paired_inits, &mut usage);
        for pair in pairs {
            let stats = usage.get(pair.emitter_name);
            self.facts.event_emitters.push(EventEmitterField {
                class: class_key.clone(),
                emitter_field: pair.emitter_field,
                event_field: pair.event_field,
                at: self.name_loc(pair.event_prop),
                emitter_escaped: stats.is_some_and(|s| s.escaped),
                direct_event_reads: stats.map_or(0, |s| s.direct_event_reads),
            });
        }
    }

    fn extract_string_emitter_class(&mut self, class: P<Node>, symbol: P<Symbol>, class_key: SymbolKey) {
        let declared = self.checker.get_declared_type_of_symbol_exported(symbol);
        let mut extends_event_emitter = false;
        let mut has_non_emitter_external_base = false;
        for &base in self.checker.get_base_types_exported(declared) {
            let Some(base_sym) = base.symbol() else {
                continue;
            };
            if self.symbol_decl_key(base_sym).is_some() {
                continue;
            }
            if is_plain_event_emitter(base_sym) {
                extends_event_emitter = true;
            } else {
                has_non_emitter_external_base = true;
            }
        }
        let mut has_on = false;
        let mut has_emit = false;
        for &member in class.members() {
            if !matches!(member.kind(), Kind::MethodDeclaration | Kind::PropertyDeclaration) || ast::is_static(member) {
                continue;
            }
            if let Some(name) = member.name().filter(|n| matches!(n.kind(), Kind::Identifier | Kind::StringLiteral)) {
                match name.text() {
                    "on" => has_on = true,
                    "emit" => has_emit = true,
                    _ => {}
                }
            }
        }
        let is_emitter = extends_event_emitter || (has_on && has_emit);
        if is_emitter || has_non_emitter_external_base {
            self.facts.string_emitter_types.push(StringEmitterType {
                key: class_key,
                has_non_emitter_external_base,
                is_emitter,
            });
        }
    }

    fn is_static_events_call(&mut self, callee_obj: P<Node>, method_node: P<Node>) -> bool {
        let obj = ast::skip_parentheses(callee_obj);
        if !matches!(obj.kind(), Kind::Identifier | Kind::PropertyAccessExpression) {
            return false;
        }
        let Some(sym) = self.resolve(method_node) else {
            return false;
        };
        declared_in_libs(sym) && (declared_in_module(sym, "events") || owner_name(sym) == Some("EventEmitter"))
    }

    fn project_event_owners(&mut self, expr: P<Node>) -> Vec<SymbolKey> {
        if ast::skip_parentheses(expr).kind() == Kind::ThisKeyword {
            return ast::get_containing_class(expr).and_then(|class| self.decl_key(class)).into_iter().collect();
        }
        let t = self.checker.get_type_at_location(expr);
        let t = self.checker.get_non_nullable_type(t);
        let mut owners = Vec::new();
        self.collect_event_owners(t, 0, &mut owners);
        owners.sort();
        owners.dedup();
        owners
    }

    fn collect_event_owners(&mut self, t: P<Type>, depth: u32, out: &mut Vec<SymbolKey>) {
        if depth > 4 {
            return;
        }
        if t.flags().contains(TypeFlags::TypeParameter) {
            if let Some(base) = self.checker.get_base_constraint_of_type_exported(t) {
                let base = self.checker.get_non_nullable_type(base);
                self.collect_event_owners(base, depth + 1, out);
            }
            return;
        }
        if t.flags().intersects(TypeFlags::UnionOrIntersection) {
            for &part in t.types() {
                self.collect_event_owners(part, depth + 1, out);
            }
            return;
        }
        if !t.flags().contains(TypeFlags::Object) {
            return;
        }
        let Some(symbol) = t.symbol().filter(|s| s.flags().intersects(SymbolFlags::Class | SymbolFlags::Interface))
        else {
            return;
        };
        let is_constructor = symbol.flags().contains(SymbolFlags::Class)
            && !t.object_flags().intersects(ObjectFlags::Class | ObjectFlags::Reference);
        if !is_constructor && let Some(key) = self.symbol_decl_key(symbol) {
            out.push(key);
        }
    }

    /// Resolves all static event names reachable from `expr`: string literals, recursive `ConditionalExpression`
    /// branches, `const` initializers, string `EnumMember`s, or a finite `StringLiteral` / union-of-`StringLiteral`
    /// static type (up to 16 members).
    fn static_event_names(&mut self, expr: P<Node>) -> Option<Vec<String>> {
        let mut out = Vec::new();
        if !self.collect_static_event_names(expr, 0, &mut out) || out.is_empty() {
            return None;
        }
        out.sort();
        out.dedup();
        (out.len() <= 16).then_some(out)
    }

    fn collect_static_event_names(&mut self, expr: P<Node>, depth: u32, out: &mut Vec<String>) -> bool {
        if depth > 4 {
            return false;
        }
        if let Some(s) = string_literal(expr) {
            out.push(s.to_owned());
            return true;
        }
        if let Some(inner) = peel_type_wrappers(expr) {
            if inner.kind() == Kind::ConditionalExpression {
                let data = inner.as_conditional_expression();
                let saved = out.len();
                if self.collect_static_event_names(data.when_true, depth + 1, out)
                    && self.collect_static_event_names(data.when_false, depth + 1, out)
                {
                    return true;
                }
                out.truncate(saved);
                return false;
            }
            let name_node = match inner.kind() {
                Kind::PropertyAccessExpression => inner.name(),
                Kind::Identifier => Some(inner),
                _ => None,
            };
            if let Some(decl) = name_node.and_then(|n| self.resolve_decl(n))
                && decl.kind() == Kind::EnumMember
                && let Some(s) = decl.initializer().and_then(string_literal)
            {
                out.push(s.to_owned());
                return true;
            }
        }
        if let Some(init) = self.resolve_const_initializer(expr) {
            let saved = out.len();
            if self.collect_static_event_names(init, depth + 1, out) {
                return true;
            }
            out.truncate(saved);
        }
        let ty = self.checker.get_type_at_location(expr);
        collect_string_literal_type_names(ty, out)
    }
}

fn collect_string_literal_type_names(ty: P<Type>, out: &mut Vec<String>) -> bool {
    if ty.flags().contains(TypeFlags::StringLiteral) {
        let Some(LiteralValue::String(text)) = ty.as_literal_type().value() else {
            return false;
        };
        out.push(text.to_owned());
        return true;
    }
    if ty.flags().contains(TypeFlags::Union) {
        let parts = ty.types();
        if parts.is_empty() || parts.len() > 16 {
            return false;
        }
        let saved = out.len();
        for &part in parts {
            if !part.flags().contains(TypeFlags::StringLiteral) {
                out.truncate(saved);
                return false;
            }
            let Some(LiteralValue::String(text)) = part.as_literal_type().value() else {
                out.truncate(saved);
                return false;
            };
            out.push(text.to_owned());
        }
        return true;
    }
    false
}

fn peel_wrappers(mut node: P<Node>) -> Option<P<Node>> {
    node = ast::skip_parentheses(node);
    while matches!(node.kind(), Kind::AsExpression | Kind::SatisfiesExpression | Kind::NonNullExpression) {
        node = ast::skip_parentheses(node.expression()?);
    }
    Some(node)
}

fn is_emitter_init(init: P<Node>) -> bool {
    let Some(mut node) = peel_wrappers(init) else {
        return false;
    };
    if node.kind() == Kind::CallExpression
        && node.expression().is_some_and(is_this_register_callee)
        && let Some(&first) = node.arguments().first()
    {
        let Some(unwrapped) = peel_wrappers(first) else {
            return false;
        };
        node = unwrapped;
    }
    node.kind() == Kind::NewExpression
        && node.expression().and_then(member_or_ident).is_some_and(|callee| callee.text().ends_with("Emitter"))
}

fn emitter_event_init(init: P<Node>) -> Option<(&'static str, P<Node>)> {
    let access = peel_wrappers(init)?;
    if access.kind() != Kind::PropertyAccessExpression || access.name()?.text() != "event" {
        return None;
    }
    let recv = peel_wrappers(access.expression()?)?;
    if recv.kind() != Kind::PropertyAccessExpression {
        return None;
    }
    if ast::skip_parentheses(recv.expression()?).kind() != Kind::ThisKeyword {
        return None;
    }
    Some((recv.name()?.text(), access))
}

fn is_this_register_callee(node: P<Node>) -> bool {
    let callee = ast::skip_parentheses(node);
    callee.kind() == Kind::PropertyAccessExpression
        && callee.expression().is_some_and(|obj| ast::skip_parentheses(obj).kind() == Kind::ThisKeyword)
        && callee.name().is_some_and(|name| name.text() == "_register")
}

fn is_this_register_arg(parent: P<Node>, child: P<Node>) -> bool {
    parent.kind() == Kind::CallExpression
        && parent.arguments().contains(&child)
        && parent.expression().is_some_and(is_this_register_callee)
}

fn scan_emitter_usage(
    node: P<Node>,
    paired_inits: &BTreeSet<P<Node>>,
    usage: &mut BTreeMap<&'static str, EmitterUsage>,
) {
    node.for_each_child(&mut |child| {
        if matches!(child.kind(), Kind::ClassDeclaration | Kind::ClassExpression) {
            return false;
        }
        if child.kind() == Kind::PropertyAccessExpression
            && child.expression().is_some_and(|obj| ast::skip_parentheses(obj).kind() == Kind::ThisKeyword)
            && let Some(name) = child.name()
            && let Some(stats) = usage.get_mut(name.text())
        {
            match ascend_parens(child) {
                Some((parent, inner))
                    if parent.kind() == Kind::PropertyAccessExpression && parent.expression() == Some(inner) =>
                {
                    if !paired_inits.contains(&parent) {
                        match parent.name().map(|n| n.text()) {
                            Some("event") => stats.direct_event_reads = stats.direct_event_reads.saturating_add(1),
                            Some("fire" | "fireAsync" | "dispose") => {}
                            _ => stats.escaped = true,
                        }
                    }
                }
                Some((parent, inner)) if is_this_register_arg(parent, inner) => {}
                _ => stats.escaped = true,
            }
        }
        scan_emitter_usage(child, paired_inits, usage);
        false
    });
}

fn is_plain_event_emitter(symbol: P<Symbol>) -> bool {
    symbol.name() == "EventEmitter"
        && (declared_in_module(symbol, "events")
            || declared_in_module(symbol, "eventemitter3")
            || declared_in_module(symbol, "mitt"))
}
