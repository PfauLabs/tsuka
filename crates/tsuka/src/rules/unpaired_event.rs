use std::collections::BTreeMap;

use tsuka_semantic::facts::{Class, EventOpKind, Location, Member, RefKind, StringEventOp, SymbolKey, Visibility};

use super::{Check, STATE, key, list};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "unpaired-event",
    profile: Profile::Experimental,
    category: STATE,
    summary: "Internal events that are fired with no subscribers or subscribed to but never fired.",
    check: Check(check),
    checks_tests: false,
};

const IGNORED_NODE_EVENTS: &[&str] = &["error", "newListener", "removeListener"];

fn check(index: &Index<'_>) -> Vec<Finding> {
    let mut findings = Vec::new();
    check_emitter_fields(index, &mut findings);
    check_string_emitters(index, &mut findings);
    findings
}

/// Form (b): Typed `Emitter<T>` backing field + exposed `onDid*` event property pairs.
fn check_emitter_fields(index: &Index<'_>, findings: &mut Vec<Finding>) {
    let mut fires_by_emitter: BTreeMap<&SymbolKey, (Vec<&Location>, Vec<&Location>)> = BTreeMap::new();
    for file in &index.facts.files {
        let is_prod = file.is_production();
        for fire in &file.emitter_fires {
            let entry = fires_by_emitter.entry(&fire.emitter_field).or_default();
            entry.1.push(&fire.at);
            if is_prod {
                entry.0.push(&fire.at);
            }
        }
    }
    for file in index.production_files() {
        for pair in &file.event_emitters {
            let Some(class) = index.classes.get(&pair.class).copied() else {
                continue;
            };
            let Some(event_member) = class.members.iter().find(|member| member.key == pair.event_field) else {
                continue;
            };
            if class.decorated
                || index.is_public(&class.key)
                || index.is_public_input(&class.key)
                || index.read_whole_in_prod(&class.key)
                || index.is_public(&pair.event_field)
                || event_member.inherited
                || event_member.is_override
                || event_member.decorated
                || event_member.deprecated
            {
                continue;
            }
            let subs = index.subclasses(&class.key);
            if subs.iter().any(|sub| {
                sub.decorated
                    || index.is_public(&sub.key)
                    || index.is_public_input(&sub.key)
                    || index.read_whole_in_prod(&sub.key)
            }) {
                continue;
            }
            let refs = index.refs_of(&pair.event_field);
            let has_ref_listener =
                refs.iter().any(|r| matches!(r.kind, RefKind::Read | RefKind::Call | RefKind::Escape));
            let has_listener = pair.direct_event_reads > 0
                || has_ref_listener
                || index.field_read_structurally(&pair.event_field)
                || has_subclass_event_read(index, &subs, event_member);
            let (prod_fires, all_fires) = fires_by_emitter
                .get(&pair.emitter_field)
                .map_or((&[][..], &[][..]), |(prod, all)| (prod.as_slice(), all.as_slice()));
            let name = format!("{}.{}", class.key.name, pair.event_field.name);
            if !prod_fires.is_empty() && !has_listener {
                let mut sites: Vec<&Location> = prod_fires.to_vec();
                sites.sort();
                sites.dedup();
                findings.push(Finding {
                    rule: &RULE,
                    key: key(&pair.event_field.file, &name),
                    at: pair.at.clone(),
                    message: format!("event `{name}` is fired but nothing subscribes to it"),
                    evidence: vec![
                        format!("fired at {}", list(sites.into_iter())),
                        format!(
                            "no code, tests included, subscribes to `{name}`; `{}` is not reachable from an entry point",
                            class.key.name
                        ),
                    ],
                    fix: format!(
                        "remove `{name}` and its backing emitter `{}`, or wire a subscriber to it",
                        pair.emitter_field.name
                    ),
                    legit_if: format!(
                        "external consumers subscribe to `{name}`, then export `{}` from an entry point; or \
                         subscribers attach dynamically",
                        class.key.name
                    ),
                    autofix: Vec::new(),
                });
                continue;
            }
            let mut prod_listeners: Vec<&Location> = refs
                .iter()
                .filter(|r| !index.in_test(&r.at) && matches!(r.kind, RefKind::Read | RefKind::Call))
                .map(|r| &r.at)
                .collect();
            if !prod_listeners.is_empty() && all_fires.is_empty() && !pair.emitter_escaped {
                prod_listeners.sort();
                prod_listeners.dedup();
                findings.push(Finding {
                    rule: &RULE,
                    key: key(&pair.event_field.file, &name),
                    at: pair.at.clone(),
                    message: format!("event `{name}` is subscribed to but never fired"),
                    evidence: vec![
                        format!("subscribed to at {}", list(prod_listeners.into_iter())),
                        format!(
                            "backing emitter `{}.{}` is never fired anywhere (tests included) and does not escape `{}`",
                            class.key.name, pair.emitter_field.name, class.key.name
                        ),
                    ],
                    fix: format!(
                        "fire `{}.{}` where the event occurs, or remove `{name}` and its dead subscribers",
                        class.key.name, pair.emitter_field.name
                    ),
                    legit_if: format!(
                        "`{}` is fired through reflection, a subclass hook, or a test double outside this project",
                        pair.emitter_field.name
                    ),
                    autofix: Vec::new(),
                });
            }
        }
    }
}

fn has_subclass_event_read(index: &Index<'_>, subs: &[&Class], event_member: &Member) -> bool {
    let name = event_member.key.name.as_ref();
    subs.iter().any(|sub| {
        let member_read = sub.members.iter().any(|m| {
            m.visibility != Visibility::Private
                && m.is_static == event_member.is_static
                && m.key.name.as_ref() == name
                && (m.is_override
                    || index.field_read_structurally(&m.key)
                    || index
                        .refs_of(&m.key)
                        .iter()
                        .any(|r| matches!(r.kind, RefKind::Read | RefKind::Call | RefKind::Escape)))
        });
        let ambient_read = !event_member.is_static
            && sub.ambient_fields.iter().any(|amb| {
                amb.name.as_ref() == name
                    && (index.field_read_structurally(amb)
                        || index
                            .refs_of(amb)
                            .iter()
                            .any(|r| matches!(r.kind, RefKind::Read | RefKind::Call | RefKind::Escape)))
            });
        member_read || ambient_read
    })
}

#[derive(Default)]
struct EmitterMeta {
    is_emitter: bool,
    has_non_emitter_external_base: bool,
}

#[derive(Default)]
struct EventStats<'a> {
    prod_emits: Vec<(&'a SymbolKey, &'a Location)>,
    all_emits: usize,
    prod_listens: Vec<(&'a SymbolKey, &'a Location)>,
    all_listens: usize,
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(len: usize) -> Self {
        Self { parent: (0..len).collect() }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while let Some(&p) = self.parent.get(x) {
            if p == x {
                break;
            }
            if let Some(&gp) = self.parent.get(p)
                && let Some(slot) = self.parent.get_mut(x)
            {
                *slot = gp;
            }
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            let (low, high) = if ra < rb { (ra, rb) } else { (rb, ra) };
            if let Some(slot) = self.parent.get_mut(high) {
                *slot = low;
            }
        }
    }
}

fn intern_key<'a>(
    key: &'a SymbolKey,
    node_ids: &mut BTreeMap<&'a SymbolKey, usize>,
    keys: &mut Vec<&'a SymbolKey>,
) -> usize {
    if let Some(&id) = node_ids.get(key) {
        id
    } else {
        let id = keys.len();
        node_ids.insert(key, id);
        keys.push(key);
        id
    }
}

/// Form (a): Strict string-keyed internal `EventEmitter` (`.on`/`.emit`) components.
fn check_string_emitters(index: &Index<'_>, findings: &mut Vec<Finding>) {
    let mut emitter_meta: BTreeMap<&SymbolKey, EmitterMeta> = BTreeMap::new();
    for file in &index.facts.files {
        for entry in &file.string_emitter_types {
            let meta = emitter_meta.entry(&entry.key).or_default();
            meta.is_emitter |= entry.is_emitter;
            meta.has_non_emitter_external_base |= entry.has_non_emitter_external_base;
        }
    }
    if !emitter_meta.values().any(|meta| meta.is_emitter) {
        return;
    }
    let mut node_ids: BTreeMap<&SymbolKey, usize> = BTreeMap::new();
    let mut keys: Vec<&SymbolKey> = Vec::new();
    for &k in index.classes.keys() {
        intern_key(k, &mut node_ids, &mut keys);
    }
    for &k in index.interfaces.keys() {
        intern_key(k, &mut node_ids, &mut keys);
    }
    for &k in emitter_meta.keys() {
        intern_key(k, &mut node_ids, &mut keys);
    }
    for file in &index.facts.files {
        for op in &file.string_events {
            intern_key(&op.owner, &mut node_ids, &mut keys);
        }
    }
    let mut uf = UnionFind::new(keys.len());
    for class in index.classes.values() {
        let Some(&cls_id) = node_ids.get(&class.key) else {
            continue;
        };
        if let Some(base) = &class.extends
            && let Some(&base_id) = node_ids.get(base)
        {
            uf.union(cls_id, base_id);
        }
        for entry in &class.implements {
            if let Some(&iface_id) = node_ids.get(&entry.target) {
                uf.union(cls_id, iface_id);
            }
        }
    }
    for iface in index.interfaces.values() {
        let Some(&iface_id) = node_ids.get(&iface.key) else {
            continue;
        };
        for base in &iface.extends {
            if let Some(&base_id) = node_ids.get(base) {
                uf.union(iface_id, base_id);
            }
        }
    }
    let mut components: BTreeMap<usize, Vec<&SymbolKey>> = BTreeMap::new();
    for (id, &k) in keys.iter().enumerate() {
        let root = uf.find(id);
        components.entry(root).or_default().push(k);
    }
    let mut ops_by_comp: BTreeMap<usize, Vec<(&StringEventOp, bool)>> = BTreeMap::new();
    for file in &index.facts.files {
        let is_prod = file.is_production();
        for op in &file.string_events {
            if let Some(&id) = node_ids.get(&op.owner) {
                let root = uf.find(id);
                ops_by_comp.entry(root).or_default().push((op, is_prod));
            }
        }
    }
    for (root, members) in components {
        let has_emitter = members.iter().any(|k| emitter_meta.get(k).is_some_and(|m| m.is_emitter));
        if !has_emitter {
            continue;
        }
        let has_external_non_emitter =
            members.iter().any(|k| emitter_meta.get(k).is_some_and(|m| m.has_non_emitter_external_base));
        if has_external_non_emitter {
            continue;
        }
        if members.iter().any(|k| index.is_public(k) || index.is_public_input(k) || index.read_whole(k)) {
            continue;
        }
        let Some(ops) = ops_by_comp.get(&root) else {
            continue;
        };
        let has_dynamic_emit =
            ops.iter().any(|(op, _)| matches!(op.kind, EventOpKind::DynamicEmit | EventOpKind::DynamicBoth));
        let has_dynamic_listen =
            ops.iter().any(|(op, _)| matches!(op.kind, EventOpKind::DynamicListen | EventOpKind::DynamicBoth));
        if has_dynamic_emit && has_dynamic_listen {
            continue;
        }
        let mut events: BTreeMap<&str, EventStats<'_>> = BTreeMap::new();
        let mut total_emits: usize = 0;
        let mut total_listens: usize = 0;
        for &(op, is_prod) in ops {
            let Some(ev) = op.event.as_deref() else {
                continue;
            };
            if IGNORED_NODE_EVENTS.contains(&ev) {
                continue;
            }
            let stats = events.entry(ev).or_default();
            match op.kind {
                EventOpKind::Emit => {
                    stats.all_emits += 1;
                    total_emits += 1;
                    if is_prod {
                        stats.prod_emits.push((&op.owner, &op.at));
                    }
                }
                EventOpKind::Listen => {
                    stats.all_listens += 1;
                    total_listens += 1;
                    if is_prod {
                        stats.prod_listens.push((&op.owner, &op.at));
                    }
                }
                EventOpKind::DynamicEmit | EventOpKind::DynamicListen | EventOpKind::DynamicBoth => {}
            }
        }
        if total_emits == 0 || total_listens == 0 {
            continue;
        }
        for (ev, mut stats) in events {
            if !has_dynamic_listen && !stats.prod_emits.is_empty() && stats.all_listens == 0 {
                stats.prod_emits.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
                stats.prod_emits.dedup();
                let Some(&(owner, first_at)) = stats.prod_emits.first() else {
                    continue;
                };
                findings.push(Finding {
                    rule: &RULE,
                    key: key(&owner.file, format_args!("{}.event:{ev}", owner.name)),
                    at: first_at.clone(),
                    message: format!("event `{ev}` on `{}` is emitted but nothing listens to it", owner.name),
                    evidence: vec![
                        format!("emitted at {}", list(stats.prod_emits.iter().map(|&(_, at)| at))),
                        format!(
                            "no code, tests included, listens for `{ev}` on `{}`; `{}` is internal and uses static \
                             event names",
                            owner.name, owner.name
                        ),
                    ],
                    fix: format!("remove the `{ev}` emit or add a listener for `{ev}` on `{}`", owner.name),
                    legit_if: format!(
                        "external consumers listen on `{}`, then export it from an entry point; or listeners \
                         register `{ev}` dynamically",
                        owner.name
                    ),
                    autofix: Vec::new(),
                });
            } else if !has_dynamic_emit && !stats.prod_listens.is_empty() && stats.all_emits == 0 {
                stats.prod_listens.sort_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)));
                stats.prod_listens.dedup();
                let Some(&(owner, first_at)) = stats.prod_listens.first() else {
                    continue;
                };
                findings.push(Finding {
                    rule: &RULE,
                    key: key(&owner.file, format_args!("{}.event:{ev}", owner.name)),
                    at: first_at.clone(),
                    message: format!("event `{ev}` on `{}` is listened to but never emitted", owner.name),
                    evidence: vec![
                        format!("listened to at {}", list(stats.prod_listens.iter().map(|&(_, at)| at))),
                        format!(
                            "no code, tests included, emits `{ev}` on `{}`; `{}` is internal and uses static event \
                             names",
                            owner.name, owner.name
                        ),
                    ],
                    fix: format!("emit `{ev}` on `{}` where the event occurs, or remove the dead listener", owner.name),
                    legit_if: format!("`{ev}` is emitted dynamically or by code outside this project"),
                    autofix: Vec::new(),
                });
            }
        }
    }
}
