use std::collections::{BTreeMap, BTreeSet};

use tsuka_semantic::facts::{ConfigField, ConfigType, Location, RefKind, SymbolKey};

use super::{Check, STATE, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "inert-config-field",
    profile: Profile::Experimental,
    category: STATE,
    summary: "Configuration fields loaded in production that no production code ever reads.",
    check: Check(check),
    checks_tests: false,
};

struct LoadedConfigs<'a> {
    types_by_key: BTreeMap<&'a SymbolKey, &'a ConfigType>,
    load_sites: BTreeMap<&'a SymbolKey, Vec<&'a Location>>,
    loaded: BTreeSet<&'a SymbolKey>,
}

/// Every configuration type loaded in production, including nested configuration types reachable through its fields.
pub(super) fn loaded_config_types<'a>(index: &'a Index<'a>) -> BTreeSet<&'a SymbolKey> {
    collect_loaded_configs(index).loaded
}

fn collect_loaded_configs<'a>(index: &'a Index<'a>) -> LoadedConfigs<'a> {
    let mut types_by_key: BTreeMap<&SymbolKey, &ConfigType> = BTreeMap::new();
    for file in &index.facts.files {
        for cfg in &file.config_types {
            types_by_key.insert(&cfg.key, cfg);
        }
    }

    // Seed loaded config types from production loads, recording load locations as evidence.
    let mut load_sites: BTreeMap<&SymbolKey, Vec<&Location>> = BTreeMap::new();
    for file in index.production_files() {
        for load in &file.config_loads {
            let Some(cfg) = types_by_key.get(&load.target) else {
                continue;
            };
            if load.strong_source || cfg.config_named {
                load_sites.entry(&cfg.key).or_default().push(&load.at);
            }
        }
    }
    if load_sites.is_empty() {
        return LoadedConfigs { types_by_key, load_sites, loaded: BTreeSet::new() };
    }

    // Propagate loaded status to nested config types referenced by fields of a loaded config type.
    let mut loaded: BTreeSet<&SymbolKey> = load_sites.keys().copied().collect();
    let mut frontier: Vec<&SymbolKey> = loaded.iter().copied().collect();
    while let Some(current) = frontier.pop() {
        let Some(cfg) = types_by_key.get(current) else {
            continue;
        };
        for field in &cfg.fields {
            for nested in &field.nested {
                if types_by_key.contains_key(nested) && loaded.insert(nested) {
                    frontier.push(nested);
                }
            }
        }
    }
    LoadedConfigs { types_by_key, load_sites, loaded }
}

/// Fields of configuration types (interfaces, object type aliases, classes, or Zod schemas) that production code
/// loads/parses but never reads in production.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let LoadedConfigs { types_by_key, load_sites, loaded } = collect_loaded_configs(index);
    if loaded.is_empty() {
        return Vec::new();
    }

    let mut findings = Vec::new();
    for cfg_key in loaded {
        let Some(&cfg) = types_by_key.get(cfg_key) else {
            continue;
        };
        if index.is_public(&cfg.key) || index.read_whole_in_prod(&cfg.key) || has_unsafe_keys_use(index, &cfg.key) {
            continue;
        }
        let sites = load_sites.get(cfg_key).map(Vec::as_slice);
        for field in &cfg.fields {
            if field.deprecated || field.key.name.starts_with(['_', '$']) {
                continue;
            }
            let mut test_reads = Vec::new();
            let mut read_in_prod = false;
            for r in index.refs_of(&field.key) {
                if matches!(r.kind, RefKind::Read | RefKind::Call) {
                    if index.in_test(&r.at) {
                        test_reads.push(&r.at);
                    } else {
                        read_in_prod = true;
                        break;
                    }
                }
            }
            if !read_in_prod && !index.field_read_structurally_in_prod(&field.key) {
                findings.push(report(cfg, field, sites, test_reads));
            }
        }
    }
    findings
}

fn report(cfg: &ConfigType, field: &ConfigField, sites: Option<&[&Location]>, test_reads: Vec<&Location>) -> Finding {
    let owner = &cfg.key.name;
    let name = &field.key.name;
    let loaded_line = match sites {
        Some(sites) => format!("`{owner}` is loaded in production at {}", list(sites.iter().copied())),
        None => format!("`{owner}` is nested inside a loaded production configuration type"),
    };
    let read_line = if test_reads.is_empty() {
        format!(
            "no production or test code reads `{owner}.{name}`, and `{owner}` is not read whole or exported from an \
             entry point"
        )
    } else {
        format!("only test code reads `{owner}.{name}`, at {}; no production code reads it", list(test_reads))
    };
    Finding {
        rule: &RULE,
        key: key(&cfg.key.file, format_args!("{owner}.{name}")),
        at: field.at.clone(),
        message: format!("config field `{owner}.{name}` is loaded in production but never read"),
        evidence: vec![loaded_line, read_line],
        fix: format!(
            "read `{owner}.{name}` where the setting should take effect, or remove `{name}` from `{owner}` and its \
             config docs"
        ),
        legit_if: format!(
            "`{name}` is accepted only for backwards compatibility with older config files, or read by another \
             process after serialization"
        ),
        autofix: Vec::new(),
    }
}

fn has_unsafe_keys_use(index: &Index<'_>, key: &SymbolKey) -> bool {
    index.refs_of(key).iter().any(|r| r.kind == RefKind::Keys { safe: false } && !index.in_test(&r.at))
}
