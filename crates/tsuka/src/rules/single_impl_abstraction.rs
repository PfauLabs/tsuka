use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Class, Import, Location, RefKind, SymbolKey};

use super::{Check, HOLLOW, key, list};
use crate::graph;
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "single-impl-abstraction",
    profile: Profile::Architecture,
    category: HOLLOW,
    summary: "Internal interfaces and abstract classes with one implementation and no test double.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let modules = Modules::new(index);
    let interfaces = index
        .interfaces
        .values()
        .filter(|interface| !interface.callable)
        .map(|interface| (&interface.key, &interface.at));
    let abstract_classes = index
        .classes
        .values()
        .filter(|class| class.is_abstract && !class.decorated)
        .map(|class| (&class.key, &class.at));
    interfaces
        .chain(abstract_classes)
        .filter_map(|(key, at)| {
            let Some([only]) = index.implementers.get(key).map(Vec::as_slice) else {
                return None;
            };
            if !is_sole_implementation(index, key, only) || modules.is_port(index, key, &only.key.file) {
                return None;
            }
            Some(report(index, key, at, only))
        })
        .collect()
}

/// Whether `only` is the sole implementation of a closed abstraction: a module-level production class, with no
/// sub-interfaces extending `abstraction`, fewer than two concrete subclasses in `only`'s `extends` hierarchy, and
/// no other `implements`/`extends` references (such as test doubles).
pub(super) fn is_sole_implementation(index: &Index<'_>, abstraction: &SymbolKey, only: &Class) -> bool {
    if !only.module_level
        || index.in_test(&only.at)
        || index.is_public(abstraction)
        || index.extended_interfaces.contains(abstraction)
        || has_multiple_concrete_subclasses(index, only)
    {
        return false;
    }
    index
        .refs_of(abstraction)
        .iter()
        .filter(|reference| matches!(reference.kind, RefKind::Implements | RefKind::Extends))
        .count()
        == 1
}

/// Walks `root` and its transitive `extends` subclasses, stopping once two concrete classes are found.
fn has_multiple_concrete_subclasses(index: &Index<'_>, root: &Class) -> bool {
    let mut seen: BTreeSet<&SymbolKey> = BTreeSet::from([&root.key]);
    let mut stack = vec![root];
    let mut concrete = 0usize;
    while let Some(cur) = stack.pop() {
        if !cur.is_abstract {
            concrete += 1;
            if concrete >= 2 {
                return true;
            }
        }
        if let Some(children) = index.implementers.get(&cur.key) {
            for &sub in children {
                if sub.extends.as_ref() == Some(&cur.key) && seen.insert(&sub.key) {
                    stack.push(sub);
                }
            }
        }
    }
    false
}

fn report(index: &Index<'_>, abstraction: &SymbolKey, at: &Location, class: &Class) -> Finding {
    let name = &abstraction.name;
    let class_name = &class.key.name;
    let is_interface = index.interfaces.contains_key(abstraction);
    let mut evidence = vec![
        format!(
            "`{class_name}` at {} is its only implementation; no other class, object literal, assertion or \
             type argument makes one, tests included",
            class.at
        ),
        format!("`{name}` is not reachable from an entry point"),
    ];
    let named: Vec<_> = index
        .refs_of(abstraction)
        .iter()
        .filter(|reference| reference.kind == RefKind::Type)
        .map(|reference| &reference.at)
        .collect();
    if !named.is_empty() {
        evidence.push(format!("named as a type at {}", list(named)));
    }
    let (message, fix) = if is_interface {
        (
            format!("`{name}` has one implementation, `{class_name}`"),
            format!("name `{class_name}` where `{name}` is named, and remove `{name}`"),
        )
    } else {
        (
            format!("abstract class `{name}` has one subclass, `{class_name}`"),
            format!("move the members of `{name}` into `{class_name}` and remove `{name}`"),
        )
    };
    Finding {
        rule: &RULE,
        key: key(&abstraction.file, name),
        at: at.clone(),
        message,
        evidence,
        fix,
        legit_if: format!(
            "a second implementation is planned, or code outside the project implements `{name}`; then export it \
             from an entry point"
        ),
        autofix: Vec::new(),
    }
}

/// Production modules and the declarations each one uses from the others, types included.
pub(super) struct Modules<'a> {
    position: BTreeMap<&'a str, usize>,
    adjacency: Vec<Vec<usize>>,
    /// Edges `(from, to)` that import only a single symbol from `to`.
    sole_symbol: BTreeMap<(usize, usize), &'a SymbolKey>,
}

impl<'a> Modules<'a> {
    pub(super) fn new(index: &Index<'a>) -> Self {
        let position: BTreeMap<&str, usize> =
            index.production_files().enumerate().map(|(at, file)| (file.path.as_str(), at)).collect();
        let mut edges: BTreeMap<(usize, usize), Option<&SymbolKey>> = BTreeMap::new();
        for (from, file) in index.production_files().enumerate() {
            for reference in file.refs.iter().filter(|reference| reference.import != Import::None) {
                if let Some(&to) = position.get(reference.to.file.as_ref()).filter(|&&to| to != from) {
                    edges
                        .entry((from, to))
                        .and_modify(|sole| {
                            if *sole != Some(&reference.to) {
                                *sole = None;
                            }
                        })
                        .or_insert(Some(&reference.to));
                }
            }
        }
        let mut adjacency = vec![Vec::new(); position.len()];
        let mut sole_symbol = BTreeMap::new();
        for ((from, to), sole) in edges {
            adjacency[from].push(to);
            if let Some(symbol) = sole {
                sole_symbol.insert((from, to), symbol);
            }
        }
        Modules { position, adjacency, sole_symbol }
    }

    /// Whether the abstraction inverts a dependency: its module does not depend on the implementation's, and
    /// naming the implementation where the abstraction is named would make a module cycle.
    pub(super) fn is_port(&self, index: &Index<'_>, abstraction: &SymbolKey, implementation_file: &str) -> bool {
        let (Some(&declared), Some(&implemented)) =
            (self.position.get(abstraction.file.as_ref()), self.position.get(implementation_file))
        else {
            return false;
        };
        if declared == implemented {
            return false;
        }
        // Any edge whose sole symbol is `abstraction` points into `declared`, so removing it cannot change
        // simple reachability out of `declared`.
        if graph::can_reach(&self.adjacency, declared, implemented) {
            return false;
        }
        // Reachability from `implemented` without edges that only imported `abstraction`, which goes away.
        let from_implemented = graph::reachable_from(&self.adjacency, implemented, |node, target| {
            !(target == declared && self.sole_symbol.get(&(node, declared)) == Some(&abstraction))
        });
        index
            .refs_of(abstraction)
            .iter()
            .filter(|reference| reference.kind != RefKind::Implements)
            .filter_map(|reference| self.position.get(reference.at.file.as_ref()))
            .any(|&user| user != implemented && from_implemented.get(user).copied().unwrap_or(false))
    }
}
