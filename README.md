<p align="center">
  <img src="assets/banner.jpg" alt="tsuka" width="900" />
</p>

<p align="center">
  <a href="https://github.com/PfauLabs/tsuka/releases/latest"><img src="https://img.shields.io/github/v/release/PfauLabs/tsuka?style=flat-square&color=0284c7" alt="Latest release"></a>
  <a href="https://www.npmjs.com/package/@pfaulabs/tsuka"><img src="https://img.shields.io/npm/v/@pfaulabs/tsuka?style=flat-square&color=0284c7" alt="npm version"></a>
  <a href="https://github.com/PfauLabs/tsuka/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/PfauLabs/tsuka/ci.yml?style=flat-square&label=CI" alt="CI"></a>
  <a href="#install"><img src="https://img.shields.io/badge/TypeScript%207-tsrs%20%C2%B7%20prebuilt-334155?style=flat-square" alt="Built on tsrs (TypeScript 7), prebuilt native binaries"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-334155?style=flat-square" alt="MIT license"></a>
</p>

<p align="center">
  <a href="#what-it-catches-that-tsc-and-eslint-miss">Examples</a> ·
  <a href="#install">Install</a> ·
  <a href="#running-in-ci">CI</a> ·
  <a href="#on-real-typescript-repositories">Repos</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#configuration-and-suppressions">Config</a> ·
  <a href="#limitations-and-when-to-skip-it">Limitations</a>
</p>

tsuka is a whole-program TypeScript linter built in Rust on [`tsrs`](https://github.com/oxc-project/tsrs) (TypeScript 7). It type-checks a `tsconfig.json` project across files and tests to catch cross-file bugs and bloat that `tsc`, Oxlint, Biome, and ESLint miss.

We built it for code written by coding agents, and ended up running it on our own hand-written TypeScript too because the same problems turn up in both.

## What it catches that tsc and ESLint miss

### Nullable parameters no caller ever passes null

In `src/users.ts`, `formatDisplayName` accepts `User | null` and guards for it:

```ts
export interface User {
  id: string;
  name: string;
}

export function formatDisplayName(user: User | null): string {
  if (user == null) return "anonymous";
  return user.name.trim();
}
```

Every call site in the repo lives in `src/profile.ts`, and none of them pass `null`:

```ts
import { formatDisplayName, type User } from "./users";

export function renderHeader(user: User): string {
  return formatDisplayName(user);
}

export function renderCard(user: User): string {
  return formatDisplayName(user);
}
```

A single-file linter has no way to know whether some other module passes `null`. tsuka checks all callers across the project (tests and files outside `tsconfig.json` that import it) and checks that `formatDisplayName` is not exported from `package.json`:

```text
error[overwide-contract]: `user` of `formatDisplayName` admits `null` or `undefined`, but no call passes either
  --> src/users.ts:6:35
   |
 6 | export function formatDisplayName(user: User | null): string {
   |                                   ^^^^^^^^^^^^^^^^^
   = evidence: 2 calls, tests included, pass a value whose type rules out `null` and `undefined`: src/profile.ts:4:10, src/profile.ts:8:10
   = evidence: `formatDisplayName` is not passed around as a value and is not reachable from an entry point
   = evidence: these checks of `user` are then dead: src/users.ts:7:7
   = fix: remove `null` and `undefined` from the type of `user`, and remove the checks
   = legit if: callers outside the project leave it out; then export `formatDisplayName` from an entry point
```

Running `tsuka fix` drops `| null` and deletes the dead `if (user == null)` check after re-checking the edit with `tsrs`.

### Copy-pasted functions across files

When an agent writes a helper in `src/cart/total.ts` without noticing `formatPrice` already exists in `src/billing/price.ts`, local variable names usually differ so grep misses it. tsuka compares normalized bodies after resolving imports, so two functions that happen to look alike while calling different modules do not match.

```ts
// src/billing/price.ts
export function formatPrice(amount: number, currency: string): string {
  const safe = Number.isFinite(amount) ? amount : 0;
  const sign = safe < 0 ? "-" : "";
  const rounded = Math.round(Math.abs(safe) * 100) / 100;
  return `${sign}${currency.trim().toUpperCase()} ${rounded.toFixed(2)}`;
}

// src/cart/total.ts
export function showTotal(value: number, unit: string): string {
  const clean = Number.isFinite(value) ? value : 0;
  const prefix = clean < 0 ? "-" : "";
  const cents = Math.round(Math.abs(clean) * 100) / 100;
  return `${prefix}${unit.trim().toUpperCase()} ${cents.toFixed(2)}`;
}
```

```text
error[semantic-clone]: `showTotal` repeats the logic of `formatPrice` in src/billing/price.ts
  --> src/cart/total.ts:1:17
   |
 1 | export function showTotal(value: number, unit: string): string {
   |                 ^^^^^^^^^
   = evidence: with locals renamed, the parameters and body match `formatPrice` at src/billing/price.ts:1:17; both use the same declarations
   = fix: call `formatPrice` from `src/billing/price.ts` instead, and remove `showTotal`
   = legit if: the copies are meant to change apart, for example in features owned by different teams
```

### More examples

<details>
<summary><img src="https://img.shields.io/static/v1?label=error&message=time-in-test&color=dc2626&style=flat-square" alt="error: time-in-test"> &nbsp;<b>Fixed sleeps in unit tests</b></summary>

<br>

Unit tests that sleep for a fixed delay before asserting on a state change get flagged when fake timers are off. Integration tests, E2E suites, and checks that nothing happened are left alone.

```ts
// test/queue.test.ts
test("flushes pending jobs", async () => {
  let flushed = false;
  setTimeout(() => { flushed = true; }, 10);
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(flushed).toBe(true);
});
```

```text
error[time-in-test]: test/queue.test.ts sleeps for a fixed time before it checks what happened
  --> test/queue.test.ts:7:34
   |
 7 |   await new Promise((resolve) => setTimeout(resolve, 50));
   |                                  ^^^^^^^^^^^^^^^^^^^^^^^
   = evidence: `setTimeout` at test/queue.test.ts:7:34, each with a check right after it
   = evidence: neither this file, a setup file nor the test runner configuration turns on fake timers
   = fix: wait for the effect itself, as `await vi.waitFor(() => expect(...))` or `await screen.findByText(...)` do, or turn on fake timers and advance them; remove the sleep if the effect is there without it
   = legit if: the test measures real time on purpose, such as a timeout of real I/O
```

</details>

<details>
<summary><img src="https://img.shields.io/static/v1?label=warning&message=blocking-in-async&color=ca8a04&style=flat-square" alt="warning: blocking-in-async"> &nbsp;<b>Blocking Node I/O hidden behind another file</b></summary>

<br>

`src/templates.ts` has a plain synchronous helper:

```ts
import { readFileSync } from "node:fs";

export function loadTemplate(name: string): string {
  return readFileSync(`templates/${name}.html`, "utf8");
}
```

`src/server.ts` calls it from an async handler:

```ts
import { loadTemplate } from "./templates";

export async function handleRequest(name: string): Promise<string> {
  return loadTemplate(name);
}
```

tsuka follows up to four synchronous hops out of async code and reports once on the leaf helper so one blocking function does not spam every caller.

```text
warning[blocking-in-async]: sync `loadTemplate` blocks the event loop via `fs.readFileSync` when called from async code
  --> src/templates.ts:3:17
   |
 3 | export function loadTemplate(name: string): string {
   |                 ^^^^^^^^^^^^
   = evidence: reached from async callers: `handleRequest`
   = evidence: call chain: handleRequest → loadTemplate
   = evidence: src/templates.ts:4:10: `fs.readFileSync`
   = fix: make `loadTemplate` async and use the async equivalents (`fs.readFileSync` → `fs/promises.readFile`)
   = legit if: this runs once during startup or in a short-lived CLI script where blocking the event loop is fine
```

CLI packages and worker threads are skipped.

</details>

<details>
<summary><img src="https://img.shields.io/static/v1?label=warning&message=stringly-matched-error&color=ca8a04&style=flat-square" alt="warning: stringly-matched-error"> &nbsp;<b>Catch blocks matching project error messages by text</b></summary>

<br>

`src/session.ts` throws a plain `Error`, and `src/handler.ts` branches on its message text. tsuka follows `throw` and `reject` sites up to six hops across files and only reports checks that match a project-thrown string:

```ts
// src/session.ts
export function openSession(token: string): string {
  if (!token) {
    throw new Error("rate limited: retry after 30s");
  }
  return token;
}

// src/handler.ts
export function connect(token: string): number {
  try {
    openSession(token);
    return 200;
  } catch (err) {
    if (err instanceof Error && err.message.includes("rate limited")) {
      return 429;
    }
    throw err;
  }
}
```

```text
warning[stringly-matched-error]: distinguishes errors from `openSession` by matching message text `"rate limited"` with `includes`
  --> src/handler.ts:8:33
   |
 8 |     if (err instanceof Error && err.message.includes("rate limited")) {
   |                                 ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   = evidence: matches thrown message at src/session.ts:3:5
   = evidence: error messages are prose for humans: rewording the message silently breaks this branch
   = fix: throw a dedicated `Error` subclass (or attach a typed `code` field) from `openSession` and check it instead of matching the message text
   = legit if: the error text originates outside this project and exposes no error class or code to match on
```

</details>

<details>
<summary><img src="https://img.shields.io/static/v1?label=warning&message=repeated-logic&color=ca8a04&style=flat-square" alt="warning: repeated-logic"> &nbsp;<b>Functions copied and edited in a few places</b></summary>

<br>

When code is copied and tweaked in a few places, exact clone checks miss it. `repeated-logic` lines up the bodies and names each difference. It also catches shared statement or JSX blocks and code that writes out an existing helper:

```ts
// src/durations.ts
export function parseMinutes(text: string): number | undefined {
  const trimmed = text.trim();
  const match = /^(\d+)\s*m$/.exec(trimmed);
  if (!match) return undefined;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value < 0) return undefined;
  return value * 60;
}

export function parseHours(text: string): number | undefined {
  const trimmed = text.trim();
  const match = /^(\d+)\s*h$/.exec(trimmed);
  if (!match) return undefined;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value < 0) return undefined;
  return value * 3600;
}
```

```text
warning[repeated-logic]: `parseMinutes` and `parseHours` are the same code but for 2 places
  --> src/durations.ts:1:17
   |
 1 | export function parseMinutes(text: string): number | undefined {
   |                 ^^^^^^^^^^^^
   = evidence: 40 of the 42 nodes of `parseMinutes` are in all of them
   = evidence: src/durations.ts:10:17: `parseHours` has `/^(\d+)\s*h$/` for `/^(\d+)\s*m$/`, `3600` for `60`
   = fix: write the code once, as a function that takes a value for `/^(\d+)\s*m$/`, a value for `60` in this file, and call it from each
   = legit if: the functions are alike by chance and each will change for reasons of its own
```

</details>

### Rules and profiles

Rules are split into four profiles, with everything except `optional` on by default:

- `--profile slop` (errors by default): `overwide-contract`, `semantic-clone`, and `time-in-test`. Good starting point for a CI gate.
- `--profile architecture` (warnings by default): `module-cycle`, `field-leak`, and `single-impl-abstraction`.
- `--profile experimental` (warnings by default): newer whole-program checks still being tuned on the corpus, such as blocking sync I/O in async code, string-matched errors, near-duplicate logic (`repeated-logic`), dead state and config fields, unpaired events, overwide unions, and stub implementations.
- `--profile optional` (warnings, off by default): `pass-through` and `undistinguished-error`. Their findings are right, though fewer than half are worth changing, so turn one on in `tsuka.toml` or pass `--profile all`.

See [`docs/rules.md`](docs/rules.md) for the full rule catalog and individual rule pages.

## Install

Prebuilt native binaries ship on npm for macOS (arm64, x64), Linux (x64, arm64 glibc), and Windows (x64). tsuka runs on Node 18+ with no Rust toolchain and works with or without a `tsconfig.json`.

```bash
# Run directly (macOS / Linux / Windows)
npx @pfaulabs/tsuka check --profile slop   # error rules only
npx @pfaulabs/tsuka check                  # slop errors + default warnings
npx @pfaulabs/tsuka fix --dry-run          # preview mechanical fixes
npx @pfaulabs/tsuka fix                    # apply fixes
```

Or install it as a devDependency:

```bash
npm install -D @pfaulabs/tsuka   # then `npx tsuka check`
pnpm add -D @pfaulabs/tsuka      # then `pnpm tsuka check`
bun add -d @pfaulabs/tsuka       # then `bunx tsuka check`
```

`tsuka fix` automates mechanical cleanup for `overwide-contract`, `write-only-state`, `unused-contract-member`, overridden defaults in `invariant-argument`, `pass-through` (when enabled), and stale suppressions. It checks candidate edits in memory with `tsrs`, drops any edit that breaks type checking, and writes the remaining changes once. Pass `--allow-dirty` if your git working tree has uncommitted or untracked files.

<details>
<summary><b>Nix, Cargo from source, standalone archives &amp; CLI flags</b></summary>

- Nix (binary cache via `pfaulabs.cachix.org`): `nix run github:PfauLabs/tsuka -- check .`
- Cargo from source: `cargo install --git https://github.com/PfauLabs/tsuka --locked tsuka`
- Standalone archives: `.tar.gz` (macOS, Linux) and `.zip` (Windows x64) with `SHA256SUMS.txt` on every [GitHub Release](https://github.com/PfauLabs/tsuka/releases)
- Full CLI flags, exit codes, and `tsuka.toml` options: [`docs/configuration.md`](docs/configuration.md)

</details>

## Running in CI

The GitHub Action pulls the tagged release, runs `tsuka check`, and posts findings as pull request annotations:

```yaml
- uses: actions/checkout@v7
- run: npm ci
- uses: PfauLabs/tsuka@vX.Y.Z
  with:
    profile: slop
    # path: packages/api                      # project directory, `.` by default
    # only: overwide-contract,semantic-clone
    # ignore: type-clone
    # since: HEAD^                            # only what a pull request adds; needs `fetch-depth: 2` in checkout
    # baseline: tsuka-baseline.json           # fail only on new findings
    # sarif: tsuka.sarif                      # upload with github/codeql-action/upload-sarif
    # fail-on-findings: false                 # annotate PR without failing the step
```

Put shared rule settings in `tsuka.toml` so local runs and CI agree, and leave `with:` for CI-only inputs like `sarif`.

On an existing codebase, `--since` reports only what a branch adds. tsuka checks the whole project twice, now and as it was when the branch left `origin/main`, so it also sees that a change in one file leaves code in another one unused:

```bash
tsuka check . --since origin/main
```

In a pull request, use `since: HEAD^` with `fetch-depth: 2` in `actions/checkout`. Without git history, record current findings once and hide those. Baseline entries hash the rule and declaration key instead of line numbers, so unrelated edits above a finding keep the baseline valid:

```bash
tsuka check . --write-baseline tsuka-baseline.json
tsuka check . --baseline tsuka-baseline.json
```

## On real TypeScript repositories

Wall times measured locally on Apple Silicon:

| Repository | Size | Wall time | Version / notes |
|---|---:|---:|---|
| `fabian-hiller/valibot` (`library`) | 59K LOC | 0.19s | `v0.3.1`, 17 rules |
| `continuedev/continue` (`core`) | 87K LOC | 0.22s | `v0.3.1`, 17 rules |
| `RooCodeInc/Roo-Code` (`src`) | 80K LOC | 0.44s | `v0.3.1`, 17 rules, full `node_modules` |
| `outline/outline` | 286K LOC | 0.73s | `v0.3.1`, 17 rules, source-only |
| `microsoft/vscode` | 4.69M LOC | 8.7s | `v0.5.1`, 4.9 GB peak RAM |

We track a 17-repository corpus (989K LOC of production TypeScript) across reference libraries, apps, and agent-written repos. The density chart below comes from `tsuka 0.3.1` (17 rules):

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/leaderboard-dark.png">
    <img src="assets/leaderboard-light.png" width="840" alt="Findings per 1,000 lines of TypeScript across 17 real repositories (tsuka 0.3.1, 989K LOC)">
  </picture>
</p>

After reviewing findings from those 17 repos in `tsuka 0.6.2`, we fixed the false positives that turned up and moved `pass-through` and `undistinguished-error` to the `optional` profile (off by default).

<details>
<summary><b>Full 17-repository corpus &amp; how many findings are worth fixing</b></summary>

| Repository | Kind | Prod KLOC | Findings (`all`) | /KLOC | `slop` | Wall time |
|---|---|---:|---:|---:|---:|---:|
| [`pmndrs/zustand`](https://github.com/pmndrs/zustand) | reference-lib | 1.8 | 0 | 0.00 | 0 | 0.04s |
| [`modelcontextprotocol/typescript-sdk`](https://github.com/modelcontextprotocol/typescript-sdk) (`core`) | reference-lib | 4.3 | 0 | 0.00 | 0 | 0.04s |
| [`fabian-hiller/valibot`](https://github.com/fabian-hiller/valibot) (`library`) | reference-lib | 59.3 | 2 | 0.03 | 0 | 0.16s |
| [`vercel/ai`](https://github.com/vercel/ai) (`packages/ai`) | reference-lib | 66.4 | 10 | 0.15 | 0 | 0.24s |
| [`sindresorhus/ky`](https://github.com/sindresorhus/ky) | reference-lib | 5.4 | 1 | 0.19 | 0 | 0.02s |
| [`trpc/trpc`](https://github.com/trpc/trpc) (`packages/server`) | reference-lib | 12.9 | 3 | 0.23 | 2 | 0.06s |
| [`mobxjs/mobx`](https://github.com/mobxjs/mobx) (`packages/mobx`) | reference-lib | 8.0 | 3 | 0.37 | 0 | 0.02s |
| [`colinhacks/zod`](https://github.com/colinhacks/zod) | reference-lib | 44.0 | 21 | 0.48 | 12 | 0.30s |
| [`sindresorhus/got`](https://github.com/sindresorhus/got) | reference-lib | 12.9 | 10 | 0.77 | 3 | 0.10s |
| [`vitejs/vite`](https://github.com/vitejs/vite) (`src/node`) | reference-lib | 46.0 | 60 | 1.31 | 23 | 0.06s |
| [`immich-app/immich`](https://github.com/immich-app/immich) (`server`) | reference-app | 65.9 | 16 | 0.24 | 3 | 0.29s |
| [`outline/outline`](https://github.com/outline/outline) | reference-app | 286.5 | 80 | 0.28 | 23 | 0.55s |
| [`cline/cline`](https://github.com/cline/cline) (`apps/vscode`) | agent | 131.8 | 70 | 0.53 | 27 | 0.18s |
| [`cline/cline`](https://github.com/cline/cline) (`apps/cli`) | agent | 62.0 | 49 | 0.79 | 30 | 0.18s |
| [`continuedev/continue`](https://github.com/continuedev/continue) (`core`) | agent | 87.2 | 76 | 0.87 | 16 | 0.15s |
| [`browserbase/stagehand`](https://github.com/browserbase/stagehand) (`packages/cli`) | agent | 14.4 | 13 | 0.91 | 4 | 0.04s |
| [`RooCodeInc/Roo-Code`](https://github.com/RooCodeInc/Roo-Code) (`src`) | agent | 80.5 | 74 | 0.92 | 14 | 0.25s |

AI reviewers read the code behind 671 findings across 19 rules in those 17 open-source projects; the table counts what `0.6.2` still reports. The first round of reviews led to fixes in the rules, so expect slightly lower numbers on new code. Rules with fewer than 9 judged findings are left out:

| Rule | Profile | Judged | Worth fixing | Matter of taste | Fine as it is | False |
|---|---|---:|---:|---:|---:|---:|
| `write-only-state` | `experimental` | 13 | **100%** | 0% | 0% | 0% |
| `stringly-matched-error` | `experimental` | 24 | **88%** | 12% | 0% | 0% |
| `semantic-clone` | `slop` | 36 | **83%** | 11% | 3% | 3% |
| `unread-data-field` | `experimental` | 26 | **77%** | 23% | 0% | 0% |
| `overwide-contract` | `slop` | 34 | **74%** | 21% | 6% | 0% |
| `time-in-test` | `slop` | 31 | **74%** | 15% | 11% | 0% |
| `module-cycle` | `architecture` | 17 | **71%** | 18% | 12% | 0% |
| `type-clone` | `experimental` | 27 | **70%** | 22% | 7% | 0% |
| `unsupplied-option` | `experimental` | 29 | **55%** | 38% | 0% | 7% |
| `speculative-generic` | `experimental` | 24 | **54%** | 17% | 8% | 21% |
| `invariant-argument` | `experimental` | 39 | **49%** | 38% | 13% | 0% |
| `pass-through` | `optional` | 32 | **47%** | 31% | 19% | 3% |
| `unused-contract-member` | `experimental` | 14 | **43%** | 43% | 0% | 14% |
| `single-impl-abstraction` | `architecture` | 19 | **42%** | 11% | 26% | 21% |
| `field-leak` | `architecture` | 10 | **40%** | 40% | 20% | 0% |
| `undistinguished-error` | `optional` | 9 | **33%** | 67% | 0% | 0% |

`time-in-test` was judged separately, by two reviewers per finding, across 20 other projects it was not tuned on.

`repeated-logic` was also judged separately on 934 findings: about **76%** worth fixing, and 71% across the six projects judged last.

</details>

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/arch-dark.png">
    <img src="assets/arch-light.png" width="880" alt="Two-crate tsuka architecture: tsuka_semantic extracts whole-program ProgramFacts via tsrs (TypeScript 7) and tsuka evaluates rules and tsrs-verified autofixes">
  </picture>
</p>

tsuka runs the project through `tsrs` once to build a whole-program graph of calls, types, and normalized function bodies, then evaluates the active rules in parallel. Internal maps are ordered, so findings come out byte-identical across runs.

Public entry points stay out of closed-world rules. tsuka reads `package.json` exports, tsup/tsdown configs, `route.ts` handlers, and imports from sibling workspace packages or `.vue`, `.svelte`, `.astro`, and `.mdx` files. Tests and files outside `tsconfig.json` that import project code still count as callers and get type-checked by `tsuka fix`. Generated files, mocks, and stories are ignored.

## Configuration and suppressions

No config file is needed. To change which rules run or exclude paths, add `tsuka.toml` in the project directory:

```toml
profile = "slop"
ignore = ["type-clone"]
exclude_paths = ["src/legacy/**"]

[rules.pass-through]   # off by default
enabled = true
```

Inline suppressions require a reason after the colon. Bare comments are ignored with a note, and stale suppressions that no longer match a finding are noted and removed by `tsuka fix`:

```ts
// tsuka-ignore[pass-through]: pins the store type for every component
export const useAppDispatch = () => useDispatch<AppDispatch>();

// tsuka-ignore-file[module-cycle]: mutually recursive AST visitor
```

See [`docs/configuration.md`](docs/configuration.md) for the rest of the config options, baselines, and CLI flags.

## Using with coding agents

If you use coding agents on your repo, `--format json` outputs structured findings with `evidence`, `fix`, `legit_if`, `fixable`, and a symbol-keyed `fingerprint`. Our [`deslop-linters` plugin](https://github.com/PfauLabs/linters-agent-plugins) tells agents to run `tsuka fix` first and fix structural issues instead of muting warnings:

```bash
# Claude Code
claude plugin install deslop-linters --marketplace PfauLabs/linters-agent-plugins

# Codex
codex plugin marketplace add PfauLabs/linters-agent-plugins && codex plugin add deslop-linters@deslop-linters

# Antigravity
agy plugin install https://github.com/PfauLabs/linters-agent-plugins
```

Without the plugin, add one line to `AGENTS.md` or `CLAUDE.md`:

> After TypeScript changes, run `npx @pfaulabs/tsuka check --format json` and fix what it reports (or add `// tsuka-ignore[<rule>]: <reason>` only when `legit if` holds).

## Limitations and when to skip it

If you maintain a small published library where most exports are public API, tsuka won't report much. Closed-world rules skip declarations reachable from `package.json`.

tsuka runs alongside `tsc` and your usual per-file linter (ESLint, Oxlint, Biome) or dead-file checker (Knip). It does not check formatting, style, or unused packages.

Each run checks one `tsconfig.json`. If your root config only lists project `references` and has no files of its own, run tsuka on each referenced project. Static analysis also cannot trace calls through `any`, untyped `require()`, or runtime DI containers, so tsuka either stays silent there or needs a suppression. Projects with `strictNullChecks` off skip nullability rules like `overwide-contract`.

tsuka bundles a pinned [`tsrs`](https://github.com/oxc-project/tsrs) TypeScript 7 preview (`7.1.0-rc.3`) and ignores the `typescript` package in `node_modules`. Custom compiler plugins or syntax newer than that build need a newer tsuka release.

## License

Part of the [Pfau Labs linters](https://github.com/orgs/PfauLabs/repositories?q=topic:deslop) alongside [`korsai`](https://github.com/PfauLabs/korsai) (Rust), [`kotachi`](https://github.com/PfauLabs/kotachi) (Kotlin), and [`jakiri`](https://github.com/PfauLabs/jakiri) (Java). Notes for contributors are in [`AGENTS.md`](AGENTS.md). Licensed under [MIT](LICENSE).
