# Configuration and CLI reference

tsuka needs no configuration file to run. When you want to pin rules or exclude paths, put a `tsuka.toml` file in the project directory (the directory containing `tsconfig.json`, or the `<project>` path passed on the command line).

Unknown keys, profiles, or rule names in `tsuka.toml` fail with exit code `2` instead of being silently ignored. Command-line flags win over file settings.

## `tsuka.toml`

```toml
profile = "slop"                         # "slop", "architecture", "experimental", "optional", or "all"
# only = ["overwide-contract"]           # run only these rules
ignore = ["type-clone"]
exclude_paths = ["src/legacy/**"]

[rules.pass-through]                     # off by default; turn on individually
enabled = true

[rules.module-cycle]
enabled = false
```

How selection options combine:

- Without `profile` or `only`, tsuka runs `slop`, `architecture`, and `experimental` (every profile except `optional`).
- `[rules.<rule>] enabled = true|false` adjusts the selected profile. It does not override an explicit `only` list.
- Passing `--profile` on the command line sets aside `only` from `tsuka.toml`. Passing `--only` sets aside `ignore` from `tsuka.toml`.
- Passing an empty `only` list (`only = []` or `--only ""`) is an error.

### `exclude_paths`

`exclude_paths` takes project-relative globs (`*` and `?` match inside one path segment, `**` spans any number of segments). Just like `exclude` in `tsconfig.json`, an entry naming a directory (trailing `/` or no wildcard in the last segment, such as `"src/legacy"`) excludes everything under it.

Excluded files are still type-checked and kept in the call graph so cross-file evidence stays accurate; tsuka only omits findings and suppression notes located inside them.

## Suppressions

Inline suppressions require a reason after the colon. A comment without a rule, with an unknown rule, or without a reason is ignored with a note. Stale suppressions whose named rules ran and reported nothing are also noted and can be removed by `tsuka fix`.

```ts
// tsuka-ignore[pass-through]: pins the store type for every component
export const useAppDispatch = () => useDispatch<AppDispatch>();

// tsuka-ignore-file[module-cycle]: mutually recursive AST visitor
```

Placement rules:

- On its own line: covers the next line of code. Placed above a multi-line decorator list, it covers the declaration below.
- Trailing on a code line, or inline as `/* tsuka-ignore[rule]: reason */ code();`: covers that line.
- Multiple rules can share one comment: `// tsuka-ignore[rule-a, rule-b]: <reason>`.

## Only new findings

`--since` leaves out the findings that the project had before a branch or a change:

```bash
tsuka check . --since origin/main   # what this branch adds
tsuka check . --since HEAD          # what the uncommitted changes add
```

tsuka checks the whole project a second time as it was, in a temporary directory, and hides the findings of that run. A comparison of changed lines would miss code that a change somewhere else leaves unused. If the first run finds nothing, there is no second one.

- The older state is the commit where `HEAD` left the history of the revision, so later commits on `origin/main` do not matter.
- Both runs use the `tsuka.toml` of today. Turning a rule on brings no old findings.
- A finding is known by the rule and the names of the code, as in a baseline. Renaming or moving the code makes it new.
- Files that git ignores, such as `node_modules` and generated types, are taken as they are today. Packages of the same workspace are taken as they were. After a change of dependencies, the types of the older code may differ from what they were, and with them a few findings.
- Installed packages are linked, never copied or written to. On Windows, where symbolic links need administrator rights or developer mode, tsuka makes junctions.

In GitHub Actions, `actions/checkout` fetches a single commit. For a pull request, two are enough:

```yaml
- uses: actions/checkout@v7
  with:
    fetch-depth: 2
- run: npm ci
- uses: PfauLabs/tsuka@vX.Y.Z
  with:
    since: HEAD^
```

## Baselines

A baseline does the same with a file in place of the git history. Record current findings once so CI only fails on new ones:

```bash
tsuka check . --write-baseline tsuka-baseline.json
tsuka check . --baseline tsuka-baseline.json
```

`tsuka fix` also accepts `--baseline`, leaving baselined findings untouched. Baseline entries hash the rule name and declaration key (`file#name`) without line numbers, so edits elsewhere in a file keep entries valid.

## CLI reference

```text
tsuka check [<project>] [--format text|json|sarif] [--color auto|always|never]
            [--profile <profile>] [--only <rule>,...] [--ignore <rule>,...]
            [--since <revision>] [--baseline <file>] [--write-baseline <file>]
tsuka fix [<project>] [--dry-run] [--allow-dirty]
          [--profile <profile>] [--only <rule>,...] [--ignore <rule>,...]
          [--baseline <file>]
tsuka --help | --version
```

`<project>` defaults to `.`. When `<project>` has no `tsconfig.json`, tsuka analyzes every `.ts`, `.tsx`, `.mts`, and `.cts` file under it (excluding `node_modules`, `dist`, and `build`) with an in-memory strict bundler configuration while still reading `package.json` entry points.

Common invocations:

```bash
tsuka check path/to/pkg --only overwide-contract,semantic-clone
tsuka check . --ignore type-clone,module-cycle
tsuka check . --since origin/main
tsuka check . --format json
tsuka check . --format sarif > tsuka.sarif
tsuka check . --color always            # auto (default, respects NO_COLOR), always, never
tsuka fix . --only overwide-contract --dry-run
tsuka fix . --allow-dirty               # edit even with uncommitted or untracked git files
```

Pass `--` before `<project>` if the path starts with `-`.

Exit codes:

- `0`: clean (no findings)
- `1`: findings reported (errors or warnings)
- `2`: CLI, configuration, tsconfig, or I/O error

## Other install methods

**Nix (binary cache via `pfaulabs.cachix.org`):**

```bash
nix run github:PfauLabs/tsuka -- check .
```

**Cargo (from source, requires the Rust version in `Cargo.toml`):**

```bash
cargo install --git https://github.com/PfauLabs/tsuka --locked tsuka
```

**Standalone binaries:** prebuilt `.tar.gz` (macOS arm64/x64, Linux x64/arm64 glibc) and `.zip` (Windows x64) archives with `SHA256SUMS.txt` are attached to every [GitHub Release](https://github.com/PfauLabs/tsuka/releases).
