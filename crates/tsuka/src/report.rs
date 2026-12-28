use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::Path;

use serde::Serialize;
use tsuka_semantic::facts::Location;

use crate::{Outcome, RULES, Severity};

const MAX_SNIPPET_WIDTH: usize = 120;
const TAB_WIDTH: usize = 4;
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Human-readable report with single-line source snippets, caret underlines, optional ANSI colors and a summary.
pub fn pretty(root: &Path, outcome: &Outcome, color: bool) -> String {
    let Palette { bold, bold_red, bold_yellow, bold_cyan, bold_green, yellow, reset } = Palette::new(color);
    let mut sources = std::collections::BTreeMap::new();
    let mut out = String::new();

    for finding in &outcome.findings {
        let at = &finding.at;
        let severity = finding.rule.profile.severity();
        let paint = if severity == Severity::Error { bold_red } else { bold_yellow };
        let gutter = (usize::try_from(at.line.checked_ilog10().unwrap_or(0)).unwrap_or(0) + 1).max(2);
        let _ =
            writeln!(out, "{paint}{}[{}]{reset}{bold}: {}{reset}", severity.name(), finding.rule.name, finding.message);
        let _ = writeln!(out, "{:gutter$}{bold_cyan}-->{reset} {at}", "");

        let source = sources.entry(&at.file).or_insert_with(|| read_source(&root.join(&*at.file))).as_deref();
        if let Some(snippet) = source.and_then(|text| extract_snippet(text, at)) {
            let offset = snippet.offset;
            let width = snippet.width;
            let _ = writeln!(out, "{:gutter$} {bold_cyan}|{reset}", "");
            let _ = writeln!(out, "{bold_cyan}{:>gutter$} |{reset} {}", at.line, snippet.line);
            let _ = writeln!(out, "{:gutter$} {bold_cyan}|{reset} {:offset$}{paint}{:^<width$}{reset}", "", "", "");
        }

        for evidence in &finding.evidence {
            let _ = writeln!(out, "{:gutter$} {bold_cyan}= evidence:{reset} {evidence}", "");
        }
        let _ = writeln!(out, "{:gutter$} {bold_cyan}={reset} {bold_green}fix:{reset} {}", "", finding.fix);
        let _ = writeln!(out, "{:gutter$} {bold_cyan}={reset} {yellow}legit if:{reset} {}", "", finding.legit_if);
        out.push('\n');
    }

    for note in &outcome.notes {
        let _ = writeln!(out, "{bold_cyan}note{reset}: {}", note.message);
        let _ = writeln!(out, "  {bold_cyan}-->{reset} {}", note.at);
    }
    if !outcome.notes.is_empty() {
        out.push('\n');
    }

    let mut extras = Vec::new();
    if outcome.suppressed > 0 {
        extras.push(format!("{} suppressed", outcome.suppressed));
    }
    if outcome.baselined > 0 {
        extras.push(format!("{} baselined", outcome.baselined));
    }
    if outcome.preexisting > 0 {
        extras.push(format!("{} not new since {}", outcome.preexisting, outcome.since));
    }
    let extras = if extras.is_empty() { String::new() } else { format!(" ({})", extras.join(", ")) };
    let count = outcome.findings.len();
    if count == 0 {
        let _ = writeln!(out, "{bold}tsuka: no findings{extras}{reset}");
    } else {
        let files = outcome.findings.iter().map(|finding| &finding.at.file).collect::<BTreeSet<_>>().len();
        let finding_word = if count == 1 { "finding" } else { "findings" };
        let file_word = if files == 1 { "file" } else { "files" };
        let _ = writeln!(out, "{bold_red}{count} {finding_word}{reset}{bold} in {files} {file_word}{extras}{reset}");
    }
    if let Some(hint) = fix_hint(outcome) {
        let _ = writeln!(out, "{hint}");
    }
    out
}

/// Reads a source file the way tsrs does, so that lines and columns agree: without a UTF-8 byte order mark, and with
/// invalid UTF-8 replaced.
fn read_source(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Some(String::from_utf8_lossy(text).into_owned())
}

/// How many findings and unused suppressions `tsuka fix` can take; `None` when none.
fn fix_hint(outcome: &Outcome) -> Option<String> {
    let fixable = outcome.findings.iter().filter(|finding| finding.fixable()).count();
    let unused = outcome.notes.iter().filter(|note| note.removable_directive).count();
    let mut parts = Vec::new();
    if fixable > 0 {
        if fixable == outcome.findings.len() {
            parts.push("fix all of them".to_owned());
        } else {
            parts.push(format!("fix {fixable} of them"));
        }
    }
    if unused > 0 {
        let word = if unused == 1 { "unused suppression" } else { "unused suppressions" };
        parts.push(format!("remove {unused} {word}"));
    }
    (!parts.is_empty()).then(|| format!("tsuka: `tsuka fix` can {} by itself", parts.join(" and ")))
}

/// Bump `SCHEMA_VERSION` when a field changes meaning or goes away; new fields keep it.
const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize)]
struct Json<'a> {
    schema_version: u32,
    tool: Tool,
    count: usize,
    suppressed: usize,
    baselined: usize,
    preexisting: usize,
    findings: Vec<JsonFinding<'a>>,
    notes: Vec<JsonNote<'a>>,
}

#[derive(Serialize)]
struct Tool {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct JsonLocation<'a> {
    file: &'a str,
    line: u32,
    column: u32,
    end_line: u32,
    end_column: u32,
}

impl<'a> From<&'a Location> for JsonLocation<'a> {
    fn from(loc: &'a Location) -> Self {
        Self { file: &loc.file, line: loc.line, column: loc.column, end_line: loc.end_line, end_column: loc.end_column }
    }
}

#[derive(Serialize)]
struct JsonFinding<'a> {
    rule: &'static str,
    severity: &'static str,
    profile: &'static str,
    category: &'static str,
    fingerprint: String,
    message: &'a str,
    location: JsonLocation<'a>,
    evidence: &'a [String],
    fixable: bool,
    fix: &'a str,
    legit_if: &'a str,
    suppress: String,
    docs_url: String,
}

#[derive(Serialize)]
struct JsonNote<'a> {
    message: &'a str,
    location: JsonLocation<'a>,
}

pub fn json(outcome: &Outcome) -> String {
    let findings = outcome
        .findings
        .iter()
        .map(|finding| {
            let rule = finding.rule;
            JsonFinding {
                rule: rule.name,
                severity: rule.profile.severity().name(),
                profile: rule.profile.name(),
                category: rule.category,
                fingerprint: finding.fingerprint(),
                message: &finding.message,
                location: JsonLocation::from(&finding.at),
                evidence: &finding.evidence,
                fixable: finding.fixable(),
                fix: &finding.fix,
                legit_if: &finding.legit_if,
                suppress: rule.suppress(),
                docs_url: rule.docs_url(),
            }
        })
        .collect();
    let notes = outcome
        .notes
        .iter()
        .map(|note| JsonNote { message: &note.message, location: JsonLocation::from(&note.at) })
        .collect();
    let report = Json {
        schema_version: SCHEMA_VERSION,
        tool: Tool { name: "tsuka", version: VERSION },
        count: outcome.findings.len(),
        suppressed: outcome.suppressed,
        baselined: outcome.baselined,
        preexisting: outcome.preexisting,
        findings,
        notes,
    };
    // korsai-ignore[panic-reachable-from-pub]: serde_json fails only on non-string map keys, and the report has none
    serde_json::to_string_pretty(&report).expect("reports serialize") + "\n"
}

fn pascal_case(kebab: &str) -> String {
    let mut out = String::with_capacity(kebab.len());
    for word in kebab.split('-') {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

/// Percent-encodes a `/`-separated path for a SARIF `uri`, which must be a valid URI reference: a space, `#`, `%` or
/// `?` in a file name would otherwise break it, and a `:` in the first segment would read as a scheme.
fn uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &byte in path.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=@".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A SARIF `artifactLocation`. Paths in the project resolve against `%SRCROOT%`; files outside it reach reports as
/// absolute paths and become `file://` URIs.
fn artifact_location(path: &str) -> serde_json::Value {
    if let [letter, b':', b'/', ..] = path.as_bytes()
        && letter.is_ascii_alphabetic()
        && let Some(rest) = path.get(2..)
    {
        serde_json::json!({ "uri": format!("file:///{}:{}", char::from(*letter), uri_path(rest)) })
    } else if path.starts_with('/') {
        serde_json::json!({ "uri": format!("file://{}", uri_path(path)) })
    } else {
        serde_json::json!({ "uri": uri_path(path), "uriBaseId": "%SRCROOT%" })
    }
}

/// SARIF 2.1.0, in the shape GitHub code scanning accepts.
pub fn sarif(outcome: &Outcome) -> String {
    let rules: Vec<serde_json::Value> = RULES
        .iter()
        .map(|rule| {
            let docs_url = rule.docs_url();
            let help_text = format!("{} Suppress with `{}`. See {docs_url}", rule.summary, rule.suppress());
            serde_json::json!({
                "id": rule.name,
                "name": pascal_case(rule.name),
                "shortDescription": { "text": rule.summary },
                "fullDescription": { "text": rule.summary },
                "helpUri": docs_url,
                "help": { "text": help_text },
                "defaultConfiguration": { "level": rule.profile.severity().name() },
                "properties": { "tags": [rule.category, rule.profile.name()] },
            })
        })
        .collect();
    let results: Vec<serde_json::Value> = outcome
        .findings
        .iter()
        .map(|finding| {
            let rule = finding.rule;
            let mut text = String::from(finding.message.as_str());
            for line in &finding.evidence {
                let _ = write!(text, "\nevidence: {line}");
            }
            let _ = write!(text, "\nfix: {}\nlegit if: {}", finding.fix, finding.legit_if);
            let at = &finding.at;
            let mut result = serde_json::json!({
                "ruleId": rule.name,
                "level": rule.profile.severity().name(),
                "message": { "text": text },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": artifact_location(&at.file),
                        "region": {
                            "startLine": at.line,
                            "startColumn": at.column,
                            "endLine": at.end_line,
                            "endColumn": at.end_column,
                        },
                    },
                }],
                "partialFingerprints": { "tsuka/v1": finding.fingerprint() },
            });
            if let Some(idx) = RULES.iter().position(|other| other.name == rule.name)
                && let Some(obj) = result.as_object_mut()
            {
                obj.insert("ruleIndex".to_owned(), serde_json::Value::from(idx));
            }
            result
        })
        .collect();
    let report = serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "tsuka",
                    "version": VERSION,
                    "semanticVersion": VERSION,
                    "informationUri": "https://github.com/PfauLabs/tsuka",
                    "rules": rules,
                },
            },
            "columnKind": "utf16CodeUnits",
            "results": results,
        }],
    });
    format!("{report:#}\n")
}

struct Palette {
    bold: &'static str,
    bold_red: &'static str,
    bold_yellow: &'static str,
    bold_cyan: &'static str,
    bold_green: &'static str,
    yellow: &'static str,
    reset: &'static str,
}

impl Palette {
    fn new(color: bool) -> Self {
        if color {
            Self {
                bold: "\x1b[1m",
                bold_red: "\x1b[1;31m",
                bold_yellow: "\x1b[1;33m",
                bold_cyan: "\x1b[1;36m",
                bold_green: "\x1b[1;32m",
                yellow: "\x1b[33m",
                reset: "\x1b[0m",
            }
        } else {
            Self { bold: "", bold_red: "", bold_yellow: "", bold_cyan: "", bold_green: "", yellow: "", reset: "" }
        }
    }
}

struct Snippet {
    line: String,
    offset: usize,
    width: usize,
}

fn extract_snippet(source: &str, at: &Location) -> Option<Snippet> {
    let line_idx = usize::try_from(at.line.checked_sub(1)?).ok()?;
    let raw = ecma_line(source, line_idx)?;
    let start_col = usize::try_from(at.column.saturating_sub(1)).ok()?;
    let start_char = utf16_offset_to_char_index(raw, start_col);
    // A node that spans lines is underlined to the end of its first line.
    let end_char = if at.end_line == at.line {
        let end_col = usize::try_from(at.end_column.saturating_sub(1)).ok()?;
        utf16_offset_to_char_index(raw, end_col)
    } else {
        raw.chars().count()
    };
    let span_chars = end_char.saturating_sub(start_char).max(1);

    let mut expanded = String::with_capacity(raw.len());
    let mut vis_len = 0usize;
    let mut vis_start = None;
    let mut vis_end = None;
    for (idx, ch) in raw.chars().enumerate() {
        if idx == start_char {
            vis_start = Some(vis_len);
        }
        if ch == '\t' {
            expanded.extend(std::iter::repeat_n(' ', TAB_WIDTH));
            vis_len += TAB_WIDTH;
        } else {
            // Control and bidirectional override characters from the scanned code must not reach the terminal.
            let unprintable = ch.is_control() || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
            expanded.push(if unprintable { char::REPLACEMENT_CHARACTER } else { ch });
            vis_len += 1;
        }
        if idx + 1 == start_char + span_chars {
            vis_end = Some(vis_len);
        }
    }
    let total = vis_len;
    let vis_start = vis_start.unwrap_or(total);
    let vis_end = vis_end.unwrap_or_else(|| total.max(vis_start + 1));
    let vis_width = vis_end.saturating_sub(vis_start).max(1);

    if total <= MAX_SNIPPET_WIDTH {
        let clamped_width = vis_width.min(total.saturating_sub(vis_start).max(1));
        return Some(Snippet { line: expanded, offset: vis_start, width: clamped_width });
    }

    let win_start = vis_start.saturating_sub(30);
    let has_left = win_start > 0;
    let budget = MAX_SNIPPET_WIDTH - usize::from(has_left);
    let remaining = total.saturating_sub(win_start);
    let has_right = remaining > budget;
    let body_len = if has_right { budget.saturating_sub(1) } else { remaining };
    let win_end = (win_start + body_len).min(total);

    let mut line = String::new();
    if has_left {
        line.push('…');
    }
    line.extend(expanded.chars().skip(win_start).take(win_end - win_start));
    if has_right {
        line.push('…');
    }
    let offset = (vis_start - win_start) + usize::from(has_left);
    let max_carets = (win_end.saturating_sub(vis_start)).max(1);
    Some(Snippet { line, offset, width: vis_width.min(max_carets) })
}

/// The 0-based line `index` of `source`, split at the ECMAScript line terminators tsrs counts lines by: LF, CR, CRLF,
/// U+2028 and U+2029. `None` past the end, including the empty line after a final terminator.
fn ecma_line(source: &str, index: usize) -> Option<&str> {
    let is_terminator = |ch| matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let mut rest = source;
    for _ in 0..index {
        let (line, after) = rest.split_once(is_terminator)?;
        let after_cr = rest.as_bytes().get(line.len()) == Some(&b'\r');
        rest = if after_cr { after.strip_prefix('\n').unwrap_or(after) } else { after };
    }
    if rest.is_empty() {
        return None;
    }
    Some(rest.split_once(is_terminator).map_or(rest, |(line, _)| line))
}

fn utf16_offset_to_char_index(line: &str, utf16_col: usize) -> usize {
    let mut utf16 = 0;
    let mut count = 0;
    for ch in line.chars() {
        if utf16 >= utf16_col {
            return count;
        }
        utf16 += ch.len_utf16();
        count += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Finding, Note, rule};

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let base =
                option_env!("CARGO_TARGET_TMPDIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
            let path = base.join(format!("tsuka-report-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn at(line: u32, column: u32, end_column: u32) -> Location {
        Location { file: "src/api.ts".into(), line, column, end_line: line, end_column }
    }

    fn sample() -> Outcome {
        let finding = Finding {
            rule: rule("invariant-argument").unwrap(),
            key: "src/api.ts#fetchUser(retries)".into(),
            at: at(1, 39, 54),
            message: "every call of `fetchUser` passes `3` as `retries`".into(),
            evidence: vec!["production calls: src/page.ts:4:3".into()],
            fix: "remove `retries` and use `3` inside `fetchUser`".into(),
            legit_if: "callers outside this project need other values".into(),
            autofix: Vec::new(),
        };
        let note =
            Note { at: at(3, 1, 30), message: "unused tsuka-ignore[pass-through]".into(), removable_directive: false };
        Outcome { findings: vec![finding], suppressed: 2, notes: vec![note], ..Outcome::default() }
    }

    #[test]
    fn pretty_renders_snippet_notes_and_summary() {
        let dir = TempDir::new("pretty");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/api.ts"),
            "export function fetchUser(id: string, retries: number): string {\n  return `${id}:${retries}`;\n}\n",
        )
        .unwrap();

        let outcome = sample();
        let plain = pretty(dir.path(), &outcome, false);
        assert!(plain.starts_with("warning[invariant-argument]: "));
        assert!(plain.contains(" 1 | export function fetchUser(id: string, retries: number): string {\n"));
        assert!(plain.contains("   |                                       ^^^^^^^^^^^^^^^\n"));
        assert!(plain.contains("note: unused tsuka-ignore[pass-through]\n  --> src/api.ts:3:1\n"));
        assert!(plain.ends_with("1 finding in 1 file (2 suppressed)\n"));
        assert!(!plain.contains('\x1b'));

        let colored = pretty(dir.path(), &outcome, true);
        assert!(colored.contains("\x1b[1;33mwarning[invariant-argument]\x1b[0m"));
        assert!(colored.contains("\x1b[1;33m^^^^^^^^^^^^^^^\x1b[0m"));

        let clean = Outcome { baselined: 1, ..Outcome::default() };
        assert_eq!(pretty(dir.path(), &clean, false), "tsuka: no findings (1 baselined)\n");
        let since = Outcome { suppressed: 1, preexisting: 2, since: "main".into(), ..Outcome::default() };
        assert_eq!(pretty(dir.path(), &since, false), "tsuka: no findings (1 suppressed, 2 not new since main)\n");
    }

    #[test]
    fn json_carries_the_contract() {
        let report: serde_json::Value = serde_json::from_str(&json(&sample())).unwrap();
        assert_eq!(report["schema_version"], 1);
        assert_eq!(report["count"], 1);
        assert_eq!(report["suppressed"], 2);
        assert_eq!(report["preexisting"], 0);
        let finding = &report["findings"][0];
        assert_eq!(finding["severity"], "warning");
        assert_eq!(finding["profile"], "experimental");
        assert_eq!(finding["fingerprint"], sample().findings[0].fingerprint());
        assert_eq!(finding["fixable"], false);
        assert_eq!(finding["location"]["end_column"], 54);
        assert_eq!(finding["suppress"], "// tsuka-ignore[invariant-argument]: <reason>");
        assert_eq!(finding["docs_url"], "https://github.com/PfauLabs/tsuka/blob/main/docs/rules/invariant-argument.md");
        assert_eq!(report["notes"][0]["location"]["line"], 3);
    }

    #[test]
    fn sarif_preserves_contract_and_key_order() {
        let raw = sarif(&sample());
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        // Round-tripping through `serde_json::Value` (alphabetical BTreeMap order) must be byte-identical.
        assert_eq!(raw, format!("{parsed:#}\n"));
        assert_eq!(parsed["version"], "2.1.0");
        assert_eq!(parsed["runs"][0]["columnKind"], "utf16CodeUnits");
        let result = &parsed["runs"][0]["results"][0];
        assert_eq!(result["ruleId"], "invariant-argument");
        assert!(result["ruleIndex"].is_u64());
        assert_eq!(result["level"], "warning");
        assert_eq!(result["partialFingerprints"]["tsuka/v1"], sample().findings[0].fingerprint());
        assert_eq!(result["locations"][0]["physicalLocation"]["artifactLocation"]["uri"], "src/api.ts");
        assert_eq!(result["locations"][0]["physicalLocation"]["region"]["endColumn"], 54);
        assert_eq!(pascal_case("invariant-argument"), "InvariantArgument");
        assert_eq!(pascal_case("über-rule"), "ÜberRule");
    }

    #[test]
    fn snippet_expands_tabs_and_windows_long_lines() {
        let tabbed = extract_snippet("\t\tconst value = 42;", &at(1, 9, 14)).unwrap();
        assert_eq!(tabbed.line, "        const value = 42;");
        assert_eq!(tabbed.offset, 14);
        assert_eq!(tabbed.width, 5);

        let long = format!("{}target{}", "a".repeat(80), "b".repeat(120));
        let windowed = extract_snippet(&long, &at(1, 81, 87)).unwrap();
        assert!(windowed.line.starts_with('…'));
        assert!(windowed.line.ends_with('…'));
        assert!(windowed.line.chars().count() <= MAX_SNIPPET_WIDTH);
        let highlighted: String = windowed.line.chars().skip(windowed.offset).take(windowed.width).collect();
        assert_eq!(highlighted, "target");
    }

    #[test]
    fn snippet_lines_follow_ecmascript_line_terminators() {
        let source = "a\rb\r\nc\u{2028}d\u{2029}e\nf\n";
        let lines: Vec<_> = (0..7).map(|index| ecma_line(source, index)).collect();
        assert_eq!(lines, [Some("a"), Some("b"), Some("c"), Some("d"), Some("e"), Some("f"), None]);
        assert_eq!(ecma_line("", 0), None);
        assert_eq!(ecma_line("a\n\nb", 1), Some(""));
    }

    #[test]
    fn snippet_hides_control_and_bidi_characters() {
        let snippet = extract_snippet("x = '\x1b[2J\u{202E}';", &at(1, 1, 2)).unwrap();
        assert_eq!(snippet.line, "x = '\u{FFFD}[2J\u{FFFD}';");
    }

    #[test]
    fn pretty_skips_the_byte_order_mark() {
        let dir = TempDir::new("bom");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/api.ts"), "\u{FEFF}export const answer = 42;\n").unwrap();
        let mut outcome = sample();
        outcome.findings[0].at = at(1, 14, 20);
        let plain = pretty(dir.path(), &outcome, false);
        assert!(plain.contains(" 1 | export const answer = 42;\n   |              ^^^^^^\n"), "{plain}");
    }

    #[test]
    fn sarif_uris_are_percent_encoded() {
        assert_eq!(uri_path("src/api.ts"), "src/api.ts");
        assert_eq!(uri_path("src/my file#1.ts"), "src/my%20file%231.ts");
        assert_eq!(uri_path("a:b/100%.ts"), "a%3Ab/100%25.ts");
        assert_eq!(uri_path("src/日.ts"), "src/%E6%97%A5.ts");
    }

    #[test]
    fn sarif_locations_outside_the_project_are_file_uris() {
        assert_eq!(
            artifact_location("/home/me/shared/types.ts"),
            serde_json::json!({ "uri": "file:///home/me/shared/types.ts" })
        );
        assert_eq!(artifact_location("C:/work/a b.ts"), serde_json::json!({ "uri": "file:///C:/work/a%20b.ts" }));
        assert_eq!(artifact_location("src/a.ts"), serde_json::json!({ "uri": "src/a.ts", "uriBaseId": "%SRCROOT%" }));
    }
}
