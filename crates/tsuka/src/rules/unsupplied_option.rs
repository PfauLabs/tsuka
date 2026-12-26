use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{Location, MemberKind, RefKind, SymbolKey};

use super::{Check, OVERWIDE, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "unsupplied-option",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Optional properties on internal options interfaces that production code reads but nothing ever supplies.",
    check: Check(check),
    checks_tests: false,
};

/// Props that components take by convention, used or not.
const STYLING_PROPS: &[&str] = &["className", "style"];

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut all_supplied: BTreeSet<&SymbolKey> = BTreeSet::new();
    let mut prod_constructions: BTreeMap<&SymbolKey, usize> = BTreeMap::new();
    let mut prod_files: BTreeSet<&str> = BTreeSet::new();

    for file in &index.facts.files {
        for supplied in &file.supplied_props {
            all_supplied.insert(&supplied.prop);
        }
        if file.is_production() {
            prod_files.insert(&file.path);
            for interface in &file.constructed_interfaces {
                *prod_constructions.entry(interface).or_default() += 1;
            }
        }
    }
    if prod_constructions.is_empty() {
        return Vec::new();
    }

    let mut findings = Vec::new();
    for interface in index.interfaces.values() {
        if interface.callable
            || index.is_public(&interface.key)
            || index.is_open_origin(&interface.key)
            || index.implementers.contains_key(&interface.key)
            || !interface.extends.is_empty()
            || index.extended_interfaces.contains(&interface.key)
            || index.refs_of(&interface.key).iter().any(|r| r.kind == RefKind::Keys { safe: false })
        {
            continue;
        }
        let Some(&constructions) = prod_constructions.get(&interface.key).filter(|&&count| count >= 1) else {
            continue;
        };
        for member in &interface.members {
            if member.kind != MemberKind::Field
                || !member.is_optional
                || member.inherited
                || member.is_phantom
                || member.deprecated
                || member.key.name.starts_with(['_', '$'])
                || STYLING_PROPS.contains(&&*member.key.name)
                || all_supplied.contains(&member.key)
            {
                continue;
            }
            let refs = index.refs_of(&member.key);
            if refs.iter().any(|r| r.kind == RefKind::Write) {
                continue;
            }
            let mut prod_reads: Vec<&Location> = refs
                .iter()
                .filter(|r| matches!(r.kind, RefKind::Read | RefKind::Call) && prod_files.contains(r.at.file.as_ref()))
                .map(|r| &r.at)
                .collect();
            if prod_reads.is_empty() {
                continue;
            }
            prod_reads.sort();
            prod_reads.dedup();
            let iface = &interface.key.name;
            let field = &member.key.name;
            let site_word = if constructions == 1 { "site constructs" } else { "sites construct" };
            findings.push(Finding {
                rule: &RULE,
                key: key(&interface.key.file, format_args!("{iface}.{field}")),
                at: member.at.clone(),
                message: format!("optional property `{iface}.{field}` is read in production but never supplied"),
                evidence: vec![
                    format!("read in production at {}", list(prod_reads)),
                    format!(
                        "{constructions} production {site_word} `{iface}` without supplying `{field}` (and 0 sites in \
                         tests); `{iface}` is internal and not dynamically populated"
                    ),
                ],
                fix: format!("remove `{field}` from `{iface}` and simplify the branches or defaults that read it"),
                legit_if: format!("external callers or a dynamic loader populate `{iface}`"),
                autofix: Vec::new(),
            });
        }
    }
    findings
}
