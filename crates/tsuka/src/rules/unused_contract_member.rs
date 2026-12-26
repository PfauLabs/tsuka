use std::collections::{BTreeMap, BTreeSet};
use std::iter;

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
    let mut sub_interfaces: BTreeMap<&SymbolKey, Vec<&Interface>> = BTreeMap::new();
    for interface in index.interfaces.values() {
        for base in &interface.extends {
            sub_interfaces.entry(base).or_default().push(interface);
        }
    }
    let mut modules: Option<Modules<'_>> = None;
    let mut findings = Vec::new();
    for interface in index.interfaces.values() {
        let key = &interface.key;
        if interface.callable || is_exposed_interface(index, interface) {
            continue;
        }
        let Some(classes) = index.implementers.get(key) else {
            continue;
        };
        let subs = transitive_sub_interfaces(&sub_interfaces, key);
        if subs.iter().any(|sub| is_exposed_interface(index, sub)) {
            continue;
        }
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
                    && !member.is_phantom
                    && !member_used_on(index, member, classes)
                    && !used_on_sub_interfaces(index, &subs, &member.key.name)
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

fn is_exposed_interface(index: &Index<'_>, interface: &Interface) -> bool {
    let key = &interface.key;
    index.is_public(key)
        || index.read_whole(key)
        || index.refs_of(key).iter().any(|reference| matches!(reference.kind, RefKind::Keys { .. }))
}

fn transitive_sub_interfaces<'a>(
    sub_interfaces: &BTreeMap<&'a SymbolKey, Vec<&'a Interface>>,
    root: &'a SymbolKey,
) -> Vec<&'a Interface> {
    if !sub_interfaces.contains_key(root) {
        return Vec::new();
    }
    let mut seen = BTreeSet::from([root]);
    let mut stack = vec![root];
    let mut result = Vec::new();
    while let Some(cur) = stack.pop() {
        let Some(children) = sub_interfaces.get(cur) else {
            continue;
        };
        for &sub in children {
            if seen.insert(&sub.key) {
                result.push(sub);
                stack.push(&sub.key);
            }
        }
    }
    result
}

fn member_used_on(index: &Index<'_>, member: &Member, classes: &[&Class]) -> bool {
    !index.refs_of(&member.key).is_empty()
        || index.field_read_structurally(&member.key)
        || used_on_union(index, classes, &member.key.name)
}

fn used_on_sub_interfaces(index: &Index<'_>, subs: &[&Interface], name: &str) -> bool {
    subs.iter().any(|sub| {
        let sub_classes = index.implementers.get(&sub.key).map_or(&[][..], Vec::as_slice);
        sub.members
            .iter()
            .filter(|sub_member| sub_member.key.name.as_ref() == name)
            .any(|sub_member| member_used_on(index, sub_member, sub_classes))
    })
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
    let family: Vec<&Class> =
        classes.iter().flat_map(|class| iter::once(*class).chain(index.subclasses(&class.key))).collect();
    let direct: BTreeSet<&Location> = family
        .iter()
        .flat_map(|class| &class.members)
        .filter(|implemented| &implemented.key.name == name)
        .flat_map(|implemented| index.refs_of(&implemented.key))
        .map(|reference| &reference.at)
        .collect();
    let structurally_used_on_class = family
        .iter()
        .flat_map(|class| &class.members)
        .filter(|implemented| &implemented.key.name == name)
        .any(|implemented| index.field_read_structurally(&implemented.key));
    let public = family.iter().any(|class| index.is_public(&class.key));
    let keep_on_classes = !direct.is_empty() || structurally_used_on_class || public;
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
    } else if public {
        (
            format!("code outside the project may use `{name}` on {implementers}"),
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
    if index.ancestors(&class.key).skip(1).any(|base| base.members.iter().any(|m| m.key.name.as_ref() == name)) {
        return true;
    }
    let mut seen = BTreeSet::from([interface]);
    let mut stack: Vec<&SymbolKey> =
        class.implements.iter().map(|other| &other.target).filter(|target| seen.insert(target)).collect();
    while let Some(key) = stack.pop() {
        let Some(other) = index.interfaces.get(key) else {
            continue;
        };
        if other.members.iter().any(|m| m.key.name.as_ref() == name) {
            return true;
        }
        for super_key in &other.extends {
            if seen.insert(super_key) {
                stack.push(super_key);
            }
        }
    }
    false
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
    #[test]
    fn structural_read_on_implementing_class_keeps_class_method_in_autofix() {
        let findings = super::super::tests::check_project(
            "unused-contract-structural-class",
            &["unused-contract-member"],
            &[
                (
                    "store.ts",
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
                ),
                (
                    "main.ts",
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
                ),
            ],
        );

        assert_eq!(findings.len(), 1, "findings: {findings:?}");
        let finding = &findings[0];
        assert_eq!(finding.message, "`Store.size` is never used through `Store`");
        assert_eq!(finding.fix, "remove `size` from `Store`; the classes keep it");
        assert_eq!(
            finding.autofix.len(),
            1,
            "must only delete Store.size, not MemoryStore.size: {:?}",
            finding.autofix
        );
    }

    #[test]
    fn declaration_merged_sub_interface_preserves_extends_and_blocks_autofix() {
        let findings = super::super::tests::check_project(
            "unused-contract-merged-extends",
            &["unused-contract-member"],
            &[(
                "di.ts",
                r#"
export interface BaseService {
  ping(): void;
}

export const SubService = "sub";
export interface SubService extends BaseService {
  pong(): void;
}

export class ImplA implements BaseService {
  ping() {}
}

export class ImplB implements BaseService {
  ping() {}
}

export function boot() {
  new ImplA().ping();
  new ImplB().ping();
  return SubService;
}
"#,
            )],
        );

        assert_eq!(findings.len(), 1, "findings: {findings:?}");
        assert_eq!(findings[0].message, "no member of `BaseService` is used through `BaseService`");
        assert!(
            findings[0].autofix.is_empty(),
            "must not autofix-delete BaseService extended by merged SubService: {:?}",
            findings[0].autofix
        );
    }

    #[test]
    fn declared_by_other_super_walks_transitive_super_interfaces() {
        let findings = super::super::tests::check_project(
            "unused-contract-transitive-super",
            &["unused-contract-member"],
            &[(
                "store.ts",
                r#"
export interface Store {
  get(key: string): string | undefined;
  size(): number;
}

export interface Measurable {
  size(): number;
}

export interface ExtendedMeasurable extends Measurable {
  label(): string;
}

export class MemoryStore implements Store, ExtendedMeasurable {
  get(_key: string) { return undefined; }
  size() { return 1; }
  label() { return "mem"; }
}

export class NoStore implements Store {
  get(_key: string) { return undefined; }
  size() { return 0; }
}

export function run(store: Store, ext: ExtendedMeasurable) {
  return [store.get("a"), ext.label()];
}

run(new MemoryStore(), new MemoryStore());
run(new NoStore(), new MemoryStore());
"#,
            )],
        );

        let store_size = findings.iter().find(|f| f.message == "`Store.size` is never used through `Store`");
        let finding = store_size.unwrap_or_else(|| panic!("expected Store.size finding in {findings:?}"));
        // Should delete Store.size and NoStore.size, but NOT MemoryStore.size (required transitively via ExtendedMeasurable -> Measurable).
        assert_eq!(
            finding.autofix.len(),
            2,
            "expected Store.size + NoStore.size deletions only, got: {:?}",
            finding.autofix
        );
    }

    #[test]
    fn overloaded_interface_method_emits_one_finding_without_interface_delete_autofix() {
        let findings = super::super::tests::check_project(
            "unused-contract-overloaded",
            &["unused-contract-member"],
            &[(
                "store.ts",
                r#"
export interface Store {
  get(key: string): string | undefined;
  find(key: string): string | undefined;
  find(key: number): string | undefined;
}

export class MemoryStore implements Store {
  get(_key: string) { return undefined; }
  find(_key: string | number) { return undefined; }
}

export class NoStore implements Store {
  get(_key: string) { return undefined; }
  find(_key: string | number) { return undefined; }
}

export function run(store: Store) {
  return store.get("a");
}

run(new MemoryStore());
run(new NoStore());
"#,
            )],
        );

        assert_eq!(findings.len(), 1, "expected 1 finding for overloaded find, got: {findings:?}");
        assert_eq!(findings[0].message, "`Store.find` is never used through `Store`");
        // Must NOT delete only 1 of 2 interface overloads; only the 2 class implementations (lines 9 & 14).
        assert_eq!(
            findings[0].autofix.len(),
            2,
            "expected only class method deletions (no partial overload deletion): {:?}",
            findings[0].autofix
        );
        for op in &findings[0].autofix {
            let crate::fix::FixOp::DeleteDeclaration(loc) = op else {
                panic!("unexpected fix op: {op:?}");
            };
            assert!(loc.line >= 8, "must not delete interface overload at line {}: {op:?}", loc.line);
        }
    }

    #[test]
    fn phantom_brand_handles_exact_types_only() {
        let findings = super::super::tests::check_project(
            "unused-contract-phantom-types",
            &["unused-contract-member"],
            &[(
                "brands.ts",
                r#"
type UndefAlias = undefined;

export interface Branded {
  readonly undefBrand: undefined;
  readonly neverBrand: never;
  readonly symBrand: unique symbol;
  readonly aliasBrand: UndefAlias;
  readonly voidProp: void;
  readonly literalProp: "tag";
  readonly unionProp: string | undefined;
  mutableUndef: undefined;
  keep(): void;
}

export class ImplA implements Branded {
  readonly undefBrand: undefined;
  declare readonly neverBrand: never;
  declare readonly symBrand: unique symbol;
  readonly aliasBrand: UndefAlias = undefined;
  readonly voidProp: void = undefined;
  readonly literalProp = "tag" as const;
  readonly unionProp: string | undefined = undefined;
  mutableUndef: undefined = undefined;
  keep() {}
}

export class ImplB implements Branded {
  readonly undefBrand: undefined;
  declare readonly neverBrand: never;
  declare readonly symBrand: unique symbol;
  readonly aliasBrand: UndefAlias = undefined;
  readonly voidProp: void = undefined;
  readonly literalProp = "tag" as const;
  readonly unionProp: string | undefined = undefined;
  mutableUndef: undefined = undefined;
  keep() {}
}

export function use(b: Branded) {
  b.keep();
}

use(new ImplA());
use(new ImplB());
"#,
            )],
        );

        let reported: Vec<&str> = findings.iter().map(|f| f.message.as_str()).collect();
        assert_eq!(
            reported,
            [
                "`Branded.voidProp` is never used through `Branded`",
                "`Branded.literalProp` is never used through `Branded`",
                "`Branded.unionProp` is never used through `Branded`",
                "`Branded.mutableUndef` is never used through `Branded`",
            ],
            "reported: {reported:#?}"
        );
    }

    #[test]
    fn a_member_that_a_subclass_uses_stays_on_the_classes() {
        let findings = super::super::tests::check_project(
            "unused-contract-subclass",
            &["unused-contract-member"],
            &[
                (
                    "sync.ts",
                    r#"
export interface Sync {
  run(): void;
  diff(): string;
}

export abstract class BaseSync implements Sync {
  run() {}
  abstract diff(): string;
}

export class UserSync extends BaseSync {
  diff() { return "users"; }
}

export class NoSync implements Sync {
  run() {}
  diff() { return ""; }
}
"#,
                ),
                (
                    "main.ts",
                    r#"
import { NoSync, UserSync, type Sync } from "./sync.js";

const start = (sync: Sync) => sync.run();
const users = new UserSync();
start(users);
start(new NoSync());
users.diff();
"#,
                ),
            ],
        );
        let fixes: Vec<&str> = findings.iter().map(|finding| finding.fix.as_str()).collect();
        assert_eq!(fixes, ["remove `diff` from `Sync`; the classes keep it"]);
    }
}
