use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

use tsuka_semantic::facts::{AsyncCallableKind, BlockingCall, FileFacts, Location, SymbolKey};

use super::{Check, callable_key, callable_name, list_names};
use crate::index::Index;
use crate::{Finding, Profile, Rule};

pub(super) const RULE: Rule = Rule {
    name: "blocking-in-async",
    profile: Profile::Experimental,
    category: "Async safety",
    summary: "Async functions that call blocking Node.js APIs directly or through synchronous helpers.",
    check: Check(check),
    checks_tests: false,
};

const MAX_CALL_DEPTH: usize = 4;

#[derive(Clone, Copy)]
enum RootKind {
    Async { startup: bool },
    EventLoop,
}

struct DirectEntry<'a> {
    key: &'a SymbolKey,
    at: Location,
    kind: AsyncCallableKind,
    calls: Vec<&'a BlockingCall>,
    all_startup: bool,
}

// Group transitive blocking chains by the synchronous leaf function so one blocking helper reached from
// ten async callers produces one actionable finding on that helper instead of ten duplicates.
struct LeafGroup<'a> {
    callers: BTreeSet<String>,
    has_async_caller: bool,
    all_startup: bool,
    shortest_chain: Vec<&'a SymbolKey>,
    calls: &'a [&'a BlockingCall],
}

/// Async functions and methods that call blocking Node.js/lib APIs (`fs.readFileSync`, `execSync`, `pbkdf2Sync`,
/// `zlib.*Sync`, `Atomics.wait`), directly or transitively through synchronous helpers across files.
fn check(index: &Index<'_>) -> Vec<Finding> {
    let checked_files: Vec<&FileFacts> = index.production_files().filter(|file| !skip_file(index, file)).collect();

    let mut direct_by_fn: BTreeMap<&SymbolKey, Vec<&BlockingCall>> = BTreeMap::new();
    let mut sync_by_fn: BTreeMap<&SymbolKey, Vec<&BlockingCall>> = BTreeMap::new();
    let mut sync_edges: BTreeMap<&SymbolKey, BTreeSet<&SymbolKey>> = BTreeMap::new();
    let async_keys: BTreeSet<&SymbolKey> =
        checked_files.iter().flat_map(|file| file.async_callables.iter().map(|callable| &callable.key)).collect();

    for &file in &checked_files {
        for call in &file.blocking_calls {
            if call.in_async {
                direct_by_fn.entry(&call.from).or_default().push(call);
            } else {
                sync_by_fn.entry(&call.from).or_default().push(call);
            }
        }
        for edge in &file.call_edges {
            // Stop at async callees (checked on their own) and skip calls from an async function made inside a
            // deferred sync callback such as `process.on("exit", () => cleanup())`.
            if edge.to_async || (async_keys.contains(&edge.from) && !edge.in_async) {
                continue;
            }
            sync_edges.entry(&edge.from).or_default().insert(&edge.to);
        }
    }

    let mut findings = Vec::new();
    let mut direct_by_key: BTreeMap<String, DirectEntry<'_>> = BTreeMap::new();
    let mut transitive_by_leaf: BTreeMap<&SymbolKey, LeafGroup<'_>> = BTreeMap::new();

    for &file in &checked_files {
        for callable in &file.async_callables {
            if let Some(direct) = direct_by_fn.get(&callable.key) {
                insert_direct(
                    &mut direct_by_key,
                    callable_key(index, &callable.key),
                    DirectEntry {
                        key: &callable.key,
                        at: callable.at.clone(),
                        kind: callable.kind,
                        calls: direct.clone(),
                        all_startup: callable.is_startup_name,
                    },
                );
            }
            let root_kind = match callable.kind {
                AsyncCallableKind::Async => RootKind::Async { startup: callable.is_startup_name },
                AsyncCallableKind::EventLoopCallback => RootKind::EventLoop,
            };
            record_transitive_from(index, &callable.key, root_kind, &sync_edges, &sync_by_fn, &mut transitive_by_leaf);
        }
    }

    let event_loop_roots: BTreeSet<&SymbolKey> = checked_files
        .iter()
        .flat_map(|file| file.event_loop_roots.iter())
        .filter(|root| !async_keys.contains(*root))
        .collect();
    for root in event_loop_roots {
        if let Some(direct) = sync_by_fn.get(root)
            && let Some(first) = direct.first()
        {
            insert_direct(
                &mut direct_by_key,
                callable_key(index, root),
                DirectEntry {
                    key: root,
                    at: first.from_at.clone(),
                    kind: AsyncCallableKind::EventLoopCallback,
                    calls: direct.clone(),
                    all_startup: false,
                },
            );
        }
        record_transitive_from(index, root, RootKind::EventLoop, &sync_edges, &sync_by_fn, &mut transitive_by_leaf);
    }

    for (finding_key, entry) in &direct_by_key {
        findings.push(report_direct(index, finding_key.clone(), entry));
    }
    for (leaf, group) in transitive_by_leaf {
        let leaf_key = callable_key(index, leaf);
        if !direct_by_key.contains_key(&leaf_key)
            && let Some(&first) = group.calls.first()
        {
            findings.push(report_transitive(index, leaf_key, leaf, first, &group));
        }
    }
    findings
}

fn insert_direct<'a>(
    direct_by_key: &mut BTreeMap<String, DirectEntry<'a>>,
    finding_key: String,
    incoming: DirectEntry<'a>,
) {
    match direct_by_key.entry(finding_key) {
        Entry::Vacant(slot) => {
            slot.insert(incoming);
        }
        Entry::Occupied(mut slot) => {
            let entry = slot.get_mut();
            entry.calls.extend(incoming.calls);
            entry.all_startup &= incoming.all_startup;
        }
    }
}

fn record_transitive_from<'a>(
    index: &Index<'_>,
    root: &'a SymbolKey,
    root_kind: RootKind,
    sync_edges: &BTreeMap<&'a SymbolKey, BTreeSet<&'a SymbolKey>>,
    sync_by_fn: &'a BTreeMap<&'a SymbolKey, Vec<&'a BlockingCall>>,
    transitive_by_leaf: &mut BTreeMap<&'a SymbolKey, LeafGroup<'a>>,
) {
    let (is_async, is_startup) = match root_kind {
        RootKind::Async { startup } => (true, startup),
        RootKind::EventLoop => (false, false),
    };
    for (chain, calls) in find_transitive(root, sync_edges, sync_by_fn) {
        let Some(&leaf) = chain.last() else {
            continue;
        };
        match transitive_by_leaf.entry(leaf) {
            Entry::Vacant(slot) => {
                slot.insert(LeafGroup {
                    callers: BTreeSet::from([callable_name(index, root)]),
                    has_async_caller: is_async,
                    all_startup: is_startup,
                    shortest_chain: chain,
                    calls,
                });
            }
            Entry::Occupied(mut slot) => {
                let group = slot.get_mut();
                group.callers.insert(callable_name(index, root));
                group.has_async_caller |= is_async;
                group.all_startup &= is_startup;
                if chain.len() < group.shortest_chain.len() {
                    group.shortest_chain = chain;
                }
            }
        }
    }
}

fn skip_file(index: &Index<'_>, file: &FileFacts) -> bool {
    if file.is_worker_thread || is_script_or_config_path(&file.path) {
        return true;
    }
    index.facts.cli_only_packages.iter().any(|pkg| {
        pkg.is_empty()
            || file.path.strip_prefix(pkg.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn is_script_or_config_path(path: &str) -> bool {
    let file_name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    if file_name.contains(".config.") || file_name.contains(".cli.") {
        return true;
    }
    let stem = file_name.split_once('.').map_or(file_name, |(stem, _)| stem);
    if stem == "cli" {
        return true;
    }
    path.split('/').any(|seg| matches!(seg, "scripts" | "bin" | "cli"))
}

fn find_transitive<'a, 'b>(
    root: &'a SymbolKey,
    sync_edges: &BTreeMap<&'a SymbolKey, BTreeSet<&'a SymbolKey>>,
    sync_by_fn: &'b BTreeMap<&'a SymbolKey, Vec<&'a BlockingCall>>,
) -> Vec<(Vec<&'a SymbolKey>, &'b [&'a BlockingCall])> {
    let mut found = Vec::new();
    let mut parent: BTreeMap<&SymbolKey, &SymbolKey> = BTreeMap::new();
    let mut queue: VecDeque<(&SymbolKey, usize)> = VecDeque::new();
    if let Some(edges) = sync_edges.get(root) {
        for &callee in edges {
            if callee != root
                && let Entry::Vacant(slot) = parent.entry(callee)
            {
                slot.insert(root);
                queue.push_back((callee, 1));
            }
        }
    }
    while let Some((current, depth)) = queue.pop_front() {
        if let Some(calls) = sync_by_fn.get(current) {
            let mut path = vec![current];
            let mut cursor = current;
            while let Some(&prev) = parent.get(cursor) {
                path.push(prev);
                cursor = prev;
            }
            path.reverse();
            found.push((path, calls.as_slice()));
        }
        if depth >= MAX_CALL_DEPTH {
            continue;
        }
        if let Some(edges) = sync_edges.get(current) {
            for &next in edges {
                if next != root
                    && let Entry::Vacant(slot) = parent.entry(next)
                {
                    slot.insert(current);
                    queue.push_back((next, depth + 1));
                }
            }
        }
    }
    found
}

const LEGIT_IF: &str =
    "this runs once during startup or in a short-lived CLI script where blocking the event loop is fine";

fn format_calls(calls: &[&BlockingCall]) -> (String, String) {
    let mut names = BTreeSet::new();
    let mut pairs = BTreeSet::new();
    for call in calls {
        names.insert(call.call);
        pairs.insert((call.call, call.async_alt));
    }
    let mut alts = String::new();
    for (i, (sync, alt)) in pairs.into_iter().enumerate() {
        if i > 0 {
            alts.push_str(", ");
        }
        let _ = write!(alts, "`{sync}` → `{alt}`");
    }
    (list_names(names), alts)
}

fn report_direct(index: &Index<'_>, finding_key: String, entry: &DirectEntry<'_>) -> Finding {
    let (names, alts) = format_calls(&entry.calls);
    let name = callable_name(index, entry.key);
    let prefix = match entry.kind {
        AsyncCallableKind::Async => "async",
        AsyncCallableKind::EventLoopCallback => "event-loop callback",
    };
    let mut evidence: Vec<String> =
        entry.calls.iter().take(3).map(|c| format!("{}: `{}` blocks the Node.js event loop", c.at, c.call)).collect();
    if entry.all_startup {
        evidence.push("startup function: acceptable if this runs once before serving requests".to_owned());
    }
    Finding {
        rule: &RULE,
        key: finding_key,
        at: entry.at.clone(),
        message: format!("{prefix} `{name}` calls blocking API directly: {names}"),
        evidence,
        fix: format!("in `{name}`, switch to the async equivalents ({alts})"),
        legit_if: LEGIT_IF.to_owned(),
        autofix: Vec::new(),
    }
}

fn report_transitive(
    index: &Index<'_>,
    finding_key: String,
    leaf: &SymbolKey,
    first: &BlockingCall,
    group: &LeafGroup<'_>,
) -> Finding {
    let (names, alts) = format_calls(group.calls);
    let chain_str = group.shortest_chain.iter().map(|&k| callable_name(index, k)).collect::<Vec<_>>().join(" → ");
    let name = callable_name(index, leaf);
    let (reached_from, context_phrase) = if group.has_async_caller {
        ("reached from async callers", "async code")
    } else {
        ("reached from event-loop callbacks", "an event-loop callback")
    };
    let mut evidence = vec![
        format!("{reached_from}: {}", list_names(group.callers.iter().map(String::as_str))),
        format!("call chain: {chain_str}"),
        format!("{}: `{}`", first.at, first.call),
    ];
    if group.all_startup {
        evidence.push(
            "all async callers are startup functions: acceptable if this runs once before serving requests".to_owned(),
        );
    }
    Finding {
        rule: &RULE,
        key: finding_key,
        at: first.from_at.clone(),
        message: format!("sync `{name}` blocks the event loop via {names} when called from {context_phrase}"),
        evidence,
        fix: format!("make `{name}` async and use the async equivalents ({alts})"),
        legit_if: LEGIT_IF.to_owned(),
        autofix: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn anon_async_callbacks_and_dynamic_imports_get_stable_deduplicated_keys() {
        let node = r#"declare module "node:fs" { export function readFileSync(path: string): string; }"#;
        let sub = r#"import { readFileSync } from "node:fs";
export function loadSync(): string { return readFileSync("sub"); }
"#;
        let server = r#"import { readFileSync } from "node:fs";
declare const server: { tool(name: string, fn: () => Promise<string>): void };
server.tool("save", async () => readFileSync("save"));
export const list = [
  async () => readFileSync("one"),
  async () => readFileSync("two"),
];
export async function runDynamic(): Promise<string> {
  const { loadSync } = await import("./sub.js");
  return loadSync();
}
"#;
        let keys: Vec<String> = super::super::tests::keys(
            "blocking-anon-keys",
            &[super::RULE.name],
            &[("node.d.ts", node), ("sub.ts", sub), ("server.ts", server)],
        )
        .into_iter()
        .map(|(_, key)| key)
        .collect();
        assert_eq!(keys, [r#"src/server.ts#tool("save")"#, "src/server.ts#<async callback>", "src/sub.ts#loadSync"]);
    }

    #[test]
    fn event_loop_callbacks_report_direct_and_transitive_with_accurate_wording() {
        let node = r#"
declare module "node:fs" {
  export function readFileSync(path: string): string;
}
declare module "node:http" {
  export function createServer(listener: (req: unknown, res: unknown) => void): void;
  export function createServer(options: { keepAlive?: boolean }, listener: (req: unknown, res: unknown) => void): void;
}
declare function setTimeout(cb: () => void, ms: number): void;
"#;
        let sub = r#"import { readFileSync } from "node:fs";
export function loadSync(): string { return readFileSync("sub"); }
"#;
        let server = r#"import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { loadSync } from "./sub.js";

function handleReq(_req: unknown, _res: unknown): string {
  return loadSync();
}

createServer({ keepAlive: true }, handleReq);
createServer((_req, _res) => {
  readFileSync("inline");
});
setTimeout(() => {
  readFileSync("ignored");
}, 1000);
"#;
        let findings = super::super::tests::check_project(
            "blocking-event-loop-wording",
            &[super::RULE.name],
            &[("node.d.ts", node), ("sub.ts", sub), ("server.ts", server)],
        );
        let messages: Vec<&str> = findings.iter().map(|f| f.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "event-loop callback `createServer` calls blocking API directly: `fs.readFileSync`",
                "sync `loadSync` blocks the event loop via `fs.readFileSync` when called from an event-loop callback",
            ]
        );
        assert!(findings[1].evidence[0].starts_with("reached from event-loop callbacks:"));
    }
}
