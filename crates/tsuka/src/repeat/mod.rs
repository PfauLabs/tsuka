//! Code that is written more than once with changes: functions that differ in a few places, code that writes out what
//! a function already does, and statements that several functions share.

mod blocks;
mod calls;
mod families;
mod params;
mod place;
mod tree;
mod unify;

use std::collections::BTreeSet;

use tsuka_semantic::facts::SymbolKey;

use crate::index::Index;
pub(crate) use blocks::Block;
pub(crate) use calls::Repeat;
pub(crate) use families::Family;
pub(crate) use params::{Need, Param};
pub(crate) use place::Place;
pub(crate) use tree::Code;

/// Everything that `repeated-logic` reports, before it is worded.
pub(crate) struct Repeats<'t, 'a> {
    pub(crate) families: Vec<Family<'t, 'a>>,
    pub(crate) calls: Vec<Repeat<'t, 'a>>,
    pub(crate) blocks: Vec<Block<'t, 'a>>,
}

pub(crate) struct Codes<'a> {
    index: &'a Index<'a>,
    /// By key, so a function comes before the ones inside it.
    pub(crate) all: Vec<Code<'a>>,
}

pub(crate) fn find<'t, 'a>(codes: &'t Codes<'a>) -> Repeats<'t, 'a> {
    let families = families::find(codes);
    let calls = calls::find(codes);
    let blocks = blocks::find(codes, &families, &calls);
    Repeats { families, calls, blocks }
}

impl<'a> Codes<'a> {
    /// The functions that people maintain, with one of each set of exact copies.
    pub(crate) fn new(index: &'a Index<'a>) -> Self {
        let mut all: Vec<Code<'a>> = Vec::new();
        for file in index.production_files() {
            let bodies = file.bodies.iter().filter(|body| !body.deprecated);
            all.extend(bodies.filter_map(|body| Some(Code::new(body, body.tree.as_ref()?, &file.source))));
        }
        all.sort_by(|a, b| a.body.key.cmp(&b.body.key));
        // `semantic-clone` reports the copies.
        let copies: BTreeSet<&SymbolKey> = index
            .exact_copies()
            .flat_map(|copies| copies.into_iter().filter(|copy| !copy.deprecated).skip(1))
            .map(|copy| &copy.key)
            .collect();
        let mut dropped: Vec<(&str, u32, u32)> = Vec::new();
        all.retain(|code| {
            let file = &*code.body.at.file;
            let (start, stop) = (code.node(0).start, code.node(0).stop);
            let is_inside = |&(other, from, to): &(&str, u32, u32)| other == file && from <= start && stop <= to;
            let is_copy = copies.contains(&code.body.key);
            if dropped.last().is_some_and(is_inside) {
                return false;
            }
            if is_copy {
                dropped.push((file, start, stop));
            }
            !is_copy
        });
        let starts: BTreeSet<(&str, u32)> = all.iter().map(|code| (&*code.body.at.file, code.node(0).start)).collect();
        for (id, code) in all.iter_mut().enumerate() {
            let file = &*code.body.at.file;
            code.enlist(id, |start| starts.contains(&(file, start)));
        }
        Self { index, all }
    }

    /// The class of a method, which code with `this` in it depends on.
    fn class(&self, code: &Code<'_>) -> Option<&SymbolKey> {
        self.index.owner_of(&code.body.key).map(|class| &class.key)
    }

    /// The class of the project that the class of a method extends.
    fn base(&self, code: &Code<'_>) -> Option<&SymbolKey> {
        self.index.owner_of(&code.body.key)?.extends.as_ref()
    }

    /// Whether one function could hold the code of both.
    fn may_share(&self, a: &Code<'_>, b: &Code<'_>) -> bool {
        let (from, to) = (&*a.body.at.file, &*b.body.at.file);
        !are_variants(from, to)
            && (self.index.reaches(from, to)
                || self.index.reaches(to, from)
                || self.index.has_common_dependency(from, to))
    }
}

/// Whether two paths are the same but for a version or a language, such as `v1/parse.ts` and `v2/parse.ts`: those are
/// kept apart on purpose.
fn are_variants(a: &str, b: &str) -> bool {
    let is_version = |part: &str| {
        let digits = part.trim_start_matches(['v', 'V']);
        !digits.is_empty() && digits.len() < part.len() && digits.starts_with(|c: char| c.is_ascii_digit())
    };
    if a == b {
        return false;
    }
    if ["locales/", "i18n/", "lang/", "translations/"].iter().any(|dir| a.contains(dir) && b.contains(dir)) {
        return true;
    }
    // A copy of a whole file that is kept beside it.
    const KEPT: &[&str] = &[".production", ".legacy", ".deprecated", ".old", ".backup", ".copy"];
    let is_kept_beside = |kept: &str, file: &str| KEPT.iter().any(|mark| kept.replacen(mark, "", 1) == file);
    if is_kept_beside(a, b) || is_kept_beside(b, a) {
        return true;
    }
    let parts = |path| str::split(path, ['/', '.', '-', '_']);
    parts(a).zip(parts(b)).any(|(x, y)| x != y && is_version(x) && is_version(y))
}

/// Every two items of a list, in its order. In a long list only neighbours: what is everywhere tells nothing apart.
fn near_pairs<T>(list: &[T]) -> impl Iterator<Item = (&T, &T)> {
    const COMMON: usize = 24;
    let reach = if list.len() > COMMON { 1 } else { COMMON };
    list.iter().enumerate().flat_map(move |(at, a)| list.iter().skip(at + 1).take(reach).map(move |b| (a, b)))
}

/// Pairs that have code of the same shape, each in the order of the list.
fn pairs<'t, 'a>(codes: &'t Codes<'a>) -> Vec<(&'t Code<'a>, &'t Code<'a>)> {
    /// Smaller subtrees are everywhere.
    const SMALLEST: usize = 6;
    /// Functions that are mostly the same have at least one in so many of their shapes in common.
    const PART: usize = 12;
    // Sorted lists: there are millions of shapes, and maps of them take several times as long.
    let mut shapes: Vec<(u64, usize)> = Vec::new();
    let mut counts = Vec::with_capacity(codes.all.len());
    for (of, code) in codes.all.iter().enumerate() {
        let mut own: Vec<u64> =
            code.subtree(code.block()).filter(|&at| code.size(at) >= SMALLEST).map(|at| code.node(at).shape).collect();
        own.sort_unstable();
        own.dedup();
        counts.push(own.len());
        shapes.extend(own.into_iter().map(|shape| (shape, of)));
    }
    shapes.sort_unstable();
    let mut together: Vec<(usize, usize)> = Vec::new();
    for list in shapes.chunk_by(|(x, _), (y, _)| x == y) {
        together.extend(near_pairs(list).map(|(&(_, a), &(_, b))| (a, b)));
    }
    together.sort_unstable();
    let count = |of: usize| counts.get(of).copied().unwrap_or(0);
    together
        .chunk_by(|x, y| x == y)
        .filter_map(|same| same.first().map(|&(a, b)| (a, b, same.len())))
        .filter(|&(a, b, shared)| shared * PART >= count(a).max(count(b)))
        .filter_map(|(a, b, _)| Some((codes.all.get(a)?, codes.all.get(b)?)))
        .collect()
}
