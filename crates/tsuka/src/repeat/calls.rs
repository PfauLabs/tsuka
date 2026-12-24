//! Code that writes out what an existing function does.

use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;
use tsuka_semantic::facts::Callee;

use super::tree::Code;
use super::unify::{Unifier, same_code};
use super::{Codes, Place, are_variants};

/// The body of `helper` is written out in other functions.
pub(crate) struct Repeat<'t, 'a> {
    pub(crate) helper: &'t Code<'a>,
    /// Each place, with the node that each parameter of the helper stands for.
    pub(crate) hosts: Vec<(Place<'t, 'a>, Vec<usize>)>,
}

struct Match<'t, 'a> {
    helper: &'t Code<'a>,
    place: Place<'t, 'a>,
    arguments: Vec<usize>,
    /// The place is all that its function does.
    is_whole: bool,
}

const MIN_HELPER: usize = 14;
/// A smaller one has to be written out more than once, or under its own name.
const MIN_UNLIKE_HELPER: usize = 18;
const MIN_LOGIC: usize = 3;
/// A subtree that is in more places than this tells nothing apart.
const COMMON: usize = 4000;

/// A function that other code could call, and how to find where it is written out.
struct Helper<'t, 'a> {
    code: &'t Code<'a>,
    params: Vec<u64>,
    /// Its statements. A lone `return` stands for the expression.
    body: Vec<usize>,
    /// Shapes that a copy has to have, each with its place in the helper.
    anchors: Vec<(u64, usize)>,
}

pub(super) fn find<'t, 'a>(codes: &'t Codes<'a>) -> Vec<Repeat<'t, 'a>> {
    let helpers: Vec<Helper<'_, '_>> = codes.all.iter().filter_map(helper).collect();
    let mut places: BTreeMap<u64, Vec<(&Code<'_>, usize)>> =
        helpers.iter().flat_map(|helper| &helper.anchors).map(|&(shape, _)| (shape, Vec::new())).collect();
    for code in &codes.all {
        for at in code.own_nodes() {
            if let Some(list) = places.get_mut(&code.node(at).shape) {
                list.push((code, at));
            }
        }
    }
    let mut matched: Vec<Match<'_, '_>> = Vec::new();
    for helper in &helpers {
        let rarest = helper.anchors.iter().filter_map(|&(shape, at)| Some((places.get(&shape)?, at)));
        let Some((list, anchor)) = rarest.min_by_key(|(list, _)| list.len()).filter(|(list, _)| list.len() <= COMMON)
        else {
            continue;
        };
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
    for found in matched.iter().filter(|found| found.is_whole) {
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
    let mut repeats: BTreeMap<&Code<'_>, Vec<(Place<'_, '_>, Vec<usize>)>> = BTreeMap::new();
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
        || code.reads_arguments(code.subtree(0))
        || code.subtree(0).any(|at| matches!(code.kind(at), CodeKind::This | CodeKind::Yield | CodeKind::Captured))
    {
        return None;
    }
    let mut params = Vec::new();
    for param in code.kids(0).into_iter().filter(|&at| at != block) {
        // A plain `name: Type`: no pattern, no default, no rest, and no type parameter.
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
    let is_free = |at: usize| {
        code.subtree(at).all(|node| {
            !matches!(code.kind(node), CodeKind::Local | CodeKind::Binding) || !params.contains(&code.node(node).label)
        })
    };
    let mut body = code.kids(block);
    if let &[only] = body.as_slice()
        && code.kind(only) == CodeKind::Return
    {
        body = code.kids(only);
    }
    let first = *body.first()?;
    let mut anchors: Vec<(u64, usize)> = (first..code.end(block))
        .filter(|&at| code.size(at) >= 2 && !matches!(code.kind(at), CodeKind::Type | CodeKind::Return) && is_free(at))
        .map(|at| (code.node(at).shape, at))
        .collect();
    anchors.sort_by_key(|&(_, at)| (std::cmp::Reverse(code.size(at)), at));
    anchors.truncate(4);
    Some(Helper { code, params, body, anchors })
}

fn may_call(codes: &Codes<'_>, host: &Code<'_>, helper: &Code<'_>) -> bool {
    let (host, helper) = (host.body, helper.body);
    let (from, to) = (&*host.at.file, &*helper.at.file);
    host.key != helper.key && codes.index.reaches(from, to) && !are_variants(from, to)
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
        unifier.unify(item, at);
        Place { code: b, nodes: b.subtree(at), last: at }
    };
    let arguments = unifier.into_arguments()?;
    let arguments: Vec<(u64, usize)> =
        helper.params.iter().map(|param| Some((*param, *arguments.get(param)?))).collect::<Option<_>>()?;
    // A whole function that only does this and is as small as the helper: the copy of a pair is reported once.
    let is_whole = place.nodes.len() + 2 >= b.size(b.block());
    if is_whole && (a.body.returns != b.body.returns || a.body.hash.is_some() && a.body.hash == b.body.hash) {
        return None;
    }
    let gives_promise = a.body.is_async && !b.body.is_async;
    // The host goes on using a local that would now be the helper's own.
    let kept = result(b, place.last).map(|value| value - 1).filter(|&name| b.kind(name) == CodeKind::Binding);
    let is_lost = place.outputs().iter().any(|&local| kept.is_none_or(|name| b.node(name).label != local));
    let fits = arguments.iter().all(|&(param, argument)| can_pass(a, param, b, argument, &place));
    (fits && !gives_promise && !is_lost).then(|| Match {
        helper: a,
        arguments: arguments.into_iter().map(|(_, argument)| argument).collect(),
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

/// Whether the host can hand the argument over before the helper runs, and the helper takes it.
fn can_pass(helper: &Code<'_>, param: u64, host: &Code<'_>, argument: usize, place: &Place<'_, '_>) -> bool {
    // `list.map` on its own has lost its list.
    if host.is_callee(argument) && host.kind(argument) == CodeKind::Member {
        return false;
    }
    let nodes = host.subtree(argument);
    let uses: Vec<usize> = helper
        .subtree(helper.block())
        .filter(|&at| helper.kind(at) == CodeKind::Local && helper.node(at).label == param)
        .collect();
    let written = host.written(place.nodes.clone());
    for node in nodes.clone() {
        match host.kind(node) {
            // A local that the repeated code declares or changes is not there yet when the call starts.
            CodeKind::Local => {
                let local = host.node(node).label;
                let declares_it =
                    nodes.clone().any(|at| host.kind(at) == CodeKind::Binding && host.node(at).label == local);
                if place.binds(local) && !declares_it || written.contains(&local) {
                    return false;
                }
            }
            // `user && user.name` does not read the name of a user that is not there.
            CodeKind::Member
                if host.may_be_missing(node + 1)
                    && uses.iter().all(|&at| helper.is_conditional(at, helper.block())) =>
            {
                return false;
            }
            CodeKind::Await | CodeKind::Yield | CodeKind::Assign | CodeKind::Jump => return false,
            // It has to run once, and first.
            CodeKind::Call => {
                let &[only] = uses.as_slice() else {
                    return false;
                };
                let start = helper.block();
                let runs_later = (start..only).any(|at| {
                    let is_done = helper.end(at) <= only;
                    is_done && matches!(helper.kind(at), CodeKind::Call | CodeKind::Assign | CodeKind::Await)
                        || !is_done && matches!(helper.kind(at), CodeKind::Statement | CodeKind::Function)
                });
                if runs_later {
                    return false;
                }
            }
            _ => {}
        }
    }
    if helper.written(helper.subtree(helper.block())).contains(&param) {
        return false;
    }
    // Two types that only share a name.
    let types = (helper.declared(param).0, host.declared(host.node(argument).label).0);
    if let (Some(wanted), Some(given)) = types
        && host.kind(argument) == CodeKind::Local
        && !same_code(helper, wanted, host, given)
        && !helper.subtree(wanted).any(|at| helper.kind(at) == CodeKind::Local)
        && host.local_at(argument).is_none_or(|local| local.primitives.as_deref().is_none_or(str::is_empty))
    {
        return false;
    }
    // `total + 1` is one thing for a number and another for a string.
    let primitives = |code: &Code<'_>, local: u64| code.local(local)?.primitives.clone();
    match primitives(host, host.node(argument).label).filter(|_| host.kind(argument) == CodeKind::Local) {
        Some(given) => primitives(helper, param)
            .is_none_or(|wanted| given.split(" | ").all(|arm| wanted.split(" | ").any(|other| other == arm))),
        None => true,
    }
}
