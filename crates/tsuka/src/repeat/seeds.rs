//! Where two pieces of code may have statements in common.

use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;

use super::tree::Code;
use super::{Codes, Place, near_pairs};

/// The least that several places have to share.
pub(super) const MIN_SHARED_BY_MANY: usize = 28;
/// Two statements smaller than this are everywhere.
const MIN_SEED: usize = 14;
/// A longer list of statements is data.
const LONGEST_LIST: usize = 1000;
/// Larger statements are compared as parts of the functions that hold them.
const MOST: usize = 1500;

/// A statement by its place in the statements of a block. An element of JSX is a list of its own.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct At<'l, 't, 'a> {
    pub(super) code: &'t Code<'a>,
    pub(super) list: &'l [usize],
    pub(super) position: usize,
}

pub(super) type Seeds<'l, 't, 'a> = BTreeMap<(u64, u64), Vec<At<'l, 't, 'a>>>;

/// The statements of every block, and every large element of JSX.
pub(super) fn lists<'t, 'a>(codes: &'t Codes<'a>) -> Vec<(&'t Code<'a>, Vec<usize>)> {
    let of = |code: &'t Code<'a>| {
        code.own_nodes().filter_map(move |at| match code.kind(at) {
            CodeKind::Block => Some((code, code.kids(at))),
            CodeKind::Build if code.size(at) >= MIN_SHARED_BY_MANY && code.text(at).starts_with('<') => {
                Some((code, vec![at]))
            }
            _ => None,
        })
    };
    codes.all.iter().flat_map(of).filter(|(_, list)| list.len() <= LONGEST_LIST).collect()
}

/// The places of each two shapes that follow one another, and of each large statement.
pub(super) fn seeds<'l, 't, 'a>(lists: &'l [(&'t Code<'a>, Vec<usize>)]) -> Seeds<'l, 't, 'a> {
    let mut seeds = Seeds::new();
    for &(code, ref list) in lists {
        for (position, &item) in list.iter().enumerate() {
            let next = list.get(position + 1);
            let shape = |at: usize| code.node(at).shape;
            let seed = match next {
                _ if code.size(item) >= MIN_SHARED_BY_MANY => (shape(item), 0),
                Some(&next) if code.size(item) + code.size(next) >= MIN_SEED => (shape(item), shape(next)),
                _ => continue,
            };
            seeds.entry(seed).or_default().push(At { code, list, position });
        }
    }
    seeds
}

/// Pairs of statements that have a large piece in common, for those that are not of the same shape themselves.
pub(super) fn alike<'l, 't, 'a>(lists: &'l [(&'t Code<'a>, Vec<usize>)]) -> BTreeSet<(At<'l, 't, 'a>, At<'l, 't, 'a>)> {
    /// The smallest piece that says something.
    const PIECE: usize = 8;
    let mut items: BTreeMap<(&Code<'_>, usize), At<'_, '_, '_>> = BTreeMap::new();
    for &(code, ref list) in lists {
        items.extend(list.iter().enumerate().map(|(position, &at)| ((code, at), At { code, list, position })));
    }
    // The statement that holds a node, and where it is.
    let around = |code: &'t Code<'a>, mut at: usize| {
        loop {
            if let Some(&item) = items.get(&(code, at)) {
                return Some((item, at));
            }
            if at == 0 {
                return None;
            }
            at = code.parent(at);
        }
    };
    let mut pieces: Vec<(u64, &Code<'_>, usize)> = Vec::new();
    for code in lists.iter().map(|&(code, _)| code).collect::<BTreeSet<_>>() {
        let large = code.own_nodes().filter(|&at| code.size(at) >= PIECE);
        pieces.extend(large.map(|at| (code.node(at).shape, code, at)));
    }
    pieces.sort_unstable_by_key(|&(shape, code, at)| (shape, code, at));
    let mut pairs = BTreeSet::new();
    for places in pieces.chunk_by(|(x, ..), (y, ..)| x == y) {
        for (&(_, a, x), &(_, b, y)) in near_pairs(places) {
            // What is around both has a pair of its own.
            if a.node(a.parent(x)).shape == b.node(b.parent(y)).shape && a.size(a.parent(x)) == b.size(b.parent(y)) {
                continue;
            }
            let (mut left, mut right) = (around(a, x), around(b, y));
            while let (Some((first, x)), Some((second, y))) = (left, right) {
                let (small, large) = (a.size(x).min(b.size(y)), a.size(x).max(b.size(y)));
                if first == second || small > MOST {
                    break;
                }
                if small >= MIN_SHARED_BY_MANY && small * 2 >= large {
                    pairs.insert((first.min(second), first.max(second)));
                }
                // The smaller one may be a part of something as large as the other.
                let (is_small, is_large) = (a.size(x) * 2 < b.size(y), b.size(y) * 2 < a.size(x));
                if !is_large && x > 0 {
                    left = around(a, a.parent(x));
                }
                if !is_small && y > 0 {
                    right = around(b, b.parent(y));
                }
                if left.is_some_and(|(_, next)| next == x) && right.is_some_and(|(_, next)| next == y) {
                    break;
                }
            }
        }
    }
    pairs
}

impl<'l, 't, 'a> At<'l, 't, 'a> {
    pub(super) fn items(self, length: usize) -> Option<&'l [usize]> {
        self.list.get(self.position..self.position + length)
    }

    pub(super) fn shape(self) -> u64 {
        self.list.get(self.position).map_or(0, |&item| self.code.node(item).shape)
    }

    pub(super) fn place(self, length: usize) -> Option<Place<'t, 'a>> {
        let items = self.items(length)?;
        let (&first, &last) = (items.first()?, items.last()?);
        Some(Place { code: self.code, nodes: first..self.code.end(last), last })
    }
}
