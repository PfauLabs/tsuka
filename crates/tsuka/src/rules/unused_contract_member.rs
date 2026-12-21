use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Class, ImplementsEntry, Interface, Location, Member, RefKind, SymbolKey};

use super::single_impl_abstraction::{self, Modules};
use super::{Check, OVERWIDE, key, list, list_names};
use crate::fix::FixOp;
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "unused-contract-member",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Interface members that no code uses through the interface.",
    check: Check(check),
    checks_tests: false,
};

/// Interfaces that classes implement. An interface no class implements describes data, and its unused members
/// are a matter for other linters.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut modules: Option<Modules<'_>> = None;
    let mut findings = Vec::new();
    for interface in index.interfaces.values() {
        let key = &interface.key;
        if interface.callable
            || index.is_public(key)
            || index.read_whole(key)
            || index.refs_of(key).iter().any(|reference| matches!(reference.kind, RefKind::Keys { .. }))
        {
            continue;
        }
        let Some(classes) = index.implementers.get(key) else {
            continue;
        };
        // If `single-impl-abstraction` reports the whole interface (i.e. it is not a dependency-inversion port),
        // its members need no finding of their own.
        if let [only] = classes.as_slice()
            && single_impl_abstraction::is_sole_implementation(index, key, only)
            && !modules.get_or_insert_with(|| Modules::new(index)).is_port(index, key, &only.key.file)
        {
            continue;
        }
        let unused: Vec<&Member> = interface
            .members
            .iter()
            .filter(|member| {
                !member.inherited
                    && index.refs_of(&member.key).is_empty()
                    && !index.field_read_structurally(&member.key)
                    && !used_on_union(index, classes, &member.key.name)
            })
            .collect();
        if !unused.is_empty() && unused.len() == interface.members.len() {
            findings.push(unused_interface(index, interface, classes));
        } else {
            findings.extend(unused.into_iter().map(|member| unused_member(index, interface, member, classes)));
        }
    }
    findings
}

fn unused_interface(index: &Index<'_>, interface: &Interface, classes: &[&Class]) -> Finding {
    let name = &interface.key.name;
    let implementers = list_names(classes.iter().map(|class| class.key.name.as_ref()));
    let implements: Vec<&ImplementsEntry> = classes
        .iter()
        .flat_map(|class| class.implements.iter().filter(|entry| entry.target == interface.key))
        .collect();
    let refs = index.refs_of(&interface.key);
    let only_class_implements = !index.extended_interfaces.contains(&interface.key)
        && !implements.is_empty()
        && refs.len() == implements.len()
        && refs.iter().all(|reference| reference.kind == RefKind::Implements);
    let mut autofix = Vec::new();
    if only_class_implements {
        autofix.push(FixOp::DeleteDeclaration(interface.decl_extent.clone()));
        autofix.extend(implements.into_iter().cloned().map(FixOp::RemoveImplements));
        autofix.extend(
            index.import_bindings_of(&interface.key).iter().map(|&binding| FixOp::RemoveImport(binding.clone())),
        );
    }
    Finding {
        rule: &RULE,
        key: key(&interface.key.file, name),
        at: interface.at.clone(),
        message: format!("no member of `{name}` is used through `{name}`"),
        evidence: vec![
            format!(
                "{implementers} implement `{name}`, but no code, tests included, reaches a member through it or reads \
                 one by name from a value of another type"
            ),
            format!("`{name}` is not reachable from an entry point"),
        ],
        fix: format!("remove `{name}` and its `implements` clauses; where it is named as a type, name the classes"),
        legit_if: format!(
            "code outside the project uses the classes through `{name}`; then export it from an entry point"
        ),
        autofix,
    }
}

fn unused_member(index: &Index<'_>, interface: &Interface, member: &Member, classes: &[&Class]) -> Finding {
    let contract = &interface.key.name;
    let name = &member.key.name;
    let implementers = list_names(classes.iter().map(|class| class.key.name.as_ref()));
    let direct: BTreeSet<&Location> = classes
        .iter()
        .flat_map(|class| &class.members)
        .filter(|implemented| &implemented.key.name == name)
        .flat_map(|implemented| index.refs_of(&implemented.key))
        .map(|reference| &reference.at)
        .collect();
    let structurally_used_on_class = classes
        .iter()
        .flat_map(|class| &class.members)
        .filter(|implemented| &implemented.key.name == name)
        .any(|implemented| index.field_read_structurally(&implemented.key));
    let keep_on_classes = !direct.is_empty() || structurally_used_on_class;
    let autofix = member_autofix(index, interface, member, classes, keep_on_classes);
    let (used, fix) = if !direct.is_empty() {
        (
            format!("code uses `{name}` on the classes directly, at {}", list(direct)),
            format!("remove `{name}` from `{contract}`; the classes keep it"),
        )
    } else if structurally_used_on_class {
        (
            format!("code reads `{name}` structurally on {implementers}"),
            format!("remove `{name}` from `{contract}`; the classes keep it"),
        )
    } else {
        (
            format!("nothing uses `{name}` on {implementers} either"),
            format!("remove `{name}` from `{contract}` and from the classes"),
        )
    };
    Finding {
        rule: &RULE,
        key: key(&interface.key.file, format_args!("{contract}.{name}")),
        at: member.at.clone(),
        message: format!("`{contract}.{name}` is never used through `{contract}`"),
        evidence: vec![
            format!(
                "{implementers} implement `{contract}`, but no code, tests included, reaches `{name}` through it or \
                 reads `{name}` by name from a value of another type"
            ),
            used,
            format!("`{contract}` is not reachable from an entry point"),
        ],
        fix,
        legit_if: format!(
            "code outside the project calls `{name}` through `{contract}`; then export `{contract}` from an entry point"
        ),
        autofix,
    }
}

fn member_autofix(
    index: &Index<'_>,
    interface: &Interface,
    member: &Member,
    classes: &[&Class],
    keep_on_classes: bool,
) -> Vec<FixOp> {
    let mut ops: Vec<FixOp> = member.decl_extent.iter().cloned().map(FixOp::DeleteDeclaration).collect();
    if keep_on_classes {
        return ops;
    }
    let name = member.key.name.as_ref();
    for class in classes {
        if declared_by_other_super(index, class, &interface.key, name) {
            continue;
        }
        for implemented in class.members.iter().filter(|m| m.key.name.as_ref() == name) {
            if !implemented.decorated
                && !implemented.is_override
                && implemented.pure_initializer
                && let Some(decl) = &implemented.decl_extent
            {
                ops.push(FixOp::DeleteDeclaration(decl.clone()));
            }
        }
    }
    ops
}

fn declared_by_other_super(index: &Index<'_>, class: &Class, interface: &SymbolKey, name: &str) -> bool {
    index.ancestors(&class.key).skip(1).any(|base| base.members.iter().any(|m| m.key.name.as_ref() == name))
        || class
            .implements
            .iter()
            .filter(|other| other.target != *interface)
            .filter_map(|other| index.interfaces.get(&other.target))
            .any(|other| other.members.iter().any(|m| m.key.name.as_ref() == name))
}

/// When TypeScript infers a value as a union of implementing classes (`A | B`), accessing `x.member` resolves to
/// both `A.member` and `B.member` at the same location rather than `Interface.member`. Tracking the first owning
/// class prevents a single class with get/set accessors or method overloads from counting twice.
fn used_on_union(index: &Index<'_>, classes: &[&Class], name: &str) -> bool {
    let mut first_owner: BTreeMap<&Location, &SymbolKey> = BTreeMap::new();
    for class in classes {
        for member in class.members.iter().filter(|member| member.key.name.as_ref() == name) {
            for reference in index.refs_of(&member.key) {
                if *first_owner.entry(&reference.at).or_insert(&class.key) != &class.key {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use crate::{Options, check};

    #[test]
    fn structural_read_on_implementing_class_keeps_class_method_in_autofix() {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let dir = base.join("tsuka-unit").join(format!("unused-contract-structural-class-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
        std::fs::write(
            dir.join("src/store.ts"),
            r#"
export interface Store {
  get(key: string): string | undefined;
  size(): number;
}

export class MemoryStore implements Store {
  get(_key: string) { return undefined; }
  size() { return 1; }
  extra() {}
}

export class NoStore implements Store {
  get(_key: string) { return undefined; }
  size() { return 0; }
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("src/main.ts"),
            r#"
import { MemoryStore, NoStore, type Store } from "./store.js";

function read(store: Store, key: string) {
  return store.get(key);
}

function inspect(target: { size(): number; extra(): void }) {
  return target.size();
}

const memory = new MemoryStore();
read(memory, "a");
read(new NoStore(), "b");
inspect(memory);
"#,
        )
        .unwrap();

        let options =
            Options { rules: BTreeSet::from(["unused-contract-member"]), checkers: Some(1), ..Options::default() };
        let outcome = check(&dir, &options).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(outcome.findings.len(), 1, "findings: {:?}", outcome.findings);
        let finding = &outcome.findings[0];
        assert_eq!(finding.message, "`Store.size` is never used through `Store`");
        assert_eq!(finding.fix, "remove `size` from `Store`; the classes keep it");
        assert_eq!(
            finding.autofix.len(),
            1,
            "must only delete Store.size, not MemoryStore.size: {:?}",
            finding.autofix
        );
    }
}
