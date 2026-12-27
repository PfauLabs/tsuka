# Rules catalog

tsuka splits its rules into four profiles:

- `slop` (errors): the rules with the highest precision on code coding agents write. Start here if you want a strict CI gate.
- `architecture` (warnings): module cycles, exposed mutable fields, and single-implementation abstractions.
- `experimental` (warnings): newer whole-program rules still being tuned on the corpus.
- `optional` (warnings, off by default): accurate findings where fewer than half are worth changing. Turn one on in `tsuka.toml` or pass `--profile all`.

Running `tsuka check` without `--profile` runs `slop`, `architecture`, and `experimental` (everything except `optional`). Pass `--profile slop` for error rules only, or `--profile all` for every rule.

"Worth fixing" percentages come from reviewing 671 findings of 19 rules across 17 open-source TypeScript repositories (`time-in-test` was judged separately across 20 other projects; `repeated-logic` was judged separately on 934 findings). Blank cells mark rules with fewer than 9 judged findings.

## `slop` profile (errors)

| Rule | Worth fixing | Autofix | What it catches |
|---|---:|:---:|---|
| [`overwide-contract`](rules/overwide-contract.md) | 74% | Yes | Optional or nullable parameters no call passes `null` or `undefined`, and nullable return types that never return either |
| [`semantic-clone`](rules/semantic-clone.md) | 83% | | Functions and methods whose bodies match once local names are renamed and imports resolve to the same declarations |
| [`time-in-test`](rules/time-in-test.md) | 74% | | Unit tests that sleep for a fixed time and then assert on what happened |

## `architecture` profile (warnings)

| Rule | Worth fixing | Autofix | What it catches |
|---|---:|:---:|---|
| [`field-leak`](rules/field-leak.md) | 40% | | Class fields and exported objects mutated from other modules |
| [`module-cycle`](rules/module-cycle.md) | 71% | | Runtime import cycles between files |
| [`single-impl-abstraction`](rules/single-impl-abstraction.md) | 42% | | Internal interfaces and abstract classes with one implementation and no test double |

## `experimental` profile (warnings)

| Rule | Worth fixing | Autofix | What it catches |
|---|---:|:---:|---|
| [`blocking-in-async`](rules/blocking-in-async.md) | | | Sync Node.js or runtime I/O (`fs.readFileSync`, `execSync`, `pbkdf2Sync`, `Atomics.wait`, etc.) reached from `async` code or event-loop callbacks |
| [`fake-implementation`](rules/fake-implementation.md) | | | Reachable production functions that return a constant or do nothing under a `TODO` or placeholder comment |
| [`inert-config-field`](rules/inert-config-field.md) | | | Fields on loaded internal config types (interfaces, classes, or Zod schemas) never read in production |
| [`invariant-argument`](rules/invariant-argument.md) | 49% | Yes | Parameters given the same constant in every call, never passed, or always overriding their default (`tsuka fix` strips overridden defaults) |
| [`overwide-union-param`](rules/overwide-union-param.md) | | | Explicit union parameters whose narrowing branches handle arms no call ever passes |
| [`pass-through-layer`](rules/pass-through-layer.md) | | | Concrete classes where at least 70% of public methods forward arguments unchanged to one internal dependency |
| [`repeated-logic`](rules/repeated-logic.md) | ~76% | | Functions that differ in a few places, code repeating an existing helper, shared statements or JSX blocks, and near-duplicate files |
| [`speculative-generic`](rules/speculative-generic.md) | 54% | | Type parameters that every use instantiates with the same type |
| [`stringly-matched-error`](rules/stringly-matched-error.md) | 88% | | `catch` branches distinguishing project-thrown errors by matching `err.message` text instead of error classes or codes |
| [`type-clone`](rules/type-clone.md) | 70% | | Module-level interfaces or object type aliases with 5+ identical fields across different files |
| [`unpaired-event`](rules/unpaired-event.md) | | | Internal `Emitter<T>` or `EventEmitter` channels that fire with no subscribers or subscribe with no fires |
| [`unproduced-variant`](rules/unproduced-variant.md) | | | Internal `enum` variants production code branches on that nothing in the program ever produces |
| [`unread-data-field`](rules/unread-data-field.md) | 77% | | Fields on internal data interfaces populated in production that nothing anywhere reads |
| [`unsupplied-option`](rules/unsupplied-option.md) | 55% | | Optional properties on internal options interfaces read in production that no caller ever supplies |
| [`unused-contract-member`](rules/unused-contract-member.md) | 43% | Yes | Members on implemented interfaces never used through the interface or a union of its implementers |
| [`write-only-state`](rules/write-only-state.md) | 100% | Yes | Class fields, constructor parameter properties, and exported variables written in code and never read |

## `optional` profile (warnings, off by default)

| Rule | Worth fixing | Autofix | What it catches |
|---|---:|:---:|---|
| [`pass-through`](rules/pass-through.md) | 47% | Yes | Functions that forward every parameter unchanged to another function (`tsuka fix` turns public wrappers into re-exports and inlines same-file wrappers) |
| [`undistinguished-error`](rules/undistinguished-error.md) | 33% | | Internal `Error` subclasses that no code tells apart via `instanceof`, `name`, or custom fields |
