//! Files that are mostly the same code: one finding says so, instead of one for each function in them.

use std::collections::{BTreeMap, BTreeSet};

use super::tree::Code;
use super::{Codes, Repeats};

/// Two files with much the same lines.
pub(crate) struct Twins<'t, 'a> {
    /// A function of each that is repeated in the other.
    pub(crate) first: &'t Code<'a>,
    pub(crate) second: &'t Code<'a>,
    /// How many lines of code both have, and how many the longer one has.
    pub(crate) shared: usize,
    pub(crate) lines: usize,
}

/// Smaller files are not worth a finding of their own.
const MIN_LINES: usize = 20;
/// In percent of the longer file.
const MIN_SHARED: usize = 80;

/// Takes out what is repeated only between two files that are mostly the same.
pub(super) fn take<'t, 'a>(codes: &Codes<'a>, repeats: &mut Repeats<'t, 'a>) -> Vec<Twins<'t, 'a>> {
    let mut known: BTreeMap<(&str, &str), Option<Twins<'t, 'a>>> = BTreeMap::new();
    let mut is_part = |members: BTreeSet<&'t Code<'a>>| {
        let files: BTreeSet<&str> = members.iter().map(|code| code.file()).collect();
        let (Some(&a), Some(&b), 2) = (files.first(), files.last(), files.len()) else {
            return false;
        };
        let of = |file: &str| members.iter().copied().find(|code| code.file() == file);
        let twins = known.entry((a, b)).or_insert_with(|| compare(codes, of(a)?, of(b)?));
        twins.is_some()
    };
    repeats.families.retain(|family| !is_part(family.members().collect()));
    repeats
        .calls
        .retain(|repeat| !is_part(repeat.hosts.iter().map(|(place, _)| place.code).chain([repeat.helper]).collect()));
    repeats.blocks.retain(|block| !is_part(block.places().map(|place| place.code).collect()));
    known.into_values().flatten().collect()
}

fn compare<'t, 'a>(codes: &Codes<'a>, first: &'t Code<'a>, second: &'t Code<'a>) -> Option<Twins<'t, 'a>> {
    let (a, b) = (lines(codes, first.file()), lines(codes, second.file()));
    let shared = a.iter().map(|(line, count)| b.get(line).map_or(0, |other| *count.min(other))).sum();
    let lines = a.values().sum::<usize>().max(b.values().sum());
    (lines >= MIN_LINES && shared * 100 >= lines * MIN_SHARED).then_some(Twins { first, second, shared, lines })
}

/// The lines that say something, with how often each is there: no imports, comments or lone brackets.
fn lines<'a>(codes: &Codes<'a>, file: &str) -> BTreeMap<&'a str, usize> {
    const SHORTEST: usize = 9;
    const OTHER: &[&str] = &["import ", "} from ", "//"];
    let source = codes.index.production_files().find(|facts| *facts.path == *file).map_or("", |facts| &facts.source);
    let mut lines = BTreeMap::new();
    let mut in_comment = false;
    for line in source.lines().map(str::trim) {
        in_comment |= line.starts_with("/*");
        let is_comment = in_comment;
        in_comment &= !line.contains("*/");
        if !is_comment && line.len() >= SHORTEST && !OTHER.iter().any(|start| line.starts_with(start)) {
            *lines.entry(line).or_default() += 1;
        }
    }
    lines
}
