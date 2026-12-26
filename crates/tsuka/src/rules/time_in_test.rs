use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{ClockCall, FileFacts, FileKind, Location, RefKind, SymbolKey};

use super::{Check, list, list_names};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "time-in-test",
    profile: Profile::Experimental,
    category: "Tests",
    summary: "Unit tests that read the real clock or wait for real time without fake timers.",
    check: Check(check),
    checks_tests: true,
};

/// Test files that read the real clock or wait for real time, so they pass or fail with the machine's speed and
/// the hour they run at. Fake timers in the file, in a setup file or in the Jest configuration silence it.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let tests = || index.facts.files.iter().filter(|file| file.kind == FileKind::Test);
    if index.facts.fake_timers_everywhere
        || tests().any(|file| file.fake_timers && !file.test_cases && !is_test_case_filename(&file.path))
    {
        return Vec::new();
    }
    let fake_timer_helpers: BTreeSet<&SymbolKey> =
        index.facts.files.iter().flat_map(|file| file.fake_timer_helpers.iter()).collect();
    let wait_helpers: BTreeMap<&SymbolKey, usize> = index
        .facts
        .files
        .iter()
        .flat_map(|file| file.wait_helpers.iter().map(|helper| (&helper.key, helper.delay_param)))
        .collect();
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
            let mut sites: Vec<(&Location, &str)> = file
                .clock_reads
                .iter()
                .filter(|read| !(file.date_mocked && read.call == ClockCall::DateNow))
                .map(|read| (&read.at, read.call.label()))
                .collect();
            for call in &file.test_delay_calls {
                if let Some(&idx) = wait_helpers.get(&call.callee)
                    && call.args.iter().any(|arg| arg.param == idx && !arg.raced_long)
                {
                    sites.push((&call.at, &call.callee.name));
                }
            }
            sites.sort_by(|(a, name_a), (b, name_b)| a.cmp(b).then_with(|| name_a.cmp(name_b)));
            let &(first_at, _) = sites.first()?;
            let calls: BTreeSet<&str> = sites.iter().map(|&(_, label)| label).collect();
            Some(Finding {
                rule: &RULE,
                key: file.path.clone(),
                at: first_at.clone(),
                message: format!("{} uses the real clock: {}", file.path, list_names(calls)),
                evidence: vec![
                    format!("calls at {}", list(sites.iter().map(|&(at, _)| at))),
                    "neither this file, a setup file nor the test runner configuration turns on fake timers".to_owned(),
                ],
                fix: "turn on fake timers (`vi.useFakeTimers()`, `jest.useFakeTimers()`) and set the time the test \
                      needs; instead of a fixed delay, wait for the event itself"
                    .to_owned(),
                legit_if: "the test measures real time on purpose, such as a benchmark or a timeout of real I/O"
                    .to_owned(),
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
