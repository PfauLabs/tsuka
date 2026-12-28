#![forbid(unsafe_code)]

pub mod fix;
mod graph;
mod index;
mod repeat;
pub mod report;
mod rules;
mod suppress;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use rules::{RULES, rule};
pub use tsuka_semantic::Error;
use tsuka_semantic::facts::{FileKind, Location, ProgramFacts};

use crate::index::Index;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Slop,
    Architecture,
    Experimental,
    Optional,
}

impl Profile {
    pub const ALL: [Profile; 4] = [Profile::Slop, Profile::Architecture, Profile::Experimental, Profile::Optional];

    /// The profiles that run when nobody chooses one.
    pub const DEFAULT: [Profile; 3] = [Profile::Slop, Profile::Architecture, Profile::Experimental];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Slop => "slop",
            Profile::Architecture => "architecture",
            Profile::Experimental => "experimental",
            Profile::Optional => "optional",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Profile::Slop => "the rules with the highest precision on code that coding agents write",
            Profile::Architecture => "module and state structure; disputable on idiomatic code",
            Profile::Experimental => "rules still being tuned on the corpus; expect more false positives",
            Profile::Optional => "off by default: right, but most findings are not worth a change",
        }
    }

    /// Findings of the `slop` rules are errors; the others are warnings.
    pub(crate) fn severity(self) -> Severity {
        match self {
            Profile::Slop => Severity::Error,
            Profile::Architecture | Profile::Experimental | Profile::Optional => Severity::Warning,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct Rule {
    pub name: &'static str,
    pub profile: Profile,
    pub category: &'static str,
    pub summary: &'static str,
    pub(crate) check: rules::Check,
    pub(crate) checks_tests: bool,
}

impl Rule {
    /// The comment that silences one of its findings.
    pub(crate) fn suppress(&self) -> String {
        format!("// tsuka-ignore[{}]: <reason>", self.name)
    }

    pub(crate) fn docs_url(&self) -> String {
        format!("https://github.com/PfauLabs/tsuka/blob/main/docs/rules/{}.md", self.name)
    }
}

#[derive(Debug)]
pub struct Finding {
    pub rule: &'static Rule,
    /// What the finding is about, such as `src/api.ts#fetchUser(retries)`: no line number, so the fingerprint
    /// survives edits elsewhere in the file.
    pub key: String,
    pub at: Location,
    pub message: String,
    pub evidence: Vec<String>,
    pub fix: String,
    pub legit_if: String,
    pub(crate) autofix: Vec<fix::FixOp>,
}

impl Finding {
    /// A stable hash of the rule and the key, for baselines and code scanning.
    pub fn fingerprint(&self) -> String {
        // FNV-1a: the standard library's hasher may change between Rust releases.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &byte in self.rule.name.as_bytes().iter().chain(b"\0").chain(self.key.as_bytes()) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    /// Whether `tsuka fix` carries a mechanical edit for this finding.
    pub(crate) fn fixable(&self) -> bool {
        !self.autofix.is_empty()
    }
}

/// Something tsuka tells the user that is not a finding and never changes the exit code.
#[derive(Debug)]
pub struct Note {
    pub at: Location,
    pub message: String,
    /// Whether this note reports an unused suppression whose named rules all ran, so `tsuka fix` can remove `at`.
    pub(crate) removable_directive: bool,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub findings: Vec<Finding>,
    pub suppressed: usize,
    pub baselined: usize,
    /// The findings that `--since` hides, and its revision.
    pub preexisting: usize,
    pub since: String,
    pub notes: Vec<Note>,
}

impl Outcome {
    /// Drops the findings whose fingerprints are in `accepted` and records how many were hidden.
    pub fn hide_baselined(&mut self, accepted: &BTreeSet<String>) {
        self.baselined += self.hide(accepted);
    }

    /// Drops the findings that the project had at the git revision `since`, by their fingerprints, and records how many.
    pub fn hide_preexisting(&mut self, known: &BTreeSet<String>, since: String) {
        self.preexisting += self.hide(known);
        self.since = since;
    }

    fn hide(&mut self, known: &BTreeSet<String>) -> usize {
        if known.is_empty() {
            return 0;
        }
        let before = self.findings.len();
        self.findings.retain(|finding| !known.contains(&finding.fingerprint()));
        before - self.findings.len()
    }
}

#[derive(Debug)]
pub struct Options {
    /// The number of checkers; `None` lets tsrs choose.
    pub checkers: Option<usize>,
    /// The rules to run.
    pub rules: BTreeSet<&'static str>,
    /// Globs of project-relative paths whose findings and suppressions are left out.
    pub exclude_paths: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options { checkers: None, rules: RULES.iter().map(|rule| rule.name).collect(), exclude_paths: Vec::new() }
    }
}

impl Options {
    /// What the analysis has to collect for these rules.
    pub(crate) fn semantic(&self) -> tsuka_semantic::Options {
        tsuka_semantic::Options { checkers: self.checkers, code: self.rules.contains("repeated-logic") }
    }
}

pub fn check(root: &Path, options: &Options) -> Result<Outcome, Error> {
    let facts = tsuka_semantic::analyze(root, &options.semantic())?;
    Ok(evaluate(&facts, options))
}

pub(crate) fn evaluate(facts: &ProgramFacts, options: &Options) -> Outcome {
    let index = Index::new(facts);
    let exclude_globs: Vec<Vec<&str>> = options.exclude_paths.iter().map(|glob| split_glob(glob)).collect();
    let excluded_path = |path: &str| exclude_globs.iter().any(|glob| glob_segments_match(glob, path));
    // Facts from tests, support files and generated code inform the rules, but only the test rules check tests,
    // and nothing checks generated or support code (stories, fixtures, mocks, benchmarks, examples), or files that
    // `tsconfig.json` leaves out.
    let mut excluded: BTreeSet<&str> = BTreeSet::new();
    let mut outside: BTreeSet<&str> = BTreeSet::new();
    for file in &facts.files {
        if file.outside {
            outside.insert(&file.path);
        }
        if file.outside || matches!(file.kind, FileKind::Generated | FileKind::Support) || excluded_path(&file.path) {
            excluded.insert(&file.path);
        }
    }
    let active: Vec<rules::Check> =
        RULES.iter().filter(|rule| options.rules.contains(rule.name)).map(|rule| rule.check).collect();
    let mut findings: Vec<Finding> = run_rules(&active, &index, options.checkers)
        .into_iter()
        .filter(|finding| {
            !excluded.contains(finding.at.file.as_ref()) && (!index.in_test(&finding.at) || finding.rule.checks_tests)
        })
        .collect();
    sort_findings(&mut findings);
    for finding in &mut findings {
        if finding.autofix.iter().any(|op| outside.contains(op.file())) {
            finding.autofix.clear();
        }
    }
    let directives =
        facts.files.iter().filter(|file| !excluded.contains(file.path.as_str())).flat_map(|file| &file.directives);
    let mut outcome = suppress::apply(findings, directives, &options.rules);
    rules::merge_convention(&index, &mut outcome.findings);
    sort_findings(&mut outcome.findings);
    outcome
}

/// Orders findings by location, then rule, message and key, so the order never depends on emission order.
fn sort_findings(findings: &mut [Finding]) {
    findings.sort_by(|a, b| (&a.at, a.rule.name, &a.message, &a.key).cmp(&(&b.at, b.rule.name, &b.message, &b.key)));
}

fn run_rules(active: &[rules::Check], index: &Index<'_>, checkers: Option<usize>) -> Vec<Finding> {
    if active.is_empty() {
        return Vec::new();
    }
    let threads = checkers
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get))
        .clamp(1, active.len());
    if threads == 1 {
        return active.iter().flat_map(|check| (check.0)(index)).collect();
    }
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut out = Vec::new();
        while let Some(check) = active.get(next.fetch_add(1, Ordering::Relaxed)) {
            out.extend((check.0)(index));
        }
        out
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..threads).map(|_| scope.spawn(worker)).collect();
        let mut findings = worker();
        for handle in handles {
            findings.extend(handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        findings
    })
}

/// Splits an `exclude_paths` glob into segments. A glob that names a directory, with a trailing `/` or no wildcard in
/// its last segment, also matches everything below it, as in `tsconfig.json` `exclude`.
fn split_glob(glob: &str) -> Vec<&str> {
    let glob = glob.trim_start_matches("./");
    let (glob, directory) = glob.strip_suffix('/').map_or((glob, false), |dir| (dir, true));
    let mut segments: Vec<&str> = glob.split('/').collect();
    if directory || segments.last().is_some_and(|last| !last.contains(['*', '?'])) {
        segments.push("**");
    }
    segments
}

/// Matches a `/`-separated path against a pre-split glob: `*` and `?` stay within one segment, `**` spans any
/// number of them.
fn glob_segments_match(glob: &[&str], path: &str) -> bool {
    fn next_segment(rem: Option<&str>) -> Option<(&str, Option<&str>)> {
        let s = rem?;
        match s.split_once('/') {
            Some((head, tail)) => Some((head, Some(tail))),
            None => Some((s, None)),
        }
    }
    fn segment_match(pattern: &str, text: &str) -> bool {
        let mut pat = pattern.chars();
        let mut txt = text.chars();
        let mut star: Option<(&str, &str)> = None;
        loop {
            match (pat.clone().next(), txt.clone().next()) {
                (Some('*'), _) => {
                    pat.next();
                    star = Some((pat.as_str(), txt.as_str()));
                }
                (Some('?'), Some(_)) => {
                    pat.next();
                    txt.next();
                }
                (Some(pc), Some(tc)) if pc == tc => {
                    pat.next();
                    txt.next();
                }
                (None, None) => return true,
                _ => {
                    let Some((star_pat, star_txt)) = star else {
                        return false;
                    };
                    let mut next_txt = star_txt.chars();
                    if next_txt.next().is_none() {
                        return false;
                    }
                    pat = star_pat.chars();
                    txt = next_txt;
                    star = Some((star_pat, txt.as_str()));
                }
            }
        }
    }

    let mut gi = 0;
    let mut rem = Some(path);
    let mut star: Option<(usize, Option<&str>)> = None;
    while rem.is_some() {
        if glob.get(gi) == Some(&"**") {
            gi += 1;
            star = Some((gi, rem));
        } else if let (Some(&pat), Some((seg, next_rem))) = (glob.get(gi), next_segment(rem))
            && segment_match(pat, seg)
        {
            gi += 1;
            rem = next_rem;
        } else if let Some((star_gi, star_rem)) = star
            && let Some((_, next_star_rem)) = next_segment(star_rem)
        {
            gi = star_gi;
            rem = next_star_rem;
            star = Some((star_gi, next_star_rem));
        } else {
            return false;
        }
    }
    while glob.get(gi) == Some(&"**") {
        gi += 1;
    }
    gi == glob.len()
}

pub(crate) fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

pub(crate) fn ends_with_ignore_ascii_case(text: &str, suffix: &str) -> bool {
    let tail = text.len().checked_sub(suffix.len()).and_then(|start| text.as_bytes().get(start..));
    tail.is_some_and(|tail| tail.eq_ignore_ascii_case(suffix.as_bytes()))
}

#[cfg(test)]
fn glob_match(glob: &str, path: &str) -> bool {
    glob_segments_match(&split_glob(glob), path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_sort_by_key_last() {
        let rule = rule("invariant-argument").unwrap();
        let finding = |key: &str| Finding {
            rule,
            key: key.to_owned(),
            at: Location { file: "a.ts".into(), line: 1, column: 1, end_line: 1, end_column: 2 },
            message: "same".into(),
            evidence: Vec::new(),
            fix: String::new(),
            legit_if: String::new(),
            autofix: Vec::new(),
        };
        let mut findings = [finding("a.ts#b"), finding("a.ts#a")];
        sort_findings(&mut findings);
        assert_eq!(findings.map(|finding| finding.key), ["a.ts#a", "a.ts#b"]);
    }

    #[test]
    fn globs_match_segments() {
        assert!(glob_match("src/legacy/**", "src/legacy/a/b.ts"));
        assert!(glob_match("src/legacy/**", "src/legacy"));
        assert!(glob_match("**/*.gen.ts", "src/api/client.gen.ts"));
        assert!(glob_match("**/*.gen.ts", "src/client.gen.ts"));
        assert!(glob_match("**/*.gen.ts", "client.gen.ts"));
        assert!(!glob_match("src/*.ts", "src/a/b.ts"));
        assert!(glob_match("src/?.ts", "src/a.ts"));
        assert!(glob_match("./src/*.ts", "src/a.ts"));
        assert!(glob_match("././src/*.ts", "src/a.ts"));
    }

    #[test]
    fn globs_naming_a_directory_match_what_is_below_it() {
        assert!(glob_match("src/legacy", "src/legacy/a/b.ts"));
        assert!(glob_match("src/legacy/", "src/legacy/a.ts"));
        assert!(glob_match("**/__generated__", "src/api/__generated__/client.ts"));
        assert!(glob_match("src/old.ts", "src/old.ts"));
        assert!(!glob_match("src/legacy", "src/legacy-v2/a.ts"));
        assert!(glob_match("src/*/", "src/a/b.ts"));
        assert!(!glob_match("src/*", "src/a/b.ts"));
        assert!(!glob_match("**/*.gen.ts", "src/a.ts"));
    }

    #[test]
    fn glob_question_matches_single_utf8_char() {
        assert!(glob_match("?.ts", "é.ts"));
        assert!(!glob_match("??.ts", "é.ts"));
        assert!(glob_match("src/?.ts", "src/日.ts"));
        assert!(!glob_match("src/???.ts", "src/日.ts"));
    }

    #[test]
    fn glob_avoids_exponential_backtracking() {
        let long_a = "a".repeat(64);
        assert!(!glob_match("*a*a*a*a*a*a*a*a*b", &long_a));
        let deep = vec!["dir"; 64].join("/");
        assert!(!glob_match("**/**/**/**/**/x", &deep));
        assert!(glob_match("**/**/**/**/**/dir", &deep));
    }
}
