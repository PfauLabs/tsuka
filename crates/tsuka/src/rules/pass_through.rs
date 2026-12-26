use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Forward, Function, Location, SymbolKey, Target};

use super::{Check, HOLLOW, key, list};
use crate::fix::FixOp;
use crate::index::Index;
use crate::{Finding, Profile, Rule, ends_with_ignore_ascii_case};

pub(super) const RULE: Rule = Rule {
    name: "pass-through",
    profile: Profile::Optional,
    category: HOLLOW,
    summary: "Functions that forward their parameters unchanged to another function.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let wrapped: BTreeSet<&SymbolKey> = index
        .functions
        .values()
        .filter_map(|function| match &forward(function)?.target {
            Target::Workspace(key)
                if index.functions.get(key).is_some_and(|next| collapsible_forward(index, next).is_some()) =>
            {
                Some(key)
            }
            _ => None,
        })
        .collect();
    // `createId` and `updateId` over one private `idColumn` are the names that other files know it by.
    let mut names_of: BTreeMap<&SymbolKey, usize> = BTreeMap::new();
    for function in index.functions.values().filter(|function| function.exported) {
        if let Some(target) = private_target(index, function) {
            *names_of.entry(target).or_default() += 1;
        }
    }
    let one_of_several = |function: &Function| {
        private_target(index, function).and_then(|target| names_of.get(target)).is_some_and(|&names| names > 1)
    };
    index
        .functions
        .values()
        .filter(|function| forward(function).is_some() && !wrapped.contains(&function.key) && !one_of_several(function))
        .filter_map(|head| report(index, head))
        .collect()
}

/// The function of the same file, not exported, that `function` forwards to.
fn private_target<'a>(index: &Index<'a>, function: &'a Function) -> Option<&'a SymbolKey> {
    let Target::Workspace(target) = &forward(function)?.target else {
        return None;
    };
    index.functions.get(target).filter(|called| !called.exported && called.key.file == function.key.file)?;
    Some(target)
}

/// A deprecated wrapper is kept for old callers on purpose.
fn forward(function: &Function) -> Option<&Forward> {
    function.forward.as_ref().filter(|_| !function.deprecated)
}

/// Returns `function`'s forwarding target if it can be folded into a caller's chain. Public exports and
/// `new Class` factories passed around as values are independent boundaries and stay evaluated on their own.
fn collapsible_forward<'a>(index: &Index<'_>, function: &'a Function) -> Option<&'a Forward> {
    let fwd = forward(function)?;
    (!index.is_public(&function.key) && !(fwd.construct && index.used_as_value(&function.key))).then_some(fwd)
}

/// Reports the chain of wrappers that starts at `head`, which no other wrapper calls.
fn report(index: &Index<'_>, head: &Function) -> Option<Finding> {
    let mut chain = vec![head];
    let mut last = forward(head)?;
    while let Target::Workspace(key) = &last.target
        && let Some(&next) = index.functions.get(key)
        && let Some(next_forward) = collapsible_forward(index, next)
        && !chain.iter().any(|seen| seen.key == next.key)
    {
        chain.push(next);
        last = next_forward;
    }
    let target = &last.target;
    // A mutual forwarding cycle (`a -> b -> c -> b`) has no outside target to call directly.
    if matches!(target, Target::Workspace(key) if chain.iter().any(|seen| seen.key == *key)) {
        return None;
    }
    let target_name = match target {
        Target::Workspace(key) => key.name.as_ref(),
        Target::External(text) => text.as_str(),
    };
    let call: Cow<'_, str> =
        if last.construct { Cow::Owned(format!("new {target_name}")) } else { Cow::Borrowed(target_name) };
    let names: Vec<&str> = chain.iter().map(|function| function.key.name.as_ref()).collect();
    let head_name = head.key.name.as_ref();

    // A `new Class(...)` factory passed around as a value cannot be replaced with `new Class`.
    if last.construct && index.used_as_value(&head.key) {
        return None;
    }

    let in_chain = |key: Option<&SymbolKey>| key.is_some_and(|key| chain.iter().any(|function| &function.key == key));
    let callers: Vec<_> = chain
        .iter()
        .flat_map(|function| index.calls_of(&function.key))
        .filter(|call| !in_chain(call.from.as_ref()))
        .map(|call| &call.at)
        .collect();
    if is_test_seam_name(head_name) && callers.iter().all(|at| index.in_test(at)) {
        return None;
    }

    let fix = if index.is_public(&head.key) {
        // A public factory, or a public name for a library function, is an API decision the rule leaves alone.
        if last.construct || matches!(target, Target::External(_)) {
            return None;
        }
        if head_name == target_name {
            format!("re-export `{target_name}` directly instead of wrapping it")
        } else {
            format!("re-export `{target_name}` as `{head_name}` instead of wrapping it")
        }
    } else {
        let removed = names.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
        format!("call `{call}` directly and remove {removed}")
    };
    let message = if chain.len() == 1 {
        if let Target::Workspace(key) = target
            && head_name == target_name
            && key.file != head.key.file
        {
            format!("`{head_name}` only passes its arguments to `{call}` in `{}`", key.file)
        } else {
            format!("`{head_name}` only passes its arguments to `{call}`")
        }
    } else {
        format!("`{head_name}` only passes its arguments on: {} → {call}", names.join(" → "))
    };

    let mut evidence = vec![format!("parameter and return types are identical to those of `{call}`")];
    if !callers.is_empty() {
        evidence.push(format!("callers: {}", list(callers)));
    }
    let legit_if = match target {
        Target::Workspace(_) => format!(
            "callers must not depend on `{target_name}` directly, for example because it belongs to another layer"
        ),
        Target::External(_) => format!(
            "callers must not depend on the library behind `{target_name}`; then give `{head_name}` types of its own"
        ),
    };
    let autofix = pass_through_autofix(index, head, &chain, last);
    let key = key(&head.key.file, head_name);
    Some(Finding { rule: &RULE, key, at: head.at.clone(), message, evidence, fix, legit_if, autofix })
}

fn pass_through_autofix(index: &Index<'_>, head: &Function, chain: &[&Function], last: &Forward) -> Vec<FixOp> {
    if index.is_public(&head.key) {
        if chain.len() != 1 || !last.plain_identifier {
            return Vec::new();
        }
        let Some(declaration) = head.decl_extent.as_ref() else {
            return Vec::new();
        };
        let head_name = &head.key.name;
        let replacement = if *last.callee_text == **head_name {
            format!("export {{ {head_name} }};")
        } else {
            format!("export {{ {} as {head_name} }};", last.callee_text)
        };
        let mut ops = vec![FixOp::Replace(declaration.clone(), replacement)];
        for reference in index.refs_of(&head.key) {
            if reference.at.file != head.key.file || inside_span(&reference.at, declaration) {
                continue;
            }
            if !reference.direct_ident {
                return Vec::new();
            }
            ops.push(FixOp::Replace(reference.at.clone(), last.callee_text.clone()));
        }
        return ops;
    }

    let file = &head.key.file;
    let mut declarations: Vec<&Location> = Vec::with_capacity(chain.len());
    for wrapper in chain {
        if wrapper.exported || &wrapper.key.file != file {
            return Vec::new();
        }
        if index.import_bindings_of(&wrapper.key).iter().any(|binding| &binding.statement.file != file) {
            return Vec::new();
        }
        let Some(decl) = wrapper.decl_extent.as_ref() else {
            return Vec::new();
        };
        declarations.push(decl);
    }
    let target_expr: Cow<'_, str> = if last.construct {
        Cow::Owned(format!("new {}", last.callee_text))
    } else {
        Cow::Borrowed(last.callee_text.as_str())
    };
    let mut ops: Vec<FixOp> = declarations.iter().map(|&decl| FixOp::DeleteDeclaration(decl.clone())).collect();
    for wrapper in chain {
        for reference in index.refs_of(&wrapper.key) {
            if declarations.iter().any(|decl| inside_span(&reference.at, decl)) {
                continue;
            }
            if &reference.at.file != file || !reference.direct_ident {
                return Vec::new();
            }
            ops.push(FixOp::Replace(reference.at.clone(), target_expr.as_ref().to_owned()));
        }
    }
    ops
}

fn inside_span(inner: &Location, outer: &Location) -> bool {
    inner.file == outer.file
        && (inner.line, inner.column) >= (outer.line, outer.column)
        && (inner.end_line, inner.end_column) <= (outer.end_line, outer.end_column)
}

fn is_test_seam_name(name: &str) -> bool {
    ["fortesting", "fortest", "fortests"].iter().any(|suffix| ends_with_ignore_ascii_case(name, suffix))
}
