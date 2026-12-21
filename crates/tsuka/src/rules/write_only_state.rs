use tsuka_semantic::facts::{Class, Location, Member, MemberKind, Ref, RefKind, SymbolKey, Visibility};

use super::{Check, STATE, key, list};
use crate::fix::FixOp;
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "write-only-state",
    profile: Profile::Experimental,
    category: STATE,
    summary: "Class fields and exported variables that code writes and nothing reads.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for class in index.classes.values() {
        if class.decorated || index.is_public(&class.key) || index.read_whole(&class.key) {
            continue;
        }
        let subs = index.subclasses(&class.key);
        if subs.iter().any(|sub| sub.decorated || index.is_public(&sub.key) || index.read_whole(&sub.key)) {
            continue;
        }
        for field in &class.members {
            if field.kind != MemberKind::Field
                || field.decorated
                || field.inherited
                || index.field_read_structurally(&field.key)
                || (field.visibility != Visibility::Private && has_subclass_read(index, &subs, field))
            {
                continue;
            }
            // `constructor(readonly x: T)` sets `x` on every `new`, and a plain `x` in the constructor reads the
            // parameter, not the field.
            let state =
                if field.decl_extent.is_none() { State::ParameterProperty(&field.key.name) } else { State::Field };
            let Some(summary) = only_writes(index, &field.key, state) else {
                continue;
            };
            // Private scalar fields are left to the compiler (`noUnusedLocals`); private collections are checked
            // because mutator calls (`this.cache.set(...)`) look like reads to the compiler.
            if field.visibility == Visibility::Private && !summary.has_mutate {
                continue;
            }
            if summary.has_mutate
                && (field.decl_extent.is_none()
                    || !field.fresh_collection_init
                    || !writes_are_fresh_collections(&summary.writes))
            {
                continue;
            }
            let name = format!("{}.{}", class.key.name, field.key.name);
            let autofix = if summary.has_mutate || has_subclass_override(&subs, field) {
                Vec::new()
            } else {
                pure_autofix(
                    field.decl_extent.as_ref().filter(|_| field.pure_initializer && !summary.has_mapped),
                    &summary.writes,
                )
            };
            findings.push(report(
                key(&field.key.file, &name),
                &name,
                &field.at,
                state,
                &summary.writes,
                &class.key.name,
                autofix,
            ));
        }
    }
    for file in &index.facts.files {
        for variable in &file.mutable_exports {
            if !index.is_public(&variable.key)
                && let Some(summary) = only_writes(index, &variable.key, State::Field)
                && (!summary.has_mutate
                    || (variable.fresh_collection_init && writes_are_fresh_collections(&summary.writes)))
            {
                let name = &variable.key.name;
                let autofix = if summary.has_mutate {
                    Vec::new()
                } else {
                    pure_autofix(
                        variable.decl_extent.as_ref().filter(|_| variable.pure_initializer && !summary.has_mapped),
                        &summary.writes,
                    )
                };
                findings.push(report(
                    key(&variable.key.file, name),
                    name,
                    &variable.at,
                    State::Field,
                    &summary.writes,
                    name,
                    autofix,
                ));
            }
        }
        for shared in &file.shared_objects {
            if shared.properties.is_empty()
                && !index.is_public(&shared.key)
                && !index.read_whole(&shared.key)
                && let Some(summary) = only_writes(index, &shared.key, State::Field)
                && summary.has_mutate
                && writes_are_fresh_collections(&summary.writes)
            {
                let name = &shared.key.name;
                findings.push(report(
                    key(&shared.key.file, name),
                    name,
                    &shared.at,
                    State::Field,
                    &summary.writes,
                    name,
                    Vec::new(),
                ));
            }
        }
    }
    findings
}

/// Whether any subclass redeclares `field` (via `override`, normal field, or `declare`) and has a read on it.
fn has_subclass_read(index: &Index<'_>, subs: &[&Class], field: &Member) -> bool {
    let name = field.key.name.as_ref();
    subs.iter().any(|sub| {
        let member_read = sub.members.iter().any(|m| {
            m.kind == MemberKind::Field
                && m.visibility != Visibility::Private
                && m.is_static == field.is_static
                && m.key.name.as_ref() == name
                && (index.field_read_structurally(&m.key)
                    || index
                        .refs_of(&m.key)
                        .iter()
                        .any(|r| !(m.decl_extent.is_none() && r.direct_ident) && !is_write_or_mutate(r.kind)))
        });
        let ambient_read = !field.is_static
            && sub.ambient_fields.iter().any(|amb| {
                amb.name.as_ref() == name
                    && (index.field_read_structurally(amb)
                        || index.refs_of(amb).iter().any(|r| !is_write_or_mutate(r.kind)))
            });
        member_read || ambient_read
    })
}

/// Whether any subclass declares an `override` member with the same name as `field` (deleting the base field would
/// introduce TS4113).
fn has_subclass_override(subs: &[&Class], field: &Member) -> bool {
    let name = field.key.name.as_ref();
    subs.iter().any(|sub| {
        sub.members.iter().any(|m| m.is_override && m.is_static == field.is_static && m.key.name.as_ref() == name)
    })
}

/// The state a finding is about: a field or variable, or a field declared as a constructor parameter.
#[derive(Clone, Copy)]
enum State<'a> {
    Field,
    ParameterProperty(&'a str),
}

struct WriteSummary<'a> {
    writes: Vec<&'a Ref>,
    has_mapped: bool,
    has_mutate: bool,
}

fn is_write_or_mutate(kind: RefKind) -> bool {
    matches!(kind, RefKind::Write | RefKind::Mutate)
}

fn writes_are_fresh_collections(writes: &[&Ref]) -> bool {
    writes.iter().all(|reference| {
        reference.kind != RefKind::Write || reference.write.as_deref().is_some_and(|w| w.fresh_collection_rhs)
    })
}

/// Where the state is written or mutated, if nothing reads it, plus whether any write goes through a mapped type or
/// mutates a collection. Writes through a mapped type, such as `Partial<T>`, do not count: they fill in some other
/// object. A parameter property is written by its declaration, so it needs no other write, and its bare uses are the
/// parameter's.
fn only_writes<'a>(index: &Index<'a>, key: &SymbolKey, state: State<'_>) -> Option<WriteSummary<'a>> {
    let parameter_property = matches!(state, State::ParameterProperty(_));
    let refs: Vec<&Ref> = index
        .refs_of(key)
        .iter()
        .copied()
        .filter(|reference| !(parameter_property && reference.direct_ident))
        .collect();
    if (refs.is_empty() && !parameter_property) || refs.iter().any(|reference| !is_write_or_mutate(reference.kind)) {
        return None;
    }
    let writes: Vec<&Ref> = refs
        .iter()
        .copied()
        .filter(|reference| !reference.write.as_deref().is_some_and(|w| w.mapped_receiver))
        .collect();
    let has_mapped = writes.len() != refs.len();
    let has_mutate = writes.iter().any(|reference| reference.kind == RefKind::Mutate);
    (!writes.is_empty() || parameter_property).then_some(WriteSummary { writes, has_mapped, has_mutate })
}

fn pure_autofix(decl_extent: Option<&Location>, writes: &[&Ref]) -> Vec<FixOp> {
    let Some(declaration) = decl_extent else {
        return Vec::new();
    };
    let Some(statements): Option<Vec<&Location>> =
        writes.iter().map(|write| write.write.as_deref().and_then(|w| w.statement.as_ref())).collect()
    else {
        return Vec::new();
    };
    let mut ops = Vec::with_capacity(1 + statements.len());
    ops.push(FixOp::DeleteDeclaration(declaration.clone()));
    ops.extend(statements.into_iter().cloned().map(FixOp::DeleteCode));
    ops
}

/// `exported` is what an entry point would have to export for the state to be read outside the project.
fn report(
    key: String,
    name: &str,
    at: &Location,
    state: State<'_>,
    writes: &[&Ref],
    exported: &str,
    autofix: Vec<FixOp>,
) -> Finding {
    let written = match state {
        State::Field => format!("written at {}", list(writes.iter().map(|write| &write.at))),
        State::ParameterProperty(_) if writes.is_empty() => "set only by its constructor parameter".to_owned(),
        State::ParameterProperty(_) => {
            format!("set by its constructor parameter and written at {}", list(writes.iter().map(|write| &write.at)))
        }
    };
    let fix = match state {
        State::Field => format!("remove `{name}` and the assignments to it"),
        State::ParameterProperty(parameter) if writes.is_empty() => {
            format!("make `{parameter}` a plain constructor parameter: drop its `readonly` or access modifier")
        }
        State::ParameterProperty(parameter) => format!(
            "make `{parameter}` a plain constructor parameter: drop its `readonly` or access modifier, and remove \
             the assignments to it"
        ),
    };
    Finding {
        rule: &RULE,
        key,
        at: at.clone(),
        message: format!("`{name}` is written but never read"),
        evidence: vec![
            written,
            format!(
                "no code, tests included, reads it by name or reads the whole object; `{exported}` is not reachable \
                 from an entry point"
            ),
        ],
        fix,
        legit_if: format!(
            "code outside the project reads it, then export `{exported}` from an entry point; or a serializer or \
             framework reads it without naming it"
        ),
        autofix,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unread_base_field_with_subclass_override_disables_autofix() {
        let findings = super::super::tests::check_project(
            "write-only-subclass-override-autofix",
            &["write-only-state"],
            &[(
                "nodes.ts",
                r#"
class BaseNode {
  tag: string;
  constructor(tag: string) {
    this.tag = tag;
  }
}

class SubNode extends BaseNode {
  override tag: "a" | "b" = "a";
}

export function make(): void {
  new SubNode("a");
}
"#,
            )],
        );

        assert_eq!(findings.len(), 1, "findings: {findings:?}");
        assert_eq!(findings[0].message, "`BaseNode.tag` is written but never read");
        assert!(
            findings[0].autofix.is_empty(),
            "must not emit autofix when a subclass overrides the field: {:?}",
            findings[0].autofix
        );
    }

    #[test]
    fn transitive_subclass_read_silences_base_field() {
        let findings = super::super::tests::check_project(
            "write-only-transitive-subclass",
            &["write-only-state"],
            &[(
                "hierarchy.ts",
                r#"
class Root {
  protected source: unknown;
  constructor(source: unknown) {
    this.source = source;
  }
}

class Mid extends Root {}

class Leaf extends Mid {
  declare source: string;
  read(): string {
    return this.source;
  }
}

export function run(): string {
  return new Leaf("ok").read();
}
"#,
            )],
        );

        assert!(findings.is_empty(), "expected no findings, got: {findings:?}");
    }

    #[test]
    fn write_only_collections_disable_autofix_and_guard_ownership() {
        let findings = super::super::tests::check_project(
            "write-only-collections-guards",
            &["write-only-state"],
            &[(
                "collections.ts",
                r#"
export const shared = new Map<string, number>();

class ParamHolder {
  constructor(readonly items: string[]) {}
  add(x: string): void {
    this.items.push(x);
  }
}

class UsedResult {
  private readonly cache = new Map<string, number>();
  private readonly items: string[] = [];

  setAndGet(k: string, v: number): number | undefined {
    return this.cache.set(k, v).get(k);
  }

  pushAndReturn = (x: string): number => this.items.push(x);
}

class WeakHolder {
  private readonly map = new WeakMap<object, string>();
  private readonly set = new WeakSet<object>();

  pin(obj: object): void {
    this.map.set(obj, "x");
    this.set.add(obj);
  }
}

export function run(obj: object, list: string[]): number {
  shared.set("a", 1);
  new ParamHolder(list).add("x");
  new WeakHolder().pin(obj);
  const used = new UsedResult();
  used.setAndGet("k", 1);
  return used.pushAndReturn("y");
}
"#,
            )],
        );

        assert_eq!(findings.len(), 1, "expected only `shared` finding, got: {findings:?}");
        assert_eq!(findings[0].message, "`shared` is written but never read");
        assert!(findings[0].autofix.is_empty(), "mutated collection must not emit autofix: {:?}", findings[0].autofix);
    }
}
