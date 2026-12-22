use tsuka_semantic::facts::{Call, Function, Location, Param};

use super::invariant_argument::{self, ContractScope, ParamLabel};
use super::{Check, OVERWIDE, callable_name, list, snippet};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "overwide-union-param",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Union-typed parameters with arms that no call in the project ever passes.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    for function in index.functions.values() {
        if function.has_var_type_annotation || index.used_as_value(&function.key) {
            continue;
        }
        let Some(scope) = invariant_argument::contract_scope(index, function) else {
            continue;
        };
        if matches!(scope, ContractScope::InternalMethod(_)) && index.read_structurally(&function.key.name) {
            continue;
        }
        if !function
            .params
            .iter()
            .take_while(|param| !param.rest)
            .any(|param| !param.union_arms.is_empty() && param.union_narrowed)
        {
            continue;
        }
        let (in_tests, production): (Vec<&Call>, Vec<&Call>) =
            index.calls_of(&function.key).iter().partition(|call| index.in_test(&call.at));
        if production.len() < 2 {
            continue;
        }
        let invariant = invariant_argument::invariant_positions(index, function);
        let mut display: Option<String> = None;
        for (position, param) in function.params.iter().enumerate().take_while(|(_, param)| !param.rest) {
            if param.union_arms.is_empty() || !param.union_narrowed || invariant.contains(&position) {
                continue;
            }
            if production.iter().filter(|call| call_supplies(call, position)).count() < 2 {
                continue;
            }
            let Some(used_mask) = used_union_arms_mask(position, param, &production, &in_tests) else {
                continue;
            };
            let full_mask = if param.union_arms.len() >= 32 { u32::MAX } else { (1u32 << param.union_arms.len()) - 1 };
            if used_mask == 0 || (used_mask & full_mask) == full_mask {
                continue;
            }
            let supplying_calls: Vec<&Call> =
                production.iter().chain(&in_tests).copied().filter(|call| call_supplies(call, position)).collect();
            let display = display.get_or_insert_with(|| callable_name(index, &function.key));
            findings.push(param_finding(function, display, scope, param, position, used_mask, &supplying_calls));
        }
    }
    findings
}

fn call_supplies(call: &Call, position: usize) -> bool {
    call.args.get(position).is_some_and(|arg| arg.union_arms_mask.is_some_and(|mask| mask != 0))
}

fn used_union_arms_mask(position: usize, param: &Param, production: &[&Call], in_tests: &[&Call]) -> Option<u32> {
    let mut used_mask = 0u32;
    for &call in production.iter().chain(in_tests) {
        if call.spread && call.args.len() <= position {
            return None;
        }
        if let Some(arg) = call.args.get(position) {
            if arg.maybe_undefined && param.default.is_some() {
                if param.default_arm_mask == u32::MAX {
                    return None;
                }
                used_mask |= param.default_arm_mask;
            }
            used_mask |= arg.union_arms_mask?;
        } else if param.default.is_some() {
            if param.default_arm_mask == u32::MAX {
                return None;
            }
            used_mask |= param.default_arm_mask;
        }
    }
    Some(used_mask)
}

fn param_finding(
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    position: usize,
    used_mask: u32,
    supplying_calls: &[&Call],
) -> Finding {
    let label = ParamLabel::new(param, position);
    let mut used = Vec::new();
    let mut unused = Vec::new();
    for (i, arm) in param.union_arms.iter().enumerate() {
        let bit = 1u32.checked_shl(u32::try_from(i).unwrap_or(u32::MAX)).unwrap_or(0);
        if (used_mask & bit) != 0 {
            used.push(arm.text.as_str());
        } else {
            unused.push(arm.text.as_str());
        }
    }
    let used_text = snippet(&used.join(" | "), 40);
    let unused_text = snippet(&unused.join(" | "), 40);
    let call_locs: Vec<&Location> = supplying_calls.iter().map(|call| &call.at).collect();
    let total_calls = call_locs.len();
    let (scope_evidence, legit_if) = match scope {
        ContractScope::FreeFunction => (
            format!("`{display}` is not passed around as a value and is not reachable from an entry point"),
            format!("callers outside the project pass `{unused_text}`; then export `{display}` from an entry point"),
        ),
        ContractScope::PrivateMethod(class) => (
            format!("`{display}` is private to `{}` and is not passed around as a value", class.key.name),
            format!("future callers inside `{}` will pass `{unused_text}`", class.key.name),
        ),
        ContractScope::InternalMethod(class) => (
            format!(
                "`{display}` is not passed around as a value and `{}` is not reachable from an entry point",
                class.key.name
            ),
            format!(
                "callers outside the project pass `{unused_text}`; then export `{}` from an entry point",
                class.key.name
            ),
        ),
    };
    Finding {
        rule: &RULE,
        key: label.finding_key(&function.key.file, display),
        at: param.at.clone(),
        message: format!("`{display}`'s {label} accepts `{unused_text}`, which no call passes"),
        evidence: vec![
            format!("{total_calls} calls (tests included) pass `{used_text}`: {}", list(call_locs)),
            format!("never passed: `{unused_text}`"),
            scope_evidence,
        ],
        fix: format!("remove `{unused_text}` from the type of {label} and simplify the handling in `{display}`"),
        legit_if,
        autofix: Vec::new(),
    }
}
