//! What a shared function would have to take for the places where two copies differ.

use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::{CodeKind, Local};

use super::place::Place;
use super::tree::Code;
use super::unify::{Hole, Unifier, What};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Need {
    /// A value that the caller has.
    Value,
    /// The name of a property.
    Key,
    /// A property, an argument or a child element that only one copy has.
    Part,
    /// A type parameter, or a type that both fit.
    Type,
    /// A function for a step in the middle.
    Function,
    /// The members that two classes both have.
    Base,
    /// A step that only one copy has.
    Step,
    /// Nothing that a parameter can carry.
    Impossible,
}

impl Need {
    /// How much a parameter takes away from what sharing the code brings.
    const fn cost(self) -> usize {
        match self {
            Need::Value => 1,
            Need::Key | Need::Part | Need::Type => 2,
            Need::Function => 3,
            Need::Base => 4,
            Need::Step => 5,
            Need::Impossible => 1000,
        }
    }
}

/// One thing that the copies would pass to the shared function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Param {
    pub(crate) need: Need,
    /// What each copy has, empty for a step that it lacks.
    pub(crate) a: String,
    pub(crate) b: String,
    /// The places of the first copy that take it. None for a type that all of them fit, or a step it lacks.
    places: BTreeSet<usize>,
}

impl Param {
    pub(crate) fn new(need: Need, a: impl Into<String>, b: impl Into<String>) -> Self {
        Self { need, a: a.into(), b: b.into(), places: BTreeSet::new() }
    }
}

impl Param {
    /// The local that one place reads where the other reads another one.
    pub(super) fn local(a: &Place<'_, '_>, x: u64, b: &Place<'_, '_>, y: u64) -> Option<Self> {
        let uses = |place: &Place<'_, '_>, local: u64| -> BTreeSet<usize> {
            let code = place.code;
            let is_use = |&at: &usize| code.kind(at) == CodeKind::Local && code.node(at).label == local;
            place.nodes.clone().filter(is_use).collect()
        };
        let (places, others) = (uses(a, x), uses(b, y));
        let (own, other) = (a.code.text(*places.first()?), b.code.text(*others.first()?));
        Some(Self { places, ..Self::new(Need::Value, own, other) })
    }
}

pub(crate) fn cost(params: &[Param]) -> usize {
    params.iter().map(|param| param.need.cost()).sum()
}

/// More values than this call for a class that holds them.
const MAX_MEMBERS: usize = 2;

/// What code outside the class would take for the members that a method uses through `this`.
pub(crate) fn own_members(code: &Code<'_>, params: &[Param]) -> Vec<Param> {
    // What is in the place of a difference is not in the shared code.
    let differs =
        |at: usize| params.iter().flat_map(|param| &param.places).any(|&place| code.subtree(place).contains(&at));
    let mut members = BTreeSet::new();
    let mut needs_object = false;
    for at in code.subtree(0).filter(|&at| code.kind(at) == CodeKind::This && !differs(at)) {
        let member = code.parent(at);
        needs_object |= code.kind(member) != CodeKind::Member || code.is_assigned(member);
        members.insert(if code.kind(member) == CodeKind::Member { code.text(member) } else { "this" }.to_owned());
    }
    let own = |need, text: String| Param::new(need, text.clone(), text);
    if needs_object || members.len() > MAX_MEMBERS {
        vec![own(Need::Base, members.into_iter().collect::<Vec<_>>().join(", "))]
    } else {
        // A method that is passed on its own loses its object.
        let is_called = |text: &String| code.subtree(0).any(|at| code.is_callee(at) && code.text(at) == text);
        let need = |text: &String| if is_called(text) { Need::Function } else { Need::Value };
        members.into_iter().map(|text| own(need(&text), text)).collect()
    }
}

/// `known` with the parameters that `more` needs too. Both are seen from the same first copy. Two places share a
/// parameter only when they have the same code in every copy.
pub(crate) fn joined(known: &[Param], more: &[Param]) -> Vec<Param> {
    let part = |param: &Param, places: BTreeSet<usize>| Param { places, ..param.clone() };
    let mut all: Vec<Param> = Vec::new();
    for param in known {
        let mut left = param.places.clone();
        for other in more {
            let both: BTreeSet<usize> = param.places.intersection(&other.places).copied().collect();
            if !both.is_empty() {
                left.retain(|place| !both.contains(place));
                all.push(Param { need: param.need.max(other.need), ..part(param, both) });
            }
        }
        if !left.is_empty() || param.places.is_empty() {
            all.push(part(param, left));
        }
    }
    let taken: BTreeSet<usize> = known.iter().flat_map(|param| &param.places).copied().collect();
    for param in more {
        let left: BTreeSet<usize> = param.places.difference(&taken).copied().collect();
        let is_known = |known: &Param| known.places.is_empty() && known.a == param.a && known.b == param.b;
        if !left.is_empty() || param.places.is_empty() && !known.iter().any(is_known) {
            all.push(part(param, left));
        }
    }
    all
}

/// One parameter for each thing that differs, however often it is used. The compared code is the given range of each.
pub(crate) fn params(
    a: &Code<'_>,
    b: &Code<'_>,
    shared: &Unifier<'_, '_>,
    ranges: &(Range<usize>, Range<usize>),
) -> Vec<Param> {
    let mut params: Vec<Param> = Vec::new();
    for hole in &shared.holes {
        let text = |code: &Code<'_>, at: Option<usize>| {
            let text = at.map_or("", |at| code.text(code.passed(at))).split_whitespace().collect::<Vec<_>>().join(" ");
            // A piece of a template comes with the marks around it.
            let piece = text.strip_prefix(['`', '}']).filter(|piece| piece.ends_with("${") || piece.ends_with('`'));
            match piece.map(|piece| piece.trim_end_matches("${").trim_end_matches('`')) {
                Some(piece) if !piece.contains("${") => format!("\"{piece}\""),
                _ => text,
            }
        };
        // `file.name` where the other has `row.name`, and both use `file` elsewhere: only the name differs.
        let member = |code: &Code<'_>, at: usize| {
            let above = code.parent(at);
            let is_read = code.kind(above) == CodeKind::Member && !code.is_callee(above) && !code.is_assigned(above);
            (code.kind(at) == CodeKind::Local && is_read).then_some(above)
        };
        let wider = || {
            let (x, y) = (hole.a?, hole.b?);
            let (own, other) = (member(a, x)?, member(b, y)?);
            let (left, right) = (a.node(x).label, b.node(y).label);
            let is_used = shared.locals().any(|(known, stands)| (known == left) != (stands == right));
            (is_used && a.node(own).label == b.node(other).label).then_some((Some(own), Some(other)))
        };
        let (own, other) = wider().unwrap_or((hole.a, hole.b));
        let mut param = Param::new(need(a, b, hole, ranges), text(a, own), text(b, other));
        param.places.extend(hole.a);
        match params.iter_mut().find(|known| known.a == param.a && known.b == param.b) {
            Some(known) => {
                known.need = known.need.max(param.need);
                known.places.extend(param.places);
            }
            None => params.push(param),
        }
    }
    if shared.other_types && !params.iter().any(|param| param.need == Need::Type) {
        params.push(Param::new(Need::Type, "", ""));
    }
    params
}

fn need(a: &Code<'_>, b: &Code<'_>, hole: &Hole, ranges: &(Range<usize>, Range<usize>)) -> Need {
    let sides = [(a, hole.a, &ranges.0), (b, hole.b, &ranges.1)];
    let sides = sides.iter().filter_map(|&(code, at, range)| Some((code, at?, range)));
    let of = |need: fn(&Code<'_>, usize, &Range<usize>) -> Need| {
        sides.clone().map(|(code, at, range)| need(code, at, range)).max().unwrap_or(Need::Impossible)
    };
    match hole.what {
        What::Value => {
            // The code after a test may rely on what it says about a type.
            let narrows = |code: &Code<'_>, at, _: &Range<usize>| {
                let is_union = |node: usize| code.local_at(node).is_some_and(|local| local.is_union);
                // `event.kind === "click"` tells which event it is.
                let has_kind = |node: usize| {
                    let is_object = |local: &Local| !local.nullable && local.kinds.contains("object");
                    code.kind(node) == CodeKind::Member
                        && is_union(node + 1)
                        && code.local_at(node + 1).is_some_and(is_object)
                };
                let is_narrowing = code.is_test(at) && code.subtree(at).any(is_union)
                    || code.test_around(at).is_some_and(|test| code.subtree(test).any(has_kind));
                if is_narrowing { Need::Impossible } else { Need::Value }
            };
            of(value).max(of(narrows))
        }
        What::Callee => {
            let method = |code: &Code<'_>, at, _: &Range<usize>| {
                if code.kind(at) == CodeKind::Member { Need::Function } else { Need::Key }
            };
            of(value).max(of(method))
        }
        What::Member => match of(value) {
            // `user.first = name` needs to know which property to set.
            Need::Value if !sides.clone().any(|(code, at, _)| code.is_assigned(at)) => Need::Value,
            _ => Need::Key,
        },
        What::Part => of(value).max(Need::Part),
        What::Operator => Need::Function,
        What::Type => Need::Type,
        What::Step => {
            let leaves = |code: &Code<'_>, at, _: &Range<usize>| {
                if code.has(code.subtree(at), CodeKind::Yield) { Need::Impossible } else { Need::Step }
            };
            of(leaves)
        }
        What::Pattern => Need::Impossible,
    }
}

/// What it takes to pass the expression at `at` to the code in `range` around it.
fn value(code: &Code<'_>, at: usize, range: &Range<usize>) -> Need {
    let nodes = code.subtree(at);
    let is_inner = |local: u64| {
        let binds = |node: usize| code.kind(node) == CodeKind::Binding && code.node(node).label == local;
        range.clone().any(|node| !nodes.contains(&node) && binds(node))
    };
    if code.is_translation(at) {
        return Need::Key;
    }
    // A check of a value has to name it.
    let is_checked = |member: usize| {
        let root = code.subtree(member).find(|&node| code.kind(node) == CodeKind::Local);
        let names = |node: usize, root: usize| {
            code.kind(node) == CodeKind::Local && code.node(node).label == code.node(root).label
        };
        root.is_none_or(|root| range.clone().take_while(|&node| node < at).any(|node| names(node, root)))
    };
    // `if (enabled) return user!.name` only claims that there is a user.
    let top = code.parent(range.start);
    let is_claimed = |member: usize| code.text(member).contains("!.") && code.is_conditional(member, top);
    // `typeof value === kind` no longer tells which type the value has.
    let above = code.parent(at);
    let is_typeof = |&part: &usize| part != at && code.text(part).starts_with("typeof ");
    let mut need = if code.kind(above) == CodeKind::Operator && code.kids(above).iter().any(is_typeof) {
        Need::Function
    } else {
        Need::Value
    };
    for node in nodes.clone() {
        let runs_now = !code.is_deferred(node, at);
        need = need.max(match code.kind(node) {
            CodeKind::Yield => Need::Impossible,
            CodeKind::Local if is_inner(code.node(node).label) => Need::Function,
            // The function around may change it after the call.
            CodeKind::Captured | CodeKind::State => Need::Function,
            CodeKind::Member if matches!(code.property(node), "length" | "size") && code.acts_before(at) => {
                Need::Function
            }
            // `state.user.name` may only be there after a check that the shared code makes.
            CodeKind::Member if runs_now && code.may_be_missing(node + 1) && (is_checked(node) || is_claimed(node)) => {
                Need::Function
            }
            CodeKind::Call if code.is_translation(node) => Need::Key,
            // Its effects belong where they are.
            CodeKind::Call | CodeKind::Assign | CodeKind::Await if runs_now => Need::Function,
            _ => Need::Value,
        });
    }
    need
}
