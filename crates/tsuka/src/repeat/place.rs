//! A piece of a function.

use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::CodeKind;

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

    /// Whether it declares the local.
    pub(super) fn binds(&self, local: u64) -> bool {
        let code = self.code;
        self.nodes.clone().any(|at| code.kind(at) == CodeKind::Binding && code.node(at).label == local)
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
        // `if (user === undefined) return;` tells the code after it that there is a user.
        let settles = |at: usize| {
            code.kind(at) == CodeKind::Statement
                && code.leaves(code.subtree(at))
                && code.subtree(at).any(|node| {
                    let local = code.node(node).label;
                    let is_open = code.local_at(node).is_some_and(|local| local.nullable) && !bound.contains(&local);
                    is_open && code.is_test_part(node, at) && after.contains(&local)
                })
        };
        (!is_early && !changes_later && !self.nodes.clone().any(settles)).then_some(outputs)
    }
}
