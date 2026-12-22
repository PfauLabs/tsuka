use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Import, TypeShape};

use super::{Check, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "type-clone",
    profile: Profile::Experimental,
    category: "Duplication",
    summary: "Interfaces and object type aliases in different files that declare the exact same fields and types.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut groups: BTreeMap<(u64, usize), Vec<&TypeShape>> = BTreeMap::new();
    for file in index.production_files() {
        for shape in &file.type_shapes {
            groups.entry((shape.hash, shape.field_count)).or_default().push(shape);
        }
    }
    let mut dir_graph: Option<BTreeMap<&str, BTreeSet<&str>>> = None;
    let mut findings = Vec::new();
    for mut shapes in groups.into_values().filter(|shapes| shapes.len() > 1) {
        let distinct_files: BTreeSet<&str> = shapes.iter().map(|shape| shape.key.file.as_ref()).collect();
        if distinct_files.len() < 2 {
            continue;
        }
        // Prefer a non-deprecated, non-DTO/protocol, public, exported, non-legacy declaration as canonical home.
        shapes.sort_by_key(|&shape| {
            let is_pub = index.is_public(&shape.key) || index.is_public_input(&shape.key);
            (
                shape.deprecated,
                is_protocol_or_dto(shape),
                !is_pub,
                !shape.exported,
                is_legacy_filename(&shape.key.file),
                &shape.key.file,
                shape.at.line,
                &shape.key.name,
                shape.key.pos,
            )
        });
        let Some((&canonical, rest)) = shapes.split_first() else {
            continue;
        };
        let canonical_proto = is_protocol_or_dto(canonical);
        let reportable: Vec<&TypeShape> = rest
            .iter()
            .copied()
            .filter(|shape| {
                shape.key.file != canonical.key.file
                    && !index.is_public(&shape.key)
                    && !index.is_public_input(&shape.key)
                    && is_protocol_or_dto(shape) == canonical_proto
                    && can_import_canonical(shape, canonical, &mut dir_graph, index)
            })
            .collect();
        for &dup in &reportable {
            let others: Vec<_> =
                reportable.iter().filter(|other| other.key != dup.key).map(|other| &other.at).collect();
            let mut evidence = vec![format!(
                "all {} properties match `{}` at {} in name, optionality, readonly modifier, and resolved type",
                dup.field_count, canonical.key.name, canonical.at
            )];
            if !others.is_empty() {
                evidence.push(format!("other copies: {}", list(others)));
            }
            findings.push(Finding {
                rule: &RULE,
                key: key(&dup.key.file, &dup.key.name),
                at: dup.at.clone(),
                message: format!(
                    "`{}` declares the same {} fields as `{}` in {}",
                    dup.key.name, dup.field_count, canonical.key.name, canonical.at.file
                ),
                evidence,
                fix: fix(canonical, dup),
                legit_if: "the two types represent separate domain models or boundary DTOs meant to evolve \
                           independently"
                    .to_owned(),
                autofix: Vec::new(),
            });
        }
    }
    findings
}

fn is_protocol_or_dto(shape: &TypeShape) -> bool {
    shape.key.name.ends_with("Dto")
        || shape.key.name.ends_with("DTO")
        || shape.key.file.contains(".protocol.")
        || shape.key.file.contains("/protocol/")
        || shape.key.file.starts_with("protocol/")
}

fn is_legacy_filename(file: &str) -> bool {
    file.contains("Conversion") || file.contains("Legacy") || file.contains("Compat")
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn is_ancestor_dir(ancestor: &str, descendant: &str) -> bool {
    if ancestor.is_empty() {
        return !descendant.is_empty();
    }
    descendant.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
}

fn build_dir_graph<'a>(index: &Index<'a>) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut graph: BTreeMap<&'a str, BTreeSet<&'a str>> = BTreeMap::new();
    for file in index.production_files() {
        for reference in &file.refs {
            if reference.import == Import::None {
                continue;
            }
            let from_dir = dir_of(&reference.at.file);
            let to_dir = dir_of(&reference.to.file);
            if from_dir != to_dir {
                graph.entry(from_dir).or_default().insert(to_dir);
            }
        }
    }
    graph
}

fn can_reach<'a>(graph: &BTreeMap<&'a str, BTreeSet<&'a str>>, start: &'a str, target: &'a str) -> bool {
    let mut visited = BTreeSet::from([start]);
    let mut stack = vec![start];
    while let Some(cur) = stack.pop() {
        let Some(neighbors) = graph.get(cur) else {
            continue;
        };
        for &next in neighbors {
            if next == target {
                return true;
            }
            if visited.insert(next) {
                stack.push(next);
            }
        }
    }
    false
}

fn can_import_canonical<'a>(
    dup: &'a TypeShape,
    canonical: &'a TypeShape,
    dir_graph: &mut Option<BTreeMap<&'a str, BTreeSet<&'a str>>>,
    index: &Index<'a>,
) -> bool {
    let dup_dir = dir_of(&dup.key.file);
    let canonical_dir = dir_of(&canonical.key.file);
    if dup_dir == canonical_dir || dup.key.name == canonical.key.name || is_ancestor_dir(canonical_dir, dup_dir) {
        return true;
    }
    let graph = dir_graph.get_or_insert_with(|| build_dir_graph(index));
    can_reach(graph, dup_dir, canonical_dir)
}

fn fix(canonical: &TypeShape, dup: &TypeShape) -> String {
    let file = &canonical.at.file;
    if canonical.exported {
        format!("import `{}` from `{file}` instead, and remove `{}`", canonical.key.name, dup.key.name)
    } else {
        format!(
            "export `{}` from `{file}` (or move it to a shared module) and import it instead of `{}`",
            canonical.key.name, dup.key.name
        )
    }
}
