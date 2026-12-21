use std::collections::BTreeSet;

use tsuka_semantic::facts::{ClockCall, FileFacts, FileKind, RefKind, SymbolKey};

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
    if index.facts.fake_timers_everywhere || tests().any(|file| file.fake_timers && !file.test_cases) {
        return Vec::new();
    }
    let fake_timer_helpers: BTreeSet<&SymbolKey> =
        index.facts.files.iter().flat_map(|file| file.fake_timer_helpers.iter()).collect();
    let uses_fake_timers = |file: &FileFacts| {
        file.fake_timers
            || (!fake_timer_helpers.is_empty()
                && (file.calls.iter().any(|call| fake_timer_helpers.contains(&call.callee))
                    || file.refs.iter().any(|reference| {
                        reference.kind == RefKind::Call && fake_timer_helpers.contains(&reference.to)
                    })))
    };
    tests()
        .filter(|file| file.test_cases && !uses_fake_timers(file))
        .filter_map(|file| {
            let reads: Vec<_> =
                file.clock_reads.iter().filter(|read| !(file.date_mocked && read.call == ClockCall::DateNow)).collect();
            let first = reads.first()?;
            let calls: BTreeSet<&str> = reads.iter().map(|read| read.call.label()).collect();
            Some(Finding {
                rule: &RULE,
                key: file.path.clone(),
                at: first.at.clone(),
                message: format!("{} uses the real clock: {}", file.path, list_names(calls)),
                evidence: vec![
                    format!("calls at {}", list(reads.iter().map(|read| &read.at))),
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
