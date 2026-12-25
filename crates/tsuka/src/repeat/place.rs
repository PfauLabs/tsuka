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

    /// Whether it is a check, such as `user !== null && user.isNew`, that tells later code which type a local has.
    pub(super) fn narrows(&self) -> bool {
        let (code, at) = (self.code, self.nodes.start);
        // `a ? b : c` says nothing about `a` to the code after it.
        let is_check = code.kind(at) == CodeKind::Operator && code.kids(at).len() < 3 || code.is_test(at);
        let is_union = |&node: &usize| code.local_at(node).is_some_and(|local| local.is_union);
        let later = |node: usize| {
            let same = |at: usize| code.kind(at) == CodeKind::Local && code.node(at).label == code.node(node).label;
            (self.nodes.end..code.len()).any(same)
        };
        is_check && self.nodes.clone().filter(is_union).any(later)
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
