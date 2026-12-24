//! Whether a call can hand over what the code that it replaces has in the place of a parameter.

use std::collections::BTreeSet;

use tsuka_semantic::code::{CodeKind, ITSELF, Local};

use super::Place;
use super::tree::Code;
use super::unify::same_code;

/// The uses of a parameter in the function that would be called, and what happens before them.
struct Uses<'t, 'a> {
    helper: &'t Code<'a>,
    first: usize,
    is_only: bool,
    /// Something runs before the last use, in the helper or for another argument.
    follows_effects: bool,
}

/// The arguments, each with the parameter that takes it. All are read before the helper runs.
pub(super) fn can_pass(helper: &Code<'_>, arguments: &[(u64, usize)], place: &Place<'_, '_>) -> bool {
    let block = helper.block();
    let host = place.code;
    let assigned = helper.written(helper.subtree(block));
    let has_call = |argument: usize| host.subtree(argument).any(|at| host.kind(at) == CodeKind::Call);
    let mut calls = Vec::new();
    for &(param, argument) in arguments {
        let mut uses =
            helper.subtree(block).filter(|&at| helper.kind(at) == CodeKind::Local && helper.node(at).label == param);
        let Some(first) = uses.next() else {
            return false;
        };
        let last = uses.next_back();
        let last = last.unwrap_or(first);
        let other_calls = arguments.iter().any(|&(other, argument)| other != param && has_call(argument));
        let follows_effects = helper.acts_before(last) || other_calls;
        let uses = Uses { helper, first, is_only: first == last, follows_effects };
        if assigned.contains(&param) || !uses.can_move(place, argument) || !takes(helper.local(param), place, argument)
        {
            return false;
        }
        if has_call(argument) {
            calls.push(first);
        }
    }
    // Arguments run in the order of the parameters.
    calls.is_sorted()
}

impl Uses<'_, '_> {
    /// Whether the value of the argument, and what reading it does, are the same at the start of the code.
    fn can_move(&self, place: &Place<'_, '_>, argument: usize) -> bool {
        let host = place.code;
        // `list.map` on its own has lost its list.
        if host.is_callee(argument) && host.kind(argument) == CodeKind::Member {
            return false;
        }
        let written = host.written(place.nodes.clone());
        let changed: BTreeSet<&str> = place
            .nodes
            .clone()
            .filter(|&at| host.kind(at) == CodeKind::Assign && host.kind(at + 1) == CodeKind::Member)
            .map(|at| host.property(at + 1))
            .collect();
        let nodes = host.subtree(argument);
        nodes.clone().all(|at| match host.kind(at) {
            // A local that the code declares or changes is not there yet when the call starts.
            CodeKind::Local => {
                let local = host.node(at).label;
                let is_own = nodes.clone().any(|at| host.kind(at) == CodeKind::Binding && host.node(at).label == local);
                (is_own || !place.binds(local)) && !written.contains(&local)
            }
            // `user && user.name` does not read the name of a user that is not there.
            CodeKind::Operator if host.text(at).ends_with(']') => !host.may_be_missing(at + 1) || self.is_reached(),
            CodeKind::Member => {
                let property = host.property(at);
                (!host.may_be_missing(at + 1) || self.is_reached())
                    && !changed.contains(property)
                    && !(self.follows_effects && (matches!(property, "length" | "size") || is_handed_over(place, at)))
            }
            CodeKind::State | CodeKind::Captured => !self.follows_effects,
            CodeKind::Call => self.is_only && self.is_reached() && !self.helper.acts_before(self.first),
            // `{}` twice is two objects.
            CodeKind::Build => host.text(at).starts_with('`') || self.is_only && !self.helper.runs_again(self.first),
            // `count(n, countDown)` in `countDown` is no simpler than the recursion.
            CodeKind::Outer => host.node(at).label != ITSELF,
            CodeKind::This => host.text(at) != "super",
            CodeKind::Other => !host.text(at).starts_with("..."),
            CodeKind::Await | CodeKind::Yield | CodeKind::Assign | CodeKind::Jump => false,
            _ => true,
        })
    }

    /// Whether the helper always gets to the first use.
    fn is_reached(&self) -> bool {
        let block = self.helper.block();
        !self.helper.is_conditional(self.first, block) && !self.helper.leaves(block..self.first)
    }
}

/// Whether the code gives the object that a member belongs to to a call, which can change it.
fn is_handed_over(place: &Place<'_, '_>, member: usize) -> bool {
    let code = place.code;
    let same = |at: usize| code.kind(at) != CodeKind::Outer && same_code(code, member + 1, code, at);
    place.nodes.clone().filter(|&at| code.kind(at) == CodeKind::Call).any(|call| {
        let is_method = code.kind(call + 1) == CodeKind::Member && same(call + 2);
        is_method || code.kids(call).into_iter().skip(1).any(same)
    })
}

/// Whether the parameter takes a value of the argument's type. Without the compiler this only knows that types are the
/// same or have the same primitives; for the rest, a property that both read has to be of one declaration.
fn takes(param: Option<&Local>, place: &Place<'_, '_>, argument: usize) -> bool {
    let host = place.code;
    let Some(param) = param else {
        return true;
    };
    if host.kind(argument) == CodeKind::Literal {
        let text = host.text(argument);
        let primitive = match text.chars().next() {
            Some('"' | '\'' | '`') => "string",
            Some('0'..='9') if text.ends_with('n') => "bigint",
            Some('0'..='9') => "number",
            _ if matches!(text, "true" | "false") => "boolean",
            _ => return !param.literal,
        };
        return !param.literal && (param.ty.is_none() || param.kinds.split(" | ").any(|kind| kind == primitive));
    }
    let Some(given) = host.type_at(argument) else {
        return true;
    };
    let (Some(wanted), Some(own)) = (param.ty, given.ty) else {
        return true;
    };
    // A check before the code, or a property that it reads without asking, says that there is a value.
    let label = host.node(argument).label;
    let top = host.parent(place.nodes.start);
    let is_read = place.nodes.clone().any(|at| {
        let object = at + 1;
        host.kind(at) == CodeKind::Member
            && host.node(at).label & 1 == 0
            && host.kind(object) == CodeKind::Local
            && host.node(object).label == label
            && !host.is_conditional(at, top)
            && !host.leaves(place.nodes.start..at)
    });
    let is_checked =
        is_read || (0..place.nodes.start).any(|at| host.end(at) <= place.nodes.start && host.settles(at, label));
    let kinds: BTreeSet<&str> = param.kinds.split(" | ").collect();
    let fits = given.kinds.split(" | ").all(|kind| match kind {
        "null" | "undefined" => is_checked || kinds.contains(kind),
        _ => wanted == own || !param.literal && kind != "object" && kinds.contains(kind),
    });
    fits && (!given.read_only || param.read_only)
}
