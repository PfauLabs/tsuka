use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tsuka_semantic::facts::{ErrorMessage, ErrorTextCheck, Location, SymbolKey, TextMatchMethod, ThrownError};

use super::{Check, OVERWIDE, callable_key, callable_name, key, list, snippet};
use crate::index::Index;
use crate::{Finding, Profile, Rule, ends_with_ignore_ascii_case, starts_with_ignore_ascii_case};

pub(super) const RULE: Rule = Rule {
    name: "stringly-matched-error",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Catch branches that distinguish project errors by matching message text instead of error types or codes.",
    check: Check(check),
    checks_tests: false,
};

const MAX_CALL_DEPTH: usize = 6;

#[derive(Default)]
struct MergedCatchSources<'a> {
    try_callees: BTreeSet<&'a SymbolKey>,
    inline_throws: Vec<&'a ThrownError>,
}

/// Production `catch` / `.catch` branches that distinguish errors thrown by project code by matching their message
/// text (`e.message.includes(...)`, `.startsWith(...)`, `===`, etc.) instead of structured error classes or codes.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut call_graph: BTreeMap<&SymbolKey, BTreeSet<&SymbolKey>> = BTreeMap::new();
    let mut throws_by_fn: BTreeMap<&SymbolKey, Vec<&ThrownError>> = BTreeMap::new();
    let mut helper_sources: BTreeMap<(&SymbolKey, usize), MergedCatchSources<'_>> = BTreeMap::new();
    for file in index.production_files() {
        for edge in &file.call_edges {
            call_graph.entry(&edge.from).or_default().insert(&edge.to);
        }
        for thrown in &file.thrown_errors {
            if let Some(from) = &thrown.from {
                throws_by_fn.entry(from).or_default().push(thrown);
            }
        }
        for helper_call in &file.catch_helper_calls {
            let entry = helper_sources.entry((&helper_call.helper, helper_call.param_index)).or_default();
            entry.try_callees.extend(helper_call.try_callees.iter());
            entry.inline_throws.extend(helper_call.inline_throws.iter());
        }
    }
    // Follow calls to sole-implementation interface methods to their implementing class method.
    add_sole_interface_edges(index, &mut call_graph);

    let mut findings = Vec::new();
    for file in index.production_files() {
        for check in &file.error_text_checks {
            if !check.needles.iter().any(|needle| ErrorTextCheck::is_valid_needle(needle)) {
                continue;
            }
            let candidates = collect_reachable_throws(
                check.inline_throws.iter(),
                check.try_callees.iter(),
                &call_graph,
                &throws_by_fn,
            );
            if let Some(finding) = first_matching_finding(
                index,
                &check.at,
                check.holder.as_ref(),
                check.method,
                &check.needles,
                check.case_insensitive,
                &candidates,
            ) {
                findings.push(finding);
            }
        }
        for pcheck in &file.param_error_checks {
            if !pcheck.needles.iter().any(|needle| ErrorTextCheck::is_valid_needle(needle)) {
                continue;
            }
            let Some(sources) = helper_sources.get(&(&pcheck.holder, pcheck.param_index)) else {
                continue;
            };
            let candidates = collect_reachable_throws(
                sources.inline_throws.iter().copied(),
                sources.try_callees.iter().copied(),
                &call_graph,
                &throws_by_fn,
            );
            if let Some(finding) = first_matching_finding(
                index,
                &pcheck.at,
                Some(&pcheck.holder),
                pcheck.method,
                &pcheck.needles,
                pcheck.case_insensitive,
                &candidates,
            ) {
                findings.push(finding);
            }
        }
    }
    findings
}

fn first_matching_finding(
    index: &Index<'_>,
    at: &Location,
    holder: Option<&SymbolKey>,
    method: TextMatchMethod,
    needles: &[String],
    case_insensitive: bool,
    candidates: &[&ThrownError],
) -> Option<Finding> {
    for needle in needles {
        if !ErrorTextCheck::is_valid_needle(needle) {
            continue;
        }
        let matched: Vec<&ThrownError> = candidates
            .iter()
            .copied()
            .filter(|thrown| matches_thrown(method, case_insensitive, needle, thrown))
            .collect();
        if let Some(&first) = matched.first() {
            return Some(report(index, at, holder, method, needle, first, &matched));
        }
    }
    None
}

fn add_sole_interface_edges<'a>(index: &Index<'a>, call_graph: &mut BTreeMap<&'a SymbolKey, BTreeSet<&'a SymbolKey>>) {
    for interface in index.interfaces.values() {
        let Some([only]) = index.implementers.get(&interface.key).map(Vec::as_slice) else {
            continue;
        };
        for iface_member in &interface.members {
            if let Some(impl_member) = only.members.iter().find(|m| m.key.name == iface_member.key.name) {
                call_graph.entry(&iface_member.key).or_default().insert(&impl_member.key);
            }
        }
    }
}

fn collect_reachable_throws<'a>(
    inline_throws: impl IntoIterator<Item = &'a ThrownError>,
    try_callees: impl IntoIterator<Item = &'a SymbolKey>,
    call_graph: &BTreeMap<&'a SymbolKey, BTreeSet<&'a SymbolKey>>,
    throws_by_fn: &BTreeMap<&'a SymbolKey, Vec<&'a ThrownError>>,
) -> Vec<&'a ThrownError> {
    let mut out: Vec<&'a ThrownError> = inline_throws.into_iter().collect();
    let mut visited: BTreeSet<&SymbolKey> = BTreeSet::new();
    let mut queue: VecDeque<(&SymbolKey, usize)> = VecDeque::new();
    for callee in try_callees {
        if visited.insert(callee) {
            queue.push_back((callee, 0));
        }
    }
    while let Some((current, depth)) = queue.pop_front() {
        if let Some(throws) = throws_by_fn.get(current) {
            out.extend(throws.iter().copied());
        }
        if depth >= MAX_CALL_DEPTH {
            continue;
        }
        if let Some(nexts) = call_graph.get(current) {
            for &next in nexts {
                if visited.insert(next) {
                    queue.push_back((next, depth + 1));
                }
            }
        }
    }
    out
}

fn matches_part(method: TextMatchMethod, case_insensitive: bool, needle: &str, part: &str) -> bool {
    match (method, case_insensitive) {
        (TextMatchMethod::Equals, false) => part == needle,
        (TextMatchMethod::Equals, true) => part.eq_ignore_ascii_case(needle),
        (TextMatchMethod::StartsWith, false) => part.starts_with(needle),
        (TextMatchMethod::StartsWith, true) => starts_with_ignore_ascii_case(part, needle),
        (TextMatchMethod::EndsWith, false) => part.ends_with(needle),
        (TextMatchMethod::EndsWith, true) => ends_with_ignore_ascii_case(part, needle),
        (TextMatchMethod::Includes | TextMatchMethod::RegexTest, false) => part.contains(needle),
        (TextMatchMethod::Includes | TextMatchMethod::RegexTest, true) => {
            let bytes = part.as_bytes();
            let needle_bytes = needle.as_bytes();
            let Some(first) = needle_bytes.first() else {
                return true;
            };
            bytes.iter().enumerate().any(|(i, byte)| {
                byte.eq_ignore_ascii_case(first)
                    && i.checked_add(needle_bytes.len())
                        .and_then(|end| bytes.get(i..end))
                        .is_some_and(|window| window.eq_ignore_ascii_case(needle_bytes))
            })
        }
    }
}

fn matches_thrown(method: TextMatchMethod, case_insensitive: bool, needle: &str, thrown: &ThrownError) -> bool {
    match method {
        TextMatchMethod::Equals => match &thrown.message {
            ErrorMessage::Exact(msg) => matches_part(method, case_insensitive, needle, msg),
            ErrorMessage::Parts(_) => false,
        },
        TextMatchMethod::StartsWith => {
            thrown.message.parts().first().is_some_and(|first| matches_part(method, case_insensitive, needle, first))
        }
        TextMatchMethod::EndsWith => {
            thrown.message.parts().last().is_some_and(|last| matches_part(method, case_insensitive, needle, last))
        }
        TextMatchMethod::Includes | TextMatchMethod::RegexTest => {
            thrown.message.parts().iter().any(|part| matches_part(method, case_insensitive, needle, part))
        }
    }
}

fn report(
    index: &Index<'_>,
    at: &Location,
    holder: Option<&SymbolKey>,
    method: TextMatchMethod,
    matched_needle: &str,
    first: &ThrownError,
    matched: &[&ThrownError],
) -> Finding {
    let producer = first.from.as_ref().map_or_else(|| first.at.file.to_string(), |from| callable_name(index, from));
    let needle = snippet(matched_needle, 40);
    // `catcher>thrower:needle`, where the catcher is the function the check is in, so that the same check in two
    // functions of one file gets two keys.
    let thrower = first.from.as_ref().map_or_else(|| first.at.file.to_string(), |from| callable_key(index, from));
    let needle_lower = matched_needle.to_ascii_lowercase();
    let finding_key = match holder {
        Some(site) => key(&at.file, format_args!("{}>{thrower}:{needle_lower}", callable_name(index, site))),
        None => key(&at.file, format_args!("{thrower}:{needle_lower}")),
    };
    let fix = match first.error_class.as_ref() {
        Some(cls) => format!(
            "match on `instanceof {}` or a typed `code` field on `{}` instead of its message text",
            cls.name, cls.name
        ),
        None => format!(
            "throw a dedicated `Error` subclass (or attach a typed `code` field) from `{producer}` and check it \
             instead of matching the message text"
        ),
    };
    Finding {
        rule: &RULE,
        key: finding_key,
        at: at.clone(),
        message: format!(
            "distinguishes errors from `{producer}` by matching message text `\"{needle}\"` with `{}`",
            method.label()
        ),
        evidence: vec![
            format!("matches thrown message at {}", list(matched.iter().map(|thrown| &thrown.at))),
            "error messages are prose for humans: rewording the message silently breaks this branch".to_owned(),
        ],
        fix,
        legit_if: "the error text originates outside this project and exposes no error class or code to match on"
            .to_owned(),
        autofix: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_catching_function_gets_its_own_key_and_methods_are_qualified() {
        let session = r#"export class Sessions {
  open(token: string): string {
    if (token === "busy") {
      throw new Error(`session rate limited for ${token}`);
    }
    return token;
  }
}
"#;
        let handler = r#"import { Sessions } from "./session.js";

function attempt(token: string): string {
  try {
    return new Sessions().open(token);
  } catch (err) {
    if (err instanceof Error && err.message.includes("rate limited")) {
      return "retry";
    }
    throw err;
  }
}

export function retry(token: string): string {
  try {
    return new Sessions().open(token);
  } catch (err) {
    if (err instanceof Error && err.message.includes("rate limited")) {
      return attempt(token);
    }
    throw err;
  }
}
"#;
        let sources = [("session.ts", session), ("handler.ts", handler)];
        let keys: Vec<String> = super::super::tests::keys("stringly-keys", &[super::RULE.name], &sources)
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        assert_eq!(
            keys,
            [
                "src/handler.ts#attempt>src/session.ts#Sessions.open:rate limited",
                "src/handler.ts#retry>src/session.ts#Sessions.open:rate limited",
            ]
        );
    }

    #[test]
    fn catch_helper_called_from_multiple_catches_emits_single_deduplicated_key() {
        let session = r#"export function openSession(token: string): string {
  throw new Error(`session rate limited for ${token}`);
}
"#;
        let handler = r#"import { openSession } from "./session.js";

function errorStatus(err: unknown): number {
  return err instanceof Error && err.message.includes("rate limited") ? 429 : 500;
}

export function first(token: string): number {
  try { openSession(token); return 200; } catch (err) { return errorStatus(err); }
}

export function second(token: string): number {
  try { openSession(token); return 200; } catch (err) { return errorStatus(err); }
}
"#;
        let keys: Vec<String> = super::super::tests::keys(
            "stringly-helper-dedup",
            &[super::RULE.name],
            &[("session.ts", session), ("handler.ts", handler)],
        )
        .into_iter()
        .map(|(_, key)| key)
        .collect();
        assert_eq!(keys, ["src/handler.ts#errorStatus>src/session.ts#openSession:rate limited"]);
    }
}
