use tsuka_semantic::facts::{BodyShape, Callee};

use super::{Check, callable_key, callable_name, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "semantic-clone",
    profile: Profile::Slop,
    category: "Duplication",
    summary: "Functions and methods whose bodies match once locals are renamed.",
    check: Check(check),
    checks_tests: false,
};

/// Clones in tests and generated code are left alone: that code is not checked.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for mut copies in index.exact_copies() {
        // Keep the copy that others can reach: the public or exported one, else the first.
        copies
            .sort_by_key(|&body| (body.nested, !index.is_public(&body.key), !body.exported, body.deprecated, &body.at));
        let Some((&keeper, rest)) = copies.split_first() else {
            continue;
        };
        let kept = callable_name(index, &keeper.key);
        let at = &keeper.at;
        for &copy in rest {
            let others: Vec<_> = rest.iter().filter(|other| other.key != copy.key).map(|other| &other.at).collect();
            let mut evidence = vec![format!(
                "with locals renamed, the parameters and body match `{kept}` at {at}; both use the same declarations"
            )];
            if !others.is_empty() {
                evidence.push(format!("other copies: {}", list(others)));
            }
            let removed = callable_name(index, &copy.key);
            findings.push(Finding {
                rule: &RULE,
                key: callable_key(index, &copy.key),
                at: copy.at.clone(),
                message: format!("`{removed}` repeats the logic of `{kept}` in {}", at.file),
                evidence,
                fix: fix(index, keeper, &kept, copy, &removed),
                legit_if: "the copies are meant to change apart, for example in features owned by different teams"
                    .to_owned(),
                autofix: Vec::new(),
            });
        }
    }
    findings
}

fn fix(index: &Index<'_>, keeper: &BodyShape, kept: &str, copy: &BodyShape, removed: &str) -> String {
    let file = &keeper.at.file;
    if copy.callee == Callee::Method || keeper.callee == Callee::Method {
        if removed == kept {
            "extract the shared logic into a helper function and call it from both methods".to_owned()
        } else {
            format!("extract the shared logic into a helper function and call it from `{removed}` and `{kept}`")
        }
    } else if keeper.nested {
        format!("move `{kept}` out of the function around it, and call it instead of `{removed}`")
    } else if copy.at.file == *file {
        format!("call `{kept}` instead, and remove `{removed}`")
    } else if !index.reaches(&copy.at.file, file) {
        format!("move `{kept}` to a package that both depend on, and call it instead of `{removed}`")
    } else if keeper.exported {
        format!("call `{kept}` from `{file}` instead, and remove `{removed}`")
    } else {
        format!("export `{kept}` from `{file}` (or move it to a shared module) and call it instead of `{removed}`")
    }
}
