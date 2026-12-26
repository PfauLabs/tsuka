<p align="center">
  <img src="assets/banner.jpg" alt="tsuka — Compiler-grade anti-slop linter for TypeScript." width="900" />
</p>

<p align="center">
  <a href="https://github.com/PfauLabs/tsuka/releases/latest"><img src="https://img.shields.io/github/v/release/PfauLabs/tsuka?style=flat-square&color=0284c7" alt="Latest release"></a>
  <a href="https://www.npmjs.com/package/@pfaulabs/tsuka"><img src="https://img.shields.io/npm/v/@pfaulabs/tsuka?style=flat-square&color=0284c7" alt="npm version"></a>
  <a href="https://github.com/PfauLabs/tsuka/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/PfauLabs/tsuka/ci.yml?style=flat-square&label=CI" alt="CI"></a>
  <a href="#install"><img src="https://img.shields.io/badge/TypeScript%207-tsrs%20%C2%B7%20prebuilt-334155?style=flat-square" alt="Built on tsrs (TypeScript 7), prebuilt native binaries"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-334155?style=flat-square" alt="MIT license"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#measured-on-989k-lines-of-typescript">Benchmarks</a> ·
  <a href="#coding-agents--ci">Coding agents</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#what-it-catches">What it catches</a> ·
  <a href="#configuration--suppressions">Config</a>
</p>

> **`tsc --noEmit` passes. ESLint is silent. Every test is green — and cross-file bloat still ships.**

`tsc`, Oxlint, Biome, and ESLint inspect one file at a time; Knip finds dead exports. Coding agents fail *between* files: optional parameters every caller passes non-null, copy-pasted logic with renamed locals, hollow wrappers, unreferenced config fields, and blocking sync I/O hidden behind async helpers. LLM reviewers are slow, pricey, and say something different on every run.

**tsuka** type-checks your whole `tsconfig.json` project in Rust on [`tsrs`](https://github.com/oxc-project/tsrs) (TypeScript 7) and **proves cross-file defects and AI-generated bloat deterministically**:

- **Sees the whole program** — traces calls, types, and `package.json` entry points across every file, including tests and callers outside `tsconfig.json`.
- **Zero LLMs, byte-identical output** — **0.19s** on `valibot` (59K LOC), **0.44s** on `Roo-Code` (80K LOC, full `node_modules`), **0.73s** on `outline` (286K LOC), **19.8s** on `vscode` (4.69M LOC).
- **Prebuilt native binary** — runs directly via `npx @pfaulabs/tsuka` on macOS, Linux, and Windows with Node 18+ and no Rust toolchain.
- **Verified `tsuka fix`** — narrows overwide types and dead null guards, deletes write-only state and unused contract members, and verifies every batch in memory with `tsrs`.

<p align="center">
  <img src="assets/demo.gif" width="900" alt="tsc and eslint pass with 0 warnings, then tsuka check catches overwide-contract and semantic-clone on Roo-Code, and tsuka fix narrows optional parameters and dead null guards verified in memory with tsrs">
</p>

## Install

Prebuilt native binaries ship on npm for **macOS** (arm64, x64), **Linux** (x64, arm64 glibc), and **Windows** (x64) — works on Node 18+ against any `tsconfig.json` with no Rust toolchain needed:

```bash
# Run directly (macOS / Linux / Windows)
npx @pfaulabs/tsuka check --profile slop   # only the 4 slop rules
npx @pfaulabs/tsuka check                  # all 24 rules (slop errors + warnings)
npx @pfaulabs/tsuka fix --dry-run          # preview mechanical fixes verified by tsrs
npx @pfaulabs/tsuka fix                    # apply fixes
```

Or add it as a project devDependency with npm, pnpm, or Bun:

```bash
npm install -D @pfaulabs/tsuka   # then `npx tsuka check`
pnpm add -D @pfaulabs/tsuka      # then `pnpm tsuka check`
bun add -d @pfaulabs/tsuka       # then `bunx tsuka check`
```

<details>
<summary><b>Nix, Cargo, standalone archives &amp; CLI flags</b></summary>

**Nix (binary cache via `pfaulabs.cachix.org`):**

```bash
nix run github:PfauLabs/tsuka -- check .
```

**Cargo (from source):**

```bash
cargo install --git https://github.com/PfauLabs/tsuka tsuka
```

**Standalone binaries:** prebuilt `.tar.gz` (macOS / Linux) and `.zip` (Windows x64) archives with `SHA256SUMS.txt` are attached to every [GitHub Release](https://github.com/PfauLabs/tsuka/releases).

**Useful flags:**

```bash
tsuka check path/to/pkg --only overwide-contract,semantic-clone
tsuka check . --ignore type-clone,module-cycle
tsuka check . --format json
tsuka check . --format sarif > tsuka.sarif
tsuka check . --write-baseline tsuka-baseline.json
tsuka check . --baseline tsuka-baseline.json
tsuka fix . --only overwide-contract --allow-dirty
```

Supports `--profile` (`slop`, `architecture`, `experimental`, `optional`, `all`), `--only`, `--ignore`, `--format` (`text`, `json`, `sarif`), `--color` (`auto`, `always`, `never`), `--baseline`, `--write-baseline`, `--dry-run`, and `--allow-dirty`. Exit codes: `0` clean, `1` findings, `2` config or I/O error.

</details>

## Measured on 989K lines of TypeScript

Measured across **17 real-world TypeScript repositories** (**989K LOC** of production TypeScript), after tuning and hand-labeling **700 findings** across a 41-project corpus. Speed (`v0.3.1`, all 17 rules, Apple Silicon): `valibot` (59K LOC) in **0.19s**, `continue/core` (87K LOC) in **0.22s**, `Roo-Code` (80K LOC, full `node_modules`) in **0.44s**, `outline` (286K LOC, source-only) in **0.73s**.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/leaderboard-dark.png">
    <img src="assets/leaderboard-light.png" width="880" alt="Findings per 1,000 lines of TypeScript across 17 real repositories (989K LOC)">
  </picture>
</p>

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

How many findings are worth fixing, by rule. AI reviewers read the code behind 671 findings of 19 rules in 17 open-source projects; the table counts the ones that this version still reports. The first round of reviews led to fixes in the rules, so expect a little less on your code. Rules with fewer than 9 judged findings are left out:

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

`time-in-test` was judged apart, by two reviewers for each finding, in 20 other projects that it was not tuned on.

`repeated-logic` was judged apart too, on 934 findings: about **76%** worth fixing, 71% in the six projects judged last.

</details>

## Coding agents &amp; CI

Every finding (`--format json`) is structured as a repair contract — `evidence`, `fix`, `legit_if`, a `fixable` flag, a ready-to-paste `suppress` comment, and a line-free `fingerprint` (or `--format sarif` for GitHub Code Scanning).

Install the [**deslop-linters** agent plugin](https://github.com/PfauLabs/linters-agent-plugins) once for Claude Code, Codex, and Antigravity so coding agents run `tsuka fix` first and repair structural defects instead of muting warnings:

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

<details>
<summary><b>GitHub Action</b></summary>

```yaml
- uses: actions/checkout@v7
- run: npm ci
- uses: PfauLabs/tsuka@vX.Y.Z
  # with:
  #   path: packages/api                      # the project, `.` by default
  #   profile: slop                           # every rule but the optional ones by default
  #   only: overwide-contract,semantic-clone  # run just these rules
  #   ignore: type-clone                      # skip these rules
  #   baseline: tsuka-baseline.json           # accept the findings in this file
  #   sarif: tsuka.sarif                      # a report for github/codeql-action/upload-sarif
  #   fail-on-findings: false                 # report without failing the step
```

Set up the rules in `tsuka.toml`, so that local runs and CI agree, and leave `with:` for what only CI needs, such as `sarif`.

The tag is the tsuka release to run. Findings become annotations on the pull request and fail the step. Settings from `tsuka.toml` apply, and `with:` overrides them.

</details>

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/arch-dark.png">
    <img src="assets/arch-light.png" width="880" alt="Two-crate tsuka architecture: tsuka_semantic extracts whole-program ProgramFacts via tsrs (TypeScript 7) and tsuka evaluates rules and tsrs-verified autofixes">
  </picture>
</p>

- **Published packages stay safe.** Reads `package.json` (`exports` including prefix wildcards, `main`, `module`, `types`, monorepo workspaces, and enclosing manifests for sub-project `tsconfig.json`s) plus types reachable from exported surfaces so library APIs never get closed-world findings; CLI-only `bin` apps (without `exports` or server/MCP deps) are handled accordingly.
- **Tests and callers outside `tsconfig.json` count.** Tests count as real call-site variation (`*.test-d.*` type tests and `e2e.*` suites are classified accurately); files below the project root outside `tsconfig.json` that import project files are read as evidence and type-checked by `tsuka fix` (never reported or edited); modules loaded via untyped `require()`, `@generated`, `@ts-nocheck`, stories, and mocks are handled honestly.
- **Deterministic &amp; verified autofix.** Runs on ordered `BTreeMap`/`BTreeSet` structures for byte-identical output across threads, respects TS1016 parameter ordering and unchecked index access when `noUncheckedIndexedAccess` is off, and verifies every `tsuka fix` batch in memory with `tsrs` (bisecting out any breaking edit and refusing dirty/untracked files without `--allow-dirty`).

## What it catches

**22 of the 24 rules** run by default (`slop` as errors, `architecture` and `experimental` as warnings). The other two, `pass-through` and `undistinguished-error`, are `optional`: their findings are right, but most are not worth a change, so [`tsuka.toml`](#configuration) has to turn them on. Noisy rules were retired rather than shipped, and how often a finding of each rule is worth fixing is [measured](#measured-on-989k-lines-of-typescript).

- **Overwide contracts &amp; dead state** — [`overwide-contract`](docs/rules/overwide-contract.md) *(autofix)* (optional or nullable params/returns never passed nullish), [`overwide-union-param`](docs/rules/overwide-union-param.md), [`invariant-argument`](docs/rules/invariant-argument.md) *(autofix)*, [`unused-contract-member`](docs/rules/unused-contract-member.md) *(autofix)*, [`write-only-state`](docs/rules/write-only-state.md) *(autofix)*, [`unread-data-field`](docs/rules/unread-data-field.md), [`unsupplied-option`](docs/rules/unsupplied-option.md), [`unproduced-variant`](docs/rules/unproduced-variant.md), [`speculative-generic`](docs/rules/speculative-generic.md), [`inert-config-field`](docs/rules/inert-config-field.md).
- **Hollow layers &amp; clones** — [`semantic-clone`](docs/rules/semantic-clone.md) (identical normalized bodies with renamed locals across files), [`repeated-logic`](docs/rules/repeated-logic.md) (near-copies, code that repeats an existing helper, shared blocks), [`type-clone`](docs/rules/type-clone.md) (identical 5+ field interfaces/aliases across files), [`pass-through`](docs/rules/pass-through.md) *(autofix, off by default)* (wrappers forwarding every parameter unchanged), [`pass-through-layer`](docs/rules/pass-through-layer.md), [`fake-implementation`](docs/rules/fake-implementation.md).
- **Errors, async, events &amp; tests** — [`undistinguished-error`](docs/rules/undistinguished-error.md) *(off by default)* (internal `Error` subclasses never distinguished in code), [`stringly-matched-error`](docs/rules/stringly-matched-error.md) (branching on project error text across `throw`/`reject` and catch helpers), [`blocking-in-async`](docs/rules/blocking-in-async.md) (sync Node/runtime I/O reached from `async` functions or event-loop callbacks), [`unpaired-event`](docs/rules/unpaired-event.md) (orphaned `Emitter<T>` and `EventEmitter` channels), [`time-in-test`](docs/rules/time-in-test.md) (tests that sleep for a fixed time and then check what happened).
- **Module &amp; type architecture** — [`field-leak`](docs/rules/field-leak.md), [`module-cycle`](docs/rules/module-cycle.md), [`single-impl-abstraction`](docs/rules/single-impl-abstraction.md).

<details>
<summary><b>Full rule catalog (3 <code>slop</code>, 3 <code>architecture</code>, 16 <code>experimental</code> &amp; 2 <code>optional</code> rules)</b></summary>

| Rule (`slop`) | Worth fixing | Autofix | Catches |
|---|---:|:---:|---|
| [`semantic-clone`](docs/rules/semantic-clone.md) | 83% | — | Functions with identical normalized bodies and symbols |
| [`overwide-contract`](docs/rules/overwide-contract.md) | 74% | Yes | Optional or nullable params/returns never passed nullish |
| [`time-in-test`](docs/rules/time-in-test.md) | 74% | — | Tests that sleep for a fixed time and then check what happened |

| Rule (`optional`, off by default) | Worth fixing | Autofix | Catches |
|---|---:|:---:|---|
| [`pass-through`](docs/rules/pass-through.md) | 47% | Yes | Wrappers forwarding every parameter unchanged |
| [`undistinguished-error`](docs/rules/undistinguished-error.md) | 33% | — | Internal `Error` subclasses never distinguished in code |

| Group | Rules (`architecture` &amp; `experimental`) |
|---|---|
| **Architecture** | [`field-leak`](docs/rules/field-leak.md) · [`module-cycle`](docs/rules/module-cycle.md) · [`single-impl-abstraction`](docs/rules/single-impl-abstraction.md) |
| **Hollow layers &amp; clones** | [`repeated-logic`](docs/rules/repeated-logic.md) · [`type-clone`](docs/rules/type-clone.md) · [`pass-through-layer`](docs/rules/pass-through-layer.md) · [`fake-implementation`](docs/rules/fake-implementation.md) |
| **Overwide contracts &amp; state** | [`overwide-union-param`](docs/rules/overwide-union-param.md) · [`invariant-argument`](docs/rules/invariant-argument.md) *(autofix)* · [`speculative-generic`](docs/rules/speculative-generic.md) · [`unused-contract-member`](docs/rules/unused-contract-member.md) *(autofix)* · [`write-only-state`](docs/rules/write-only-state.md) *(autofix)* · [`unread-data-field`](docs/rules/unread-data-field.md) · [`unsupplied-option`](docs/rules/unsupplied-option.md) · [`unproduced-variant`](docs/rules/unproduced-variant.md) · [`inert-config-field`](docs/rules/inert-config-field.md) |
| **Errors, async &amp; events** | [`stringly-matched-error`](docs/rules/stringly-matched-error.md) · [`blocking-in-async`](docs/rules/blocking-in-async.md) · [`unpaired-event`](docs/rules/unpaired-event.md) |

</details>

## Configuration &amp; suppressions

Zero configuration required. Add `tsuka.toml` in the project root when you want to pin a profile or exclude paths:

```toml
profile = "slop"
ignore = ["type-clone"]
exclude_paths = ["src/legacy/**"]

[rules.pass-through] # off by default
enabled = true
```

As with tsconfig `exclude`, an `exclude_paths` entry that names a directory (no wildcard in the last segment, or a trailing `/`) excludes everything below it.

Suppressions always require a reason; stale ones are reported as notes and removed by `tsuka fix`:

```ts
// tsuka-ignore[pass-through]: pins the store type for every component
export const useAppDispatch = () => useDispatch<AppDispatch>();

// tsuka-ignore-file[module-cycle]: intentional mutually recursive AST visitor
```

Adopt incrementally with `--write-baseline tsuka-baseline.json` / `--baseline tsuka-baseline.json` (hashes line-free fingerprints), or upload `--format sarif` directly to GitHub Code Scanning.

---

Part of the [Pfau Labs `#deslop` linters](https://github.com/orgs/PfauLabs/repositories?q=topic:deslop) — **tsuka** for TypeScript, [`korsai`](https://github.com/PfauLabs/korsai) for Rust, [`kotachi`](https://github.com/PfauLabs/kotachi) for Kotlin, and [`jakiri`](https://github.com/PfauLabs/jakiri) for Java. See [`AGENTS.md`](AGENTS.md) for development notes and invariants. Licensed under [MIT](LICENSE).
