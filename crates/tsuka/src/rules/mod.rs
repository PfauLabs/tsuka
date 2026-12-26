// korsai-ignore-file[wide-directory]: one independent module per rule

mod blocking_in_async;
mod fake_implementation;
mod field_leak;
mod inert_config_field;
mod invariant_argument;
mod module_cycle;
mod overwide_contract;
mod overwide_union_param;
mod pass_through;
mod pass_through_layer;
mod repeated_logic;
mod semantic_clone;
mod single_impl_abstraction;
mod speculative_generic;
mod stringly_matched_error;
mod time_in_test;
mod type_clone;
mod undistinguished_error;
mod unpaired_event;
mod unproduced_variant;
mod unread_data_field;
mod unsupplied_option;
mod unused_contract_member;
mod write_only_state;

pub(crate) use single_impl_abstraction::merge_convention;

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use tsuka_semantic::facts::SymbolKey;

use crate::index::Index;
use crate::{Finding, Rule};

#[derive(Clone, Copy)]
pub(crate) struct Check(pub(crate) fn(&Index<'_>) -> Vec<Finding>);

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Check(..)")
    }
}

const HOLLOW: &str = "Hollow layers";
const OVERWIDE: &str = "Overwide interfaces";
const STATE: &str = "State & layers";

/// Every rule, in the order they run.
pub const RULES: &[Rule] = &[
    blocking_in_async::RULE,
    fake_implementation::RULE,
    field_leak::RULE,
    inert_config_field::RULE,
    invariant_argument::RULE,
    module_cycle::RULE,
    overwide_contract::RULE,
    overwide_union_param::RULE,
    pass_through::RULE,
    pass_through_layer::RULE,
    repeated_logic::RULE,
    semantic_clone::RULE,
    single_impl_abstraction::RULE,
    speculative_generic::RULE,
    stringly_matched_error::RULE,
    time_in_test::RULE,
    type_clone::RULE,
    undistinguished_error::RULE,
    unpaired_event::RULE,
    unproduced_variant::RULE,
    unread_data_field::RULE,
    unsupplied_option::RULE,
    unused_contract_member::RULE,
    write_only_state::RULE,
];

pub fn rule(name: &str) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.name == name)
}

/// A finding's key: the file and name of the declaration it is about.
fn key(file: &str, name: impl fmt::Display) -> String {
    format!("{file}#{name}")
}

/// How findings name a function or method: a class method is `Class.method`, so methods of the same name in two
/// classes of one file are told apart.
fn callable_name(index: &Index<'_>, callable: &SymbolKey) -> String {
    match index.owner_of(callable) {
        Some(class) => format!("{}.{}", class.key.name, callable.name),
        None => callable.name.to_string(),
    }
}

fn callable_key(index: &Index<'_>, callable: &SymbolKey) -> String {
    key(&callable.file, callable_name(index, callable))
}

/// Numbers the findings that share a key, such as two nested functions of one name, by their place. Otherwise a baseline
/// with one would hide the others.
fn distinct_keys(findings: &mut [Finding]) {
    findings.sort_by(|a, b| a.at.cmp(&b.at));
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for finding in findings {
        let count = seen.entry(finding.key.clone()).or_default();
        *count += 1;
        if *count > 1 {
            finding.key = format!("{}#{count}", finding.key);
        }
    }
}

/// Source text on one line, cut to `max_len` characters so it fits in a message.
fn snippet(text: &str, max_len: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut cut: String = chars.by_ref().take(max_len).collect();
    if chars.next().is_some() {
        cut.push('…');
    }
    cut
}

/// Up to three items and how many more there are.
fn list<T: fmt::Display>(items: impl IntoIterator<Item = T, IntoIter: ExactSizeIterator>) -> String {
    const SHOWN: usize = 3;
    let items = items.into_iter();
    let total = items.len();
    let mut text = String::new();
    for (index, item) in items.take(SHOWN).enumerate() {
        if index > 0 {
            text.push_str(", ");
        }
        let _ = write!(text, "{item}");
    }
    if total > SHOWN {
        let _ = write!(text, ", … (+{})", total - SHOWN);
    }
    text
}

fn list_names<'a>(names: impl IntoIterator<Item = &'a str, IntoIter: ExactSizeIterator>) -> String {
    struct Backtick<'a>(&'a str);

    impl fmt::Display for Backtick<'_> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "`{}`", self.0)
        }
    }

    list(names.into_iter().map(Backtick))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_has_a_docs_page() {
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/rules");
        for rule in RULES {
            assert!(docs.join(format!("{}.md", rule.name)).is_file(), "docs/rules/{}.md is missing", rule.name);
        }
    }

    /// Runs `rules` on a temporary project with `sources` under `src/` and returns its findings.
    pub(super) fn check_project(project: &str, rules: &[&'static str], sources: &[(&str, &str)]) -> Vec<Finding> {
        let root = std::env::temp_dir().join(format!("tsuka-{project}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("tsconfig.json"), r#"{ "compilerOptions": { "strict": true }, "include": ["src"] }"#)
            .unwrap();
        for (path, source) in sources {
            std::fs::write(root.join("src").join(path), source).unwrap();
        }
        let options = crate::Options { rules: rules.iter().copied().collect(), ..crate::Options::default() };
        let outcome = crate::check(&root, &options);
        let _ = std::fs::remove_dir_all(&root);
        outcome.unwrap().findings
    }

    /// The `(rule, key)` of every finding `rules` report on a project of `sources` under `src/`.
    pub(super) fn keys(project: &str, rules: &[&'static str], sources: &[(&str, &str)]) -> Vec<(&'static str, String)> {
        check_project(project, rules, sources).into_iter().map(|finding| (finding.rule.name, finding.key)).collect()
    }

    #[test]
    fn methods_of_the_same_name_in_one_file_get_their_own_keys() {
        let mut source = String::from(
            r#"import { readFileSync } from "node:fs";
export class Users { async load() { return readFileSync("users.json"); } }
export class Orders { async load() { return readFileSync("orders.json"); } }
"#,
        );
        for class in ["Csv", "Tsv", "Ssv"] {
            let _ = write!(
                source,
                r#"export class {class} {{
  render(rows: string[][]): string {{
    const out: string[] = [];
    for (const row of rows) {{
      out.push(row.map((cell) => cell.replace(/"/g, '""')).join(","));
    }}
    return out.join("\n");
  }}
}}
"#
            );
        }
        let node = r#"declare module "node:fs" { export function readFileSync(path: string): string; }"#;
        let rules = ["blocking-in-async", "semantic-clone"];
        assert_eq!(
            keys("callable-keys", &rules, &[("node.d.ts", node), ("classes.ts", &source)]),
            [
                ("blocking-in-async", "src/classes.ts#Users.load".to_owned()),
                ("blocking-in-async", "src/classes.ts#Orders.load".to_owned()),
                ("semantic-clone", "src/classes.ts#Tsv.render".to_owned()),
                ("semantic-clone", "src/classes.ts#Ssv.render".to_owned()),
            ]
        );
    }
}
