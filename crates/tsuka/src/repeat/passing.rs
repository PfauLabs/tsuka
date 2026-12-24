//! Whether a call can hand over what the code that it replaces has in the place of a parameter.

use std::collections::BTreeSet;

use tsuka_semantic::code::{CodeKind, Local};

use super::Place;
use super::tree::Code;

/// The uses of a parameter in the function that would be called, and what happens before them.
struct Uses<'t, 'a> {
    helper: &'t Code<'a>,
    first: usize,
    last: usize,
    is_only: bool,
}

/// The arguments, each with the parameter that takes it. All are read before the helper runs.
pub(super) fn can_pass(helper: &Code<'_>, arguments: &[(u64, usize)], place: &Place<'_, '_>) -> bool {
    let block = helper.block();
    let host = place.code;
    let assigned = helper.written(helper.subtree(block));
    let mut calls = Vec::new();
    for &(param, argument) in arguments {
        let mut uses =
            helper.subtree(block).filter(|&at| helper.kind(at) == CodeKind::Local && helper.node(at).label == param);
        let Some(first) = uses.next() else {
            return false;
        };
        let last = uses.next_back();
        let uses = Uses { helper, first, last: last.unwrap_or(first), is_only: last.is_none() };
        if assigned.contains(&param) || !uses.can_move(place, argument) || !takes(helper.local(param), place, argument)
        {
            return false;
        }
        if host.subtree(argument).any(|at| host.kind(at) == CodeKind::Call) {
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
            CodeKind::Member => {
                let property = host.property(at);
                (!host.may_be_missing(at + 1) || self.is_reached())
                    && !changed.contains(property)
                    && (!matches!(property, "length" | "size") || !self.helper.acts_before(self.last))
            }
            CodeKind::State | CodeKind::Captured => !self.helper.acts_before(self.last),
            CodeKind::Call => self.is_only && self.is_reached() && !self.helper.acts_before(self.first),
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

/// Whether the parameter takes a value of the argument's type. Without the compiler this only knows that types are the
/// same or have the same primitives; for the rest, a property that both read has to be of one declaration.
fn takes(param: Option<&Local>, place: &Place<'_, '_>, argument: usize) -> bool {
    let host = place.code;
    let Some(param) = param else {
        return true;
    };
    if host.kind(argument) == CodeKind::Literal {
        return !param.literal;
    }
    let Some(given) = host.local_at(argument) else {
        return true;
    };
    let (Some(wanted), Some(own)) = (param.ty, given.ty) else {
        return true;
    };
    // The code reads a property without asking whether there is a value, so a check before it has settled that.
    let label = host.node(argument).label;
    let is_checked = place.nodes.clone().any(|at| {
        let object = at + 1;
        host.kind(at) == CodeKind::Member
            && host.node(at).label & 1 == 0
            && host.kind(object) == CodeKind::Local
            && host.node(object).label == label
    });
    if given.nullable && !param.nullable && !is_checked || given.read_only && !param.read_only {
        return false;
    }
    let arms: BTreeSet<&str> = param.primitives.split(" | ").collect();
    wanted == own
        || !param.literal && !given.primitives.is_empty() && given.primitives.split(" | ").all(|arm| arms.contains(arm))
}
