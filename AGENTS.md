# AGENTS.md

Agent instructions for `tsuka`. See `README.md` for project overview, rule catalog, and crate layout.

## Design Bar

- **Whole-program only.** Only add or extend checks that require cross-file types or a closed world; per-file syntax/style and unused-file checks are out of scope.
- **Precision over recall.** Treat every false positive on idiomatic TypeScript as a bug. Prefer silencing noisy patterns over shipping weak rules.
- **Actionable diagnostics.** Every finding must carry concrete `= evidence:`, a specific `= fix:`, and a `= legit if:` escape hatch.
- **Stable keys.** Every finding sets a `key` that names what it is about (`file#name`) without line numbers; baselines and SARIF fingerprints hash it.
- **New rules** get an entry in `RULES` (`crates/tsuka/src/rules/mod.rs`) with profile, category and summary, and a page in `docs/rules/<rule>.md`. New rules start in the `experimental` profile.
- **JSON contract:** bump `SCHEMA_VERSION` in `crates/tsuka/src/report.rs` when a JSON field changes meaning or goes away; new fields keep it.

## Repo Invariants

- **Strict crate boundary:** never import `tsrs_*` in `crates/tsuka`; all `tsrs` usage stays inside `crates/tsuka_semantic`.
- **Determinism:** `clippy.toml` denies `HashMap`/`HashSet` — always use `BTreeMap`/`BTreeSet`. Output must stay byte-identical across 1 or N threads.
- **Pinned `tsrs`:** every `tsrs_*` crate is exact-pinned in root `Cargo.toml` — upgrade them together.
- **Keep release symbols:** do not add `strip = true` to `[profile.release]` (readable backtraces matter while `tsrs` is on RC releases).
- **Local-only notes:** `docs/design.md` (if present) is excluded via `.git/info/exclude` — never force-add or commit it.

## Verification & Fixtures

Before finishing any code change, run `just check` (or each step directly):

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
korsai check .
```

- `korsai` is part of CI (pinned by the tag of the `PfauLabs/korsai` action in `.github/workflows/ci.yml`); install or update locally with `brew install PfauLabs/tap/korsai` / `brew upgrade PfauLabs/tap/korsai`.
- Every false-positive fix or new rule guard **must** add a regression variant (`variants/<case>.edit` and `variants/<case>.expected`) under `tests/fixtures/<rule>/`.
- Use `just bless` (`TSUKA_BLESS=1 cargo test --locked`) only after intentional diagnostic text changes, and inspect the snapshot diff before committing.

## Changelog (`CHANGELOG.md`)

- Follow [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/) and Semantic Versioning.
- Add every **user-visible** change (rule behavior, false-positive fixes, CLI/output/packaging changes) under `## [Unreleased]` (`Added`, `Changed`, `Fixed`, `Removed`). Write what changed for someone running `tsuka`, not internal refactors or PR titles.
- **Never** manually cut a `## [X.Y.Z] - YYYY-MM-DD` section, edit the compare links at the bottom, or hand-bump versions in `Cargo.toml`, `Cargo.lock`, or `npm/tsuka/package.json` — the release workflow owns all four atomically.

## Releases

Releases run **only** via `workflow_dispatch` on `.github/workflows/release.yml` — never create or push `v*` tags manually (tag pushes do nothing, and an existing tag blocks the workflow).

When asked to cut a release:

1. Verify `## [Unreleased]` in `CHANGELOG.md` is non-empty and accurate, and that `main` is pushed and green.
2. Dispatch without a leading `v`:
   ```bash
   gh workflow run release.yml --repo PfauLabs/tsuka --ref main -f version=X.Y.Z
   ```
   Prereleases (`X.Y.Z-rc.1`) automatically publish as GitHub prereleases and under the npm `next` dist-tag.
3. Wait for the run to finish without pushing to `main` (the workflow aborts if `HEAD` moves mid-build). It cuts `CHANGELOG.md`, stamps manifests, runs tests, builds all 5 targets, then commits/tags `main`, creates the GitHub Release from `CHANGELOG.md`, and publishes all 6 `@pfaulabs/tsuka*` packages to npm via OIDC Trusted Publishing (no `NPM_TOKEN`). If no macOS runner turns up, the GitHub Release goes out without the macOS archives and nothing reaches npm. Re-run the `Build (macOS)` job within a day (`gh run rerun <run-id> --job <job-id>`, while the build artifacts still exist): the archives and npm follow.
4. Fast-forward local `main` (`git pull --ff-only origin main`) to pick up the release commit.
