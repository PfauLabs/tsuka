//! A piece of a function.

use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::{AWAIT_USING, CodeKind, USING};

use super::tree::Code;

/// Statements of one function, or an expression in it.
#[derive(Clone)]
pub(crate) struct Place<'t, 'a> {
    pub(crate) code: &'t Code<'a>,
    pub(crate) nodes: Range<usize>,
    pub(crate) last: usize,
}

impl Place<'_, '_> {
    pub(super) fn overlaps(&self, other: &Self) -> bool {
        self.code == other.code && self.nodes.start < other.nodes.end && other.nodes.start < self.nodes.end
    }

    /// Whether the function has nothing else.
    pub(super) fn is_whole(&self) -> bool {
        self.nodes.len() + 2 >= self.code.size(self.code.block())
    }

    /// Whether it declares the local.
    pub(super) fn binds(&self, local: u64) -> bool {
        let code = self.code;
        self.nodes.clone().any(|at| code.kind(at) == CodeKind::Binding && code.node(at).label == local)
    }

    /// Whether it is a check, such as `user !== null && user.isNew`, that may tell later code which type a value has.
    pub(super) fn narrows(&self) -> bool {
        const CHECKS: &[&str] = &["&&", "||", "==", "!=", "instanceof", "in"];
        let (code, at) = (self.code, self.nodes.start);
        let is_check = match code.kids(at)[..] {
            [one] => code.text(at).starts_with('!') && one > at,
            [left, _] => {
                let rest = code.text(at).strip_prefix(code.text(left)).map_or("", str::trim_start);
                CHECKS.iter().any(|word| rest.starts_with(word))
            }
            _ => false,
        };
        // Nothing is known about the types of variables outside of the function and most properties.
        let may_change = |&node: &usize| {
            let is_name = matches!(code.kind(node), CodeKind::Local | CodeKind::Captured | CodeKind::Member);
            is_name && code.type_at(node).is_none_or(|ty| ty.is_union || ty.nullable)
        };
        let later = |node: usize| {
            let is_same = |at: usize| code.kind(at) == code.kind(node) && code.text(at) == code.text(node);
            (self.nodes.end..code.len()).any(is_same)
        };
        code.kind(at) == CodeKind::Operator && is_check && self.nodes.clone().filter(may_change).any(later)
            || code.is_test(at) && self.nodes.clone().filter(may_change).any(later)
    }

    /// The locals that it declares and other code uses. `None` when that code needs more than their values: it stands
    /// before them, or a function here changes them later.
    pub(super) fn outputs(&self) -> Option<BTreeSet<u64>> {
        let code = self.code;
        let locals = |kind: CodeKind, nodes: Range<usize>| {
            nodes.filter(move |&at| code.kind(at) == kind).map(|at| code.node(at).label)
        };
        let bound: BTreeSet<u64> = locals(CodeKind::Binding, self.nodes.clone()).collect();
        let is_early = locals(CodeKind::Local, 0..self.nodes.start).any(|local| bound.contains(&local));
        let after: BTreeSet<u64> = locals(CodeKind::Local, self.nodes.end..code.len()).collect();
        let outputs: BTreeSet<u64> = bound.intersection(&after).copied().collect();
        let block = code.parent(self.nodes.start);
        let deferred =
            self.nodes.clone().filter(|&at| code.kind(at) == CodeKind::Assign && code.is_deferred(at, block));
        let changes_later =
            deferred.flat_map(|at| code.written(code.subtree(at))).any(|local| outputs.contains(&local));
        let open = after.iter().filter(|&&local| code.local(local).is_some_and(|local| local.is_union));
        let open: Vec<u64> = open.copied().filter(|local| !bound.contains(local)).collect();
        // A check inside of a callback or another check says nothing about the code after them.
        let settles = |at: usize| code.parent(at) == block && open.iter().any(|&local| code.settles(at, local));
        // It would be disposed of before the code after it runs.
        let is_short_lived = self.nodes.end < code.end(block)
            && self.nodes.clone().any(|at| {
                let is_disposed = matches!(code.node(at).label, USING | AWAIT_USING);
                code.kind(at) == CodeKind::Let && is_disposed && code.parent(at) == block
            });
        let is_lost = is_early || changes_later || is_short_lived || self.nodes.clone().any(settles);
        (!is_lost).then_some(outputs)
    }
}
