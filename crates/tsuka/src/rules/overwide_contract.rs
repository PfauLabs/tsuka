use std::collections::BTreeSet;

use tsuka_semantic::facts::{
    Call, Function, Location, NullCleanup, NullCleanupKind, Param, RefKind, Returns, SymbolKey,
};

use super::invariant_argument::{self, ContractScope, ParamLabel};
use super::{Check, OVERWIDE, callable_name, key, list, snippet};
use crate::fix::FixOp;
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "overwide-contract",
    profile: Profile::Slop,
    category: OVERWIDE,
    summary: "Parameters that admit `null` or `undefined` no call passes, and nullable returns that never return either.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for function in index.functions.values() {
        let Some(scope) = invariant_argument::contract_scope(index, function) else {
            continue;
        };
        if let Some(returns) = function.returns.as_ref().filter(|returns| !returns.nullish) {
            let display = callable_name(index, &function.key);
            findings.push(return_finding(function, &display, scope, returns));
        }
        if matches!(scope, ContractScope::InternalMethod(_)) && index.read_structurally(&function.key.name) {
            continue;
        }
        // A function passed around as a value may be called with anything; test-only calls do not establish a
        // production contract.
        let calls = index.calls_of(&function.key);
        if calls.iter().all(|call| index.in_test(&call.at)) || index.used_as_value(&function.key) {
            continue;
        }
        let candidates: Vec<(usize, &Param)> = function
            .params
            .iter()
            .enumerate()
            .take_while(|(_, param)| !param.rest)
            .filter(|&(position, param)| {
                param.nullable
                    && !param.all_optional
                    && param.default.is_none()
                    && !param.key.as_ref().is_some_and(|key| index.is_reassigned_nullish(key))
                    && calls.iter().all(|call| call.args.get(position).is_some_and(|arg| !arg.maybe_nullish))
            })
            .collect();
        if candidates.is_empty() {
            continue;
        }
        let invariant = invariant_argument::invariant_positions(index, function);
        let emitted: Vec<(usize, &Param)> =
            candidates.into_iter().filter(|(position, _)| !invariant.contains(position)).collect();
        if emitted.is_empty() {
            continue;
        }
        let display = callable_name(index, &function.key);
        let emitted_positions: BTreeSet<usize> = emitted.iter().map(|&(position, _)| position).collect();
        let first_remaining_question = function
            .params
            .iter()
            .enumerate()
            .take_while(|(_, param)| !param.rest)
            .find_map(|(i, param)| (param.question.is_some() && !emitted_positions.contains(&i)).then_some(i));
        let mut earlier_question_unfixable = false;
        for (position, param) in emitted {
            if param.question.is_some() && first_remaining_question.is_some_and(|first| position > first) {
                continue;
            }
            let mut finding = param_finding(index, function, &display, scope, param, position, calls);
            if param.question.is_some() {
                if earlier_question_unfixable {
                    finding.autofix.clear();
                } else if finding.autofix.is_empty() {
                    earlier_question_unfixable = true;
                }
            }
            findings.push(finding);
        }
    }
    findings
}

fn param_finding(
    index: &Index<'_>,
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    position: usize,
    calls: &[&Call],
) -> Finding {
    let label = ParamLabel::new(param, position);
    let checks: Vec<&Location> = param
        .key
        .iter()
        .flat_map(|key| index.refs_of(key))
        .filter(|reference| reference.kind == RefKind::NullCheck)
        .map(|reference| &reference.at)
        .collect();
    let (message, mut fix) = if param.question.is_some() {
        (format!("{label} of `{display}` is optional, but every call passes it"), format!("make {label} required"))
    } else {
        (
            format!("{label} of `{display}` admits `null` or `undefined`, but no call passes either"),
            format!("remove `null` and `undefined` from the type of {label}"),
        )
    };
    let (noun, verb) = if calls.len() == 1 { ("call", "passes") } else { ("calls", "pass") };
    let (scope_evidence, legit_if) = match scope {
        ContractScope::FreeFunction => (
            format!("`{display}` is not passed around as a value and is not reachable from an entry point"),
            format!("callers outside the project leave it out; then export `{display}` from an entry point"),
        ),
        ContractScope::PrivateMethod(class) => (
            format!("`{display}` is private to `{}` and is not passed around as a value", class.key.name),
            "future callers inside the class are expected to leave it out or pass `null` or `undefined`".to_owned(),
        ),
        ContractScope::InternalMethod(class) => (
            format!(
                "`{display}` is not passed around as a value and `{}` is not reachable from an entry point",
                class.key.name
            ),
            format!("callers outside the project leave it out; then export `{}` from an entry point", class.key.name),
        ),
    };
    let mut evidence = vec![
        format!(
            "{} {noun}, tests included, {verb} a value whose type rules out `null` and `undefined`: {}",
            calls.len(),
            list(calls.iter().map(|call| &call.at))
        ),
        scope_evidence,
    ];
    if !checks.is_empty() {
        evidence.push(format!("these checks of {label} are then dead: {}", list(checks)));
        fix.push_str(", and remove the checks");
    }
    let mut autofix = Vec::new();
    if let Some(question) = &param.question {
        autofix.push(FixOp::Replace(question.clone(), String::new()));
    }
    if let Some(replacement) = &param.non_nullish_type {
        autofix.push(FixOp::Replace(replacement.at.clone(), replacement.text.clone()));
    }
    if !autofix.is_empty() {
        match param.key.as_ref().and_then(|param_key| cleanups(index, param_key)) {
            Some(cleanups) => autofix.extend(cleanups),
            // Narrowing the type and leaving a listed check behind makes the check dead code that linters reject.
            None => autofix.clear(),
        }
    }
    Finding {
        rule: &RULE,
        key: label.finding_key(&function.key.file, display),
        at: param.at.clone(),
        message,
        evidence,
        fix,
        legit_if,
        autofix,
    }
}

/// The edits that remove every dead check of a parameter, or `None` when one of them has no safe edit, the
/// parameter is reassigned, or two edits overlap.
fn cleanups(index: &Index<'_>, param: &SymbolKey) -> Option<Vec<FixOp>> {
    let mut sites: Vec<&NullCleanup> = index.null_cleanups_of(param).to_vec();
    if sites.is_empty() {
        return Some(Vec::new());
    }
    if index.refs_of(param).iter().any(|reference| reference.kind == RefKind::Write) {
        return None;
    }
    sites.sort_by(|a, b| a.at.cmp(&b.at));
    let overlap = sites.windows(2).any(|pair| {
        let (a, b) = (&pair[0].at, &pair[1].at);
        a.file == b.file && (b.line, b.column) < (a.end_line, a.end_column)
    });
    if overlap {
        return None;
    }
    sites
        .into_iter()
        .map(|cleanup| match &cleanup.kind {
            NullCleanupKind::OptionalDot => Some(FixOp::Replace(cleanup.at.clone(), ".".to_owned())),
            NullCleanupKind::DeleteSpan => Some(FixOp::Replace(cleanup.at.clone(), String::new())),
            NullCleanupKind::DeleteNullGuard => Some(FixOp::DeleteCode(cleanup.at.clone())),
            NullCleanupKind::Replace(text) => Some(FixOp::Replace(cleanup.at.clone(), text.clone())),
            NullCleanupKind::Manual => None,
        })
        .collect()
}

fn return_finding(function: &Function, display: &str, scope: ContractScope<'_>, returns: &Returns) -> Finding {
    let autofix = returns
        .non_nullish_type
        .iter()
        .map(|replacement| FixOp::Replace(replacement.at.clone(), replacement.text.clone()))
        .collect();
    let scope_evidence = match scope {
        ContractScope::FreeFunction => format!("`{display}` is not reachable from an entry point"),
        ContractScope::PrivateMethod(class) => format!("`{display}` is private to `{}`", class.key.name),
        ContractScope::InternalMethod(class) => format!("`{}` is not reachable from an entry point", class.key.name),
    };
    Finding {
        rule: &RULE,
        key: key(&function.key.file, format_args!("{display}:return")),
        at: returns.at.clone(),
        message: format!(
            "`{display}` declares `{}`, but never returns `null` or `undefined`",
            snippet(&returns.declared, 40)
        ),
        evidence: vec![
            "every `return` gives a value whose type rules out `null` and `undefined`, and the end of the body is \
             unreachable"
                .to_owned(),
            scope_evidence,
        ],
        fix: format!(
            "remove `null` and `undefined` from the return type of `{display}`, and the checks callers make on its \
             result"
        ),
        legit_if: "a missing result is part of the contract and an implementation that returns one is planned"
            .to_owned(),
        autofix,
    }
}
