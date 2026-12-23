use std::collections::{BTreeMap, BTreeSet};
use std::iter;

use tsuka_semantic::facts::{Import, Location};

use super::{Check, STATE, list_names};
use crate::graph::{self, Graph};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "module-cycle",
    profile: Profile::Architecture,
    category: STATE,
    summary: "Runtime import cycles between files or sibling directories.",
    check: Check(check),
    checks_tests: false,
};

/// The values one module or directory uses from another.
struct Edge<'a> {
    symbols: BTreeSet<&'a str>,
    first_use: &'a Location,
}

type Edges<'a> = BTreeMap<(&'a str, &'a str), Edge<'a>>;

#[derive(Clone, Copy)]
enum CycleScope {
    Modules,
    Directories,
}

impl CycleScope {
    fn label(self) -> &'static str {
        match self {
            CycleScope::Modules => "modules",
            CycleScope::Directories => "directories",
        }
    }
}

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
            let name = reference.to.name.as_ref();
            edges
                .entry((from, to))
                .and_modify(|edge| {
                    edge.symbols.insert(name);
                    edge.first_use = edge.first_use.min(&reference.at);
                })
                .or_insert_with(|| Edge { symbols: BTreeSet::from([name]), first_use: &reference.at });
        }
    }

    let mut findings = Vec::new();
    let mut component_of = BTreeMap::new();
    let graph = graph::from_edges(edges.keys().copied());
    for (id, component) in graph::cycles(&graph).into_iter().enumerate() {
        component_of.extend(component.iter().map(|&file| (file, id)));
        findings.extend(report(CycleScope::Modules, &edges, &graph, &component));
    }
    // A cycle of files already explains the cycle it makes between their directories.
    edges
        .retain(|(from, to), _| component_of.get(from).is_none_or(|component| component_of.get(to) != Some(component)));
    findings.extend(directory_cycles(&edges));
    findings
}

/// Cycles between sibling directories, built from the uses between files in different subdirectories.
fn directory_cycles(file_edges: &Edges<'_>) -> Vec<Finding> {
    let mut by_parent: BTreeMap<&str, Edges<'_>> = BTreeMap::new();
    for (&(from, to), edge) in file_edges {
        let Some((parent, from_dir, to_dir)) = sibling_dirs(from, to) else {
            continue;
        };
        merge(by_parent.entry(parent).or_default(), (from_dir, to_dir), edge);
    }

    let mut findings = Vec::new();
    for edges in by_parent.into_values() {
        let graph = graph::from_edges(edges.keys().copied());
        for component in graph::cycles(&graph) {
            findings.extend(report(CycleScope::Directories, &edges, &graph, &component));
        }
    }
    findings
}

fn merge<'a>(edges: &mut Edges<'a>, key: (&'a str, &'a str), edge: &Edge<'a>) {
    let merged = edges.entry(key).or_insert_with(|| Edge { symbols: BTreeSet::new(), first_use: edge.first_use });
    merged.symbols.extend(&edge.symbols);
    merged.first_use = merged.first_use.min(edge.first_use);
}

/// For two file paths in different sibling subdirectories under a shared parent directory, returns
/// `(parent_dir, from_subdir, to_subdir)` as slices of `from` and `to`.
fn sibling_dirs<'a>(from: &'a str, to: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let dirs = |path| iter::successors(parent_dir(path), |dir| parent_dir(dir));
    dirs(from).find_map(|from_dir| {
        let parent = parent_dir(from_dir);
        let to_dir = dirs(to).find(|dir| parent_dir(dir) == parent)?;
        (from_dir != to_dir).then_some((parent.unwrap_or(""), from_dir, to_dir))
    })
}

fn parent_dir(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

/// Reports a strongly connected `component` through the shortest cycle that contains its weakest edge: the one
/// with the fewest symbols, then the first by its ends.
fn report(scope: CycleScope, edges: &Edges<'_>, graph: &Graph<&str>, component: &[&str]) -> Option<Finding> {
    let what = scope.label();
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

    let mut evidence: Vec<String> = cycle
        .array_windows()
        .map(|&[a, b]| {
            let edge = edges.get(&(a, b))?;
            let symbols = list_names(edge.symbols.iter().copied());
            Some(format!("`{a}` uses {symbols} from `{b}`"))
        })
        .collect::<Option<Vec<_>>>()?;
    let others: Vec<&str> = component.iter().copied().filter(|node| !cycle.contains(node)).collect();
    if !others.is_empty() {
        evidence.push(format!(
            "{} more {what} are tangled with these: {}",
            others.len(),
            list_names(others.iter().copied())
        ));
    }
    let needs = if weakest.symbols.len() == 1 { "it" } else { "them" };
    Some(Finding {
        rule: &RULE,
        key: format!("{what}:{}", component.join(",")),
        at: weakest.first_use.clone(),
        message: format!("{what} depend on each other in a cycle: {}", cycle.join(" → ")),
        evidence,
        fix: format!(
            "break the cycle where `{from}` uses `{to}`: it needs only {}; move {needs} out of `{to}`, into `{from}` \
             or into a new module that does not depend on `{from}`",
            list_names(weakest.symbols.iter().copied()),
        ),
        legit_if: "the files are one unit that is always loaded and changed together".to_owned(),
        autofix: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_dirs_handles_leading_slash_utf8_paths() {
        assert_eq!(sibling_dirs("/日本/a/x.ts", "/日本/b/y.ts"), Some(("/日本", "/日本/a", "/日本/b")));
        assert_eq!(sibling_dirs("/a/x.ts", "/b/y.ts"), Some(("", "/a", "/b")));
        assert_eq!(sibling_dirs("src/a/x.ts", "src/b/y.ts"), Some(("src", "src/a", "src/b")));
        assert_eq!(sibling_dirs("a/x.ts", "b/y.ts"), Some(("", "a", "b")));
        assert_eq!(sibling_dirs("src/a/deep/x.ts", "src/b/y.ts"), Some(("src", "src/a", "src/b")));
        assert_eq!(sibling_dirs("src/a/x.ts", "src/a/sub/y.ts"), None);
        assert_eq!(sibling_dirs("/a/x.ts", "/a/y.ts"), None);
        assert_eq!(sibling_dirs("x.ts", "a/y.ts"), None);
    }
}
