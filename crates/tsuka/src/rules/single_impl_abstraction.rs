use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Class, Import, Location, RefKind, SymbolKey};

use super::{Check, HOLLOW, key, list, list_names};
use crate::graph::{self, Graph};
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

/// This many interfaces named after their class are one decision about the project, not a mistake in each place.
const CONVENTION: usize = 6;

/// Makes one finding of the interfaces named after their only class, `IStore` of `Store`, when there are many. It takes
/// what is left once suppressed and excluded findings are out: a silenced interface neither counts nor hides the others.
pub(crate) fn merge_convention(index: &Index<'_>, findings: &mut Vec<Finding>) {
    let mirrors: BTreeMap<&Location, &str> = index
        .interfaces
        .values()
        .filter(|interface| {
            let only = index.implementers.get(&interface.key).and_then(|classes| classes.first());
            only.is_some_and(|only| interface.key.name.strip_prefix('I') == Some(&only.key.name))
        })
        .map(|interface| (&interface.at, interface.key.name.as_ref()))
        .collect();
    let is_mirror = |finding: &Finding| finding.rule.name == RULE.name && mirrors.contains_key(&finding.at);
    if findings.iter().filter(|finding| is_mirror(finding)).count() < CONVENTION {
        return;
    }
    let merged: Vec<Location> =
        findings.extract_if(.., |finding| is_mirror(finding)).map(|finding| finding.at).collect();
    findings.extend(report_convention(&merged, &mirrors));
}

fn report_convention(interfaces: &[Location], names: &BTreeMap<&Location, &str>) -> Option<Finding> {
    let names = list_names(interfaces.iter().filter_map(|at| names.get(at).copied()).collect::<Vec<_>>());
    Some(Finding {
        rule: &RULE,
        key: "convention:I".to_owned(),
        at: interfaces.iter().min()?.clone(),
        message: format!("{} interfaces repeat the one class that implements each: {names}", interfaces.len()),
        evidence: vec![
            format!("declared at {}", list(interfaces)),
            "each has one implementation, tests included, and none is reachable from an entry point".to_owned(),
        ],
        fix: "name the classes where the interfaces are named, and remove the interfaces".to_owned(),
        legit_if: "the project pairs every class with an interface on purpose; then turn the rule off in `tsuka.toml`"
            .to_owned(),
        autofix: Vec::new(),
    })
}

/// Whether `only` is the sole implementation of a closed abstraction: a module-level production class, with no
/// sub-interfaces extending `abstraction`, fewer than two concrete subclasses in `only`'s `extends` hierarchy, and
/// no other `implements`/`extends` references (such as test doubles).
pub(super) fn is_sole_implementation(index: &Index<'_>, abstraction: &SymbolKey, only: &Class) -> bool {
    if !only.module_level
        || index.in_test(&only.at)
        || index.is_public(abstraction)
        || index.extended_interfaces.contains(abstraction)
        || std::iter::once(only).chain(index.subclasses(&only.key)).filter(|class| !class.is_abstract).nth(1).is_some()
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
    files: BTreeSet<&'a str>,
    graph: Graph<&'a str>,
    /// Edges `(from, to)` that import only a single symbol from `to`.
    sole_symbol: BTreeMap<(&'a str, &'a str), &'a SymbolKey>,
}

impl<'a> Modules<'a> {
    pub(super) fn new(index: &Index<'a>) -> Self {
        let files: BTreeSet<&str> = index.production_files().map(|file| file.path.as_str()).collect();
        let mut edges: BTreeMap<(&str, &str), Option<&SymbolKey>> = BTreeMap::new();
        for file in index.production_files() {
            let from = file.path.as_str();
            for reference in file.refs.iter().filter(|reference| reference.import != Import::None) {
                if let Some(&to) = files.get(reference.to.file.as_ref()).filter(|&&to| to != from) {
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
        let graph = graph::from_edges(edges.keys().copied());
        let sole_symbol = edges.into_iter().filter_map(|(edge, sole)| Some((edge, sole?))).collect();
        Modules { files, graph, sole_symbol }
    }

    /// Whether the abstraction inverts a dependency: its module does not depend on the implementation's, and
    /// naming the implementation where the abstraction is named would make a module cycle.
    pub(super) fn is_port(&self, index: &Index<'_>, abstraction: &SymbolKey, implementation_file: &str) -> bool {
        let (Some(&declared), Some(&implemented)) =
            (self.files.get(abstraction.file.as_ref()), self.files.get(implementation_file))
        else {
            return false;
        };
        if declared == implemented {
            return false;
        }
        // Any edge whose sole symbol is `abstraction` points into `declared`, so removing it cannot change
        // simple reachability out of `declared`.
        if graph::shortest_path(&self.graph, declared, implemented, |_| true).is_some() {
            return false;
        }
        // Reachability from `implemented` without edges that only imported `abstraction`, which goes away.
        let from_implemented = graph::reachable_from(&self.graph, implemented, |node, target| {
            !(target == declared && self.sole_symbol.get(&(node, declared)) == Some(&abstraction))
        });
        index
            .refs_of(abstraction)
            .iter()
            .filter(|reference| reference.kind != RefKind::Implements)
            .map(|reference| reference.at.file.as_ref())
            .any(|user| user != implemented && from_implemented.contains(user))
    }
}
