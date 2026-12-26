use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{FileFacts, FileKind, HelperDelay, Location, RefKind, SleepCall, SymbolKey};

use super::{Check, list, list_names};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "time-in-test",
    profile: Profile::Slop,
    category: "Tests",
    summary: "Unit tests that sleep for a fixed time and then check what has happened.",
    check: Check(check),
    checks_tests: true,
};

/// Test files that sleep and then check what has happened: too short a sleep fails on a slow machine, and too long a one
/// makes every run wait. Fake timers in the file, in a setup file or in the Jest configuration silence it.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let tests = || index.facts.files.iter().filter(|file| file.kind == FileKind::Test);
    if index.facts.fake_timers_everywhere
        || tests().any(|file| file.fake_timers && !file.test_cases && !is_test_case_filename(&file.path))
    {
        return Vec::new();
    }
    let fake_timer_helpers: BTreeSet<&SymbolKey> =
        index.facts.files.iter().flat_map(|file| file.fake_timer_helpers.iter()).collect();
    let sleep_helpers: BTreeMap<&SymbolKey, HelperDelay> = index
        .facts
        .files
        .iter()
        .flat_map(|file| &file.sleep_helpers)
        .map(|helper| (&helper.key, helper.delay))
        .collect();
    let sleeps = |call: &&SleepCall| match sleep_helpers.get(&call.callee) {
        Some(HelperDelay::Fixed) => true,
        Some(&HelperDelay::Param { index, by_default }) => call.args.get(index).copied().unwrap_or(by_default),
        None => false,
    };
    let uses_fake_timers = |file: &FileFacts| {
        file.fake_timers
            || (!fake_timer_helpers.is_empty()
                && (file.calls.iter().any(|call| fake_timer_helpers.contains(&call.callee))
                    || file.refs.iter().any(|reference| {
                        reference.kind == RefKind::Call && fake_timer_helpers.contains(&reference.to)
                    })))
    };
    let real_services: BTreeSet<&str> =
        index.facts.files.iter().filter(|file| file.real_services).map(|file| file.path.as_str()).collect();
    // The helper that starts the containers may be in a file of its own.
    let runs_services = |file: &FileFacts| {
        file.real_services || file.refs.iter().any(|reference| real_services.contains(&*reference.to.file))
    };
    tests()
        .filter(|file| file.test_cases && !uses_fake_timers(file) && !runs_services(file))
        .filter_map(|file| {
            let mut sites: Vec<(&Location, &str)> = file.fixed_sleeps.iter().map(|at| (at, "setTimeout")).collect();
            sites.extend(file.sleep_calls.iter().filter(sleeps).map(|call| (&call.at, &*call.callee.name)));
            sites.sort_unstable();
            let &(first_at, _) = sites.first()?;
            let calls: BTreeSet<&str> = sites.iter().map(|&(_, label)| label).collect();
            Some(Finding {
                rule: &RULE,
                key: file.path.clone(),
                at: first_at.clone(),
                message: format!("{} sleeps for a fixed time before it checks what happened", file.path),
                evidence: vec![
                    format!("{} at {}, each with a check right after it", list_names(calls), list(sites.iter().map(|&(at, _)| at))),
                    "neither this file, a setup file nor the test runner configuration turns on fake timers".to_owned(),
                ],
                fix: "wait for the effect itself, as `await vi.waitFor(() => expect(...))` or `await screen.findByText(...)` \
                      do, or turn on fake timers and advance them; remove the sleep if the effect is there without it"
                    .to_owned(),
                legit_if: "the test measures real time on purpose, such as a timeout of real I/O".to_owned(),
                autofix: Vec::new(),
            })
        })
        .collect()
}

/// Files named `*.test.*`, `*.spec.*`, `*.test-d.*`, or `*.spec-d.*` are test files, never global setup files.
/// Setup files such as `setup.vitest.ts` or `setup.jest.ts` are intentionally left eligible.
fn is_test_case_filename(path: &str) -> bool {
    let file_name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    [".test.", ".spec.", ".test-d.", ".spec-d."].iter().any(|marker| file_name.contains(marker))
}
