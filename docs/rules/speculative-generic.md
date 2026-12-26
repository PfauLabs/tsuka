# speculative-generic

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces · **Worth fixing:** 54% (13/24)

Catches constrained, defaulted, or explicitly instantiated type parameters of functions, classes, interfaces, type aliases and methods that every use (`>= 3`, at least 1 in production) resolves to the same concrete type. A defaulted `T = unknown` that no use sets counts as `unknown` in every use.

```text
warning[speculative-generic]: type parameter `T` of `firstOf` is `Item` in every use
  --> src/collections.ts:5:17
   |
 5 | export function firstOf<T extends Item>(items: T[]): T | undefined {
   |                 ^^^^^^^
   = evidence: 3 uses, tests included, give `T` the type `Item`: src/main.ts:16:3, src/main.ts:17:3, src/main.ts:18:3
   = evidence: `firstOf` is not passed around as a value and is not reachable from an entry point
   = fix: replace `T` with `Item` in `firstOf` and remove the type parameter
   = legit if: code outside the project uses `firstOf` with other types; then export it from an entry point
```

## When it stays silent

- Unconstrained, non-defaulted type parameters inferred at every call site (standard parametric utilities like `withLock<T>`).
- Fewer than 3 uses, test-only uses, uses with `any`, uses with an argument whose type is unknown because its package is not installed, uses forwarding an outer type parameter, or uses spanning two or more distinct types.
- Declarations exported from an entry point or passed around as values, and methods of a class that another class extends or that is exported from an entry point.
- Generated, vendored, and support files. See [`tests/fixtures/speculative-generic/variants/`](../../tests/fixtures/speculative-generic/variants/).

## Suppressing

```ts
// tsuka-ignore[speculative-generic]: shared helper parameterized for upcoming payload types
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[speculative-generic]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
