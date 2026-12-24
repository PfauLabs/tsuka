//! Statements that several functions share.

use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;

use super::params::{Need, Param, cost, joined, params};
use super::tree::Code;
use super::unify::Unifier;
use super::{Codes, Family, Place, Repeat, are_versions, near_pairs};

/// The same statements, or the same element of JSX, in several places.
pub(crate) struct Block<'t, 'a> {
    pub(crate) first: Place<'t, 'a>,
    /// The other places, with what each has where the first has something else.
    pub(crate) others: Vec<(Place<'t, 'a>, Vec<Param>)>,
    /// What the shared function would take for what differs.
    pub(crate) params: Vec<Param>,
    /// How many statements there are.
    pub(crate) length: usize,
    pub(crate) is_jsx: bool,
}

impl<'t, 'a> Block<'t, 'a> {
    pub(crate) fn places(&self) -> impl Iterator<Item = &Place<'t, 'a>> {
        std::iter::once(&self.first).chain(self.others.iter().map(|(place, _)| place))
    }
}

/// Too little code for a function of its own.
const MIN_SHARED: usize = 40;
/// When the two places differ, so that the function takes more than the locals.
const MIN_SHARED_WITH_PARAMS: usize = 50;
/// Enough when three places or more have it.
const MIN_SHARED_BY_MANY: usize = 28;
const MIN_LOGIC: usize = 7;
const PER_COST: usize = 10;
/// What the shared function may take: the locals it reads and what differs.
const MAX_INPUTS: usize = 5;
/// Two statements smaller than this are everywhere.
const MIN_SEED: usize = 14;
/// What it may give back: more than one value takes an object to return and to take apart.
const MAX_OUTPUTS: usize = 2;
const COST_OF_OUTPUT: usize = 2;
/// A longer list of statements is data.
const LONGEST_LIST: usize = 1000;
/// Longer runs are only tried as a whole.
const LONGEST: usize = 16;

/// A statement by its place in the statements of a block. An element of JSX is a list of its own.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct At<'l, 't, 'a> {
    code: &'t Code<'a>,
    list: &'l [usize],
    position: usize,
}

/// The same `length` statements from two positions on.
struct Run<'l, 't, 'a> {
    a: At<'l, 't, 'a>,
    b: At<'l, 't, 'a>,
    length: usize,
    size: usize,
}

type Seeds<'l, 't, 'a> = BTreeMap<(u64, u64), Vec<At<'l, 't, 'a>>>;

pub(super) fn find<'t, 'a>(
    codes: &'t Codes<'a>,
    families: &[Family<'t, 'a>],
    calls: &[Repeat<'t, 'a>],
) -> Vec<Block<'t, 'a>> {
    let lists = lists(codes);
    let seeds = seeds(&lists);
    let mut family_of: BTreeMap<&Code<'_>, usize> = BTreeMap::new();
    for (number, family) in families.iter().enumerate() {
        family_of.extend(family.members().map(|member| (member, number)));
    }
    let is_known = |a: &Code<'_>, b: &Code<'_>| family_of.get(a).is_some_and(|family| family_of.get(b) == Some(family));

    let mut runs = Vec::new();
    let mut seen = BTreeSet::new();
    for places in seeds.values().filter(|places| places.len() > 1) {
        for (&a, &b) in near_pairs(places) {
            if !is_known(a.code, b.code) {
                let run = Run::around(a, b);
                if seen.insert((run.a, run.b, run.length)) {
                    runs.extend(run.settle(codes));
                }
            }
        }
    }
    runs.sort_by_key(|run| (std::cmp::Reverse(run.size), run.a, run.b));
    let mut taken: BTreeMap<&Code<'_>, Vec<Place<'_, '_>>> = BTreeMap::new();
    for (place, _) in calls.iter().flat_map(|repeat| &repeat.hosts) {
        taken.entry(place.code).or_default().push(place.clone());
    }
    let mut blocks = Vec::new();
    for run in &runs {
        let is_free = |place: &Place<'_, '_>| {
            taken.get(place.code).is_none_or(|places| !places.iter().any(|known| known.overlaps(place)))
        };
        let Some(first) = run.a.place(run.length).filter(&is_free) else {
            continue;
        };
        let is_jsx = run.a.code.kind(first.nodes.start) == CodeKind::Build;
        let mut block = Block { first, others: Vec::new(), params: Vec::new(), length: run.length, is_jsx };
        let mut shared = usize::MAX;
        let mut files = BTreeSet::from([run.a.code.file()]);
        // Every other place that starts like the first one.
        let shape = run.a.shape();
        let starts = seeds.range((shape, 0)..=(shape, u64::MAX)).flat_map(|(_, places)| places);
        for &other in std::iter::once(&run.b).chain(starts).filter(|&&other| other != run.a) {
            let Some(place) = other.place(run.length).filter(&is_free) else {
                continue;
            };
            if block.places().any(|known| known.overlaps(&place)) {
                continue;
            }
            if let Some((size, params)) = compare(codes, run.a, other, run.length) {
                let all = joined(&block.params, &params);
                if is_worth_it(size, &all) && codes.joins(&mut files, other.code) {
                    block.params = all;
                    shared = shared.min(size);
                    block.others.push((place, params));
                }
            }
        }
        let least = match block.others.len() {
            1 if block.params.is_empty() => MIN_SHARED,
            1 => MIN_SHARED_WITH_PARAMS,
            _ => MIN_SHARED_BY_MANY,
        };
        if !block.others.is_empty() && shared >= least {
            for place in block.places() {
                taken.entry(place.code).or_default().push(place.clone());
            }
            blocks.push(block);
        }
    }
    blocks
}

/// The statements of every block, and every large element of JSX.
fn lists<'t, 'a>(codes: &'t Codes<'a>) -> Vec<(&'t Code<'a>, Vec<usize>)> {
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
fn seeds<'l, 't, 'a>(lists: &'l [(&'t Code<'a>, Vec<usize>)]) -> Seeds<'l, 't, 'a> {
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

fn is_worth_it(size: usize, params: &[Param]) -> bool {
    size >= MIN_SHARED_BY_MANY && size >= PER_COST * cost(params) && params.iter().all(|param| param.need < Need::Step)
}

impl<'l, 't, 'a> At<'l, 't, 'a> {
    fn items(self, length: usize) -> Option<&'l [usize]> {
        self.list.get(self.position..self.position + length)
    }

    fn shape(self) -> u64 {
        self.list.get(self.position).map_or(0, |&item| self.code.node(item).shape)
    }

    fn place(self, length: usize) -> Option<Place<'t, 'a>> {
        let items = self.items(length)?;
        let (&first, &last) = (items.first()?, items.last()?);
        Some(Place { code: self.code, nodes: first..self.code.end(last), last })
    }
}

impl<'l, 't, 'a> Run<'l, 't, 'a> {
    /// All the statements of the same shape around two.
    fn around(a: At<'l, 't, 'a>, b: At<'l, 't, 'a>) -> Self {
        let same = |&(x, y): &(&usize, &usize)| a.code.node(*x).shape == b.code.node(*y).shape;
        let (before_a, on_a) = a.list.split_at(a.position.min(a.list.len()));
        let (before_b, on_b) = b.list.split_at(b.position.min(b.list.len()));
        let back = before_a.iter().rev().zip(before_b.iter().rev()).take_while(same).count();
        let mut length = back + on_a.iter().zip(on_b).take_while(same).count();
        if a.code == b.code && a.list == b.list {
            length = length.min(b.position - a.position);
        }
        let start = |at: At<'l, 't, 'a>| At { position: at.position - back, ..at };
        Self { a: start(a), b: start(b), length, size: 0 }
    }

    /// The largest part of a run that a function could hold.
    fn settle(&self, codes: &Codes<'_>) -> Option<Self> {
        let shortest = if self.length > LONGEST { self.length } else { 1 };
        let mut best: Option<Self> = None;
        for length in (shortest..=self.length).rev() {
            for skip in 0..=self.length - length {
                let start = |at: At<'l, 't, 'a>| At { position: at.position + skip, ..at };
                let (a, b) = (start(self.a), start(self.b));
                let size = a.place(length)?.nodes.len();
                if size < MIN_SHARED_BY_MANY || best.as_ref().is_some_and(|best| best.size >= size) {
                    continue;
                }
                if let Some((shared, params)) = compare(codes, a, b, length)
                    && is_worth_it(shared, &params)
                {
                    best = Some(Self { a, b, length, size });
                }
            }
        }
        best
    }
}

/// How much two runs share and what differs, if a function could hold either.
fn compare(codes: &Codes<'_>, a: At<'_, '_, '_>, b: At<'_, '_, '_>, length: usize) -> Option<(usize, Vec<Param>)> {
    let (place_a, place_b) = (a.place(length)?, b.place(length)?);
    // Whole functions are compared as such, with their signatures. Guards that prove different types have the same
    // checks, and versions the same steps, on purpose.
    let part = |place: &Place<'_, '_>| (place.nodes.len() + 1) * 4 / place.code.size(place.code.block()).max(1);
    let are_guards = a.code.is_guard() && b.code.is_guard();
    let both = part(&place_a).min(part(&place_b));
    if both >= 4 || both == 3 && are_guards || are_versions(&a.code.body.key.name, &b.code.body.key.name) {
        return None;
    }
    let uses_this = a.code.has(place_a.nodes.clone(), CodeKind::This);
    if a.code.logic(place_a.nodes.clone()) < MIN_LOGIC
        || !codes.may_share(a.code.file(), b.code.file())
        || uses_this && codes.class(a.code).is_none_or(|class| codes.class(b.code) != Some(class))
    {
        return None;
    }
    let outputs_a = outputs(&place_a)?;
    let outputs_b = outputs(&place_b)?;
    let mut shared = Unifier::new(a.code, b.code).parts();
    for (&x, &y) in a.items(length)?.iter().zip(b.items(length)?) {
        shared.unify(x, y);
    }
    if shared.size < MIN_SHARED_BY_MANY {
        return None;
    }
    // A place can ignore what it has no use for.
    let turned = shared.locals().iter().filter(|(_, other)| outputs_b.contains(other)).map(|&(own, _)| own);
    let outputs = outputs_a.iter().copied().chain(turned).collect::<BTreeSet<_>>().len();
    let inputs = shared.locals().iter().filter(|&&(local, _)| !place_a.binds(local)).count();
    let params = params(a.code, b.code, &shared, &(place_a.nodes, place_b.nodes));
    let extra = PER_COST * COST_OF_OUTPUT * outputs.saturating_sub(1);
    (outputs <= MAX_OUTPUTS && inputs + params.len() <= MAX_INPUTS && shared.size >= extra)
        .then(|| (shared.size - extra, params))
}

/// The locals that a function with these statements would give back. `None` when no function can hold them.
fn outputs(place: &Place<'_, '_>) -> Option<BTreeSet<u64>> {
    let code = place.code;
    let nodes = || place.nodes.clone();
    let block = code.parent(place.nodes.start);
    let is_last = place.nodes.end == code.end(block) && code.kind(code.parent(block)) == CodeKind::Function;
    // It would return from the shared function only, not from this one.
    if !is_last && code.returns(nodes(), block) || code.has(nodes(), CodeKind::Yield) || code.reads_arguments(nodes()) {
        return None;
    }
    let leaves_loop = |jump: usize| {
        let mut above = code.parent(jump);
        // A labelled jump, or one whose loop is around the statements.
        while place.nodes.contains(&above) {
            if code.is_target_of(above, jump) {
                return code.text(jump).split_whitespace().count() > 1;
            }
            above = code.parent(above);
        }
        true
    };
    if nodes().any(|node| code.kind(node) == CodeKind::Jump && leaves_loop(node)) {
        return None;
    }
    // The caller would not see the new value of its own variable, and a callback in the shared function would not see
    // the values that the caller gives it later.
    let written = code.written(0..code.len());
    let is_stale = |node: usize| {
        let local = code.node(node).label;
        let changes = written.contains(&local) && !place.binds(local);
        code.kind(node) == CodeKind::Local && changes && code.is_deferred(node, block)
    };
    let writes_outside = code.written(nodes()).iter().any(|&local| !place.binds(local))
        || nodes().any(|at| code.kind(at) == CodeKind::Captured && code.is_target(at));
    if writes_outside || nodes().any(is_stale) { None } else { place.outputs() }
}
