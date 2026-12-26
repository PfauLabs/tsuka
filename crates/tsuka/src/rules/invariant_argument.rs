use std::collections::BTreeSet;
use std::fmt;

use tsuka_semantic::facts::{ArgValue, Call, Class, Function, Param, SymbolKey, Visibility};

use super::{Check, OVERWIDE, callable_name, key, list, snippet};
use crate::fix::FixOp;
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "invariant-argument",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Parameters that get the same value in every call, are never passed, or always override their default.",
    check: Check(check),
    checks_tests: false,
};

/// What a call passes for one parameter.
#[derive(PartialEq)]
enum Passed<'a> {
    Absent,
    Value(&'a ArgValue),
}

enum Invariant<'a> {
    NeverPassed,
    AlwaysSame(&'a str),
    DefaultOverridden(&'a str),
}

/// How messages and finding keys name a parameter.
pub(super) struct ParamLabel<'a> {
    name: Option<&'a str>,
    position: usize,
}

impl<'a> ParamLabel<'a> {
    pub(super) fn new(param: &'a Param, position: usize) -> Self {
        ParamLabel { name: param.key.as_ref().map(|key| key.name.as_ref()), position }
    }

    pub(super) fn finding_key(&self, file: &str, function: &str) -> String {
        match self.name {
            Some(name) => key(file, format_args!("{function}({name})")),
            None => key(file, format_args!("{function}(parameter {})", self.position + 1)),
        }
    }
}

impl fmt::Display for ParamLabel<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name {
            Some(name) => write!(f, "`{name}`"),
            None => write!(f, "parameter {}", self.position + 1),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ContractScope<'a> {
    FreeFunction,
    PrivateMethod(&'a Class),
    InternalMethod(&'a Class),
}

/// Whether `function` is eligible for contract checks. Callers checking parameters must also ensure an
/// `InternalMethod` name is not read structurally.
pub(super) fn contract_scope<'a>(index: &Index<'a>, function: &Function) -> Option<ContractScope<'a>> {
    let Some(class) = index.owner_of(&function.key) else {
        return (!index.is_public(&function.key)).then_some(ContractScope::FreeFunction);
    };
    let member = class.members.iter().find(|member| member.key == function.key)?;
    if member.visibility == Visibility::Private {
        return Some(ContractScope::PrivateMethod(class));
    }
    let internal = !index.is_public(&class.key)
        && !index.is_public(&function.key)
        && !member.inherited
        && !member.is_override
        && index.subclasses(&class.key).is_empty();
    internal.then_some(ContractScope::InternalMethod(class))
}

fn check(index: &Index<'_>) -> Vec<Finding> {
    let shared = passed_options(index);
    let mut findings = Vec::new();
    for function in index.functions.values() {
        let Some((scope, production, in_tests)) = split_calls(index, function) else {
            continue;
        };
        let display = callable_name(index, &function.key);
        let mut earlier_question = false;
        let mut earlier_kept_question = false;
        for (position, param) in function.params.iter().enumerate().take_while(|(_, param)| !param.rest) {
            let kind = classify_param(position, param, &production, &in_tests).filter(|kind| {
                !matches!(kind, Invariant::NeverPassed)
                    || !option_of(&function.key, param).is_some_and(|option| shared.contains(&option))
            });
            let removed_by_invariant = matches!(kind, Some(Invariant::NeverPassed | Invariant::AlwaysSame(_)));
            if let Some(kind) = kind {
                let label = ParamLabel::new(param, position);
                match kind {
                    Invariant::NeverPassed => {
                        findings.push(never_passed(function, &display, scope, param, &label, &production));
                    }
                    Invariant::AlwaysSame(value) => {
                        findings.push(always_same(function, &display, scope, param, &label, value, &production));
                    }
                    Invariant::DefaultOverridden(default) => {
                        if !earlier_kept_question {
                            let mut finding =
                                default_overridden(function, &display, scope, param, &label, default, &production);
                            if earlier_question {
                                finding.autofix.clear();
                            }
                            findings.push(finding);
                        }
                    }
                }
            }
            if param.question.is_some() {
                earlier_question = true;
                if !removed_by_invariant {
                    earlier_kept_question = true;
                }
            }
        }
    }
    findings
}

/// An optional parameter of a named type, by the directory of its function, its name and the type.
type SharedOption<'a> = (&'a str, &'a str, &'a str);

fn option_of<'a>(function: &'a SymbolKey, param: &'a Param) -> Option<SharedOption<'a>> {
    let directory = function.file.rsplit_once('/').map_or("", |(directory, _)| directory);
    let named = param.optional_type.as_deref().filter(|text| text.starts_with(char::is_uppercase))?;
    Some((directory, param.key.as_ref()?.name.as_ref(), named))
}

/// The optional parameters that some call passes. Functions beside each other that take the same one have a common
/// signature, such as query hooks with `options`, and the one whose callers need no options is no exception.
fn passed_options<'a>(index: &Index<'a>) -> BTreeSet<SharedOption<'a>> {
    let mut passed = BTreeSet::new();
    for function in index.functions.values() {
        for (position, param) in function.params.iter().enumerate().take_while(|(_, param)| !param.rest) {
            let used = |call: &&Call| matches!(passed_at(call, position), Some(Passed::Value(_)));
            if let Some(option) = option_of(&function.key, param)
                && index.calls_of(&function.key).iter().any(used)
            {
                passed.insert(option);
            }
        }
    }
    passed
}

/// Positions of parameters on `function` that `invariant-argument` already reports.
pub(super) fn invariant_positions(index: &Index<'_>, function: &Function) -> BTreeSet<usize> {
    let Some((_, production, in_tests)) = split_calls(index, function) else {
        return BTreeSet::new();
    };
    invariant_positions_for(function, &production, &in_tests)
}

pub(super) fn invariant_positions_for(
    function: &Function,
    production: &[&Call],
    in_tests: &[&Call],
) -> BTreeSet<usize> {
    function
        .params
        .iter()
        .enumerate()
        .take_while(|(_, param)| !param.rest)
        .filter(|&(position, param)| classify_param(position, param, production, in_tests).is_some())
        .map(|(position, _)| position)
        .collect()
}

pub(super) fn split_calls<'a>(
    index: &Index<'a>,
    function: &Function,
) -> Option<(ContractScope<'a>, Vec<&'a Call>, Vec<&'a Call>)> {
    let scope = contract_scope(index, function)?;
    if matches!(scope, ContractScope::InternalMethod(_)) && index.read_structurally(&function.key.name) {
        return None;
    }
    if index.used_as_value(&function.key) {
        return None;
    }
    let (in_tests, production): (Vec<&Call>, Vec<&Call>) =
        index.calls_of(&function.key).iter().partition(|call| index.in_test(&call.at));
    (production.len() >= 2).then_some((scope, production, in_tests))
}

fn classify_param<'a>(
    position: usize,
    param: &'a Param,
    production: &[&'a Call],
    in_tests: &[&'a Call],
) -> Option<Invariant<'a>> {
    let (&first_call, rest_production) = production.split_first()?;
    let first = passed_at(first_call, position)?;
    let mut uniform = true;
    let mut any_absent = first == Passed::Absent;
    let mut any_maybe_undefined = first_call.args.get(position).is_some_and(|arg| arg.maybe_undefined);
    for &call in rest_production.iter().chain(in_tests) {
        let value = passed_at(call, position)?;
        if value != first {
            uniform = false;
        }
        if value == Passed::Absent {
            any_absent = true;
        }
        any_maybe_undefined |= call.args.get(position).is_some_and(|arg| arg.maybe_undefined);
    }
    let ambient_default = param.di_bag || param.default.as_ref().is_some_and(|default| default.ambient);
    let ignored_placeholder = param.key.as_ref().is_some_and(|key| key.name.starts_with('_'));
    match first {
        Passed::Absent
            if uniform
                && (param.question.is_some() || param.default.is_some())
                && !ambient_default
                && !ignored_placeholder =>
        {
            Some(Invariant::NeverPassed)
        }
        Passed::Value(ArgValue::Literal(value) | ArgValue::Constant { written: value, .. }) if uniform => {
            Some(Invariant::AlwaysSame(value))
        }
        _ => param
            .default
            .as_ref()
            .filter(|default| {
                !default.ambient && !matches!(default.text.as_str(), "{}" | "[]") && !any_maybe_undefined && !any_absent
            })
            .map(|default| Invariant::DefaultOverridden(&default.text)),
    }
}

/// `None` when a spread hides what the call passes at `position`. Passing `undefined` is the same as passing nothing.
fn passed_at(call: &Call, position: usize) -> Option<Passed<'_>> {
    match call.args.get(position).map(|arg| &arg.value) {
        Some(ArgValue::Literal(text)) if text == "undefined" => Some(Passed::Absent),
        Some(value) => Some(Passed::Value(value)),
        None if call.spread => None,
        None => Some(Passed::Absent),
    }
}

fn always_same(
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    label: &ParamLabel<'_>,
    value: &str,
    production: &[&Call],
) -> Finding {
    let value = snippet(value, 40);
    finding(
        function,
        display,
        scope,
        param,
        label,
        production,
        format!("every call of `{display}` passes `{value}` as {label}"),
        format!("remove {label} and use `{value}` inside `{display}`"),
        Vec::new(),
    )
}

fn never_passed(
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    label: &ParamLabel<'_>,
    production: &[&Call],
) -> Finding {
    let fix = match &param.default {
        Some(default) => {
            format!("remove {label} and use its default `{}` inside `{display}`", snippet(&default.text, 40))
        }
        None => format!("remove {label} and the code that handles it being `undefined`"),
    };
    finding(
        function,
        display,
        scope,
        param,
        label,
        production,
        format!("no call of `{display}` passes {label}"),
        fix,
        Vec::new(),
    )
}

fn default_overridden(
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    label: &ParamLabel<'_>,
    default: &str,
    production: &[&Call],
) -> Finding {
    let default = snippet(default, 40);
    let autofix = param
        .default
        .as_ref()
        .and_then(|default| default.tail.clone())
        .map(|tail| FixOp::Replace(tail, String::new()))
        .into_iter()
        .collect();
    finding(
        function,
        display,
        scope,
        param,
        label,
        production,
        format!("every call of `{display}` passes {label}, so its default `{default}` is never used"),
        format!("remove the default and make {label} required"),
        autofix,
    )
}

#[expect(clippy::too_many_arguments, reason = "finding constructor shared by the three invariant-argument kinds")]
fn finding(
    function: &Function,
    display: &str,
    scope: ContractScope<'_>,
    param: &Param,
    label: &ParamLabel<'_>,
    production: &[&Call],
    message: String,
    fix: String,
    autofix: Vec<FixOp>,
) -> Finding {
    let (scope_evidence, legit_if) = match scope {
        ContractScope::FreeFunction => (
            format!(
                "tests do not vary it; `{display}` is not reachable from an entry point and is never used as a value"
            ),
            format!("callers outside this project need other values; then export `{display}` from an entry point"),
        ),
        ContractScope::PrivateMethod(class) => (
            format!(
                "tests do not vary it; `{display}` is private to `{}` and is never used as a value",
                class.key.name
            ),
            "future callers inside the class will vary this argument".to_owned(),
        ),
        ContractScope::InternalMethod(class) => (
            format!(
                "tests do not vary it; `{}` is not reachable from an entry point and is never used as a value",
                class.key.name
            ),
            format!(
                "callers outside this project need other values; then export `{}` from an entry point",
                class.key.name
            ),
        ),
    };
    Finding {
        rule: &RULE,
        key: label.finding_key(&function.key.file, display),
        at: param.at.clone(),
        message,
        evidence: vec![format!("production calls: {}", list(production.iter().map(|call| &call.at))), scope_evidence],
        fix,
        legit_if,
        autofix,
    }
}
