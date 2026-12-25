//! What two pieces of code share, and the places where they differ.

use std::collections::BTreeMap;

use tsuka_semantic::code::{CodeKind, ITSELF};

use super::tree::Code;

/// Longer lists of statements are data.
/// Two functions that need more are too large to line up.
const MOST_ESTIMATES: usize = 1_000_000;
const LONGEST_LIST: usize = 300;
/// An object with a property of its own has to share this much to be the same one.
const PER_PART: usize = 8;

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
    /// A property, an argument or a child element that only one has, or another one in its place.
    Part,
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

/// Stands for a local that the other code has no counterpart of.
const NOBODY: u64 = u64::MAX;

type Pairs = Vec<(Option<usize>, Option<usize>)>;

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

    /// The locals that stand for each other.
    pub(crate) fn locals(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.locals.iter().copied().filter(|&(x, y)| x != NOBODY && y != NOBODY)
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
        if left.label != right.label && !(left.kind == CodeKind::Function && self.are_async_twins(x, y)) {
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
        let pairs = match self.together(x, y) {
            Some(pairs) => pairs,
            // An `if` with an `else` that the other lacks.
            None if left.kind == CodeKind::Statement => side_by_side(&kids_a, &kids_b),
            None => {
                self.restore(before);
                self.hole(if is_step(left.kind) { What::Step } else { What::Value }, x, y);
                return;
            }
        };
        for pair in pairs {
            match pair {
                (Some(x), Some(y)) if left.kind != CodeKind::Build || self.go_together(x, y) => self.unify(x, y),
                (a, b) if left.kind == CodeKind::Statement => self.holes.push(Hole { what: What::Step, a, b }),
                (x, y) => self.part(x, y),
            }
        }
        // An expression with little in common is one difference, not several, and nothing can stand for a lone property
        // of an object.
        let holes = self.holes.get(before.holes..).unwrap_or_default();
        let is_part = |kind: CodeKind| matches!(kind, CodeKind::Field | CodeKind::Other);
        let lone = holes.iter().any(|hole| hole.a.is_some_and(|at| hole.what == What::Value && is_part(a.kind(at))));
        // A small object with other properties is another value.
        let parts = holes.iter().filter(|hole| hole.what == What::Part).count();
        let is_pattern = kids_a.iter().any(|&kid| binds(a, kid));
        let lone = lone || left.kind == CodeKind::Build && !is_pattern && self.size - before.size < PER_PART * parts;
        // Neither can anything stand for a part of a text that has to be a literal.
        let is_whole = !holes.is_empty() && (a.is_translation(x) || a.is_tagged(x));
        if !is_step(left.kind) && (lone || is_whole || holes.len() > 1 && self.size - before.size < 3 * holes.len()) {
            self.restore(before);
            self.hole(What::Value, x, y);
        }
    }

    /// Whether two callbacks differ only in an `async` that waits for nothing.
    fn are_async_twins(&self, x: usize, y: usize) -> bool {
        let (a, b) = (self.a, self.b);
        let plain = |code: &Code<'a>, at: usize| {
            let text = code.text(at);
            let rest = text.strip_prefix("async").map_or(text, str::trim_start);
            (text.len() != rest.len(), rest.starts_with("function"), rest.starts_with("function*"))
        };
        let waits = |code: &Code<'_>, at: usize| {
            code.subtree(at).any(|node| code.kind(node) == CodeKind::Await && !code.is_deferred(node, at + 1))
        };
        let (left, right) = (plain(a, x), plain(b, y));
        // A call keeps whether an error is thrown or rejects.
        self.arguments.is_none()
            && x > 0
            && y > 0
            && left.0 != right.0
            && left.1 == right.1
            && left.2 == right.2
            && !waits(a, x)
            && !waits(b, y)
    }

    /// The parts of two nodes of the same kind that go together. `None` when they have different numbers of them and
    /// nothing tells which belong to each other.
    fn together(&mut self, x: usize, y: usize) -> Option<Pairs> {
        let (a, b) = (self.a, self.b);
        let (mut kids_a, mut kids_b) = (a.kids(x), b.kids(y));
        match a.kind(x) {
            // The tag with its attributes, then the children.
            CodeKind::Build
                if a.is_element(x)
                    && b.is_element(y)
                    && let (Some((&first, rest)), Some((&second, others))) =
                        (kids_a.split_first(), kids_b.split_first())
                    && a.kind(first) == CodeKind::Other
                    && b.kind(second) == CodeKind::Other =>
            {
                let mut pairs = vec![(Some(first), Some(second))];
                pairs.extend(in_place(self.align(rest, others)));
                return Some(pairs);
            }
            // A call that replaces an object has to run its values in their order.
            CodeKind::Build
                if self.arguments.is_none()
                    && let Some(pairs) = fields(a, &kids_a, b, &kids_b) =>
            {
                return Some(pairs);
            }
            // Which type a parameter or a variable has makes no difference to what the code does.
            CodeKind::Other | CodeKind::Let | CodeKind::Call if kids_a.len() != kids_b.len() => {
                let is_type = |code: &Code<'_>, kids: &[usize]| kids.iter().any(|&at| code.kind(at) == CodeKind::Type);
                if is_type(a, &kids_a) != is_type(b, &kids_b) {
                    kids_a.retain(|&at| a.kind(at) != CodeKind::Type);
                    kids_b.retain(|&at| b.kind(at) != CodeKind::Type);
                    self.other_types |= a.kind(x) == CodeKind::Call;
                }
                // `load(id)` and `load(id, true)`.
                let is_same_callee = a.node(x + 1).label == b.node(y + 1).label && a.kind(x + 1) == b.kind(y + 1);
                if a.kind(x) == CodeKind::Call && is_same_callee && kids_a.len().min(kids_b.len()) > 1 {
                    return Some(side_by_side(&kids_a, &kids_b));
                }
            }
            _ => {}
        }
        (kids_a.len() == kids_b.len()).then(|| kids_a.into_iter().map(Some).zip(kids_b.into_iter().map(Some)).collect())
    }

    /// Whether two parts of an object or an element can be one: fields need the same name.
    fn go_together(&self, x: usize, y: usize) -> bool {
        let (left, right) = (self.a.node(x), self.b.node(y));
        !(left.kind == CodeKind::Field && right.kind == CodeKind::Field) || left.label == right.label
    }

    /// Parts that do not go together, or one that only one side has.
    fn part(&mut self, x: Option<usize>, y: Option<usize>) {
        let names = |code: &Code<'_>, at: Option<usize>| -> Option<u64> {
            let at = at.filter(|&at| code.kind(at) == CodeKind::Field)?;
            (code.kind(at + 1) == CodeKind::Binding).then(|| code.node(at + 1).label)
        };
        match (names(self.a, x), names(self.b, y)) {
            // `{ id, name }` beside `{ id }`: what the code does with `name` is the difference.
            (Some(own), None) if y.is_none() => self.locals.push((own, NOBODY)),
            (None, Some(own)) if x.is_none() => self.locals.push((NOBODY, own)),
            // `{ name }` and `{ title }`.
            (Some(own), Some(other)) if self.pair(own, other) => {
                self.holes.push(Hole { what: What::Part, a: x, b: y });
            }
            (None, None) => {
                let is_pattern = x.is_some_and(|x| binds(self.a, x)) || y.is_some_and(|y| binds(self.b, y));
                self.holes.push(Hole { what: if is_pattern { What::Pattern } else { What::Part }, a: x, b: y });
            }
            _ => self.holes.push(Hole { what: What::Pattern, a: x, b: y }),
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
        for (x, y) in side_by_side(a, b) {
            // Two results of a callback are two values.
            let value = |code: &Code<'_>, at: Option<usize>| {
                at.filter(|&at| code.kind(at) == CodeKind::Return && code.size(at) > 1).map(|at| at + 1)
            };
            let hole = match (value(self.a, x), value(self.b, y)) {
                (Some(x), Some(y)) => Hole { what: What::Value, a: Some(x), b: Some(y) },
                _ => Hole { what: What::Step, a: x, b: y },
            };
            self.holes.push(hole);
        }
        a.clear();
        b.clear();
    }

    /// The items of both lists in order: together where that gives the most code in common, else alone.
    fn align(&mut self, a: &[usize], b: &[usize]) -> Pairs {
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

    /// Whether two statements of different shapes are mostly the same.
    pub(crate) fn are_alike(&mut self, x: usize, y: usize) -> bool {
        // `const id = next()` is like any other.
        const SMALLEST: usize = 10;
        let (small, large) = (self.a.size(x).min(self.b.size(y)), self.a.size(x).max(self.b.size(y)));
        small >= SMALLEST && self.estimate(x, y) * 3 >= large * 2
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
        let pairs = if a.kind(x) == CodeKind::Block {
            self.align(&kids_a, &kids_b)
        } else {
            let known = self.other_types;
            let pairs = self.together(x, y);
            self.other_types = known;
            pairs.unwrap_or_else(|| side_by_side(&kids_a, &kids_b))
        };
        let shared = 1 + pairs.into_iter().filter_map(|(i, j)| Some(self.estimate(i?, j?))).sum::<usize>();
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

/// The items of two lists by their places. The shorter one has none for the rest.
fn side_by_side(own: &[usize], others: &[usize]) -> Pairs {
    let longest = own.len().max(others.len());
    (0..longest).map(|at| (own.get(at).copied(), others.get(at).copied())).collect()
}

/// Those between two that go together are each in the place of another.
fn in_place(pairs: Pairs) -> Pairs {
    let mut all = Pairs::new();
    let (mut own, mut others) = (Vec::new(), Vec::new());
    let flush = |all: &mut Pairs, own: &mut Vec<usize>, others: &mut Vec<usize>| {
        all.extend(side_by_side(own, others));
        own.clear();
        others.clear();
    };
    for pair in pairs {
        if let (Some(_), Some(_)) = pair {
            flush(&mut all, &mut own, &mut others);
            all.push(pair);
        } else {
            own.extend(pair.0);
            others.extend(pair.1);
        }
    }
    flush(&mut all, &mut own, &mut others);
    all
}

/// The properties of two objects, patterns or elements by their names. `None` when `...rest` makes their order matter,
/// or when they are not all named.
fn fields(a: &Code<'_>, own: &[usize], b: &Code<'_>, others: &[usize]) -> Option<Pairs> {
    let is_named = |code: &Code<'_>, at: usize| code.kind(at) == CodeKind::Field && !code.text(at).starts_with("...");
    let is_plain = own.iter().all(|&at| is_named(a, at)) && others.iter().all(|&at| is_named(b, at));
    if !is_plain || own.is_empty() || others.is_empty() {
        return None;
    }
    let mut left: Vec<usize> = others.to_vec();
    let mut pairs = Pairs::new();
    let mut alone = Vec::new();
    for &x in own {
        match left.iter().position(|&y| b.node(y).label == a.node(x).label) {
            Some(at) => pairs.push((Some(x), Some(left.remove(at)))),
            None => alone.push(x),
        }
    }
    pairs.extend(side_by_side(&alone, &left));
    Some(pairs)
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
