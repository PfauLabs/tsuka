use std::collections::{BTreeMap, BTreeSet};

use tsrs_ast::{Kind, Node, SourceFile};
use tsrs_core::P;

use super::{node_end, node_pos};
use crate::facts::{Directive, DirectiveScope, Location};
use crate::line_and_column;

const MARKER: &str = "tsuka-ignore";

/// The `tsuka-ignore` comments of `file`, in source order.
pub(super) fn directives(path: &str, file: P<SourceFile>) -> Vec<Directive> {
    let text = file.text();
    if !text.contains(MARKER) {
        return Vec::new();
    }
    // Every comment is trivia before a node: on the line of the token before it, or on lines of its own. A comment
    // alone before a closing brace is missed, but it precedes no code to silence.
    let mut comments = BTreeSet::new();
    let mut decorator_spans = BTreeMap::new();
    collect(text, file.as_node(), &mut comments, &mut decorator_spans);
    // The line of a declaration's first decorator -> the line where the declaration itself starts.
    let mut decorated: BTreeMap<u32, u32> = BTreeMap::new();
    for (start, end) in decorator_spans.into_values() {
        let (first, _) = line_and_column(file, start);
        let (declaration, _) = line_and_column(file, tsrs_scanner::skip_trivia(text, end));
        let last = decorated.entry(first).or_insert(first);
        *last = (*last).max(declaration);
    }
    // Lines as `line_and_column` counts them: CR, LS and PS end a line too.
    let starts = tsrs_scanner::get_ecma_line_starts(&*file);
    let line_ends: Vec<usize> = starts.iter().skip(1).map(|&next| next as usize).chain([text.len()]).collect();
    let lines: Vec<&str> =
        starts.iter().zip(&line_ends).map(|(&start, &end)| text.get(start as usize..end).unwrap_or_default()).collect();
    comments
        .into_iter()
        .filter_map(|(pos, end)| {
            let comment = text.get(pos as usize..end as usize)?;
            let body = match comment.strip_prefix("//") {
                Some(body) => body,
                None => {
                    let inner = comment.strip_prefix("/*").unwrap_or(comment);
                    let inner = inner.strip_suffix("*/").unwrap_or(inner);
                    inner.trim_start_matches('*')
                }
            };
            let parsed = parse(body.trim())?;
            let (line, column) = line_and_column(file, pos);
            let (end_line, end_column) = line_and_column(file, end);
            let scope = match parsed.scope {
                Scope::File => DirectiveScope::File,
                Scope::Lines => {
                    let line_start = starts.get((line as usize).saturating_sub(1)).map_or(0, |&start| start as usize);
                    let line_end = line_ends.get((end_line as usize).saturating_sub(1)).copied().unwrap_or(text.len());
                    let followed_by = if !text.get(line_start..pos as usize)?.trim().is_empty() {
                        Followed::CodeBefore
                    } else if is_code(text.get(end as usize..line_end)?) {
                        Followed::CodeAfter
                    } else {
                        Followed::NextLines
                    };
                    let (first, last) = covered_lines(&lines, &decorated, followed_by, line, end_line);
                    DirectiveScope::Lines(first..=last)
                }
            };
            let at = Location { file: super::intern(path), line, column, end_line, end_column };
            Some(Directive { at, scope, rules: parsed.rules, reason: parsed.reason })
        })
        .collect()
}

/// Collects the spans of comments that mention the marker, and for each decorated declaration the span from the start
/// of its first decorator to the end of its last.
fn collect(
    text: &'static str,
    node: P<Node>,
    comments: &mut BTreeSet<(u32, u32)>,
    decorator_spans: &mut BTreeMap<P<Node>, (u32, u32)>,
) {
    let pos = node_pos(node);
    let found =
        tsrs_scanner::get_trailing_comment_ranges(text, pos).chain(tsrs_scanner::get_leading_comment_ranges(text, pos));
    for range in found {
        let (start, end) = (range.pos(), range.end());
        if text.get(start as usize..end as usize).is_some_and(|raw| raw.contains(MARKER)) {
            comments.insert((start, end));
        }
    }
    if node.kind() == Kind::Decorator
        && let Some(declaration) = node.parent()
    {
        let (start, end) = (tsrs_scanner::skip_trivia(text, pos), node_end(node));
        let span = decorator_spans.entry(declaration).or_insert((start, end));
        *span = (span.0.min(start), span.1.max(end));
    }
    node.for_each_child(&mut |child| {
        collect(text, child, comments, decorator_spans);
        false
    });
}

#[derive(PartialEq)]
enum Scope {
    Lines,
    File,
}

struct ParsedDirective {
    scope: Scope,
    rules: Vec<String>,
    reason: Option<String>,
}

/// Whether a comment's text is a `tsuka-ignore` directive, well-formed or not.
pub(super) fn is_directive(body: &str) -> bool {
    parse(body).is_some()
}

/// Reads `tsuka-ignore[a, b]: reason` or `tsuka-ignore-file[a]: reason` from a comment's text. A longer word such as
/// `tsuka-ignored` is prose, but another form such as `tsuka-ignore-files[a]` or `tsuka-ignore-next-line` reads as a
/// `tsuka-ignore` that names no rule, so that the mistake gets a note rather than passing in silence.
fn parse(body: &str) -> Option<ParsedDirective> {
    let in_word = |rest: &str| rest.starts_with(|c: char| c.is_alphanumeric() || c == '_');
    let rest = body.strip_prefix(MARKER).filter(|rest| !in_word(rest))?;
    let (scope, rest) = match rest.strip_prefix("-file") {
        Some(rest) if !in_word(rest) => (Scope::File, rest),
        _ => (Scope::Lines, rest),
    };
    let (rules, rest) = match rest.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((names, rest)) => {
            let mut rules: Vec<String> =
                names.split(',').map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect();
            rules.sort();
            (rules, rest)
        }
        None => (Vec::new(), rest),
    };
    let reason = rest.trim_start().strip_prefix(':').unwrap_or(rest).trim();
    Some(ParsedDirective { scope, rules, reason: (!reason.is_empty()).then(|| reason.to_owned()) })
}

#[derive(Clone, Copy)]
enum Followed {
    CodeBefore,
    CodeAfter,
    NextLines,
}

/// The comment's own line when code comes before it on that line. Otherwise the line of the code that follows it, on
/// its last line or below, through the decorators that start there to the declaration they decorate.
fn covered_lines(
    lines: &[&str],
    decorated: &BTreeMap<u32, u32>,
    followed_by: Followed,
    line: u32,
    end_line: u32,
) -> (u32, u32) {
    let first = match followed_by {
        Followed::CodeBefore => return (line, line),
        Followed::CodeAfter => end_line,
        Followed::NextLines => {
            let Some(skipped) = lines.iter().skip(end_line as usize).position(|line| is_code(line)) else {
                return (line, line);
            };
            u32::try_from(skipped).map_or(u32::MAX, |skipped| end_line.saturating_add(skipped).saturating_add(1))
        }
    };
    (first, decorated.get(&first).copied().unwrap_or(first))
}

fn is_code(line: &str) -> bool {
    let line = line.trim();
    !(line.is_empty() || line.starts_with("//") || line.starts_with("/*") || line.starts_with('*'))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{FileOverride, Options, analyze_overlay};

    #[test]
    fn parses_rules_scope_and_reason() {
        let parsed = parse("tsuka-ignore[pass-through, field-leak]: the hook pins the type").unwrap();
        assert!(parsed.scope == Scope::Lines);
        assert_eq!(parsed.rules, ["field-leak", "pass-through"]);
        assert_eq!(parsed.reason.as_deref(), Some("the hook pins the type"));

        let parsed = parse("tsuka-ignore-file[module-cycle]").unwrap();
        assert!(parsed.scope == Scope::File);
        assert_eq!(parsed.rules, ["module-cycle"]);
        assert_eq!(parsed.reason, None);

        let parsed = parse("tsuka-ignore: why").unwrap();
        assert!(parsed.rules.is_empty());
        assert_eq!(parsed.reason.as_deref(), Some("why"));

        assert!(parse("see tsuka-ignore in the README").is_none());
        assert!(parse("tsuka-ignored until the migration lands").is_none());
        assert!(parse("tsuka-ignore_me").is_none());
        for typo in ["tsuka-ignore-files[module-cycle]: typo", "tsuka-ignore-next-line"] {
            let parsed = parse(typo).unwrap();
            assert!(parsed.scope == Scope::Lines && parsed.rules.is_empty(), "{typo}");
        }
    }

    #[test]
    fn counts_lines_as_ecmascript_does() {
        let dir = crate::tests::TempDir::new("directive-line-breaks");
        let source = "export const a = \"\u{2028}\";\r\n// tsuka-ignore[x]: y\r\nexport const b = 1;\r// tsuka-ignore[x]: z\rexport const c = 2;\r\n";
        let overlay = BTreeMap::from([
            ("tsconfig.json".to_owned(), FileOverride::Replace(r#"{ "include": ["src"] }"#.to_owned())),
            ("src/a.ts".to_owned(), FileOverride::Replace(source.to_owned())),
        ]);
        let facts =
            analyze_overlay(dir.path(), &Options { checkers: Some(1), ..Options::default() }, &overlay).unwrap();
        let file = facts.files.iter().find(|file| file.path == "src/a.ts").unwrap();
        let scopes: Vec<_> = file.directives.iter().map(|directive| directive.scope.clone()).collect();
        assert_eq!(scopes, [DirectiveScope::Lines(4..=4), DirectiveScope::Lines(6..=6)]);
    }

    #[test]
    fn covers_the_code_that_follows_through_decorators() {
        let dir = crate::tests::TempDir::new("directive-coverage");
        let source = r#"// tsuka-ignore[x]: a

@Injectable()
@Other()
export class A {}
/* tsuka-ignore[x]: b */ export const b = 1;
// tsuka-ignore[x]: c
@Component({
  selector: "c",
}) @Other()
export class C {}
const d = 1; // tsuka-ignore[x]: d
/* tsuka-ignore[x]: e */
export const e = d;
"#;
        let overlay = BTreeMap::from([
            ("tsconfig.json".to_owned(), FileOverride::Replace(r#"{ "include": ["src"] }"#.to_owned())),
            ("src/a.ts".to_owned(), FileOverride::Replace(source.to_owned())),
        ]);
        let facts =
            analyze_overlay(dir.path(), &Options { checkers: Some(1), ..Options::default() }, &overlay).unwrap();
        let file = facts.files.iter().find(|file| file.path == "src/a.ts").unwrap();
        let scopes: Vec<_> = file.directives.iter().map(|directive| directive.scope.clone()).collect();
        let expected = [3..=5, 6..=6, 8..=11, 12..=12, 14..=14].map(DirectiveScope::Lines);
        assert_eq!(scopes, expected);
    }
}
