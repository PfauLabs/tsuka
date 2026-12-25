//! A function's code, with what the comparison asks of it.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::{CodeKind, CodeNode, CodeTree, Local, location};
use tsuka_semantic::facts::{BodyShape, Location};

/// The least that several places have to share.
pub(super) const MIN_SHARED_BY_MANY: usize = 18;

pub(crate) struct Code<'a> {
    pub(crate) body: &'a BodyShape,
    tree: &'a CodeTree,
    source: &'a str,
    parents: Vec<u32>,
    /// How deep the nodes are nested.
    depth: usize,
    /// Its place in the list of all functions.
    id: usize,
    /// The nodes of functions inside this one that are in the list themselves.
    inner: Vec<Range<usize>>,
}

/// A parameter, or a property that one takes apart.
pub(super) struct Parameter {
    pub(super) part: usize,
    /// The declared type of the whole parameter.
    pub(super) ty: Option<usize>,
    pub(super) default: Option<usize>,
    pub(super) is_rest: bool,
}

/// What is around the root and after the last node.
static NOTHING: CodeNode = CodeNode { kind: CodeKind::Other, label: 0, shape: 0, end: 0, start: 0, stop: 0 };

impl PartialEq for Code<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Code<'_> {}

impl PartialOrd for Code<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Code<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.id.cmp(&other.id)
    }
}

impl<'a> Code<'a> {
    pub(crate) fn new(body: &'a BodyShape, tree: &'a CodeTree, source: &'a str) -> Self {
        let mut parents: Vec<u32> = Vec::with_capacity(tree.nodes.len());
        let mut open: Vec<(u32, u32)> = Vec::new();
        let mut depth = 0;
        for (at, node) in (0u32..).zip(&tree.nodes) {
            while open.last().is_some_and(|&(_, end)| end <= at) {
                open.pop();
            }
            parents.push(open.last().map_or(0, |&(parent, _)| parent));
            open.push((at, node.end));
            depth = depth.max(open.len());
        }
        Self { body, tree, source, parents, depth, id: 0, inner: Vec::new() }
    }

    /// Gives the function its place in the list. `is_listed` tells which functions inside it are there too.
    pub(super) fn enlist(&mut self, id: usize, is_listed: impl Fn(u32) -> bool) {
        self.id = id;
        let functions = (1..self.len()).filter(|&at| self.kind(at) == CodeKind::Function);
        self.inner = functions.filter(|&at| is_listed(self.node(at).start)).map(|at| self.subtree(at)).collect();
    }

    /// Whether the comparison, which calls itself for each level, can go all the way down.
    pub(super) fn is_shallow(&self) -> bool {
        const DEEPEST: usize = 400;
        self.depth <= DEEPEST
    }

    pub(crate) fn file(&self) -> &'a str {
        &self.body.at.file
    }

    /// Whether the other function is inside of this one.
    pub(super) fn holds(&self, inner: &Code<'_>) -> bool {
        let (root, other) = (self.node(0), inner.node(0));
        self != inner && self.file() == inner.file() && root.start <= other.start && other.stop <= root.stop
    }

    pub(crate) fn len(&self) -> usize {
        self.tree.nodes.len()
    }

    /// The nodes without those of the functions inside it that are in the list themselves.
    pub(super) fn own_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        let mut inner = self.inner.iter().peekable();
        let mut next = 0;
        std::iter::from_fn(move || {
            while let Some(range) = inner.peek()
                && range.start <= next
            {
                next = next.max(range.end);
                inner.next();
            }
            let at = next;
            next += 1;
            (at < self.len()).then_some(at)
        })
    }

    pub(crate) fn node(&self, at: usize) -> &'a CodeNode {
        self.tree.nodes.get(at).unwrap_or(&NOTHING)
    }

    pub(crate) fn kind(&self, at: usize) -> CodeKind {
        self.node(at).kind
    }

    pub(crate) fn end(&self, at: usize) -> usize {
        self.node(at).end as usize
    }

    pub(crate) fn size(&self, at: usize) -> usize {
        self.end(at).saturating_sub(at)
    }

    pub(crate) fn kids(&self, at: usize) -> Vec<usize> {
        self.tree.kids(at).collect()
    }

    pub(crate) fn parent(&self, at: usize) -> usize {
        self.parents.get(at).map_or(0, |&parent| parent as usize)
    }

    /// The nodes below and including `at`.
    pub(crate) fn subtree(&self, at: usize) -> Range<usize> {
        at..self.end(at)
    }

    /// The block that is the function's body.
    pub(crate) fn block(&self) -> usize {
        self.tree.kids(0).last().unwrap_or(0)
    }

    /// Whether the local is a parameter of the function.
    pub(crate) fn is_param(&self, local: u64) -> bool {
        (0..self.block()).any(|at| self.kind(at) == CodeKind::Binding && self.node(at).label == local)
    }

    /// Where a parameter gets its name.
    pub(super) fn parameter(&self, local: u64) -> Option<Parameter> {
        let names = |&at: &usize| self.kind(at) == CodeKind::Binding && self.node(at).label == local;
        let name = (0..self.block()).find(names)?;
        let part = self.parent(name);
        let whole = self.kids(0).into_iter().find(|&at| self.subtree(at).contains(&name))?;
        let value = |&at: &usize| at > name && self.kind(at) != CodeKind::Type;
        Some(Parameter {
            part,
            ty: self.kids(whole).into_iter().find(|&at| self.kind(at) == CodeKind::Type),
            default: self.kids(part).into_iter().find(value),
            is_rest: self.text(whole).starts_with("..."),
        })
    }

    pub(crate) fn text(&self, at: usize) -> &'a str {
        let node = self.node(at);
        self.source.get(node.start as usize..node.stop as usize).unwrap_or("")
    }

    pub(crate) fn local(&self, local: u64) -> Option<&'a Local> {
        self.tree.locals.get(usize::try_from(local).ok()?)
    }

    /// Whether the nodes use the `arguments` of the function around them.
    pub(crate) fn reads_arguments(&self, mut nodes: Range<usize>) -> bool {
        nodes.any(|at| self.kind(at) == CodeKind::Outer && self.text(at) == "arguments")
    }

    pub(crate) fn location(&self, first: usize, last: usize) -> Location {
        location(&self.body.at.file, self.source, self.node(first).start, self.node(last).stop)
    }

    /// How many nodes in the range do something.
    pub(crate) fn logic(&self, range: Range<usize>) -> usize {
        range
            .filter(|&at| {
                matches!(
                    self.kind(at),
                    CodeKind::Call | CodeKind::Assign | CodeKind::Operator | CodeKind::Await | CodeKind::Statement
                )
            })
            .count()
    }

    /// How much the nodes decide and compute themselves.
    pub(crate) fn decisions(&self, range: Range<usize>) -> usize {
        let of = |at: usize| match self.kind(at) {
            CodeKind::Operator => 1,
            CodeKind::Assign => 2,
            CodeKind::Statement => {
                let starts = |word: &&str| self.text(at).starts_with(*word);
                let is_guard = || {
                    let arms = self.kids(at);
                    let only = |&arm: &usize| self.kids(arm).len() == 1 && self.always_leaves(arm);
                    arms.len() == 2 && arms.last().is_some_and(only)
                };
                match () {
                    () if starts(&"if") => 2 - usize::from(is_guard()),
                    () if ["for", "while", "do", "switch"].iter().any(starts) => 2,
                    () if starts(&"try") => 4,
                    () => 0,
                }
            }
            _ => 0,
        };
        range.map(of).sum()
    }

    pub(crate) fn has(&self, mut range: Range<usize>, kind: CodeKind) -> bool {
        range.any(|at| self.kind(at) == kind)
    }

    /// Whether the `break` or `continue` below, if it has no label, goes here.
    pub(crate) fn is_target_of(&self, at: usize, jump: usize) -> bool {
        let starts = |word: &str| self.text(at).starts_with(word);
        let is_loop = ["for", "while", "do"].into_iter().any(starts);
        self.kind(at) == CodeKind::Statement && (is_loop || starts("switch") && self.text(jump).starts_with("break"))
    }

    /// The local that a node names.
    pub(crate) fn local_at(&self, at: usize) -> Option<&'a Local> {
        self.local(self.node(at).label).filter(|_| self.kind(at) == CodeKind::Local)
    }

    /// Whether the node names the local.
    pub(crate) fn names(&self, at: usize, local: u64) -> bool {
        self.kind(at) == CodeKind::Local && self.node(at).label == local
    }

    /// What is known about the type of a local or a member.
    pub(crate) fn type_at(&self, at: usize) -> Option<&'a Local> {
        let member = || {
            let found = self.tree.members.binary_search_by_key(&at, |&(node, _)| node as usize).ok()?;
            self.tree.members.get(found).map(|(_, ty)| ty)
        };
        self.local_at(at).or_else(member)
    }

    /// The value below a cast. `<Type>value` has it last.
    pub(crate) fn value_in(&self, cast: usize) -> usize {
        self.tree.kids(cast).find(|&at| self.kind(at) != CodeKind::Type).unwrap_or(cast)
    }

    /// Whether `at` is what a call calls.
    pub(crate) fn is_callee(&self, at: usize) -> bool {
        let call = self.parent(at);
        self.kind(call) == CodeKind::Call && call + 1 == at
    }

    /// Whether `at` is the condition of an `if`.
    pub(crate) fn is_test(&self, at: usize) -> bool {
        let above = self.parent(at);
        self.kind(above) == CodeKind::Statement && above + 1 == at && self.text(above).starts_with("if")
    }

    /// Whether `node` is in the condition of the `if` at `at`.
    pub(crate) fn is_test_part(&self, node: usize, at: usize) -> bool {
        self.is_test(at + 1) && self.subtree(at + 1).contains(&node)
    }

    /// Whether reading a property of the value at `at` fails when a check of the code around it does not hold: it is
    /// a local that may be `null`, or a property of another value.
    pub(crate) fn may_be_missing(&self, at: usize) -> bool {
        match self.kind(at) {
            CodeKind::Local => self.local_at(at).is_some_and(|local| local.nullable),
            CodeKind::Cast => self.may_be_missing(self.value_in(at)),
            // `Color.Red.name` is always there.
            CodeKind::Member => {
                let root = (at..self.end(at)).find(|&node| self.kind(node) != CodeKind::Member);
                root.is_some_and(|root| self.kind(root) != CodeKind::Outer)
            }
            // `users[0]`, and what a call gives.
            CodeKind::Operator | CodeKind::Call => true,
            _ => false,
        }
    }

    /// Whether `at` is a call such as `t("Save")`. Tools that collect the texts need them to be literals.
    pub(crate) fn is_translation(&self, at: usize) -> bool {
        const NAMES: &[&str] =
            &["t", "$t", "_", "msg", "gettext", "localize", "localize2", "defineMessage", "formatMessage"];
        self.kind(at) == CodeKind::Call && NAMES.contains(&self.text(at + 1).rsplit('.').next().unwrap_or(""))
    }

    /// Whether `at` is an expression that may be worth a function or a component of its own.
    pub(super) fn is_large_value(&self, at: usize) -> bool {
        // Arithmetic on its own is as easy to read as the name of a function.
        let is_math = || !self.subtree(at).any(|node| matches!(self.kind(node), CodeKind::Call | CodeKind::Field));
        if self.size(at) < MIN_SHARED_BY_MANY || self.is_callee(at) || self.is_assigned(at) {
            return false;
        }
        let (above, text) = (self.parent(at), self.text(at));
        // A tag sees which parts of its template are text, and `as const` keeps the type of what it is on.
        if self.is_tagged(above) || self.text(above).ends_with("as const") {
            return false;
        }
        match self.kind(at) {
            // One that is a statement goes with the statements beside it.
            CodeKind::Call | CodeKind::Operator => {
                // In `users?.filter(isNew).length` nothing after `?.` runs without users.
                let rest = self.text(above).strip_prefix(text).map_or("", str::trim_start);
                let goes_on = rest.starts_with(['.', '[']) || rest.starts_with("?.") || rest.starts_with("!.");
                let is_cut = goes_on && self.may_stop(at);
                self.kind(above) != CodeKind::Block && !text.starts_with("...") && !is_cut && !is_math()
            }
            // `{ name, id }` on the left side of `=` is a pattern, and the attributes of an element are not a value.
            CodeKind::Build if self.is_element(at) => true,
            CodeKind::Build => !self.binds(at) && !self.text(above).starts_with('<') && !is_math(),
            _ => false,
        }
    }

    /// Whether the code at `at` declares a local that code around it may use.
    pub(super) fn binds(&self, at: usize) -> bool {
        self.subtree(at).any(|node| self.kind(node) == CodeKind::Binding && !self.is_deferred(node, at))
    }

    /// Whether `?.` may end the chain at `at` itself, unlike the one in `users.map((user) => user.team?.name)`.
    fn may_stop(&self, at: usize) -> bool {
        let is_link = |&at: &usize| matches!(self.kind(at), CodeKind::Call | CodeKind::Member | CodeKind::Operator);
        std::iter::successors(Some(at), |&at| Some(at + 1)).take_while(is_link).any(|at| {
            let rest = self.text(at).strip_prefix(self.text(at + 1)).map_or("", str::trim_start);
            rest.starts_with("?.")
        })
    }

    /// Whether it is what a `describe(...)` holds, also with `.skip`, `.only` or `.each`.
    pub(super) fn is_suite(&self) -> bool {
        /// A longer table of cases is rare.
        const LINES: usize = 200;
        let before = self.source.get(..self.node(0).start as usize).unwrap_or("");
        let mut indent = usize::MAX;
        // The call may start lines above, as in `describe.each([` with a case on each line.
        let mut lines = before.rsplit('\n').take(LINES).filter(|line| !line.trim().is_empty());
        let start = lines.find_map(|line| {
            let text = line.trim_start();
            let is_out = line.len() - text.len() <= indent;
            indent = indent.min(line.len() - text.len());
            let is_name = text.starts_with(char::is_alphabetic) && !text.starts_with("async");
            (is_out && is_name).then_some(text)
        });
        start.and_then(|text| text.strip_prefix("describe")).is_some_and(|rest| rest.starts_with(['(', '.']))
    }

    /// The element around a text such as `<Trans>Save</Trans>`, which has to be passed as a whole, or `at` itself.
    pub(crate) fn passed(&self, at: usize) -> usize {
        let above = self.parent(at);
        if self.is_element(above) && self.text(above).starts_with("<Trans>") { above } else { at }
    }

    /// Whether `at` is an element of JSX.
    pub(crate) fn is_element(&self, at: usize) -> bool {
        self.kind(at) == CodeKind::Build && self.text(at).starts_with('<')
    }

    /// Whether `at` is a tagged template: the tag sees which parts of it are text.
    pub(crate) fn is_tagged(&self, at: usize) -> bool {
        self.kind(at) == CodeKind::Call && self.text(at).ends_with('`')
    }

    /// Whether it proves a type, as `value is User` says.
    pub(crate) fn is_guard(&self) -> bool {
        let is_proof = |&at: &usize| self.kind(at) == CodeKind::Type && self.kind(at + 1) != CodeKind::Binding;
        self.kids(0).iter().any(is_proof)
    }

    pub(crate) fn calls_super(&self) -> bool {
        self.subtree(0).any(|at| self.kind(at) == CodeKind::This && self.text(at) == "super")
    }

    pub(crate) fn is_assigned(&self, at: usize) -> bool {
        let above = self.parent(at);
        self.kind(above) == CodeKind::Assign && above + 1 == at
    }

    /// Whether `at` is a variable that is assigned.
    pub(crate) fn is_target(&self, at: usize) -> bool {
        self.is_assigned(at)
            && matches!(self.kind(at), CodeKind::Local | CodeKind::Captured | CodeKind::State | CodeKind::Outer)
    }

    /// Whether the code may not run every time that the code of `top` around it does.
    pub(crate) fn is_conditional(&self, at: usize, top: usize) -> bool {
        let (mut below, mut above) = (at, self.parent(at));
        while below > top {
            let may_skip = match self.kind(above) {
                CodeKind::Function => true,
                // `a && b` and `a ? b : c` always run `a`.
                CodeKind::Operator => above + 1 != below,
                // The condition of an `if` and the list of a loop run once, that of `while` each time.
                CodeKind::Statement => {
                    let has_steps = self.text(above).starts_with("for") && self.kind(above + 1) == CodeKind::Other;
                    let repeats = has_steps || ["while", "do"].iter().any(|word| self.text(above).starts_with(word));
                    let is_part = matches!(self.kind(below), CodeKind::Block | CodeKind::Other | CodeKind::Statement);
                    is_part || repeats && self.kind(below) != CodeKind::Let
                }
                _ => false,
            };
            if may_skip {
                return true;
            }
            (below, above) = (above, self.parent(above));
        }
        false
    }

    /// Whether a loop or a callback in the function holds `at`.
    pub(crate) fn runs_again(&self, at: usize) -> bool {
        let block = self.block();
        let mut above = self.parent(at);
        while above > block {
            let is_loop = ["for", "while", "do"].iter().any(|word| self.text(above).starts_with(word));
            if self.kind(above) == CodeKind::Function || self.kind(above) == CodeKind::Statement && is_loop {
                return true;
            }
            above = self.parent(above);
        }
        false
    }

    /// Whether the function that holds `at` directly is async.
    pub(crate) fn is_async_at(&self, at: usize) -> bool {
        let mut above = self.parent(at);
        while above > 0 && self.kind(above) != CodeKind::Function {
            above = self.parent(above);
        }
        if above == 0 { self.body.is_async } else { self.text(above).starts_with("async") }
    }

    /// The condition of the `if` that `at` is a part of.
    pub(crate) fn test_around(&self, at: usize) -> Option<usize> {
        let mut part = at;
        while part > 0 && !matches!(self.kind(part), CodeKind::Statement | CodeKind::Block | CodeKind::Function) {
            if self.is_test(part) {
                return Some(part);
            }
            part = self.parent(part);
        }
        None
    }

    /// Whether code that ends before `at` can change what other code reads.
    pub(crate) fn acts_before(&self, at: usize) -> bool {
        let block = self.block();
        (block..at).any(|node| {
            matches!(self.kind(node), CodeKind::Call | CodeKind::Assign | CodeKind::Await)
                && self.end(node) <= at
                && !self.is_deferred(node, block)
        })
    }

    /// Whether nothing after the statement at `at` runs: it returns or throws on every path.
    pub(crate) fn always_leaves(&self, at: usize) -> bool {
        let last = |block: usize| self.kids(block).last().is_some_and(|&last| self.always_leaves(last));
        let starts = |word: &str| self.text(at).starts_with(word);
        match self.kind(at) {
            CodeKind::Return => true,
            CodeKind::Block => last(at),
            CodeKind::Statement if starts("throw") => true,
            CodeKind::Statement if starts("if") => {
                let arms = self.kids(at);
                arms.len() == 3 && arms.iter().skip(1).all(|&arm| self.always_leaves(arm))
            }
            _ => false,
        }
    }

    /// Whether the nodes can end the function, or the loop around them, before the code after them.
    pub(crate) fn leaves(&self, mut nodes: Range<usize>) -> bool {
        let (top, end) = (nodes.start, nodes.end);
        nodes.any(|at| {
            let is_exit = match self.kind(at) {
                CodeKind::Return | CodeKind::Jump => true,
                CodeKind::Statement => self.text(at).starts_with("throw"),
                _ => false,
            };
            // `return f(value)` gets to `value` first.
            is_exit && self.end(at) <= end && !self.is_deferred(at, top)
        })
    }

    /// Whether `at` is like `if (user === undefined) return;`, which tells the code after it what the local is.
    pub(crate) fn settles(&self, at: usize, local: u64) -> bool {
        self.kind(at) == CodeKind::Statement
            && self.subtree(at).any(|node| self.names(node, local) && self.is_test_part(node, at))
            && self.kids(at).into_iter().skip(1).any(|arm| self.always_leaves(arm))
    }

    /// The name of the property that a member reads.
    pub(crate) fn property(&self, member: usize) -> &'a str {
        let is_part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '#');
        self.text(member).rsplit(|c| !is_part(c)).next().unwrap_or("")
    }

    /// The locals that the nodes assign.
    pub(crate) fn written(&self, range: Range<usize>) -> BTreeSet<u64> {
        let targets = range.filter(|&at| self.kind(at) == CodeKind::Assign).flat_map(|at| {
            // `[a, b] = pair` assigns every name in the pattern, and `(a as any) = value` assigns `a`.
            let target = if self.kind(at + 1) == CodeKind::Cast { self.value_in(at + 1) } else { at + 1 };
            if self.kind(target) == CodeKind::Build { self.subtree(target) } else { target..target + 1 }
        });
        targets.filter(|&at| self.kind(at) == CodeKind::Local).map(|at| self.node(at).label).collect()
    }

    /// Whether the nodes, which are in the block `top`, return from the function around it.
    pub(crate) fn returns(&self, mut nodes: Range<usize>, top: usize) -> bool {
        nodes.any(|at| self.kind(at) == CodeKind::Return && !self.is_deferred(at, top))
    }

    /// Whether a function between `at` and `top` holds `at`, so that it does not run with the code of `top`.
    pub(crate) fn is_deferred(&self, at: usize, top: usize) -> bool {
        let mut above = at;
        while above > top {
            above = self.parent(above);
            if above >= top && self.kind(above) == CodeKind::Function {
                return true;
            }
        }
        false
    }
}
