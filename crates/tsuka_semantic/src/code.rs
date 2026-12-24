//! The code of a function as a tree, for comparing functions with each other.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use crate::facts::Location;

/// The label of a name that means the function itself.
pub const ITSELF: u64 = 8;
pub const USING: u64 = 2;
pub const AWAIT_USING: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CodeKind {
    /// A function: its type parameters, its parameters and its body, which is a `Block`.
    Function,
    /// A list of statements.
    Block,
    /// One declared variable: its name or pattern, and its initializer. The label is `USING` or `AWAIT_USING` when it
    /// is disposed of at the end of its block.
    Let,
    Statement,
    Return,
    /// `break` or `continue`.
    Jump,
    /// The name of a local where it is declared. The label is its index in `locals`.
    Binding,
    /// A use of a local. The label is its index in `locals`.
    Local,
    /// A use of a local of a function around this one.
    Captured,
    /// A use of a module variable that can change.
    State,
    /// A use of anything else that has a name.
    Outer,
    /// `object.name`, with the object below it. The last bit of the label tells `?.` from `.`.
    Member,
    /// A property of an object literal or of a pattern.
    Field,
    Literal,
    /// `this` or `super`.
    This,
    /// A call, a `new` or a tagged template: the callee, then the arguments.
    Call,
    /// An assignment, `++`, `--` or `delete`: the target comes first.
    Assign,
    Operator,
    /// `value as Type`.
    Cast,
    Await,
    Yield,
    /// An object, array, template, pattern or JSX element.
    Build,
    Type,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct CodeNode {
    pub kind: CodeKind,
    /// What the node is, aside from what is below it: the declaration that a name resolves to, the value of a
    /// literal, an operator.
    pub label: u64,
    /// A hash of the subtree in which locals, literals, operators, types and declarations of the same name are alike.
    pub shape: u64,
    /// One past the last node of the subtree.
    pub end: u32,
    /// Offsets in the text of the file.
    pub start: u32,
    pub stop: u32,
}

#[derive(Debug, Clone)]
pub struct Local {
    /// Equal for the same type, apart from `null` and `undefined`. `None` for one that says nothing definite, such as
    /// `any`.
    pub ty: Option<u64>,
    /// The kinds of values that it admits, such as `number | undefined | object`. Empty when unknown.
    pub kinds: Arc<str>,
    pub nullable: bool,
    /// Checks can tell its values apart by type, not only by value like those of `"on" | "off"`.
    pub is_union: bool,
    /// It admits single texts or numbers only, such as `"on" | "off"`.
    pub literal: bool,
    pub read_only: bool,
}

/// Nodes in the order of the source: each is followed by what is below it.
#[derive(Debug, Default)]
pub struct CodeTree {
    pub nodes: Vec<CodeNode>,
    pub locals: Vec<Local>,
    /// The types of members such as `order.ids`, without `null` and `undefined`, by the node.
    pub members: Vec<(u32, Local)>,
}

impl CodeTree {
    pub fn kids(&self, at: usize) -> impl Iterator<Item = usize> + Clone + '_ {
        let end = self.nodes.get(at).map_or(0, |node| node.end as usize);
        let mut next = at + 1;
        std::iter::from_fn(move || {
            let kid = next;
            next = self.nodes.get(kid)?.end as usize;
            (kid < end).then_some(kid)
        })
    }

    /// Ends the subtree of `at` with the nodes there are.
    pub(crate) fn close(&mut self, at: usize) {
        let end = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        let mut hasher = DefaultHasher::new();
        if let Some(node) = self.nodes.get_mut(at) {
            node.end = end;
            node.kind.hash(&mut hasher);
            // A type that differs still leaves the code alike.
            if node.kind != CodeKind::Type {
                node.shape.hash(&mut hasher);
                for kid in self.kids(at) {
                    self.nodes.get(kid).map(|node| node.shape).hash(&mut hasher);
                }
            }
        }
        if let Some(node) = self.nodes.get_mut(at) {
            node.shape = hasher.finish();
        }
    }

    /// Equal for trees with the same code, whatever their locals are called.
    pub(crate) fn hash(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        for node in &self.nodes {
            (node.kind, node.label, node.end).hash(&mut hasher);
        }
        hasher.finish()
    }
}

/// Where the text from offset `start` to `stop` of `source` is.
pub fn location(file: &str, source: &str, start: u32, stop: u32) -> Location {
    let position = |offset: u32| {
        let before = source.get(..offset as usize).unwrap_or(source);
        let is_break = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
        let lines = before.matches(is_break).count() - before.matches("\r\n").count();
        let column = before.rsplit(is_break).next().unwrap_or("").encode_utf16().count();
        let number = |count: usize| u32::try_from(count + 1).unwrap_or(u32::MAX);
        (number(lines), number(column))
    };
    let (line, column) = position(start);
    let (end_line, end_column) = position(stop);
    Location { file: file.into(), line, column, end_line, end_column }
}
