//! Code that writes out what an existing function does.

use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;
use tsuka_semantic::facts::Callee;

use super::passing::can_pass;
use super::tree::Code;
use super::unify::Unifier;
use super::{Codes, Place, are_variants, are_versions};

/// The body of `helper` is written out in other functions.
pub(crate) struct Repeat<'t, 'a> {
    pub(crate) helper: &'t Code<'a>,
    /// Each place, with what a call there would pass.
    pub(crate) hosts: Vec<(Place<'t, 'a>, Arguments)>,
}

/// Nodes of the code around the call.
#[derive(Clone)]
pub(crate) struct Arguments {
    pub(crate) types: Vec<usize>,
    pub(crate) values: Vec<usize>,
}

struct Match<'t, 'a> {
    helper: &'t Code<'a>,
    place: Place<'t, 'a>,
    arguments: Arguments,
    /// The place is all that its function does.
    is_whole: bool,
}

const MIN_HELPER: usize = 14;
/// A smaller one has to be written out more than once, or under its own name.
const MIN_UNLIKE_HELPER: usize = 18;
const MIN_LOGIC: usize = 3;
/// A name that is in more places than this tells nothing apart.
const COMMON: usize = 400;

/// A function that other code could call, and how to find where it is written out.
struct Helper<'t, 'a> {
    code: &'t Code<'a>,
    types: Vec<u64>,
    params: Vec<u64>,
    /// Its statements. A lone `return` stands for the expression.
    body: Vec<usize>,
    /// The names and literals that a copy has to have, each with its place.
    anchors: Vec<(u64, usize)>,
}

pub(super) fn find<'t, 'a>(codes: &'t Codes<'a>) -> Vec<Repeat<'t, 'a>> {
    let helpers: Vec<Helper<'_, '_>> = codes.all.iter().filter_map(helper).collect();
    // How often each name is there, then where the rarest of each helper are.
    let mut counts: BTreeMap<u64, usize> =
        helpers.iter().flat_map(|helper| &helper.anchors).map(|&(label, _)| (label, 0)).collect();
    for code in &codes.all {
        for at in code.own_nodes().filter(|&at| is_anchor(code, at)) {
            if let Some(count) = counts.get_mut(&code.node(at).label) {
                *count += 1;
            }
        }
    }
    let rarest = |helper: &Helper<'_, '_>| {
        let count = |label: u64| counts.get(&label).copied().unwrap_or(0);
        let rarest = helper.anchors.iter().copied().min_by_key(|&(label, at)| (count(label), at));
        rarest.filter(|&(label, _)| (2..=COMMON).contains(&count(label)))
    };
    let mut places: BTreeMap<u64, Vec<(&Code<'_>, usize)>> =
        helpers.iter().filter_map(rarest).map(|(label, _)| (label, Vec::new())).collect();
    for code in &codes.all {
        for at in code.own_nodes().filter(|&at| is_anchor(code, at)) {
            if let Some(list) = places.get_mut(&code.node(at).label) {
                list.push((code, at));
            }
        }
    }
    let mut matched: Vec<Match<'_, '_>> = Vec::new();
    for helper in &helpers {
        let Some((label, anchor)) = rarest(helper) else {
            continue;
        };
        let list = places.get(&label).map_or(&[][..], Vec::as_slice);
        let mut hosts = BTreeSet::new();
        for &(host, at) in list {
            if let Some(found) = matches(helper, anchor, host, at)
                && may_call(codes, host, helper.code)
                && hosts.insert((host, found.place.nodes.start))
            {
                matched.push(found);
            }
        }
    }
    // Functions that are the same are each written out in the others: all but one of them should call that one.
    let mut chosen: BTreeMap<&Code<'_>, &Code<'_>> = BTreeMap::new();
    let better = |a: &'t Code<'a>, b: &'t Code<'a>| if (!a.body.exported, a) <= (!b.body.exported, b) { a } else { b };
    let whole: BTreeSet<(&Code<'_>, &Code<'_>)> =
        matched.iter().filter(|found| found.is_whole).map(|found| (found.helper, found.place.code)).collect();
    // `formatDefault()` can be `format(60)`, but not the other way round.
    for found in matched.iter().filter(|found| whole.contains(&(found.place.code, found.helper))) {
        let best = better(found.helper, found.place.code);
        for code in [found.helper, found.place.code] {
            let known = chosen.entry(code).or_insert(best);
            *known = better(known, best);
        }
    }
    let places: BTreeSet<(&Code<'_>, &Code<'_>, usize)> =
        matched.iter().map(|found| (found.helper, found.place.code, found.place.nodes.start)).collect();
    matched.retain(|found| match chosen.get(found.helper) {
        Some(&best) if best != found.helper => {
            best != found.place.code && !places.contains(&(best, found.place.code, found.place.nodes.start))
        }
        _ => true,
    });
    // The largest function that a place repeats is the one to call.
    matched.sort_by_key(|found| {
        let size = found.place.nodes.len();
        (found.place.code, std::cmp::Reverse(size), found.place.nodes.start, found.helper)
    });
    let mut kept: BTreeMap<&Code<'_>, Vec<Match<'_, '_>>> = BTreeMap::new();
    let mut repeats: BTreeMap<&Code<'_>, Vec<(Place<'_, '_>, Arguments)>> = BTreeMap::new();
    for found in matched {
        let host = found.place.code;
        let is_taken = kept.get(host).is_some_and(|known| known.iter().any(|known| known.place.overlaps(&found.place)));
        // Two functions that are the same are each written out in the other.
        let is_mutual = kept.get(found.helper).is_some_and(|known| known.iter().any(|known| known.helper == host));
        if !is_taken && !is_mutual {
            repeats.entry(found.helper).or_default().push((found.place.clone(), found.arguments.clone()));
            kept.entry(host).or_default().push(found);
        }
    }
    let is_worth_it = |repeat: &Repeat<'_, '_>| {
        let name = &repeat.helper.body.key.name;
        repeat.helper.size(repeat.helper.block()) >= MIN_UNLIKE_HELPER
            || repeat.hosts.len() > 1
            || repeat.hosts.iter().all(|(place, _)| place.code.body.key.name == *name)
    };
    repeats.into_iter().map(|(helper, hosts)| Repeat { helper, hosts }).filter(is_worth_it).collect()
}

fn helper<'t, 'a>(code: &'t Code<'a>) -> Option<Helper<'t, 'a>> {
    let block = code.block();
    if code.body.nested
        || code.body.callee != Callee::Function
        || code.size(block) < MIN_HELPER
        || code.logic(code.subtree(block)) < MIN_LOGIC
        || code.body.is_generator
        || code.body.overloaded
        || code.reads_arguments(code.subtree(0))
        || code.subtree(0).any(|at| matches!(code.kind(at), CodeKind::This | CodeKind::Yield | CodeKind::Captured))
    {
        return None;
    }
    let (mut types, mut params) = (Vec::new(), Vec::new());
    for param in code.kids(0).into_iter().filter(|&at| at != block) {
        if code.kind(param) == CodeKind::Type {
            // A type parameter, or what a guard proves.
            types.extend((code.kind(param + 1) == CodeKind::Binding).then(|| code.node(param + 1).label));
            continue;
        }
        // A plain `name: Type`: no pattern, no default and no rest.
        let parts = code.kids(param);
        let &[name, ref rest @ ..] = parts.as_slice() else {
            return None;
        };
        let is_plain = code.kind(name) == CodeKind::Binding && rest.iter().all(|&at| code.kind(at) == CodeKind::Type);
        if !is_plain || code.text(param).starts_with("...") {
            return None;
        }
        params.push(code.node(name).label);
    }
    let mut body = code.kids(block);
    if let &[only] = body.as_slice()
        && code.kind(only) == CodeKind::Return
    {
        body = code.kids(only);
    }
    let first = *body.first()?;
    let nodes = first..code.end(block);
    let anchors = nodes.filter(|&at| is_anchor(code, at)).map(|at| (code.node(at).label, at)).collect();
    Some(Helper { code, types, params, body, anchors })
}

fn is_anchor(code: &Code<'_>, at: usize) -> bool {
    matches!(code.kind(at), CodeKind::Member | CodeKind::Outer | CodeKind::State | CodeKind::Literal)
}

fn may_call(codes: &Codes<'_>, host: &Code<'_>, helper: &Code<'_>) -> bool {
    let (from, to) = (&*host.body.at.file, &*helper.body.at.file);
    // A callback at the top of the file may run before a `const` below it is there.
    let is_too_early = from == to && host.body.callee == Callee::Unnamed && host.node(0).start < helper.node(0).start;
    let name = &*helper.body.key.name;
    let is_shadowed = (0..host.len()).any(|at| host.kind(at) == CodeKind::Binding && host.text(at) == name);
    host != helper
        && !are_versions(&host.body.key.name, name)
        && !is_too_early
        && !is_shadowed
        && codes.index.reaches(from, to)
        && !are_variants(from, to)
}

/// The helper's body around the node `at` of the host, which has the shape of the node `anchor` of the helper.
fn matches<'t, 'a>(helper: &Helper<'t, 'a>, anchor: usize, b: &'t Code<'a>, at: usize) -> Option<Match<'t, 'a>> {
    let a = helper.code;
    if a == b {
        return None;
    }
    let (position, &item) = helper.body.iter().enumerate().find(|&(_, &item)| a.subtree(item).contains(&anchor))?;
    let (mut above, mut at) = (anchor, at);
    while above != item {
        above = a.parent(above);
        at = b.parent(at);
    }
    let mut unifier = Unifier::new(a, b).calling();
    let place = if a.parent(item) == a.block() {
        let block = b.parent(at);
        let kids = b.kids(block);
        let start = kids.iter().position(|&kid| kid == at)?.checked_sub(position)?;
        let items = kids.get(start..start + helper.body.len())?;
        for (&item, &other) in helper.body.iter().zip(items) {
            let value = result(b, other).filter(|_| a.kind(item) == CodeKind::Return && a.size(item) > 1);
            match value {
                // `return total` of the helper is `const sum = total` of the host.
                Some(value) if b.kind(other) != CodeKind::Return => unifier.unify(item + 1, value),
                _ => unifier.unify(item, other),
            }
        }
        let (&first, &last) = (items.first()?, items.last()?);
        let place = Place { code: b, nodes: first..b.end(last), last };
        // An early `return` of the helper has to end the host too.
        let ends_host = place.nodes.end == b.end(block) && b.kind(b.parent(block)) == CodeKind::Function;
        if b.kind(block) != CodeKind::Block || b.returns(place.nodes.clone(), block) && !ends_host {
            return None;
        }
        place
    } else {
        // The value of `list[0].run` is not what `list[0].run = go` sets or `list[0].run()` calls.
        if b.is_assigned(at) || b.is_callee(at) && (b.kind(at) == CodeKind::Member || b.text(at).ends_with(']')) {
            return None;
        }
        unifier.unify(item, at);
        Place { code: b, nodes: b.subtree(at), last: at }
    };
    let arguments = unifier.into_arguments()?;
    // A type parameter that only the parameters use is inferred.
    let types: Vec<usize> = helper.types.iter().filter_map(|param| arguments.get(param).copied()).collect();
    let types = if types.len() == helper.types.len() { types } else { Vec::new() };
    let arguments: Vec<(u64, usize)> =
        helper.params.iter().map(|param| Some((*param, *arguments.get(param)?))).collect::<Option<_>>()?;
    // A whole function that only does this and is as small as the helper: the copy of a pair is reported once.
    let is_whole = place.is_whole();
    if is_whole && (a.body.contract != b.body.contract || a.body.hash.is_some() && a.body.hash == b.body.hash) {
        return None;
    }
    // `await format(value)` lets other code run in between, so the host has to wait there already.
    let block = a.block();
    let waits = a.subtree(block).any(|at| a.kind(at) == CodeKind::Await && !a.is_conditional(at, block))
        || matches!(b.kind(b.parent(place.nodes.start)), CodeKind::Await | CodeKind::Return)
        || b.kind(place.last) == CodeKind::Return
        || place.nodes.end == b.end(b.block());
    let gives_promise = a.body.is_async && !(b.is_async_at(place.nodes.start) && waits);
    // The host goes on using a local that would now be the helper's own.
    let gives = helper.body.last().is_some_and(|&last| a.kind(last) == CodeKind::Return);
    let kept = result(b, place.last)
        .filter(|_| gives)
        .map(|value| value - 1)
        .filter(|&name| b.kind(name) == CodeKind::Binding);
    let is_lost = place.outputs()?.iter().any(|&local| kept.is_none_or(|name| b.node(name).label != local));
    let fits = can_pass(a, &arguments, &place);
    (fits && !gives_promise && !is_lost).then(|| Match {
        helper: a,
        arguments: Arguments { types, values: arguments.into_iter().map(|(_, argument)| argument).collect() },
        place,
        is_whole,
    })
}

/// The expression whose value a statement keeps: `return value` or `const name = value`.
fn result(code: &Code<'_>, statement: usize) -> Option<usize> {
    let kids = code.kids(statement);
    match (code.kind(statement), kids.as_slice()) {
        (CodeKind::Return, &[value]) => Some(value),
        (CodeKind::Let, &[name, value]) if code.kind(name) == CodeKind::Binding => Some(value),
        _ => None,
    }
}
