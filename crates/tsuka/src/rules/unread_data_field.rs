use std::collections::BTreeMap;

use tsuka_semantic::facts::{Location, MemberKind, RefKind, SymbolKey};

use super::{Check, STATE, inert_config_field, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "unread-data-field",
    profile: Profile::Experimental,
    category: STATE,
    summary: "Fields on internal data interfaces that production code populates but nothing reads.",
    check: Check(check),
    checks_tests: false,
};

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut prod_supplies: BTreeMap<&SymbolKey, Vec<&Location>> = BTreeMap::new();
    for file in index.production_files() {
        for supplied in &file.supplied_props {
            if !supplied.in_default_init {
                prod_supplies.entry(&supplied.prop).or_default().push(&supplied.at);
            }
        }
        for reference in &file.refs {
            if reference.kind == RefKind::Write {
                prod_supplies.entry(&reference.to).or_default().push(&reference.at);
            }
        }
    }
    if prod_supplies.is_empty() {
        return Vec::new();
    }

    let loaded_configs = inert_config_field::loaded_config_types(index);
    let mut findings = Vec::new();
    for interface in index.interfaces.values() {
        if interface.callable
            || index.is_public(&interface.key)
            || index.read_whole(&interface.key)
            || index.implementers.contains_key(&interface.key)
            || !interface.extends.is_empty()
            || index.extended_interfaces.contains(&interface.key)
            || loaded_configs.contains(&interface.key)
            || index.refs_of(&interface.key).iter().any(|r| r.kind == RefKind::Keys { safe: false })
        {
            continue;
        }
        for member in &interface.members {
            if member.kind != MemberKind::Field
                || member.inherited
                || member.is_phantom
                || member.deprecated
                || member.key.name.starts_with(['_', '$'])
            {
                continue;
            }
            let Some(raw_sites) = prod_supplies.get(&member.key) else {
                continue;
            };
            if is_read_anywhere(index, &member.key) {
                continue;
            }
            let mut sites = raw_sites.clone();
            sites.sort();
            sites.dedup();
            let iface = &interface.key.name;
            let field = &member.key.name;
            findings.push(Finding {
                rule: &RULE,
                key: key(&interface.key.file, format_args!("{iface}.{field}")),
                at: member.at.clone(),
                message: format!("data field `{iface}.{field}` is populated in production but never read"),
                evidence: vec![
                    format!("populated in production at {}", list(sites)),
                    format!(
                        "no production or test code reads `{iface}.{field}`, and `{iface}` never escapes whole or \
                         through an entry point"
                    ),
                ],
                fix: format!("remove `{field}` from `{iface}` and the sites that populate it"),
                legit_if: format!("`{iface}` is serialized or read dynamically outside static TypeScript types"),
                autofix: Vec::new(),
            });
        }
    }
    findings
}

fn is_read_anywhere(index: &Index<'_>, member: &SymbolKey) -> bool {
    index.field_read_structurally(member)
        || index.refs_of(member).iter().any(|r| {
            matches!(r.kind, RefKind::Read | RefKind::Call | RefKind::Mutate | RefKind::NullCheck | RefKind::Escape)
        })
}
