use std::collections::BTreeSet;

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
        let subs = subclasses(index, &class.key);
        if subs.iter().any(|sub| sub.decorated || index.is_public(&sub.key) || index.read_whole(&sub.key)) {
            continue;
        }
        for field in &class.members {
            if field.kind != MemberKind::Field
                || field.visibility == Visibility::Private
                || field.decorated
                || field.inherited
                || index.field_read_structurally(&field.key)
                || has_subclass_read(index, &subs, field)
            {
                continue;
            }
            // `constructor(readonly x: T)` sets `x` on every `new`, and a plain `x` in the constructor reads the
            // parameter, not the field.
            let state =
                if field.decl_extent.is_none() { State::ParameterProperty(&field.key.name) } else { State::Field };
            if let Some((writes, has_mapped)) = only_writes(index, &field.key, state) {
                let name = format!("{}.{}", class.key.name, field.key.name);
                let autofix = if has_subclass_override(&subs, field) {
                    Vec::new()
                } else {
                    pure_autofix(field.decl_extent.as_ref().filter(|_| field.pure_initializer && !has_mapped), &writes)
                };
                findings.push(report(
                    key(&field.key.file, &name),
                    &name,
                    &field.at,
                    state,
                    &writes,
                    &class.key.name,
                    autofix,
                ));
            }
        }
    }
    for file in &index.facts.files {
        for variable in &file.mutable_exports {
            if !index.is_public(&variable.key)
                && let Some((writes, has_mapped)) = only_writes(index, &variable.key, State::Field)
            {
                let name = &variable.key.name;
                let autofix = pure_autofix(
                    variable.decl_extent.as_ref().filter(|_| variable.pure_initializer && !has_mapped),
                    &writes,
                );
                findings.push(report(
                    key(&variable.key.file, name),
                    name,
                    &variable.at,
                    State::Field,
                    &writes,
                    name,
                    autofix,
                ));
            }
        }
    }
    findings
}

/// Transitive project subclasses extending `root`, guarded against cycles.
fn subclasses<'a>(index: &Index<'a>, root: &'a SymbolKey) -> Vec<&'a Class> {
    if !index.implementers.contains_key(root) {
        return Vec::new();
    }
    let mut seen = BTreeSet::from([root]);
    let mut stack = vec![root];
    let mut result = Vec::new();
    while let Some(cur) = stack.pop() {
        let Some(children) = index.implementers.get(cur) else {
            continue;
        };
        for &sub in children {
            if sub.extends.as_ref() == Some(cur) && seen.insert(&sub.key) {
                result.push(sub);
                stack.push(&sub.key);
            }
        }
    }
    result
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
                        .any(|r| !(m.decl_extent.is_none() && r.direct_ident) && r.kind != RefKind::Write))
        });
        let ambient_read = !field.is_static
            && sub.ambient_fields.iter().any(|amb| {
                amb.name.as_ref() == name
                    && (index.field_read_structurally(amb)
                        || index.refs_of(amb).iter().any(|r| r.kind != RefKind::Write))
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

/// Where the state is written, if nothing reads it, plus whether any write goes through a mapped type.
/// Writes through a mapped type, such as `Partial<T>`, do not count: they fill in some other object.
/// A parameter property is written by its declaration, so it needs no other write, and its bare uses are the
/// parameter's.
fn only_writes<'a>(index: &Index<'a>, key: &SymbolKey, state: State<'_>) -> Option<(Vec<&'a Ref>, bool)> {
    let parameter_property = matches!(state, State::ParameterProperty(_));
    let refs: Vec<&Ref> = index
        .refs_of(key)
        .iter()
        .copied()
        .filter(|reference| !(parameter_property && reference.direct_ident))
        .collect();
    if (refs.is_empty() && !parameter_property) || refs.iter().any(|reference| reference.kind != RefKind::Write) {
        return None;
    }
    let writes: Vec<&Ref> = refs
        .iter()
        .copied()
        .filter(|reference| !reference.write.as_deref().is_some_and(|w| w.mapped_receiver))
        .collect();
    let has_mapped = writes.len() != refs.len();
    (!writes.is_empty() || parameter_property).then_some((writes, has_mapped))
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
}
