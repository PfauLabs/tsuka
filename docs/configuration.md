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

## Baselines

On an existing codebase, record current findings once so CI only fails on new ones:

```bash
tsuka check . --write-baseline tsuka-baseline.json
tsuka check . --baseline tsuka-baseline.json
```

`tsuka fix` also accepts `--baseline`, leaving baselined findings untouched. Baseline entries hash the rule name and declaration key (`file#name`) without line numbers, so edits elsewhere in a file keep entries valid.

## CLI reference

```text
tsuka check [<project>] [--format text|json|sarif] [--color auto|always|never]
            [--profile <profile>] [--only <rule>,...] [--ignore <rule>,...]
            [--baseline <file>] [--write-baseline <file>]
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
