//! A function's code, with what the comparison asks of it.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Range;

use tsuka_semantic::code::{CodeKind, CodeNode, CodeTree, Local, location};
use tsuka_semantic::facts::{BodyShape, Location};

pub(crate) struct Code<'a> {
    pub(crate) body: &'a BodyShape,
    tree: &'a CodeTree,
    source: &'a str,
    parents: Vec<u32>,
    /// Its place in the list of all functions.
    id: usize,
    /// The nodes of functions inside this one that are in the list themselves.
    inner: Vec<Range<usize>>,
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
        for (at, node) in (0u32..).zip(&tree.nodes) {
            while open.last().is_some_and(|&(_, end)| end <= at) {
                open.pop();
            }
            parents.push(open.last().map_or(0, |&(parent, _)| parent));
            open.push((at, node.end));
        }
        Self { body, tree, source, parents, id: 0, inner: Vec::new() }
    }

    /// Gives the function its place in the list. `is_listed` tells which functions inside it are there too.
    pub(super) fn enlist(&mut self, id: usize, is_listed: impl Fn(u32) -> bool) {
        self.id = id;
        let functions = (1..self.len()).filter(|&at| self.kind(at) == CodeKind::Function);
        self.inner = functions.filter(|&at| is_listed(self.node(at).start)).map(|at| self.subtree(at)).collect();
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

    /// The declared type and the default value of a parameter, of a property that it takes apart, or the constraint of
    /// a type parameter.
    pub(super) fn declared(&self, local: u64) -> (Option<usize>, Option<usize>) {
        let names = |&at: &usize| self.kind(at) == CodeKind::Binding && self.node(at).label == local;
        let Some(name) = (0..self.block()).find(names) else {
            return (None, None);
        };
        let after = self.kids(self.parent(name)).into_iter().filter(|&at| at > name);
        let (types, values): (Vec<_>, Vec<_>) = after.partition(|&at| self.kind(at) == CodeKind::Type);
        (types.first().copied(), values.first().copied())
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

    pub(crate) fn has(&self, mut range: Range<usize>, kind: CodeKind) -> bool {
        range.any(|at| self.kind(at) == kind)
    }

    /// Whether a plain `break` or `continue` below ends here.
    pub(crate) fn is_loop(&self, at: usize) -> bool {
        let starts = |word: &str| self.text(at).starts_with(word);
        self.kind(at) == CodeKind::Statement && ["for", "while", "do", "switch"].into_iter().any(starts)
    }

    /// The local that a node names.
    pub(crate) fn local_at(&self, at: usize) -> Option<&'a Local> {
        self.local(self.node(at).label).filter(|_| self.kind(at) == CodeKind::Local)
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

    /// Whether reading a property of the value at `at` fails when a check of the code around it does not hold: it is
    /// a local that may be `null`, or a property of another value.
    pub(crate) fn may_be_missing(&self, at: usize) -> bool {
        match self.kind(at) {
            CodeKind::Local => self.local_at(at).is_some_and(|local| local.nullable),
            CodeKind::Member => {
                let root = (at..self.end(at)).find(|&node| self.kind(node) != CodeKind::Member);
                root.is_some_and(|root| self.kind(root) != CodeKind::Outer)
            }
            _ => false,
        }
    }

    /// Whether `at` is a call such as `t("Save")`. Tools that collect the texts need them to be literals.
    pub(crate) fn is_translation(&self, at: usize) -> bool {
        const NAMES: &[&str] =
            &["t", "$t", "_", "msg", "gettext", "localize", "localize2", "defineMessage", "formatMessage"];
        self.kind(at) == CodeKind::Call && NAMES.contains(&self.text(at + 1).rsplit('.').next().unwrap_or(""))
    }

    /// Whether `at` is a tagged template: the tag sees which parts of it are text.
    pub(crate) fn is_tagged(&self, at: usize) -> bool {
        self.kind(at) == CodeKind::Call && self.text(at).ends_with('`')
    }

    /// Whether `at` is a variable that is assigned.
    pub(crate) fn is_target(&self, at: usize) -> bool {
        let above = self.parent(at);
        self.kind(above) == CodeKind::Assign
            && above + 1 == at
            && matches!(self.kind(at), CodeKind::Local | CodeKind::Captured | CodeKind::Outer)
    }

    /// Whether the code may not run every time that the code of `top` around it does.
    pub(crate) fn is_conditional(&self, at: usize, top: usize) -> bool {
        let (mut below, mut above) = (at, self.parent(at));
        while below > top {
            let is_first = above + 1 == below;
            let kind = self.kind(above);
            // `a && b` and `a ? b : c` always run `a`, and `for (x of list)` reads the list.
            let is_list = kind == CodeKind::Statement && self.kind(below) != CodeKind::Block;
            if kind == CodeKind::Function
                || matches!(kind, CodeKind::Statement | CodeKind::Operator) && !is_first && !is_list
            {
                return true;
            }
            (below, above) = (above, self.parent(above));
        }
        false
    }

    /// The locals that the nodes assign.
    pub(crate) fn written(&self, range: Range<usize>) -> BTreeSet<u64> {
        let targets = range.filter(|&at| self.kind(at) == CodeKind::Assign).flat_map(|at| {
            // `[a, b] = pair` assigns every name in the pattern.
            let is_pattern = self.kind(at + 1) == CodeKind::Build;
            if is_pattern { self.subtree(at + 1) } else { at + 1..at + 2 }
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
