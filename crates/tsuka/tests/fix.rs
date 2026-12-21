use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tsuka::Options;
use tsuka::fix::{FixOptions, fix, render};

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fix-tests").join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (rel, content) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
    }
}

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "strict": true,
    "target": "ES2022",
    "module": "NodeNext",
    "moduleResolution": "NodeNext",
    "noEmit": true
  },
  "include": ["src"]
}
"#;

fn allow_dirty() -> FixOptions {
    FixOptions { dry_run: false, allow_dirty: true, baselined: BTreeSet::new() }
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn overwide_contract_fixes_params_returns_cleanups_and_preserves_crlf() {
    let dir = scratch("overwide-contract");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/users.ts",
                "export interface User {\n\
                 \x20 id: string;\n\
                 \x20 name: string;\n\
                 }\n\
                 \n\
                 const users = new Map<string, User>();\n\
                 \n\
                 export function requireUser(id: string): User | undefined {\n\
                 \x20 const user = users.get(id);\n\
                 \x20 if (!user) throw new Error(`no user ${id}`);\n\
                 \x20 return user;\n\
                 }\n\
                 \n\
                 export function greet(user: User | null, punctuation?: string): string {\n\
                 \x20 if (user == null) return \"hi\";\n\
                 \x20 return `hi ${user?.name}${punctuation ?? \"!\"}`;\n\
                 }\n\
                 \n\
                 export function shout(label: string | null | undefined): string {\n\
                 \x20 return label!.toUpperCase();\n\
                 }\n",
            ),
            (
                "src/crlf.ts",
                "export function badge(name: string | null): string {\r\n  return name ?? \"anon\";\r\n}\r\n",
            ),
            // U+2028 ends a line for TypeScript, so the finding below it sits on line 3.
            (
                "src/separator.ts",
                "export const separator = \"\u{2028}\";\n\
                 export function label(name: string | null): string {\n\
                 \x20 return name ?? \"anon\";\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { greet, requireUser, shout, type User } from \"./users.js\";\n\
                 import { badge } from \"./crlf.js\";\n\
                 import { label } from \"./separator.js\";\n\
                 \n\
                 const ada: User = { id: \"1\", name: \"Ada\" };\n\
                 const bob: User = { id: \"2\", name: \"Bob\" };\n\
                 console.log(greet(ada, \"!\"), greet(bob, \"?\"), requireUser(\"1\"), shout(\"a\"), shout(\"b\"), badge(\"a\"), badge(\"b\"));\n\
                 console.log(label(\"a\"), label(\"b\"));\n",
            ),
        ],
    );

    let fixed = fix(&dir, &Options::default(), &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.unmatched.is_empty(), "unmatched: {:?}", fixed.unmatched);
    assert!(fixed.left.findings.is_empty(), "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.applied.len(), 6);

    let users = fs::read_to_string(dir.join("src/users.ts")).unwrap();
    assert!(users.contains("export function requireUser(id: string): User {"));
    assert!(users.contains("export function greet(user: User, punctuation: string): string {"));
    assert!(!users.contains("if (user == null)"));
    assert!(users.contains("return `hi ${user.name}${punctuation}`;"));
    assert!(users.contains("export function shout(label: string): string {"));
    assert!(users.contains("return label.toUpperCase();"));

    let crlf = fs::read_to_string(dir.join("src/crlf.ts")).unwrap();
    assert_eq!(crlf, "export function badge(name: string): string {\r\n  return name;\r\n}\r\n");

    let separator = fs::read_to_string(dir.join("src/separator.ts")).unwrap();
    assert!(separator.contains("export function label(name: string): string {\n  return name;\n}"), "{separator}");
}

#[test]
fn overwide_contract_removes_truth_tests_and_skips_params_with_checks_it_cannot_remove() {
    let dir = scratch("overwide-truth-tests");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/session.ts",
                "export interface Session {\n\
                 \x20 id: string;\n\
                 }\n\
                 \n\
                 export function active(session: Session | null, ready: boolean): boolean {\n\
                 \x20 return !!session && ready;\n\
                 }\n\
                 \n\
                 export function label(session: Session | null): string {\n\
                 \x20 return session ? session.id : \"none\";\n\
                 }\n\
                 \n\
                 export function describe(session: Session | null): string {\n\
                 \x20 return session == null ? \"none\" : session.id;\n\
                 }\n\
                 \n\
                 export function owner(session?: Session): string {\n\
                 \x20 if (!session) throw new Error(\"no session\");\n\
                 \x20 return session.id;\n\
                 }\n\
                 \n\
                 export function kept(session: Session | null): string {\n\
                 \x20 if (session) {\n\
                 \x20   return session.id;\n\
                 \x20 }\n\
                 \x20 return \"none\";\n\
                 }\n\
                 \n\
                 export function text(name: string | null): string {\n\
                 \x20 return name || \"anon\";\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { active, describe, kept, label, owner, text, type Session } from \"./session.js\";\n\
                 \n\
                 const ada: Session = { id: \"1\" };\n\
                 const bob: Session = { id: \"2\" };\n\
                 console.log(active(ada, true), active(bob, false), label(ada), label(bob), describe(ada), describe(bob));\n\
                 console.log(owner(ada), owner(bob), kept(ada), kept(bob), text(\"a\"), text(\"b\"));\n",
            ),
        ],
    );

    let fixed = fix(&dir, &Options::default(), &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.unmatched.is_empty(), "unmatched: {:?}", fixed.unmatched);
    assert_eq!(fixed.applied.len(), 5);
    assert_eq!(fixed.left.findings.len(), 1, "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.left.findings[0].key, "src/session.ts#kept(session)");
    assert!(
        fixed.left.findings[0]
            .evidence
            .iter()
            .any(|line| line.starts_with("these checks of `session` are then dead: ")),
        "evidence: {:?}",
        fixed.left.findings[0].evidence
    );

    let session = fs::read_to_string(dir.join("src/session.ts")).unwrap();
    assert!(session.contains("export function active(session: Session, ready: boolean): boolean {\n  return ready;"));
    assert!(session.contains("export function label(session: Session): string {\n  return session.id;"));
    assert!(session.contains("export function describe(session: Session): string {\n  return session.id;"));
    assert!(session.contains("export function owner(session: Session): string {\n  return session.id;"));
    assert!(session.contains("export function kept(session: Session | null): string {\n  if (session) {"));
    assert!(session.contains("export function text(name: string): string {\n  return name || \"anon\";"));
}

#[test]
fn files_outside_tsconfig_are_evidence_only() {
    let dir = scratch("outside-evidence");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/plugins.ts",
                "export interface Plugin {\n\
                 \x20 setup(): void;\n\
                 }\n\
                 \n\
                 export class Analytics implements Plugin {\n\
                 \x20 setup() {}\n\
                 }\n\
                 \n\
                 export function formatPrice(amount: number, currency: string): string {\n\
                 \x20 const rounded = Math.round(amount * 100) / 100;\n\
                 \x20 const [whole, cents = \"00\"] = rounded.toFixed(2).split(\".\");\n\
                 \x20 const grouped = whole.replace(/\\B(?=(\\d{3})+(?!\\d))/g, \",\");\n\
                 \x20 return `${currency} ${grouped}.${cents}`;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { Analytics, formatPrice } from \"./plugins.js\";\n\
                 \n\
                 new Analytics().setup();\n\
                 console.log(formatPrice(1, \"EUR\"));\n",
            ),
            (
                "scripts/report.ts",
                "import { formatPrice, type Plugin } from \"../src/plugins.js\";\n\
                 \n\
                 class Fake implements Plugin {\n\
                 \x20 setup() {}\n\
                 }\n\
                 \n\
                 export const showTotal = (value: number, unit: string): string => {\n\
                 \x20 const rounded = Math.round(value * 100) / 100;\n\
                 \x20 const [whole, cents = \"00\"] = rounded.toFixed(2).split(\".\");\n\
                 \x20 const grouped = whole.replace(/\\B(?=(\\d{3})+(?!\\d))/g, \",\");\n\
                 \x20 return `${unit} ${grouped}.${cents}`;\n\
                 };\n\
                 \n\
                 new Fake().setup();\n\
                 console.log(formatPrice(2, \"USD\"), showTotal(3, \"GBP\"));\n",
            ),
        ],
    );
    let script = fs::read_to_string(dir.join("scripts/report.ts")).unwrap();

    let checked = tsuka::check(&dir, &Options::default()).unwrap();
    let rules: Vec<&str> = checked.findings.iter().map(|finding| finding.rule.name).collect();
    assert_eq!(rules, ["unused-contract-member"], "findings: {:?}", checked.findings);

    // Removing `Plugin` would also remove its import from the script, which tsuka never edits.
    let fixed = fix(&dir, &Options::default(), &allow_dirty()).unwrap();
    assert!(fixed.applied.is_empty(), "applied: {:?}", fixed.applied);
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert_eq!(fs::read_to_string(dir.join("scripts/report.ts")).unwrap(), script);
}

#[test]
fn overwide_contract_bisects_out_a_fix_that_breaks_type_checking() {
    let dir = scratch("overwide-bisect");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/lib.ts",
                "export interface User { name: string }\n\
                 \n\
                 export function good(user: User | null): string {\n\
                 \x20 return user?.name ?? \"anon\";\n\
                 }\n\
                 \n\
                 export function breaks(user: User): User | null {\n\
                 \x20 return user;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { good, breaks, type User } from \"./lib.js\";\n\
                 const ada: User = { name: \"Ada\" };\n\
                 const bob: User = { name: \"Bob\" };\n\
                 let chosen = breaks(ada);\n\
                 chosen = null;\n\
                 console.log(good(ada), good(bob), breaks(bob), chosen);\n",
            ),
        ],
    );

    let fixed = fix(&dir, &Options::default(), &allow_dirty()).unwrap();
    assert_eq!(fixed.applied.len(), 1);
    assert_eq!(fixed.broken.len(), 1);
    assert!(fixed.broken[0].1.contains("TS2322"), "unexpected error: {}", fixed.broken[0].1);
    assert_eq!(fixed.left.findings.len(), 1);

    let lib = fs::read_to_string(dir.join("src/lib.ts")).unwrap();
    assert!(lib.contains("export function good(user: User): string {"));
    assert!(lib.contains("export function breaks(user: User): User | null {"));
    let summary = render(&fixed);
    assert!(summary.contains("tsuka: fixed 1 finding in 1 file"));
    assert!(summary.contains("the fix breaks type checking"));
    assert!(summary.contains("TS2322"));
}

#[test]
fn write_only_state_deletes_pure_fields_and_spares_impure_writes() {
    let dir = scratch("write-only-state");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/counter.ts",
                "export class Counter {\n\
                 \x20 /** Counts increments. */\n\
                 \x20 count = 0;\n\
                 \x20 total = 0;\n\
                 \n\
                 \x20 constructor(public tag: string) {\n\
                 \x20   this.tag = \"fixed\";\n\
                 \x20 }\n\
                 \n\
                 \x20 increment(): number {\n\
                 \x20   this.count++;\n\
                 \x20   this.total += 1;\n\
                 \x20   return this.total;\n\
                 \x20 }\n\
                 }\n\
                 \n\
                 export let pureExport = 0;\n\
                 export let lastRun = 0;\n\
                 \n\
                 export function run(): number {\n\
                 \x20 pureExport += 1;\n\
                 \x20 lastRun = Date.now();\n\
                 \x20 return new Counter(\"runs\").increment();\n\
                 }\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["write-only-state"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty());
    assert_eq!(fixed.applied.len(), 2);
    // `Counter.tag` (parameter property) and `lastRun` (`Date.now()`) are not mechanically deleted.
    assert_eq!(fixed.left.findings.len(), 2);

    let counter = fs::read_to_string(dir.join("src/counter.ts")).unwrap();
    assert!(!counter.contains("Counts increments"));
    assert!(!counter.contains("count = 0"));
    assert!(!counter.contains("this.count++"));
    assert!(!counter.contains("pureExport"));
    assert!(counter.contains("export let lastRun = 0;"));
    assert!(counter.contains("lastRun = Date.now();"));
    assert!(counter.contains("constructor(public tag: string)"));
}

#[test]
fn unused_contract_member_removes_members_and_empty_sole_interface_files() {
    let dir = scratch("unused-contract-member");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/plugin.ts",
                "export interface Plugin {\n\
                 \x20 setup(): void;\n\
                 }\n",
            ),
            (
                "src/store.ts",
                "import type { Plugin } from \"./plugin.js\";\n\
                 \n\
                 export interface Store {\n\
                 \x20 get(key: string): string | undefined;\n\
                 \x20 clear(): void;\n\
                 \x20 size(): number;\n\
                 }\n\
                 \n\
                 export class MemoryStore implements Plugin, Store {\n\
                 \x20 private data = new Map<string, string>();\n\
                 \x20 setup() {}\n\
                 \x20 get(key: string) {\n\
                 \x20   return this.data.get(key);\n\
                 \x20 }\n\
                 \x20 clear() {\n\
                 \x20   this.data.clear();\n\
                 \x20 }\n\
                 \x20 size() {\n\
                 \x20   return this.data.size;\n\
                 \x20 }\n\
                 }\n\
                 \n\
                 export class NoStore implements Plugin, Store {\n\
                 \x20 setup() {}\n\
                 \x20 get() {\n\
                 \x20   return undefined;\n\
                 \x20 }\n\
                 \x20 clear() {}\n\
                 \x20 size() {\n\
                 \x20   return 0;\n\
                 \x20 }\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { MemoryStore, NoStore, type Store } from \"./store.js\";\n\
                 \n\
                 function read(store: Store, key: string) {\n\
                 \x20 return store.get(key);\n\
                 }\n\
                 \n\
                 const m = new MemoryStore();\n\
                 read(m, \"a\");\n\
                 read(new NoStore(), \"b\");\n\
                 m.clear();\n\
                 m.setup();\n\
                 new NoStore().setup();\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["unused-contract-member"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.left.findings.is_empty(), "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.applied.len(), 3);

    // `src/plugin.ts` became empty and was deleted; its import and `Plugin, ` entries went too.
    assert!(!dir.join("src/plugin.ts").exists());
    let store = fs::read_to_string(dir.join("src/store.ts")).unwrap();
    assert!(!store.contains("plugin.js"));
    assert!(store.contains("export class MemoryStore implements Store {"));
    assert!(store.contains("export class NoStore implements Store {"));
    // `clear` left `Store` but stayed on the classes; `size` left both `Store` and the classes.
    assert!(!store.contains("clear(): void;"));
    assert!(store.contains("clear() {"));
    assert!(!store.contains("size("));
}

#[test]
fn invariant_argument_removes_only_typed_overridden_defaults() {
    let dir = scratch("invariant-argument");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/api.ts",
                "export function format(value: number, unit: string = \"ms\"): string {\n\
                 \x20 return `${value}${unit}`;\n\
                 }\n\
                 \n\
                 export function untyped(value: number, unit = \"ms\"): string {\n\
                 \x20 return `${value}${unit}`;\n\
                 }\n\
                 \n\
                 export function fixed(id: string, retries: number): string {\n\
                 \x20 return `${id}:${retries}`;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { format, untyped, fixed } from \"./api.js\";\n\
                 console.log(format(1, \"s\"), format(2, \"ms\"), untyped(1, \"s\"), untyped(2, \"ms\"), fixed(\"a\", 3), fixed(\"b\", 3));\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["invariant-argument"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty());
    assert_eq!(fixed.applied.len(), 1);
    assert_eq!(fixed.left.findings.len(), 2);

    let api = fs::read_to_string(dir.join("src/api.ts")).unwrap();
    assert!(api.contains("export function format(value: number, unit: string): string {"));
    assert!(api.contains("export function untyped(value: number, unit = \"ms\"): string {"));

    let again = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(again.applied.is_empty() && again.broken.is_empty() && again.unmatched.is_empty());
    assert_eq!(fs::read_to_string(dir.join("src/api.ts")).unwrap(), api);
}

#[test]
fn pass_through_reexports_public_wrappers_and_inlines_same_file_wrappers() {
    let dir = scratch("pass-through");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            ("package.json", r#"{ "name": "demo", "exports": { ".": "./src/index.ts" } }"#),
            (
                "src/compute.ts",
                "export function compute(input: number): number {\n\
                 \x20 return input * 2;\n\
                 }\n\
                 \n\
                 function localWrap(input: number): number {\n\
                 \x20 return compute(input);\n\
                 }\n\
                 \n\
                 export function useLocal(n: number): number {\n\
                 \x20 return localWrap(n) + 1;\n\
                 }\n",
            ),
            (
                "src/index.ts",
                "import { compute, useLocal } from \"./compute.js\";\n\
                 \n\
                 export function calculate(input: number): number {\n\
                 \x20 return compute(input);\n\
                 }\n\
                 \n\
                 export { useLocal };\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["pass-through"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.left.findings.is_empty(), "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.applied.len(), 2);

    let index = fs::read_to_string(dir.join("src/index.ts")).unwrap();
    assert!(index.contains("export { compute as calculate };"));
    assert!(!index.contains("export function calculate"));

    let compute = fs::read_to_string(dir.join("src/compute.ts")).unwrap();
    assert!(!compute.contains("localWrap"));
    assert!(compute.contains("return compute(n) + 1;"));
}

#[test]
fn pass_through_does_not_delete_exported_wrapper_with_zero_static_callers() {
    let dir = scratch("pass-through-exported-zero-callers");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/worker.ts",
                "function runImpl(input: string): string {\n\
                 \x20 return input.trim();\n\
                 }\n\
                 \n\
                 export function activate(input: string): string {\n\
                 \x20 return runImpl(input);\n\
                 }\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["pass-through"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.applied.is_empty(), "applied: {:?}", fixed.applied);
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert_eq!(fixed.left.findings.len(), 1, "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.left.findings[0].key, "src/worker.ts#activate");

    let worker = fs::read_to_string(dir.join("src/worker.ts")).unwrap();
    assert!(worker.contains("export function activate(input: string): string {"));
}

#[test]
fn overwide_contract_still_reports_function_merged_with_namespace() {
    let dir = scratch("overwide-fn-namespace-merge");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/lib.ts",
                "export function format(value: string | null): string {\n\
                 \x20 return value ?? \"empty\";\n\
                 }\n\
                 export namespace format {\n\
                 \x20 export type Label = string;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { format } from \"./lib.js\";\n\
                 const a: format.Label = format(\"a\");\n\
                 const b: format.Label = format(\"b\");\n\
                 console.log(a, b);\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["overwide-contract"]), ..Options::default() };
    let report = tsuka::check(&dir, &options).unwrap();
    let keys: Vec<&str> = report.findings.iter().map(|finding| finding.key.as_str()).collect();
    assert_eq!(keys, ["src/lib.ts#format(value)"]);
}

#[test]
fn suppressions_removes_unused_comments_and_spares_partial_multi_rule() {
    let dir = scratch("suppressions");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/app.ts",
                "// tsuka-ignore-file[pass-through]: no longer needed\n\
                 \n\
                 // tsuka-ignore[pass-through]: stale standalone\n\
                 export function alpha(x: number): number {\n\
                 \x20 return x + 1;\n\
                 }\n\
                 \n\
                 export const beta = 1; // tsuka-ignore[pass-through]: stale inline\n\
                 \n\
                 // tsuka-ignore[pass-through, field-leak]: other rule did not run\n\
                 export const gamma = 2;\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["pass-through"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty());
    assert!(fixed.left.findings.is_empty());
    assert_eq!(fixed.applied.len(), 3);

    let app = fs::read_to_string(dir.join("src/app.ts")).unwrap();
    assert!(!app.contains("no longer needed"));
    assert!(!app.contains("stale standalone"));
    assert!(!app.contains("stale inline"));
    assert!(app.contains("export const beta = 1;\n"));
    assert!(app.contains("tsuka-ignore[pass-through, field-leak]: other rule did not run"));
}

#[test]
fn cli_supports_dry_run_git_clean_check_baseline_and_check_hints() {
    let dir = scratch("cli-ux");
    let source = "export function badge(name: string | null): string {\n  return name ?? \"anon\";\n}\n";
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            ("src/a.ts", source),
            ("src/main.ts", "import { badge } from \"./a.js\";\nconsole.log(badge(\"a\"), badge(\"b\"));\n"),
        ],
    );

    let bin = env!("CARGO_BIN_EXE_tsuka");

    // `check` prints the fix hint and JSON includes `fixable: true`.
    let check_text = Command::new(bin).args(["check", "--color", "never"]).arg(&dir).output().unwrap();
    assert_eq!(check_text.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&check_text.stdout);
    assert!(stdout.contains("tsuka: `tsuka fix` can fix all of them by itself"), "{stdout}");

    let check_json = Command::new(bin).args(["check", "--format", "json"]).arg(&dir).output().unwrap();
    assert_eq!(check_json.status.code(), Some(1));
    let parsed: serde_json::Value = serde_json::from_slice(&check_json.stdout).unwrap();
    assert_eq!(parsed["findings"][0]["fixable"], true);

    // Without git, `fix` refuses without `--allow-dirty`.
    let untracked = Command::new(bin).arg("fix").arg(&dir).output().unwrap();
    assert_eq!(untracked.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&untracked.stderr).contains("--allow-dirty"));

    // `--dry-run --allow-dirty` reports what would change and leaves files untouched.
    let dry = Command::new(bin).args(["fix", "--dry-run", "--allow-dirty"]).arg(&dir).output().unwrap();
    assert_eq!(dry.status.code(), Some(0));
    let dry_out = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_out.contains("tsuka: would fix 1 finding in 1 file"), "{dry_out}");
    assert!(dry_out.contains("tsuka: no findings left"), "{dry_out}");
    assert_eq!(fs::read_to_string(dir.join("src/a.ts")).unwrap(), source);

    // `--baseline` hides the finding from `fix` so nothing is modified.
    let baseline = dir.join("tsuka-baseline.json");
    let wrote = Command::new(bin).args(["check", "--write-baseline"]).arg(&baseline).arg(&dir).output().unwrap();
    assert_eq!(wrote.status.code(), Some(0));
    let with_baseline =
        Command::new(bin).args(["fix", "--allow-dirty", "--baseline"]).arg(&baseline).arg(&dir).output().unwrap();
    assert_eq!(with_baseline.status.code(), Some(0));
    assert_eq!(fs::read_to_string(dir.join("src/a.ts")).unwrap(), source);
    let _ = fs::remove_file(&baseline);

    // Initialize a git repo: dirty tree fails without `--allow-dirty`, clean tree succeeds.
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "init"]);

    // An untracked subdirectory inside a git repo must also be refused without `--allow-dirty`.
    let untracked_sub = dir.join("untracked-pkg");
    write_files(
        &untracked_sub,
        &[
            ("tsconfig.json", TSCONFIG),
            ("src/a.ts", source),
            ("src/main.ts", "import { badge } from \"./a.js\";\nconsole.log(badge(\"a\"), badge(\"b\"));\n"),
        ],
    );
    let untracked_in_repo = Command::new(bin).arg("fix").arg(&untracked_sub).output().unwrap();
    assert_eq!(untracked_in_repo.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&untracked_in_repo.stderr).contains("git does not track"));
    let _ = fs::remove_dir_all(&untracked_sub);

    fs::write(dir.join("src/a.ts"), format!("{source}\n")).unwrap();
    let dirty = Command::new(bin).arg("fix").arg(&dir).output().unwrap();
    assert_eq!(dirty.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&dirty.stderr).contains("uncommitted changes"));

    fs::write(dir.join("src/a.ts"), source).unwrap();
    let clean = Command::new(bin).arg("fix").arg(&dir).output().unwrap();
    assert_eq!(clean.status.code(), Some(0));
    let clean_out = String::from_utf8_lossy(&clean.stdout);
    assert!(clean_out.contains("tsuka: fixed 1 finding in 1 file"), "{clean_out}");
    assert!(fs::read_to_string(dir.join("src/a.ts")).unwrap().contains("badge(name: string): string"));
}

#[test]
fn preserves_clean_fixes_alongside_preexisting_ts_error_and_avoids_ts1016() {
    let dir = scratch("preexisting-and-ts1016");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            ("src/broken_unrelated.ts", "export const bad: number = \"not a number\";\n"),
            (
                "src/api.ts",
                "export function greet(name: string | null): string {\n\
                 \x20 return name ?? \"anon\";\n\
                 }\n\
                 \n\
                 export function format(prefix?: string, suffix?: string): string {\n\
                 \x20 return `${prefix ?? \"\"}${suffix ?? \"\"}`;\n\
                 }\n\
                 \n\
                 export function pick(flag: boolean): string | null {\n\
                 \x20 return flag ? \"a\" : \"b\";\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { greet, format, pick } from \"./api.js\";\n\
                 let chosen = pick(true);\n\
                 chosen = null;\n\
                 console.log(greet(\"a\"), greet(\"b\"), format(undefined, \"!\"), format(\"hi\", \"?\"), chosen);\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["overwide-contract"]), ..Options::default() };
    // `format(suffix)` stays silent rather than emitting a TS1016-violating finding.
    let before = tsuka::check(&dir, &options).unwrap();
    assert!(
        !before.findings.iter().any(|finding| finding.key.contains("format")),
        "unexpected finding on `format`: {:?}",
        before.findings.iter().map(|finding| &finding.key).collect::<Vec<_>>()
    );

    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    // `greet(name)` fixes cleanly despite the unrelated TS error in `broken_unrelated.ts`;
    // `pick:return` introduces TS2322 (`chosen = null` after narrowing inferred `chosen` to `string`) and is bisected out.
    assert_eq!(fixed.applied.len(), 1);
    assert_eq!(fixed.broken.len(), 1);
    assert!(fixed.broken[0].1.contains("TS2322"), "unexpected error: {}", fixed.broken[0].1);

    let api = fs::read_to_string(dir.join("src/api.ts")).unwrap();
    assert!(api.contains("export function greet(name: string): string {"));
    assert!(api.contains("export function format(prefix?: string, suffix?: string): string {"));
    assert!(api.contains("export function pick(flag: boolean): string | null {"));
}

#[test]
fn clears_autofix_on_chained_optional_and_default_after_never_passed_optional() {
    let dir = scratch("chained-optional-and-default-after-optional");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/api.ts",
                "export function pair(first?: string, second?: string): string {\n\
                 \x20 first = first ?? \"fallback\";\n\
                 \x20 return `${first}:${second ?? \"\"}`;\n\
                 }\n\
                 \n\
                 export function tagged(prefix?: string, unit: string = \"ms\"): string {\n\
                 \x20 return `${prefix ?? \"\"}:${unit}`;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { pair, tagged } from \"./api.js\";\n\
                 console.log(pair(\"a\", \"b\"), pair(\"c\", \"d\"), tagged(undefined, \"s\"), tagged(undefined, \"m\"));\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["overwide-contract", "invariant-argument"]), ..Options::default() };
    let report = tsuka::check(&dir, &options).unwrap();
    let keys: Vec<&str> = report.findings.iter().map(|finding| finding.key.as_str()).collect();
    // `pair(first)` is unfixable (reassigned), so `pair(second)` must also have its autofix cleared;
    // `tagged(prefix)` is NeverPassed (unfixable), so `tagged(unit)` DefaultOverridden must also clear autofix.
    assert!(keys.contains(&"src/api.ts#pair(first)"), "keys: {keys:?}");
    assert!(keys.contains(&"src/api.ts#pair(second)"), "keys: {keys:?}");
    assert!(keys.contains(&"src/api.ts#tagged(prefix)"), "keys: {keys:?}");
    assert!(keys.contains(&"src/api.ts#tagged(unit)"), "keys: {keys:?}");

    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.applied.is_empty(), "applied: {:?}", fixed.applied);
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert_eq!(fixed.left.findings.len(), 4, "left: {:?}", fixed.left.findings);
}

#[test]
fn refuses_to_edit_files_git_does_not_track() {
    let dir = scratch("untracked-file");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            ("src/main.ts", "import { badge } from \"./new.js\";\nconsole.log(badge(\"a\"), badge(\"b\"));\n"),
        ],
    );
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "init"]);
    let source = "export function badge(name: string | null): string {\n  return name ?? \"anon\";\n}\n";
    write_files(&dir, &[("src/new.ts", source)]);

    let clean = FixOptions { dry_run: false, allow_dirty: false, baselined: BTreeSet::new() };
    let refused = fix(&dir, &Options::default(), &clean).unwrap_err().to_string();
    assert!(refused.contains("git does not track") && refused.contains("src/new.ts"), "{refused}");
    assert_eq!(fs::read_to_string(dir.join("src/new.ts")).unwrap(), source);

    git(&dir, &["add", "src/new.ts"]);
    git(&dir, &["commit", "-qm", "add"]);
    let fixed = fix(&dir, &Options::default(), &clean).unwrap();
    assert_eq!(fixed.applied.len(), 1);
    assert!(fs::read_to_string(dir.join("src/new.ts")).unwrap().contains("badge(name: string): string"));
}

#[test]
fn keeps_each_line_ending_and_skips_unedited_non_utf8_files() {
    let dir = scratch("line-endings-and-encodings");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/mixed.ts",
                "export function badge(name: string | null): string {\r\n  return name ?? \"anon\";\n}\r\n// tail\n",
            ),
            ("src/old_mac.ts", "export function tag(name: string | null): string {\r  return name ?? \"x\";\r}\r"),
            (
                "src/main.ts",
                "import { badge } from \"./mixed.js\";\n\
                 import { tag } from \"./old_mac.js\";\n\
                 console.log(badge(\"a\"), badge(\"b\"), tag(\"a\"), tag(\"b\"));\n",
            ),
        ],
    );
    // A Latin-1 `é` next to a type error: no fix edits this file, so it need not be UTF-8.
    fs::write(dir.join("src/latin1.ts"), b"export const bad: number = \"caf\xe9\";\n").unwrap();

    let options = Options { rules: BTreeSet::from(["overwide-contract"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert_eq!(fixed.applied.len(), 2);

    let mixed = fs::read_to_string(dir.join("src/mixed.ts")).unwrap();
    assert_eq!(mixed, "export function badge(name: string): string {\r\n  return name;\n}\r\n// tail\n");
    let old_mac = fs::read_to_string(dir.join("src/old_mac.ts")).unwrap();
    assert_eq!(old_mac, "export function tag(name: string): string {\r  return name;\r}\r");
}

#[cfg(unix)]
#[test]
fn write_atomically_keeps_symlinks_and_permissions_and_cleans_up_on_failure() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use tsuka::fix::write_atomically;

    let dir = scratch("write-atomically");
    let real = dir.join("src/real.ts");
    fs::write(&real, "old").unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
    symlink("src/real.ts", dir.join("link.ts")).unwrap();

    write_atomically(&dir.join("link.ts"), b"new").unwrap();
    assert!(fs::symlink_metadata(dir.join("link.ts")).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&real).unwrap(), "new");
    assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);

    // A dangling symlink gets its target created, as `fs::write` would.
    symlink("src/missing.ts", dir.join("dangling.ts")).unwrap();
    write_atomically(&dir.join("dangling.ts"), b"made").unwrap();
    assert_eq!(fs::read_to_string(dir.join("src/missing.ts")).unwrap(), "made");

    fs::set_permissions(&real, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(write_atomically(&real, b"refused").is_err());
    assert_eq!(fs::read_to_string(&real).unwrap(), "new");

    // Renaming a file over a directory fails; the temporary file must not stay behind.
    fs::create_dir(dir.join("src/folder.ts")).unwrap();
    assert!(write_atomically(&dir.join("src/folder.ts"), b"x").is_err());
    let mut names: Vec<String> =
        fs::read_dir(dir.join("src")).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["folder.ts", "missing.ts", "real.ts"]);
}

#[test]
fn overwide_contract_fixes_async_return_type() {
    let dir = scratch("overwide-async-return");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/users.ts",
                "export interface User {\n\
                 \x20 id: string;\n\
                 }\n\
                 \n\
                 const users = new Map<string, User>();\n\
                 \n\
                 export async function fetchUser(id: string): Promise<User | undefined> {\n\
                 \x20 const user = users.get(id);\n\
                 \x20 if (!user) throw new Error(`no user ${id}`);\n\
                 \x20 return user;\n\
                 }\n",
            ),
            (
                "src/main.ts",
                "import { fetchUser } from \"./users.js\";\n\
                 export async function run(): Promise<string> {\n\
                 \x20 const user = await fetchUser(\"1\");\n\
                 \x20 return user ? user.id : \"none\";\n\
                 }\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["overwide-contract"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.unmatched.is_empty(), "unmatched: {:?}", fixed.unmatched);
    assert!(fixed.left.findings.is_empty(), "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.applied.len(), 1);

    let users = fs::read_to_string(dir.join("src/users.ts")).unwrap();
    assert!(users.contains("export async function fetchUser(id: string): Promise<User> {"), "{users}");
}

#[test]
fn overwide_contract_fixes_private_class_method_param_and_async_return() {
    let dir = scratch("overwide-private-method");
    write_files(
        &dir,
        &[
            ("tsconfig.json", TSCONFIG),
            (
                "src/service.ts",
                "export interface User {\n\
                 \x20 id: string;\n\
                 }\n\
                 \n\
                 export class UserService {\n\
                 \x20 async run(a: User, b: User): Promise<string> {\n\
                 \x20   const first = await this.format(a, \"!\");\n\
                 \x20   const second = await this.format(b, \"?\");\n\
                 \x20   return `${first}:${second}`;\n\
                 \x20 }\n\
                 \n\
                 \x20 private async format(user: User, suffix?: string): Promise<string | undefined> {\n\
                 \x20   return `${user.id}${suffix ?? \"\"}`;\n\
                 \x20 }\n\
                 }\n",
            ),
        ],
    );

    let options = Options { rules: BTreeSet::from(["overwide-contract"]), ..Options::default() };
    let fixed = fix(&dir, &options, &allow_dirty()).unwrap();
    assert!(fixed.broken.is_empty(), "broken: {:?}", fixed.broken);
    assert!(fixed.unmatched.is_empty(), "unmatched: {:?}", fixed.unmatched);
    assert!(fixed.left.findings.is_empty(), "left: {:?}", fixed.left.findings);
    assert_eq!(fixed.applied.len(), 2);

    let service = fs::read_to_string(dir.join("src/service.ts")).unwrap();
    assert!(service.contains("private async format(user: User, suffix: string): Promise<string> {"), "{service}");
    assert!(service.contains("return `${user.id}${suffix}`;"), "{service}");
}
