//! Statements that several functions share.

use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::code::CodeKind;

use super::params::{Need, Param, cost, joined, params};
use super::seeds::{At, alike, lists, seeds};
use super::tree::{Code, MIN_SHARED_BY_MANY};
use super::unify::Unifier;
use super::{Codes, Family, Place, Repeat, are_versions, near_pairs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Statements,
    /// An element of JSX.
    Element,
    Expression,
}

/// The same statements, or the same expression, in several places.
pub(crate) struct Block<'t, 'a> {
    pub(crate) first: Place<'t, 'a>,
    /// The other places, with what each has where the first has something else.
    pub(crate) others: Vec<(Place<'t, 'a>, Vec<Param>)>,
    /// What the shared function would take for what differs.
    pub(crate) params: Vec<Param>,
    /// How many statements there are.
    pub(crate) length: usize,
    pub(crate) form: Form,
}

impl<'t, 'a> Block<'t, 'a> {
    pub(crate) fn places(&self) -> impl DoubleEndedIterator<Item = &Place<'t, 'a>> {
        std::iter::once(&self.first).chain(self.others.iter().map(|(place, _)| place))
    }

    /// What the code after the statements needs from the shared function, in the first place that needs the most.
    pub(crate) fn gives_back(&self) -> Vec<String> {
        self.places().map(gives_back).rev().max_by_key(Vec::len).unwrap_or_default()
    }
}

fn gives_back(place: &Place<'_, '_>) -> Vec<String> {
    let code = place.code;
    let Some(outcome) = outcome(place) else {
        return Vec::new();
    };
    let name = |&local: &u64| {
        let names =
            |&at: &usize| matches!(code.kind(at), CodeKind::Binding | CodeKind::Local) && code.node(at).label == local;
        let name = code.text(place.nodes.clone().find(names)?);
        Some(if place.binds(local) { format!("`{name}`") } else { format!("the new `{name}`") })
    };
    let mut values: Vec<String> = outcome.outputs.iter().filter_map(name).collect();
    let block = code.parent(place.nodes.start);
    let is_value = |at: usize| code.kind(at) == CodeKind::Return && code.size(at) > 1 && !code.is_deferred(at, block);
    match (place.nodes.clone().any(is_value), outcome.may_return) {
        (true, true) => values.push("what to return, if anything".to_owned()),
        (true, false) => values.push("what to return".to_owned()),
        (false, true) => values.push("whether to return".to_owned()),
        (false, false) => {}
    }
    values
}

/// Too little code for a function of its own, unless it takes little to share it.
const MIN_SHARED: usize = 40;
const LEAST_LOGIC: usize = 3;
/// The least for a pair that has more logic. Each point of cost asks for more code.
const MIN_LOGIC: usize = 5;
const MIN_SHARED_DENSE: usize = 26;
const MORE_PER_COST: usize = 3;
/// Two elements of JSX with less are easier to read where they are.
const MIN_SHARED_JSX: usize = 62;
/// The same for more than two, and for other expressions.
const MIN_SHARED_IN_PLACE: usize = 28;
/// Two expressions with less are often the same formula by chance.
const MIN_SHARED_VALUE: usize = 32;
/// What a pair with several differences decides and computes itself, unless it is this long.
const MIN_DECISIONS: usize = 2;
const LONG: usize = 60;
/// So many places that are too small to share are a habit or rows of data. Comparing each with every other takes long.
const TABLE: usize = 24;
const PER_COST: usize = 9;
/// What the shared function may take: the locals it reads and what differs.
const MAX_INPUTS: usize = 5;
/// A large block may take one more for so many nodes.
const PER_INPUT: usize = 20;
const MORE_INPUTS: usize = 3;
/// What it may give back: more than one value takes an object to return and to take apart.
const MAX_OUTPUTS: usize = 3;
const PER_OUTPUT: usize = 14;
const PER_RETURN: usize = 5;
/// Longer runs are only tried as a whole.
const LONGEST: usize = 16;

/// The same `length` statements from two positions on.
struct Run<'l, 't, 'a> {
    a: At<'l, 't, 'a>,
    b: At<'l, 't, 'a>,
    length: usize,
    size: usize,
}

pub(super) fn find<'t, 'a>(
    codes: &'t Codes<'a>,
    families: &[Family<'t, 'a>],
    calls: &[Repeat<'t, 'a>],
) -> Vec<Block<'t, 'a>> {
    let lists = lists(codes);
    let seeds = seeds(&lists);
    let mut members: BTreeMap<&str, Vec<(&Code<'_>, usize)>> = BTreeMap::new();
    for (number, family) in families.iter().enumerate() {
        for member in family.members() {
            members.entry(member.file()).or_default().push((member, number));
        }
    }
    // Two functions of a family, or what is inside of them.
    let is_known = |a: &Code<'_>, b: &Code<'_>| {
        let around = |code: &Code<'_>| {
            let all = members.get(code.file()).into_iter().flatten();
            all.copied().filter(|&(member, _)| member == code || member.holds(code)).collect::<Vec<_>>()
        };
        let (left, right) = (around(a), around(b));
        left.iter().any(|&(x, family)| right.iter().any(|&(y, other)| family == other && x != y))
    };

    let mut runs = Vec::new();
    let mut seen = BTreeSet::new();
    let same = seeds.values().flat_map(|places| near_pairs(places)).map(|(&a, &b)| (a, b));
    for (a, b) in same.chain(alike(&lists)).filter(|(a, b)| !is_known(a.code, b.code)) {
        let run = Run::around(a, b);
        if seen.insert((run.a, run.b, run.length)) {
            runs.extend(run.settle(codes));
        }
    }
    let mut partners: BTreeMap<At<'_, '_, '_>, BTreeSet<At<'_, '_, '_>>> = BTreeMap::new();
    for run in &runs {
        partners.entry(run.a).or_default().insert(run.b);
        partners.entry(run.b).or_default().insert(run.a);
    }
    runs.sort_by_key(|run| (std::cmp::Reverse(run.size), run.a, run.b));
    let mut taken: BTreeMap<&Code<'_>, Vec<Place<'_, '_>>> = BTreeMap::new();
    for (place, _) in calls.iter().flat_map(|repeat| &repeat.hosts) {
        taken.entry(place.code).or_default().push(place.clone());
    }
    let mut blocks: Vec<Block<'t, 'a>> = Vec::new();
    let mut tables = BTreeSet::new();
    for run in &runs {
        if tables.contains(&run.a) {
            continue;
        }
        let is_free = |place: &Place<'_, '_>| {
            taken.get(place.code).is_none_or(|places| !places.iter().any(|known| known.overlaps(place)))
        };
        let Some(first) = run.a.place(run.length).filter(&is_free) else {
            continue;
        };
        let form = form(&first);
        let mut block = Block { first, others: Vec::new(), params: Vec::new(), length: run.length, form };
        let mut shared = usize::MAX;
        let mut read = Vec::new();
        let mut starts_of = vec![run.a];
        let mut is_enough = false;
        let mut files = BTreeSet::from([run.a.code.file()]);
        // Every other place that starts like the first one.
        let shape = run.a.shape();
        let starts = seeds.range((shape, 0)..=(shape, u64::MAX)).flat_map(|(_, places)| places);
        let near = partners.get(&run.a).into_iter().flatten();
        for &other in std::iter::once(&run.b).chain(starts).chain(near).filter(|&&other| other != run.a) {
            let Some(place) = other.place(run.length).filter(&is_free) else {
                continue;
            };
            if block.places().any(|known| known.overlaps(&place)) {
                continue;
            }
            if let Some(Match { shared: size, mut params, others }) = compare(codes, run.a, other, run.length) {
                let all = joined(&block.params, &params);
                // One more place with differences of its own must not spoil what the others share.
                let enough = shared.min(size) >= least(&block.first, form, block.others.len() + 2, &all);
                if is_worth_it(size, &all) && (enough || !is_enough) && codes.joins(&mut files, other.code) {
                    is_enough = enough;
                    block.params = all;
                    shared = shared.min(size);
                    read = joined(&read, &others);
                    params.extend(others);
                    block.others.push((place, params));
                    starts_of.push(other);
                }
            }
        }
        // Two functions that share one formula often share its mirror images, of the same shape.
        let formula = |block: &Block<'t, 'a>| {
            let codes: BTreeSet<_> = block.places().map(|place| place.code).collect();
            (codes, block.first.code.node(block.first.nodes.start).shape)
        };
        if form == Form::Expression {
            let own = formula(&block);
            if blocks.iter().any(|known| known.form == form && formula(known) == own) {
                continue;
            }
        }
        if is_enough {
            block.params.extend(read);
            for place in block.places() {
                taken.entry(place.code).or_default().push(place.clone());
            }
            blocks.push(block);
        } else if block.others.len() >= TABLE {
            tables.extend(starts_of);
        }
    }
    blocks
}

fn form(place: &Place<'_, '_>) -> Form {
    let (code, at) = (place.code, place.nodes.start);
    match code.kind(code.parent(at)) {
        _ if code.is_element(at) => Form::Element,
        CodeKind::Block => Form::Statements,
        _ => Form::Expression,
    }
}

/// How much code so many places have to share.
fn least(first: &Place<'_, '_>, form: Form, places: usize, params: &[Param]) -> usize {
    let (code, nodes) = (first.code, || first.nodes.clone());
    let (cost, logic) = (cost(params), code.logic(nodes()));
    let is_pair = places == 2;
    let more = MORE_PER_COST * cost;
    match form {
        Form::Element if is_pair => MIN_SHARED_JSX,
        Form::Expression if nodes().any(|at| code.is_element(at)) => MIN_SHARED_JSX,
        Form::Expression if is_pair => MIN_SHARED_VALUE + more,
        Form::Element | Form::Expression => MIN_SHARED_IN_PLACE + more,
        _ if !is_pair => MIN_SHARED_BY_MANY + more,
        // A few calls with other values in each place.
        Form::Statements if cost > 1 && code.decisions(nodes()) < MIN_DECISIONS => LONG,
        _ if logic >= MIN_LOGIC => MIN_SHARED_DENSE + more,
        Form::Statements => MIN_SHARED + more,
    }
}

fn is_worth_it(size: usize, params: &[Param]) -> bool {
    size >= MIN_SHARED_BY_MANY
        && size >= PER_COST * cost(params)
        && params.iter().all(|param| param.need < Need::Impossible)
}

impl<'l, 't, 'a> Run<'l, 't, 'a> {
    /// All the statements of the same shape around two.
    fn around(a: At<'l, 't, 'a>, b: At<'l, 't, 'a>) -> Self {
        let mut shared = Unifier::new(a.code, b.code);
        let mut same =
            |&(x, y): &(&usize, &usize)| a.code.node(*x).shape == b.code.node(*y).shape || shared.are_alike(*x, *y);
        let (before_a, on_a) = a.list.split_at(a.position.min(a.list.len()));
        let (before_b, on_b) = b.list.split_at(b.position.min(b.list.len()));
        let back = before_a.iter().rev().zip(before_b.iter().rev()).take_while(&mut same).count();
        let mut length = back + on_a.iter().zip(on_b).take_while(&mut same).count();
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
                if let Some(Match { shared, params, .. }) = compare(codes, a, b, length)
                    && is_worth_it(shared, &params)
                    && best.as_ref().is_none_or(|best| best.size < worth(shared, &params))
                {
                    best = Some(Self { a, b, length, size: worth(shared, &params) });
                }
            }
        }
        best
    }
}

/// What is left of the shared code after what it takes to share it.
fn worth(size: usize, params: &[Param]) -> usize {
    size.saturating_sub(cost(params))
}

/// What two runs have in common.
struct Match {
    shared: usize,
    params: Vec<Param>,
    /// What a call passes besides, which differs too.
    others: Vec<Param>,
}

/// The variables that two places of one function read in place of each other. Those of two functions always are others,
/// which has to be said when one is inside the other: a function between them would see the outer ones.
fn others(a: &Place<'_, '_>, b: &Place<'_, '_>, inputs: &[(u64, u64)], params: &[Param]) -> Vec<Param> {
    let is_nested = a.code.holds(b.code) || b.code.holds(a.code);
    let apart = inputs.iter().filter(|(x, y)| is_nested || a.code == b.code && x != y);
    apart
        .filter_map(|&(x, y)| Param::local(a, x, b, y))
        .filter(|own| !params.iter().any(|param| param.a == own.a && param.b == own.b))
        .collect()
}

/// How much two runs share and what differs, if a function could hold either.
fn compare(codes: &Codes<'_>, a: At<'_, '_, '_>, b: At<'_, '_, '_>, length: usize) -> Option<Match> {
    let (place_a, place_b) = (a.place(length)?, b.place(length)?);
    // Whole functions are compared as such, with their signatures. Guards that prove different types have the same
    // checks, and versions the same steps, on purpose.
    let part = |place: &Place<'_, '_>| (place.nodes.len() + 1) * 4 / place.code.size(place.code.block()).max(1);
    let are_guards = a.code.is_guard() && b.code.is_guard();
    let both = part(&place_a).min(part(&place_b));
    if both >= 4 || both == 3 && are_guards || are_versions(&a.code.body.key.name, &b.code.body.key.name) {
        return None;
    }
    // What `save(user);` gives is not used, unlike that of `return save(user);`.
    if form(&place_a) != form(&place_b) {
        return None;
    }
    let uses_this = a.code.has(place_a.nodes.clone(), CodeKind::This);
    let logic = a.code.logic(place_a.nodes.clone());
    if logic < LEAST_LOGIC
        || !codes.may_share(a.code.file(), b.code.file())
        || uses_this && codes.class(a.code).is_none_or(|class| codes.class(b.code) != Some(class))
    {
        return None;
    }
    let (outcome_a, outcome_b) = (outcome(&place_a)?, outcome(&place_b)?);
    let (outputs_a, outputs_b) = (outcome_a.outputs, outcome_b.outputs);
    let may_return = outcome_a.may_return || outcome_b.may_return;
    let mut shared = Unifier::new(a.code, b.code).parts();
    for (&x, &y) in a.items(length)?.iter().zip(b.items(length)?) {
        shared.unify(x, y);
    }
    if shared.size < MIN_SHARED_BY_MANY || shared.size * 4 < place_a.nodes.len().max(place_b.nodes.len()) * 3 {
        return None;
    }
    // A place can ignore what it has no use for.
    let turned = shared.locals().filter(|(_, other)| outputs_b.contains(other)).map(|(own, _)| own);
    let outputs = outputs_a.iter().copied().chain(turned).collect::<BTreeSet<_>>().len();
    let inputs: Vec<(u64, u64)> = shared.locals().filter(|&(local, _)| !place_a.binds(local)).collect();
    let params = params(a.code, b.code, &shared, &(place_a.nodes.clone(), place_b.nodes.clone()));
    // What to return comes back in a value that also says whether to.
    let extra = PER_OUTPUT * outputs.saturating_sub(1) + usize::from(may_return) * PER_RETURN;
    let most_inputs = MAX_INPUTS + (shared.size / PER_INPUT).min(MORE_INPUTS);
    (outputs <= MAX_OUTPUTS && inputs.len() + params.len() <= most_inputs && shared.size >= extra).then(|| Match {
        shared: shared.size - extra,
        others: others(&place_a, &place_b, &inputs, &params),
        params,
    })
}

/// What a function with the statements would give back.
struct Outcome {
    /// The locals that the code after them uses.
    outputs: BTreeSet<u64>,
    /// They may end the function around them, and the ones after them run when they do not.
    may_return: bool,
}

/// `None` when no function can hold the statements.
fn outcome(place: &Place<'_, '_>) -> Option<Outcome> {
    let code = place.code;
    let nodes = || place.nodes.clone();
    let block = code.parent(place.nodes.start);
    if code.has(nodes(), CodeKind::Yield) || code.reads_arguments(nodes()) {
        return None;
    }
    if form(place) != Form::Statements {
        // A shared function gives back the value only.
        let is_whole = code.written(nodes()).into_iter().all(|local| place.binds(local)) && !place.narrows();
        let is_plain = !nodes().any(|at| matches!(code.kind(at), CodeKind::Function | CodeKind::Assign));
        if is_plain || !is_whole {
            return is_whole.then(|| Outcome { outputs: BTreeSet::new(), may_return: false });
        }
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
    // Nothing runs after the statements: the function ends with them, or they always return.
    let is_last = place.nodes.end == code.end(block) && code.kind(code.parent(block)) == CodeKind::Function;
    let is_end = is_last || code.always_leaves(place.last);
    let may_return = !is_end && code.returns(nodes(), block);
    // The caller would not see the new value of its own variable, and a callback in the shared function would not see
    // the values that the caller gives it later.
    let written = code.written(0..code.len());
    let is_stale = |node: usize| {
        let local = code.node(node).label;
        let changes = written.contains(&local) && !place.binds(local);
        code.kind(node) == CodeKind::Local && changes && code.is_deferred(node, block)
    };
    if nodes().any(|at| code.kind(at) == CodeKind::Captured && code.is_target(at)) || nodes().any(is_stale) {
        return None;
    }
    let mut outputs = place.outputs()?;
    let written = || code.written(nodes()).into_iter().filter(|&local| !place.binds(local));
    // When the shared function throws, a handler around the call would read the old value.
    let above = std::iter::successors(Some(block), |&at| (at > 0).then(|| code.parent(at)));
    let handlers = above
        .filter(|&at| code.kind(at) == CodeKind::Statement && code.text(at).starts_with("try"))
        .flat_map(|at| code.end(at + 1)..code.end(at));
    if handlers.into_iter().any(|at| written().any(|local| code.names(at, local))) {
        return None;
    }
    // `query = filter(query, name)`: one variable of the caller can get a new value, if nothing else comes back.
    // One that nobody reads later is a local of the shared function.
    let is_read = |local: u64| {
        code.runs_again(place.nodes.start) || (place.nodes.end..code.len()).any(|at| code.names(at, local))
    };
    let outside: BTreeSet<u64> = written().filter(|&local| !is_end && is_read(local)).collect();
    if !outside.is_empty() {
        // A callback that was there before may read it while the shared function runs.
        let is_shared =
            |at: usize| code.is_deferred(at, code.block()) && outside.iter().any(|&local| code.names(at, local));
        if outside.len() > 1 || !outputs.is_empty() || (code.block()..place.nodes.start).any(is_shared) {
            return None;
        }
        outputs.extend(outside);
    }
    if may_return && !outputs.is_empty() { None } else { Some(Outcome { outputs, may_return }) }
}
