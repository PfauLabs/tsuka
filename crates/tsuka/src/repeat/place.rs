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
    pub(crate) first: usize,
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

    /// The locals that it declares and the code after it uses.
    pub(super) fn outputs(&self) -> BTreeSet<u64> {
        let code = self.code;
        let bound: BTreeSet<u64> =
            self.nodes.clone().filter(|&at| code.kind(at) == CodeKind::Binding).map(|at| code.node(at).label).collect();
        let after = (self.nodes.end..code.len()).filter(|&at| code.kind(at) == CodeKind::Local);
        after.map(|at| code.node(at).label).filter(|local| bound.contains(local)).collect()
    }
}
