//! What two pieces of code share, and the places where they differ.

use std::collections::BTreeMap;

use tsuka_semantic::code::{CodeKind, ITSELF};

use super::tree::Code;

/// Longer lists of statements are data.
/// Two functions that need more are too large to line up.
const MOST_ESTIMATES: usize = 1_000_000;
const LONGEST_LIST: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum What {
    /// Two expressions.
    Value,
    /// The function that is called.
    Callee,
    Operator,
    /// The property that is read.
    Member,
    Type,
    /// A statement that only one has, or two that have nothing in common.
    Step,
    /// Something that no parameter can stand for, such as a pattern.
    Pattern,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Hole {
    pub(crate) what: What,
    pub(crate) a: Option<usize>,
    pub(crate) b: Option<usize>,
}

pub(crate) struct Unifier<'t, 'a> {
    a: &'t Code<'a>,
    b: &'t Code<'a>,
    /// Which local of the other stands for each local, in the order they were paired.
    locals: Vec<(u64, u64)>,
    /// What the other has for each parameter of `a`, when `a` is a function that `b` could call.
    arguments: Option<BTreeMap<u64, usize>>,
    /// The nodes that both have.
    pub(crate) size: usize,
    pub(crate) holes: Vec<Hole>,
    /// The two are parts of functions, not whole ones.
    is_part: bool,
    /// A property of the same name belongs to another type.
    pub(crate) other_types: bool,
    estimates: BTreeMap<(usize, usize), usize>,
}

impl<'t, 'a> Unifier<'t, 'a> {
    pub(crate) fn new(a: &'t Code<'a>, b: &'t Code<'a>) -> Self {
        Self {
            a,
            b,
            locals: Vec::new(),
            arguments: None,
            size: 0,
            holes: Vec::new(),
            other_types: false,
            is_part: false,
            estimates: BTreeMap::new(),
        }
    }

    /// Compares two functions as a whole. A parameter goes with the one that is used in its place.
    pub(crate) fn functions(mut self) -> Self {
        self.unify(self.a.block(), self.b.block());
        self.signatures();
        self
    }

    /// Like `functions`, but the parameters go together in their order: `gap(a, b)` that returns `b - a` in one and
    /// `a - b` in the other differs there, and not wherever else the parameters are.
    pub(crate) fn functions_in_order(mut self) -> Self {
        let names = |code: &Code<'_>| -> Vec<u64> {
            let is_named = |&at: &usize| code.kind(at) == CodeKind::Other && code.kind(at + 1) == CodeKind::Binding;
            let parts = code.kids(0).into_iter().filter(is_named);
            parts.map(|at| code.node(at + 1).label).collect()
        };
        self.locals = names(self.a).into_iter().zip(names(self.b)).collect();
        self.functions()
    }

    /// What the signatures say about the parameters that go together, and the type that a guard proves.
    fn signatures(&mut self) {
        let (a, b, size) = (self.a, self.b, self.size);
        // The types may bring in type parameters, with constraints of their own.
        let mut next = 0;
        while let Some(&(x, y)) = self.locals.get(next) {
            next += 1;
            let (Some(x), Some(y)) = (a.parameter(x), b.parameter(y)) else {
                continue;
            };
            if let (Some(x), Some(y)) = (x.ty, y.ty) {
                self.unify(x, y);
            }
            // `{ width }` and `{ height }`.
            if a.kind(x.part) == CodeKind::Field
                && b.kind(y.part) == CodeKind::Field
                && a.node(x.part).label != b.node(y.part).label
            {
                self.holes.push(Hole { what: What::Value, a: Some(x.part), b: Some(y.part) });
            }
            if x.is_rest != y.is_rest {
                self.holes.push(Hole { what: What::Type, a: Some(x.part), b: Some(y.part) });
            }
            match (x.default, y.default) {
                (Some(x), Some(y)) => self.unify(x, y),
                (None, None) => {}
                (a, b) => self.holes.push(Hole { what: What::Value, a, b }),
            }
        }
        let guard = |code: &Code<'_>| {
            code.kids(0)
                .into_iter()
                .find(|&at| code.kind(at) == CodeKind::Type && code.kind(at + 1) != CodeKind::Binding)
        };
        // A guard for a type parameter would claim more than it checks.
        if let (Some(x), Some(y)) = (guard(a), guard(b))
            && !same_code(a, x, b, y)
        {
            self.holes.push(Hole { what: What::Pattern, a: Some(x), b: Some(y) });
        }
        self.size = size;
    }

    /// Compares parts of two functions.
    pub(crate) fn parts(mut self) -> Self {
        self.is_part = true;
        self
    }

    pub(crate) fn locals(&self) -> &[(u64, u64)] {
        &self.locals
    }

    /// Lets each parameter of `a` stand for whatever `b` has in its place.
    pub(crate) fn calling(mut self) -> Self {
        self.arguments = Some(BTreeMap::new());
        self
    }

    /// What `b` would pass for each parameter of `a`, if a call of `a` can replace the code.
    pub(crate) fn into_arguments(self) -> Option<BTreeMap<u64, usize>> {
        self.arguments.filter(|_| self.holes.is_empty() && !self.other_types)
    }

    pub(crate) fn unify(&mut self, x: usize, y: usize) {
        // A call can only replace the same code.
        if self.arguments.is_some() && !self.holes.is_empty() {
            return;
        }
        let (a, b) = (self.a, self.b);
        let (left, right) = (a.node(x), b.node(y));
        if left.kind == CodeKind::Local
            && let Some(arguments) = &self.arguments
            && a.is_param(left.label)
        {
            match arguments.get(&left.label) {
                Some(&known) if !same_code(b, known, b, y) => self.hole(What::Value, x, y),
                Some(_) => {}
                None => {
                    if let Some(arguments) = &mut self.arguments {
                        arguments.insert(left.label, y);
                    }
                }
            }
            return;
        }
        // `value as Type` runs like `value`.
        if left.kind == CodeKind::Cast && right.kind != CodeKind::Cast {
            self.other_types = true;
            return self.unify(a.value_in(x), y);
        }
        if right.kind == CodeKind::Cast && left.kind != CodeKind::Cast {
            self.other_types = true;
            return self.unify(x, b.value_in(y));
        }
        // In a function of its own, `walk(node)` no longer calls the function around it.
        if self.is_part && left.label & !1 == ITSELF && matches!(left.kind, CodeKind::Outer | CodeKind::Member) {
            self.hole(What::Value, x, y);
            return;
        }
        if left.kind != right.kind {
            let what = if is_step(left.kind) || is_step(right.kind) { What::Step } else { What::Value };
            self.hole(what, x, y);
            return;
        }
        match left.kind {
            CodeKind::Local | CodeKind::Binding => {
                if self.pair(left.label, right.label) {
                    self.size += 1;
                } else {
                    self.hole(What::Value, x, y);
                }
            }
            CodeKind::Block => self.lists(x, y),
            CodeKind::Type => {
                let before = self.state();
                self.nodes(x, y);
                if self.holes.len() > before.holes {
                    self.restore(before);
                    self.hole(What::Type, x, y);
                }
            }
            _ => self.nodes(x, y),
        }
    }

    fn nodes(&mut self, x: usize, y: usize) {
        let (a, b) = (self.a, self.b);
        let (left, right) = (a.node(x), b.node(y));
        let (kids_a, kids_b) = (a.kids(x), b.kids(y));
        let before = self.state();
        if left.label != right.label {
            if left.kind == CodeKind::Member && (left.label ^ right.label) & 1 != 0 {
                self.hole(What::Operator, x, y);
            }
            match left.kind {
                // `user.name` and `order.name`: the same code for two types.
                CodeKind::Member if left.label & !1 == right.label & !1 => {}
                CodeKind::Member if a.property(x) == b.property(y) => self.other_types = true,
                CodeKind::Member => self.hole(What::Member, x, y),
                CodeKind::Operator | CodeKind::Assign if kids_a.len() == kids_b.len() => {
                    self.hole(What::Operator, x, y);
                }
                kind => {
                    self.hole(if is_step(kind) { What::Step } else { What::Value }, x, y);
                    return;
                }
            }
        } else {
            self.size += 1;
        }
        let same_length = kids_a.len() == kids_b.len();
        // An `if` with an `else` that the other lacks.
        if !same_length && left.kind != CodeKind::Statement {
            self.restore(before);
            self.hole(if is_step(left.kind) { What::Step } else { What::Value }, x, y);
            return;
        }
        for (&kid_a, &kid_b) in kids_a.iter().zip(&kids_b) {
            self.unify(kid_a, kid_b);
        }
        for &kid in kids_a.iter().skip(kids_b.len()) {
            self.holes.push(Hole { what: What::Step, a: Some(kid), b: None });
        }
        for &kid in kids_b.iter().skip(kids_a.len()) {
            self.holes.push(Hole { what: What::Step, a: None, b: Some(kid) });
        }
        // An expression with little in common is one difference, not several, and nothing can stand for a lone property
        // of an object.
        let holes = self.holes.get(before.holes..).unwrap_or_default();
        let is_part = |kind: CodeKind| matches!(kind, CodeKind::Field | CodeKind::Other);
        let lone = holes.iter().any(|hole| hole.a.is_some_and(|at| hole.what == What::Value && is_part(a.kind(at))));
        // Neither can anything stand for a part of a text that has to be a literal.
        let is_whole = !holes.is_empty() && (a.is_translation(x) || a.is_tagged(x));
        if !is_step(left.kind) && (lone || is_whole || holes.len() > 1 && self.size - before.size < 3 * holes.len()) {
            self.restore(before);
            self.hole(What::Value, x, y);
        }
    }

    /// Lines up two lists of statements.
    fn lists(&mut self, x: usize, y: usize) {
        self.size += 1;
        let (mut own, mut others) = (Vec::new(), Vec::new());
        for step in self.align(&self.a.kids(x), &self.b.kids(y)) {
            match step {
                (Some(a), Some(b)) => {
                    self.steps(&mut own, &mut others);
                    self.unify(a, b);
                }
                (a, b) => {
                    own.extend(a);
                    others.extend(b);
                }
            }
        }
        self.steps(&mut own, &mut others);
    }

    /// Statements between two that go together: each two that stand in the same place are one difference.
    fn steps(&mut self, a: &mut Vec<usize>, b: &mut Vec<usize>) {
        let (mut own, mut others) = (a.drain(..), b.drain(..));
        loop {
            let hole = Hole { what: What::Step, a: own.next(), b: others.next() };
            if hole.a.is_none() && hole.b.is_none() {
                return;
            }
            self.holes.push(hole);
        }
    }

    /// The items of both lists in order: together where that gives the most code in common, else alone.
    fn align(&mut self, a: &[usize], b: &[usize]) -> Vec<(Option<usize>, Option<usize>)> {
        let mut steps = Vec::new();
        let (mut left_a, mut left_b) = (a, b);
        // For each pair of tails, how much they share, from the shortest tails of `a` up.
        let mut rows = vec![vec![0; b.len() + 1]];
        for &x in a.iter().rev().filter(|_| a.len().max(b.len()) <= LONGEST_LIST) {
            let below = rows.last().cloned().unwrap_or_default();
            let mut row = vec![0];
            for ((&y, down), diagonal) in b.iter().rev().zip(below.iter().skip(1)).zip(&below) {
                let with = match self.estimate(x, y) {
                    0 => 0,
                    shared => shared + diagonal,
                };
                row.push(with.max(*down).max(row.last().copied().unwrap_or(0)));
            }
            rows.push(row);
        }
        let shared = |a: usize, b: usize| rows.get(a).and_then(|row| row.get(b)).copied().unwrap_or(0);
        while let (Some((&x, rest_a)), Some((&y, rest_b))) = (left_a.split_first(), left_b.split_first()) {
            let best = shared(left_a.len(), left_b.len());
            let both = self.estimate(x, y);
            if both > 0 && best == both + shared(rest_a.len(), rest_b.len()) {
                steps.push((Some(x), Some(y)));
                (left_a, left_b) = (rest_a, rest_b);
            } else if best == shared(rest_a.len(), left_b.len()) {
                steps.push((Some(x), None));
                left_a = rest_a;
            } else {
                steps.push((None, Some(y)));
                left_b = rest_b;
            }
        }
        steps.extend(left_a.iter().map(|&x| (Some(x), None)));
        steps.extend(left_b.iter().map(|&y| (None, Some(y))));
        steps
    }

    /// About how many nodes two pieces of code share. Zero when they have less than half in common.
    fn estimate(&mut self, x: usize, y: usize) -> usize {
        let (a, b) = (self.a, self.b);
        if a.node(x).shape == b.node(y).shape {
            return a.size(x);
        }
        let (small, large) = (a.size(x).min(b.size(y)), a.size(x).max(b.size(y)));
        if a.kind(x) != b.kind(y) || small * 2 < large || self.estimates.len() > MOST_ESTIMATES {
            return 0;
        }
        if let Some(&known) = self.estimates.get(&(x, y)) {
            return known;
        }
        let (kids_a, kids_b) = (a.kids(x), b.kids(y));
        let shared = 1 + if a.kind(x) == CodeKind::Block {
            let steps = self.align(&kids_a, &kids_b);
            steps.into_iter().filter_map(|(i, j)| Some(self.estimate(i?, j?))).sum()
        } else {
            kids_a.iter().zip(&kids_b).map(|(&i, &j)| self.estimate(i, j)).sum::<usize>()
        };
        let shared = if shared * 2 >= large { shared } else { 0 };
        self.estimates.insert((x, y), shared);
        shared
    }

    /// Whether the two locals stand for each other, from now on if neither is taken.
    fn pair(&mut self, x: u64, y: u64) -> bool {
        match self.locals.iter().find(|&&(a, b)| a == x || b == y) {
            Some(&known) => known == (x, y),
            None => {
                self.locals.push((x, y));
                true
            }
        }
    }

    fn hole(&mut self, what: What, x: usize, y: usize) {
        let what = match what {
            What::Value if binds(self.a, x) || binds(self.b, y) => What::Pattern,
            // A parameter would get the new value, not the caller's variable.
            What::Value if self.a.is_target(x) || self.b.is_target(y) => What::Pattern,
            What::Value | What::Member if self.a.is_callee(x) && self.b.is_callee(y) => What::Callee,
            what => what,
        };
        self.holes.push(Hole { what, a: Some(x), b: Some(y) });
    }

    fn state(&self) -> State {
        State { size: self.size, holes: self.holes.len(), locals: self.locals.len(), other_types: self.other_types }
    }

    fn restore(&mut self, state: State) {
        self.size = state.size;
        self.holes.truncate(state.holes);
        self.locals.truncate(state.locals);
        self.other_types = state.other_types;
    }
}

/// How far a comparison has come, to take back a part of it.
#[derive(Clone, Copy)]
struct State {
    size: usize,
    holes: usize,
    locals: usize,
    other_types: bool,
}

fn is_step(kind: CodeKind) -> bool {
    matches!(kind, CodeKind::Statement | CodeKind::Return | CodeKind::Jump | CodeKind::Let | CodeKind::Block)
}

/// Whether the code at `at` declares a local that code around it may use.
fn binds(code: &Code<'_>, at: usize) -> bool {
    code.subtree(at).any(|node| code.kind(node) == CodeKind::Binding && !code.is_deferred(node, at))
}

/// Whether two subtrees are the same code, with the locals of each by their numbers.
pub(super) fn same_code(a: &Code<'_>, x: usize, b: &Code<'_>, y: usize) -> bool {
    let nodes = |code: &Code<'_>, at| -> Vec<_> {
        code.subtree(at).map(|node| (code.kind(node), code.node(node).label, code.size(node))).collect()
    };
    nodes(a, x) == nodes(b, y)
}
