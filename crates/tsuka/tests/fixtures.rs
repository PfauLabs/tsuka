//! Runs tsuka on every project under `tests/fixtures/<rule>/<case>` and compares the text report with the
//! case's `expected.txt`.
//!
//! A variant, `tests/fixtures/<rule>/variants/<name>.edit`, is the rule's `reported` case with a few lines
//! changed. Its `<name>.expected` lists the findings that the change takes away (`-`) or adds (`+`), so each
//! variant shows which edit silences which finding. A variant that changes no finding fails.
//!
//! An edit file opens with a description, then has blocks of `--- <path>`, the old text, `+++` and the new
//! text. The old text must occur exactly once in the file; an empty old text creates the file.
//!
//! Notes, such as one for a `tsuka-ignore` comment that silences nothing, are compared like findings.
//!
//! `TSUKA_BLESS=1` rewrites `expected.txt` and `.expected` files.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tsuka::{Options, Outcome};

/// Projects checked at a time. Each run of tsuka has threads of its own.
const WORKERS: usize = 6;

#[test]
fn fixtures() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let bless = std::env::var_os("TSUKA_BLESS").is_some();
    let rules = sorted(&root).into_iter().filter(|path| path.is_dir());
    let cases: Vec<PathBuf> =
        rules.flat_map(|rule| sorted(&rule)).filter(|case| case.is_dir() && !case.ends_with("variants")).collect();
    let mut failed = Vec::new();
    let reports = in_parallel(&cases, |case| {
        let report = run(case, None);
        assert_eq!(report, run(case, Some(1)), "{}: output depends on the checker count", case.display());
        report
    });
    let mut edits = Vec::new();
    for (case, report) in cases.iter().zip(&reports) {
        compare(&case.join("expected.txt"), report, bless, &mut failed);
        let variants = case.with_file_name("variants");
        if case.ends_with("reported") && variants.exists() {
            let files = sorted(&variants).into_iter().filter(|path| path.extension().is_some_and(|ext| ext == "edit"));
            edits.extend(files.map(|edit| (case, report, edit)));
        }
    }
    let changed = in_parallel(&edits, |(reported, base, edit)| changes(base, &run(&apply(reported, edit), None)));
    for ((_, _, edit), changes) in edits.iter().zip(&changed) {
        if changes.is_empty() {
            failed.push(format!("{}: the edit changes no finding\n", edit.display()));
        } else {
            compare(&edit.with_extension("expected"), changes, bless, &mut failed);
        }
    }
    assert!(failed.is_empty(), "snapshots differ (TSUKA_BLESS=1 to accept):\n\n{}", failed.join("\n"));
}

/// What `work` gives for each item, in their order.
fn in_parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let result = work(item);
                    done.lock().unwrap().push((index, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|&(index, _)| index);
    done.into_iter().map(|(_, result)| result).collect()
}

fn run(case: &Path, checkers: Option<usize>) -> String {
    let options = Options { checkers, ..Options::default() };
    let outcome = tsuka::check(case, &options).unwrap_or_else(|error| panic!("{}: {error}", case.display()));
    render_text(&outcome)
}

fn render_text(outcome: &Outcome) -> String {
    let mut out = String::new();
    for finding in &outcome.findings {
        let at = &finding.at;
        writeln!(out, "error[{}]: {}", finding.rule.name, finding.message).unwrap();
        writeln!(out, "  --> {}:{}:{}", at.file, at.line, at.column).unwrap();
        for evidence in &finding.evidence {
            writeln!(out, "   = evidence: {evidence}").unwrap();
        }
        writeln!(out, "   = fix: {}", finding.fix).unwrap();
        writeln!(out, "   = legit if: {}", finding.legit_if).unwrap();
        out.push('\n');
    }
    for note in &outcome.notes {
        writeln!(out, "note: {}", note.message).unwrap();
        writeln!(out, "  --> {}:{}:{}", note.at.file, note.at.line, note.at.column).unwrap();
    }
    out
}

fn compare(expected: &Path, actual: &str, bless: bool, failed: &mut Vec<String>) {
    if bless {
        std::fs::write(expected, actual).unwrap();
    } else if std::fs::read_to_string(expected).ok().as_deref() != Some(actual) {
        failed.push(format!("{}:\n{actual}", expected.display()));
    }
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    paths
}

/// The findings and notes, by headline, that one report has and the other lacks. Locations are left out because an edit
/// moves the lines below it.
fn changes(base: &str, variant: &str) -> String {
    let mut count: BTreeMap<&str, i32> = BTreeMap::new();
    let headlines = |report| str::lines(report).filter(|line| line.starts_with("error[") || line.starts_with("note: "));
    for line in headlines(base) {
        *count.entry(line).or_default() -= 1;
    }
    for line in headlines(variant) {
        *count.entry(line).or_default() += 1;
    }
    let mut changes = String::new();
    for (line, &n) in count.iter().filter(|(_, n)| **n < 0) {
        for _ in 0..n.unsigned_abs() {
            let _ = writeln!(changes, "- {line}");
        }
    }
    for (line, &n) in count.iter().filter(|(_, n)| **n > 0) {
        for _ in 0..n.unsigned_abs() {
            let _ = writeln!(changes, "+ {line}");
        }
    }
    changes
}

/// Copies the reported case to a scratch directory and applies the edit file to it.
fn apply(reported: &Path, edit: &Path) -> PathBuf {
    let rule = reported.parent().unwrap().file_name().unwrap();
    let name = edit.file_stem().unwrap();
    let project = Path::new(env!("CARGO_TARGET_TMPDIR")).join("variants").join(rule).join(name);
    let _ = std::fs::remove_dir_all(&project);
    copy(reported, &project);

    let text = std::fs::read_to_string(edit).unwrap();
    let mut blocks = text.split("\n--- ");
    let description = blocks.next().unwrap_or_default();
    assert!(!description.trim().is_empty(), "{}: the edit has no description", edit.display());
    for block in blocks {
        let mut lines = block.lines();
        let path = lines.next().unwrap();
        assert!(block.lines().any(|line| line == "+++"), "{}: a block for {path} has no `+++` line", edit.display());
        let old = lines.by_ref().take_while(|&line| line != "+++").collect::<Vec<_>>().join("\n");
        let new = lines.collect::<Vec<_>>().join("\n");
        let file = project.join(path);
        let source = if old.is_empty() {
            assert!(!file.exists(), "{}: {path} exists, so the old text must not be empty", edit.display());
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            format!("{new}\n")
        } else {
            let source = std::fs::read_to_string(&file).unwrap_or_default();
            assert_eq!(source.matches(&old).count(), 1, "{}: the old text must occur once in {path}", edit.display());
            source.replacen(&old, &new, 1)
        };
        std::fs::write(&file, source).unwrap();
    }
    project
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for path in sorted(from) {
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &target);
        } else if !path.ends_with("expected.txt") {
            std::fs::copy(&path, target).unwrap();
        }
    }
}
