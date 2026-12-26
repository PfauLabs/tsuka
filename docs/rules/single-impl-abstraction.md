# single-impl-abstraction

**Profile:** architecture · **Severity:** warning · **Category:** Hollow layers · **Worth fixing:** 42% (8/19)

Catches internal interfaces and abstract classes with exactly one implementation in the project, no test double or mock, and no dependency-inversion boundary.

```text
warning[single-impl-abstraction]: abstract class `Handler` has one subclass, `UpperHandler`
  --> src/handlers.ts:1:23
   |
 1 | export abstract class Handler {
   |                       ^^^^^^^
   = evidence: `UpperHandler` at src/handlers.ts:9:14 is its only implementation; no other class, object literal, assertion or type argument makes one, tests included
   = evidence: `Handler` is not reachable from an entry point
   = fix: move the members of `Handler` into `UpperHandler` and remove `Handler`
   = legit if: a second implementation is planned, or code outside the project implements `Handler`; then export it from an entry point
```

Six or more interfaces that repeat their only class (`IUserStore` of `UserStore`) are one finding: the convention is the thing to decide on.

## When it stays silent

- Interfaces or abstract classes with two or more implementations (classes, transitive concrete subclasses, object literals, test doubles, or mocking libraries), or extended by another interface (including declaration-merged interfaces).
- Dependency-inversion ports (where the implementation depends on the interface's consumer), decorated abstract classes, and classes declared locally inside a function body.
- Entry-point exports, generated, vendored, and support files. See [`tests/fixtures/single-impl-abstraction/variants/`](../../tests/fixtures/single-impl-abstraction/variants/).

## Suppressing

```ts
// tsuka-ignore[single-impl-abstraction]: second storage backend planned for Q3
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[single-impl-abstraction]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
