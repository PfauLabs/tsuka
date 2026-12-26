use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Import, Location, SymbolKey};

use super::{Check, STATE, list_names};
use crate::graph::{self, Graph};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "module-cycle",
    profile: Profile::Architecture,
    category: STATE,
    summary: "Runtime import cycles between files.",
    check: Check(check),
    checks_tests: false,
};

/// The values one module uses from another.
struct Edge<'a> {
    symbols: BTreeSet<&'a SymbolKey>,
    first_use: &'a Location,
}

type Edges<'a> = BTreeMap<(&'a str, &'a str), Edge<'a>>;

/// Production code only: tests are not checked, and an import from a test is not part of the design. Uses of
/// types, `implements` included, are left out: they do not order module loading, and a cycle through types alone
/// is common and harmless.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let files: BTreeSet<&str> = index.production_files().map(|file| file.path.as_str()).collect();
    let mut edges = Edges::new();
    for file in index.production_files() {
        let from = file.path.as_str();
        let values =
            file.refs.iter().filter(|reference| reference.import == Import::Value && reference.kind.by_value());
        for reference in values {
            let Some(&to) = files.get(reference.to.file.as_ref()).filter(|&&to| to != from) else {
                continue;
            };
            let used = &reference.to;
            edges
                .entry((from, to))
                .and_modify(|edge| {
                    edge.symbols.insert(used);
                    edge.first_use = edge.first_use.min(&reference.at);
                })
                .or_insert_with(|| Edge { symbols: BTreeSet::from([used]), first_use: &reference.at });
        }
    }

    let calls: BTreeSet<(&SymbolKey, &SymbolKey)> =
        index.production_files().flat_map(|file| &file.call_edges).map(|edge| (&edge.from, &edge.to)).collect();
    let graph = graph::from_edges(edges.keys().copied());
    graph::cycles(&graph).into_iter().filter_map(|component| report(&edges, &graph, &calls, &component)).collect()
}

/// Reports a strongly connected `component` through the shortest cycle that contains its weakest edge: the one
/// with the fewest symbols, then the first by its ends.
fn report(
    edges: &Edges<'_>,
    graph: &Graph<&str>,
    calls: &BTreeSet<(&SymbolKey, &SymbolKey)>,
    component: &[&str],
) -> Option<Finding> {
    let inside = |node: &str| component.binary_search(&node).is_ok();
    let ((from, to), weakest) = component
        .iter()
        .flat_map(|&from| {
            graph::targets(graph, from)
                .filter(move |&to| inside(to))
                .filter_map(move |to| edges.get(&(from, to)).map(|edge| ((from, to), edge)))
        })
        .min_by_key(|&((from, to), edge)| (edge.symbols.len(), from, to))?;
    let mut cycle = vec![from];
    cycle.extend(graph::shortest_path(graph, to, from, inside)?);

    // A walk over a tree needs both functions, whichever file holds them.
    let recursive = |used: &SymbolKey| {
        let back = edges.get(&(to, from)).into_iter().flat_map(|edge| &edge.symbols);
        back.into_iter().any(|&caller| calls.contains(&(caller, used)) && calls.contains(&(used, caller)))
    };
    if component.len() == 2 && weakest.symbols.iter().all(|&used| recursive(used)) {
        return None;
    }

    let names = |edge: &Edge<'_>| list_names(edge.symbols.iter().map(|symbol| &*symbol.name).collect::<BTreeSet<_>>());
    let mut evidence: Vec<String> = cycle
        .array_windows()
        .map(|&[a, b]| {
            let edge = edges.get(&(a, b))?;
            Some(format!("`{a}` uses {} from `{b}`", names(edge)))
        })
        .collect::<Option<Vec<_>>>()?;
    let others: Vec<&str> = component.iter().copied().filter(|node| !cycle.contains(node)).collect();
    if !others.is_empty() {
        evidence.push(format!(
            "{} more modules are tangled with these: {}",
            others.len(),
            list_names(others.iter().copied())
        ));
    }
    let needs = if weakest.symbols.len() == 1 { "it" } else { "them" };
    Some(Finding {
        rule: &RULE,
        key: format!("modules:{}", component.join(",")),
        at: weakest.first_use.clone(),
        message: format!("modules depend on each other in a cycle: {}", cycle.join(" → ")),
        evidence,
        fix: format!(
            "break the cycle where `{from}` uses `{to}`: it needs only {}; move {needs} out of `{to}`, into `{from}` \
             or into a new module that does not depend on `{from}`",
            names(weakest),
        ),
        legit_if: "the files are one unit that is always loaded and changed together".to_owned(),
        autofix: Vec::new(),
    })
}
