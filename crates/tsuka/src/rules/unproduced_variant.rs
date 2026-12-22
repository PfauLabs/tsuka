use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{EnumUseKind, Location, RefKind, SymbolKey};

use super::{Check, OVERWIDE, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "unproduced-variant",
    profile: Profile::Experimental,
    category: OVERWIDE,
    summary: "Internal enum variants that production code branches on but nothing in the program ever produces.",
    check: Check(check),
    checks_tests: false,
};

#[derive(Default)]
struct MemberUses<'a> {
    prod_branches: Vec<&'a Location>,
    has_produce: bool,
}

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut by_enum: BTreeMap<&SymbolKey, BTreeMap<&SymbolKey, MemberUses<'_>>> = BTreeMap::new();
    for file in &index.facts.files {
        let is_prod = file.is_production();
        for use_site in &file.enum_member_uses {
            let entry = by_enum.entry(&use_site.enum_key).or_default().entry(&use_site.member_key).or_default();
            match use_site.kind {
                EnumUseKind::Branch => {
                    if is_prod && !index.in_test(&use_site.at) {
                        entry.prod_branches.push(&use_site.at);
                    }
                }
                EnumUseKind::Produce => entry.has_produce = true,
            }
        }
    }
    let mut generic_open: BTreeSet<(&SymbolKey, usize)> = BTreeSet::new();
    for file in &index.facts.files {
        for (generic_key, param_index) in &file.generic_open_origin {
            generic_open.insert((generic_key, *param_index));
        }
    }
    let mut extra_open: BTreeSet<&SymbolKey> = BTreeSet::new();
    if !generic_open.is_empty() {
        for file in &index.facts.files {
            for target in &file.type_arg_targets {
                if generic_open.contains(&(&target.target, target.param_index)) {
                    extra_open.extend(&target.reached);
                }
            }
        }
        let mut stack: Vec<&SymbolKey> = extra_open.iter().copied().collect();
        while let Some(cur) = stack.pop() {
            let Some(iface) = index.interfaces.get(cur) else {
                continue;
            };
            for child in &iface.contained_types {
                if extra_open.insert(child) {
                    stack.push(child);
                }
            }
        }
    }
    let mut findings = Vec::new();
    for file in index.production_files() {
        for enum_decl in &file.enums {
            if enum_decl.is_bitflag
                || index.is_public(&enum_decl.key)
                || index.is_public_input(&enum_decl.key)
                || index.is_open_origin(&enum_decl.key)
                || extra_open.contains(&enum_decl.key)
                || index.refs_of(&enum_decl.key).iter().any(|r| r.kind == RefKind::Keys { safe: false })
            {
                continue;
            }
            let Some(uses_by_member) = by_enum.get(&enum_decl.key) else {
                continue;
            };
            let produced_member_count = enum_decl
                .members
                .iter()
                .filter(|member| uses_by_member.get(&member.key).is_some_and(|uses| uses.has_produce))
                .count();
            if produced_member_count == 0 {
                continue;
            }
            for member in &enum_decl.members {
                if member.deprecated {
                    continue;
                }
                let Some(uses) = uses_by_member.get(&member.key) else {
                    continue;
                };
                if uses.has_produce || uses.prod_branches.is_empty() {
                    continue;
                }
                let mut branches = uses.prod_branches.clone();
                branches.sort();
                branches.dedup();
                let enum_name = &enum_decl.key.name;
                let member_name = &member.key.name;
                let (noun, verb) = if produced_member_count == 1 { ("variant", "is") } else { ("variants", "are") };
                findings.push(Finding {
                    rule: &RULE,
                    key: key(&enum_decl.key.file, format_args!("{enum_name}.{member_name}")),
                    at: member.at.clone(),
                    message: format!(
                        "enum variant `{enum_name}.{member_name}` is branched on in production but never produced"
                    ),
                    evidence: vec![
                        format!("branched on in production at {}", list(branches.into_iter())),
                        format!(
                            "0 sites (tests included) produce `{enum_name}.{member_name}` while \
                             {produced_member_count} other {noun} of `{enum_name}` {verb} produced; `{enum_name}` is \
                             internal and closed-origin"
                        ),
                    ],
                    fix: format!(
                        "remove `{member_name}` from `{enum_name}` and delete the dead branches, or construct it where \
                         intended"
                    ),
                    legit_if: format!(
                        "values of `{enum_name}` arrive from an external API, database, or serialized payload without \
                         a typed boundary"
                    ),
                    autofix: Vec::new(),
                });
            }
        }
    }
    findings
}
