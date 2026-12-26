use tsuka_semantic::facts::{Class, RefKind};

use super::{Check, OVERWIDE, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "undistinguished-error",
    profile: Profile::Optional,
    category: OVERWIDE,
    summary: "Internal `Error` subclasses that no code tells apart from other errors.",
    check: Check(check),
    checks_tests: false,
};

/// Members every error has; declaring them tells nothing apart.
const ERROR_MEMBERS: &[&str] = &["name", "message", "stack", "cause"];

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for class in index.classes.values() {
        if !class.error || class.decorated || index.is_public(&class.key) || distinguished(index, class) {
            continue;
        }
        let refs = index.refs_of(&class.key);
        // Anything but `new` tells the class apart: a type, `instanceof`, a subclass, or a use as a value.
        if refs.is_empty() || refs.iter().any(|reference| reference.kind != RefKind::Call) {
            continue;
        }
        // `super(cause, "Check the network.")` keeps that wording in one place. Throwing the base error instead
        // would repeat it at every `throw`, or is not possible when the base is abstract.
        if class.message_template
            && (refs.len() > 1 || index.ancestors(&class.key).any(|ancestor| ancestor.is_abstract))
        {
            continue;
        }
        let name = &class.key.name;
        findings.push(Finding {
            rule: &RULE,
            key: key(&class.key.file, name),
            at: class.at.clone(),
            message: format!("nothing tells `{name}` apart from other errors"),
            evidence: vec![
                format!("constructed at {}", list(refs.iter().map(|reference| &reference.at))),
                format!(
                    "no code, tests included, checks it with `instanceof`, compares its `name`, names it in a type \
                     or reads a member of its own; `{name}` is not reachable from an entry point"
                ),
            ],
            fix: format!(
                "throw the base error with a clear message and remove `{name}`, or handle `{name}` where it is caught"
            ),
            legit_if: format!(
                "code outside the project tells `{name}` apart, for example a client that checks `instanceof`; then \
                 export it from an entry point"
            ),
            autofix: Vec::new(),
        });
    }
    findings
}

fn distinguished(index: &Index<'_>, class: &Class) -> bool {
    class.dynamic_fields
        || index.read_whole(&class.key)
        || index.name_compared(&class.key.name)
        || class.error_names.iter().any(|name| index.name_compared(name))
        // A subclass of a project error that carries read fields (e.g. `code`, `statusCode`) specializes those
        // fields via `super(...)`, so callers distinguish it through the base error's fields.
        || index.ancestors(&class.key).any(|ancestor| has_read_error_fields(index, ancestor))
}

fn has_read_error_fields(index: &Index<'_>, class: &Class) -> bool {
    class.members.iter().filter(|member| !ERROR_MEMBERS.contains(&member.key.name.as_ref())).any(|member| {
        member.inherited
            || index.read_structurally(&member.key.name)
            || index.refs_of(&member.key).iter().any(|reference| reference.kind != RefKind::Write)
    })
}
