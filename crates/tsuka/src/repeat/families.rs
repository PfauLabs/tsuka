//! Groups of whole functions that one function with parameters can replace.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use super::params::{Need, Param, cost, joined, own_members, params};
use super::unify::Unifier;
use super::{Code, Codes, Repeat, are_versions, pairs};

/// Functions that are the same code but for a few places.
pub(crate) struct Family<'t, 'a> {
    /// The one that the others are compared with.
    pub(crate) center: &'t Code<'a>,
    /// The others, with what each has where the center has something else.
    pub(crate) others: Vec<(&'t Code<'a>, Vec<Param>)>,
    /// What the shared function would take.
    pub(crate) params: Vec<Param>,
    /// The nodes that all have.
    pub(crate) shared: usize,
}

/// The smallest pairs side by side, such as `goBack` and `goForward`, are easier to read than what they would share.
const MIN_SHARED_IN_FILE: usize = 33;

impl<'t, 'a> Family<'t, 'a> {
    /// Whether the shared code is worth what it takes to keep it in one place.
    pub(super) fn is_worth_it(&self) -> bool {
        let (code, cost) = (self.center, cost(&self.params));
        let body = || code.subtree(code.block());
        let is_pair_in_file =
            self.others.len() == 1 && self.members().all(|member| member.file() == self.center.file());
        let least = if is_pair_in_file { MIN_SHARED_IN_FILE } else { MIN_SHARED };
        if body().any(|at| code.is_element(at)) {
            return self.shared >= least && (self.shared >= MIN_MARKUP || cost <= CHEAP);
        }
        let decisions = code.decisions(body());
        self.shared >= MANY || self.shared >= least && decisions >= FEW || cost <= 1 && decisions >= FEW_IN_COPY
    }

    pub(crate) fn members(&self) -> impl Iterator<Item = &'t Code<'a>> + '_ {
        std::iter::once(self.center).chain(self.others.iter().map(|&(other, _)| other))
    }
}

/// Too little code for a function of its own.
const MIN_SHARED: usize = 30;
const MIN_SHARED_IN_COPY: usize = 24;
const MIN_LOGIC: usize = 5;
/// Enough when so much code is left after what it takes to share it.
const LEAST_LOGIC: usize = 3;
const MUCH: usize = 32;
/// A pair needs this many shared nodes for each point of cost, a larger group fewer: each more copy is one more that
/// the shared function saves.
const PER_COST_PAIR: usize = 9;
const PER_COST_GROUP: usize = 6;
const PER_COST_CROWD: usize = 5;
const MAX_PARAMS: usize = 6;
/// A large function may take one more for so many nodes.
const PER_PARAM: usize = 50;
const MORE_PARAMS: usize = 6;

/// A route that checks access and runs a query decides less than this: its logic is in what it calls. That does not
/// matter when there is a lot of it.
const FEW: usize = 4;
/// The same for functions with one difference at most, which may be smaller too.
const FEW_IN_COPY: usize = 2;
const MANY: usize = 80;
/// Elements with fewer nodes and several differences are easier to read where they are.
const MIN_MARKUP: usize = 50;
const CHEAP: usize = 2;

type Likeness = (usize, Vec<Param>);

/// What `a` and `b` share, if that is most of both and the rest can become parameters.
fn likeness(codes: &Codes<'_>, left: &Code<'_>, right: &Code<'_>) -> Option<Likeness> {
    let larger = left.size(left.block()).max(right.size(right.block()));
    // An async function and its synchronous twin, or a generator, cannot be one.
    if left.node(0).label != right.node(0).label {
        return None;
    }
    // `mapAssetV1` and `mapAssetV2` are kept apart on purpose.
    if are_versions(&left.body.key.name, &right.body.key.name) {
        return None;
    }
    // The other one is too small to hold most of this one.
    if left.size(left.block()).min(right.size(right.block())) * 4 < larger * 3
        || !codes.may_share(left.file(), right.file())
    {
        return None;
    }
    let ranges = (left.subtree(left.block()), right.subtree(right.block()));
    let logic = left.logic(ranges.0.clone());
    if logic < LEAST_LOGIC {
        return None;
    }
    let read = |shared: Unifier<'_, '_>| {
        let is_enough = shared.size >= MIN_SHARED_IN_COPY && shared.size * 4 >= larger * 3;
        is_enough.then(|| (shared.size, params(left, right, &shared, &ranges)))
    };
    let mut readings = vec![read(Unifier::new(left, right).functions())];
    if readings.iter().flatten().all(|(_, params)| !params.is_empty()) {
        readings.insert(0, read(Unifier::new(left, right).functions_in_order()));
    }
    let (size, mut params) = readings.into_iter().flatten().min_by_key(|(_, params)| cost(params))?;
    // `return JSON.parse(text)` is anything, so only the declared types tell two loaders apart.
    let other_result = left.body.contract.zip(right.body.contract).is_some_and(|(x, y)| x != y);
    if other_result && params.iter().all(|param| param.need != Need::Type) {
        params.push(Param::new(Need::Type, "", ""));
    }
    let same_class = codes.class(left).is_some_and(|class| codes.class(right) == Some(class));
    // Only a class between them and the one that they extend could call `super` for both.
    let same_base = codes.base(left).is_some_and(|base| codes.base(right) == Some(base));
    if !same_class && !same_base && left.calls_super() {
        return None;
    }
    if !same_class && !same_base {
        params.extend(own_members(left, &params));
    }
    if params.iter().any(|param| param.need == Need::Impossible) {
        return None;
    }
    let is_much = logic >= MIN_LOGIC || size >= MUCH + LEAST_LOGIC * cost(&params);
    (is_much && size >= PER_COST_CROWD * cost(&params)).then_some((size, params))
}

fn is_worth_it(shared: usize, params: &[Param], members: usize) -> bool {
    let per_cost = match members {
        0..=2 => PER_COST_PAIR,
        3 => PER_COST_GROUP,
        _ => PER_COST_CROWD,
    };
    let values = params.iter().filter(|param| param.need != Need::Type).count();
    values <= MAX_PARAMS + (shared / PER_PARAM).min(MORE_PARAMS) && shared >= per_cost * cost(params)
}

/// `calls_of` are the functions that write out what another one does: they should call it.
pub(super) fn find<'t, 'a>(codes: &'t Codes<'a>, calls_of: &[Repeat<'t, 'a>]) -> Vec<Family<'t, 'a>> {
    let calls: BTreeSet<(&Code<'_>, &Code<'_>)> = calls_of
        .iter()
        .flat_map(|repeat| repeat.hosts.iter().map(|(place, _)| (repeat.helper, place.code)))
        .flat_map(|(helper, host)| [(helper, host), (host, helper)])
        .collect();
    let mut called: BTreeMap<&Code<'_>, BTreeSet<&Code<'_>>> = BTreeMap::new();
    for repeat in calls_of {
        for (place, _) in repeat.hosts.iter().filter(|(place, _)| place.is_whole()) {
            called.entry(place.code).or_default().insert(repeat.helper);
        }
    }
    let call_the_same =
        |a, b| called.get(a).zip(called.get(b)).is_some_and(|(a, b): (&BTreeSet<_>, &BTreeSet<_>)| !a.is_disjoint(b));
    let mut alike: BTreeMap<&Code<'_>, BTreeMap<&Code<'_>, Likeness>> = BTreeMap::new();
    for (a, b) in pairs(codes) {
        if calls.contains(&(a, b)) || call_the_same(a, b) {
            continue;
        }
        // The places of the differences are those of the first, so each way is its own comparison.
        if let (Some(found), Some(turned)) = (likeness(codes, a, b), likeness(codes, b, a)) {
            alike.entry(a).or_default().insert(b, found);
            alike.entry(b).or_default().insert(a, turned);
        }
    }
    let mut families = Vec::new();
    // Around the function that is like the most others, then around the next.
    while let Some((&center, near)) = alike.iter().max_by_key(|&(&code, near)| (near.len(), Reverse(code))) {
        let mut near: Vec<_> = near.iter().collect();
        near.sort_by_key(|&(&other, (_, params))| (cost(params), other));
        let mut family = Family { center, others: Vec::new(), params: Vec::new(), shared: usize::MAX };
        let mut files = BTreeSet::from([center.file()]);
        // The last state in which it was worth it: the price of a group holds once it is one.
        let mut settled = (0, usize::MAX);
        for (&other, (shared, params)) in near {
            let all = joined(&family.params, params);
            let shared = family.shared.min(*shared);
            // As if in a group: more of them may follow.
            if is_worth_it(shared, &all, usize::MAX) && codes.joins(&mut files, other) {
                family.others.push((other, params.clone()));
                (family.params, family.shared) = (all, shared);
                if is_worth_it(family.shared, &family.params, family.others.len() + 1) {
                    settled = (family.others.len(), shared);
                }
            }
        }
        if settled.0 < family.others.len() {
            family.others.truncate(settled.0);
            family.shared = settled.1;
            family.params = family.others.iter().fold(Vec::new(), |all, (_, params)| joined(&all, params));
        }
        family.others.sort_by_key(|&(other, _)| other);
        // Those that it did not take in may still go with each other.
        let done: Vec<_> = family.members().collect();
        alike.retain(|code, _| !done.contains(code));
        for near in alike.values_mut() {
            near.retain(|other, _| !done.contains(other));
        }
        alike.retain(|_, near| !near.is_empty());
        if !family.others.is_empty() {
            families.push(family);
        }
    }
    without_nested(families)
}

/// Leaves out the functions inside functions that are reported themselves.
fn without_nested<'t, 'a>(families: Vec<Family<'t, 'a>>) -> Vec<Family<'t, 'a>> {
    let reported: BTreeSet<&Code<'_>> = families.iter().flat_map(Family::members).collect();
    let is_inside = |inner: &Code<'_>| inner.body.nested && reported.iter().any(|outer| outer.holds(inner));
    families.into_iter().filter(|family| !family.members().all(is_inside)).collect()
}
