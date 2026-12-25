//! Code that is written more than once with changes: functions that differ in a few places, code that writes out what
//! a function already does, and statements that several functions share.

mod blocks;
mod calls;
mod families;
mod files;
mod params;
mod passing;
mod place;
mod seeds;
mod tree;
mod unify;

use std::collections::BTreeSet;

use tsuka_semantic::facts::SymbolKey;

use crate::index::Index;
pub(crate) use blocks::{Block, Form};
pub(crate) use calls::Repeat;
pub(crate) use families::Family;
pub(crate) use files::Twins;
pub(crate) use params::{Need, Param};
pub(crate) use place::Place;
pub(crate) use tree::Code;

/// Everything that `repeated-logic` reports, before it is worded.
pub(crate) struct Repeats<'t, 'a> {
    pub(crate) families: Vec<Family<'t, 'a>>,
    pub(crate) calls: Vec<Repeat<'t, 'a>>,
    pub(crate) blocks: Vec<Block<'t, 'a>>,
    pub(crate) files: Vec<Twins<'t, 'a>>,
}

pub(crate) struct Codes<'a> {
    index: &'a Index<'a>,
    /// By key, so a function comes before the ones inside it.
    pub(crate) all: Vec<Code<'a>>,
}

pub(crate) fn find<'t, 'a>(codes: &'t Codes<'a>) -> Repeats<'t, 'a> {
    let calls = calls::find(codes);
    let mut families = families::find(codes, &calls);
    let blocks = blocks::find(codes, &families, &calls);
    // Only now, or their statements would be reported instead.
    families.retain(Family::is_worth_it);
    let mut repeats = Repeats { families, calls, blocks, files: Vec::new() };
    repeats.files = files::take(codes, &mut repeats);
    repeats
}

impl<'a> Codes<'a> {
    /// The functions that people maintain here, with one of each set of exact copies.
    pub(crate) fn new(index: &'a Index<'a>) -> Self {
        let mut all: Vec<Code<'a>> = Vec::new();
        for file in index.production_files().filter(|file| !file.ported && !is_migration(&file.path)) {
            let bodies = file.bodies.iter().filter(|body| !body.deprecated);
            all.extend(bodies.filter_map(|body| Some(Code::new(body, body.tree.as_ref()?, &file.source))));
        }
        all.retain(Code::is_shallow);
        all.sort_by(|a, b| a.body.key.cmp(&b.body.key));
        let starts: BTreeSet<(&str, u32)> = all.iter().map(|code| (code.file(), code.node(0).start)).collect();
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
            // Tests by any file name, such as `useChat.clienttest.tsx`.
            let name = &code.body.key.name;
            let is_test = name.starts_with("describe(") || name.starts_with("describe.");
            let is_out = is_test || copies.contains(&code.body.key) || index.is_sent_as_text(&code.body.key);
            if dropped.last().is_some_and(is_inside) {
                return false;
            }
            if is_out {
                dropped.push((file, start, stop));
            }
            !is_out
        });
        for (id, code) in all.iter_mut().enumerate() {
            let file = &*code.body.at.file;
            code.enlist(id, |start| starts.contains(&(file, start)));
        }
        Self { index, all }
    }

    /// The class of a method, which code with `this` in it depends on.
    fn class(&self, code: &Code<'_>) -> Option<&SymbolKey> {
        self.index.class_of(code.body).map(|class| &class.key)
    }

    /// The class of the project that the class of a method extends.
    fn base(&self, code: &Code<'_>) -> Option<&SymbolKey> {
        self.index.class_of(code.body)?.extends.as_ref()
    }

    /// Whether one function could hold the code of two files.
    fn may_share(&self, a: &str, b: &str) -> bool {
        a == b
            || !are_variants(a, b)
                && (self.index.reaches(a, b) || self.index.reaches(b, a) || self.index.has_common_dependency(a, b))
    }

    /// Whether the code of the file can join that of others, and adds it if so.
    fn joins(&self, files: &mut BTreeSet<&'a str>, code: &Code<'a>) -> bool {
        let file = code.file();
        let joins = files.contains(file) || files.iter().all(|known| self.may_share(known, file));
        if joins {
            files.insert(file);
        }
        joins
    }
}

/// Whether two paths are the same but for a version or a language, such as `v1/parse.ts` and `v2/parse.ts`: those are
/// kept apart on purpose.
fn are_variants(a: &str, b: &str) -> bool {
    if a == b {
        return false;
    }
    if is_translation(a) && is_translation(b) {
        return true;
    }
    // A copy of a whole file that is kept beside it.
    const KEPT: &[&str] = &[".production", ".legacy", ".deprecated", ".old", ".backup", ".copy"];
    let is_kept_beside = |kept: &str, file: &str| {
        let is_mark = |mark: &str| kept.len() == file.len() + mark.len() && kept.replacen(mark, "", 1) == file;
        KEPT.iter().any(|mark| is_mark(mark))
    };
    if is_kept_beside(a, b) || is_kept_beside(b, a) {
        return true;
    }
    let parts = |path| str::split(path, ['/', '.', '-', '_']);
    // `legacy-insert-field.ts` stays as it is for what depends on it.
    let is_frozen = |path| parts(path).any(|part| part == "legacy");
    if is_frozen(a) != is_frozen(b) {
        return true;
    }
    parts(a).zip(parts(b)).any(|(x, y)| are_versions(x, y))
}

/// Every two items of a list, in its order. In a long one each goes with the next and with the first few, which is
/// enough to find a group of functions that are all alike.
fn near_pairs<T>(list: &[T]) -> impl Iterator<Item = (&T, &T)> {
    const COMMON: usize = 24;
    let is_long = list.len() > COMMON;
    let reach = if is_long { 1 } else { COMMON };
    let near = list.iter().enumerate();
    let near = near.flat_map(move |(at, a)| list.iter().skip(at + 1).take(reach).map(move |b| (a, b)));
    const FIRST: usize = 3;
    let first = list.iter().take(if is_long { FIRST } else { 0 }).enumerate();
    near.chain(first.flat_map(move |(at, a)| list.iter().skip(at + 2).map(move |b| (a, b))))
}

/// Whether two names differ in a version at the end, such as `v1` and `v2`.
fn are_versions(a: &str, b: &str) -> bool {
    let split = |name| {
        let stem = str::trim_end_matches(name, |c: char| c.is_ascii_digit());
        (stem.len() < name.len()).then(|| stem.strip_suffix(['v', 'V'])).flatten()
    };
    a != b && split(a).is_some_and(|stem| split(b) == Some(stem))
}

/// Migrations stay as they ran.
fn is_migration(path: &str) -> bool {
    path.split('/').any(|dir| dir == "migrations")
}

/// Whether a file holds the texts of one language, such as `locales/pt-BR.ts`.
fn is_translation(path: &str) -> bool {
    const DIRS: &[&str] = &["locale", "locales", "i18n", "lang", "langs", "translations"];
    let mut parts = path.rsplit('/');
    let name = parts.next().unwrap_or("").split('.').next().unwrap_or("");
    let language = name.split(['-', '_']).next().unwrap_or("");
    let is_language = matches!(language.len(), 2 | 3) && language.chars().all(|c| c.is_ascii_lowercase());
    is_language && parts.any(|dir| DIRS.contains(&dir))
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
