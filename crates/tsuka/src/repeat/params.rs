//! What a shared function would have to take for the places where two copies differ.

use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::CodeKind;

use super::tree::Code;
use super::unify::{Hole, Unifier, What};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Need {
    /// A value that the caller has.
    Value,
    /// The name of a property.
    Key,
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
            Need::Key | Need::Type => 2,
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
}

pub(crate) fn cost(params: &[Param]) -> usize {
    params.iter().map(|param| param.need.cost()).sum()
}

/// More values than this call for a class that holds them.
const MAX_MEMBERS: usize = 2;

/// What code outside the class would take for the members that a method uses through `this`.
pub(crate) fn own_members(code: &Code<'_>) -> Vec<Param> {
    let mut members = BTreeSet::new();
    let mut needs_object = false;
    for at in code.subtree(0).filter(|&at| code.kind(at) == CodeKind::This) {
        let member = code.parent(at);
        let above = code.parent(member);
        needs_object |=
            code.kind(member) != CodeKind::Member || code.kind(above) == CodeKind::Assign && above + 1 == member;
        members.insert(if code.kind(member) == CodeKind::Member { code.text(member) } else { "this" }.to_owned());
    }
    let calls_super = code.subtree(0).any(|at| code.kind(at) == CodeKind::This && code.text(at) == "super");
    let own = |need, text: String| Param { need, b: text.clone(), a: text };
    if calls_super {
        vec![own(Need::Impossible, "super".to_owned())]
    } else if needs_object || members.len() > MAX_MEMBERS {
        vec![own(Need::Base, members.into_iter().collect::<Vec<_>>().join("`, `"))]
    } else {
        // A method that is passed on its own loses its object.
        let is_called = |text: &String| code.subtree(0).any(|at| code.is_callee(at) && code.text(at) == text);
        let need = |text: &String| if is_called(text) { Need::Function } else { Need::Value };
        members.into_iter().map(|text| own(need(&text), text)).collect()
    }
}

/// `known` with the parameters that `more` needs too. Both are seen from the same first copy.
pub(crate) fn joined(known: &[Param], more: &[Param]) -> Vec<Param> {
    let mut all = known.to_vec();
    for param in more {
        let same = |known: &&mut Param| known.a == param.a && (!param.a.is_empty() || known.b == param.b);
        match all.iter_mut().find(same) {
            Some(known) => known.need = known.need.max(param.need),
            None => all.push(param.clone()),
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
            let text = at.map_or("", |at| code.text(at)).split_whitespace().collect::<Vec<_>>().join(" ");
            // A piece of a template comes with the marks around it.
            let piece = text.strip_prefix(['`', '}']).filter(|piece| piece.ends_with("${") || piece.ends_with('`'));
            match piece.map(|piece| piece.trim_end_matches("${").trim_end_matches('`')) {
                Some(piece) if !piece.contains("${") => format!("\"{piece}\""),
                _ => text,
            }
        };
        let param = Param { need: need(a, b, hole, ranges), a: text(a, hole.a), b: text(b, hole.b) };
        match params.iter_mut().find(|known| known.a == param.a && known.b == param.b) {
            Some(known) => known.need = known.need.max(param.need),
            None => params.push(param),
        }
    }
    if shared.other_types && !params.iter().any(|param| param.need == Need::Type) {
        params.push(Param { need: Need::Type, a: String::new(), b: String::new() });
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
                let nullable = |node: usize| code.local_at(node).is_some_and(|local| local.nullable);
                let is_narrowing = code.is_test(at) && code.subtree(at).any(nullable);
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
            Need::Value => Need::Value,
            _ => Need::Key,
        },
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
    let mut need = Need::Value;
    for node in nodes.clone() {
        let runs_now = !code.is_deferred(node, at);
        need = need.max(match code.kind(node) {
            CodeKind::Yield => Need::Impossible,
            CodeKind::Local if is_inner(code.node(node).label) => Need::Function,
            // The function around may change it after the call.
            CodeKind::Captured => Need::Function,
            // `state.user.name` may only be there after a check that the shared code makes.
            CodeKind::Member if runs_now && code.may_be_missing(node + 1) => Need::Function,
            CodeKind::Call if code.is_translation(node) => Need::Key,
            // Its effects belong where they are.
            CodeKind::Call | CodeKind::Assign | CodeKind::Await if runs_now => Need::Function,
            _ => Need::Value,
        });
    }
    need
}
