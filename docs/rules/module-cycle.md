# module-cycle

**Profile:** architecture · **Severity:** warning · **Category:** State & layers · **Worth fixing:** 71% (12/17)

Catches static runtime import cycles between files, seeing through barrel re-exports. Reports the weakest edge — the one needing the fewest declarations moved to break the cycle.

```text
warning[module-cycle]: modules depend on each other in a cycle: src/a.ts → src/b.ts → src/a.ts
  --> src/a.ts:6:10
   |
 6 |   return format(id).trim();
   |          ^^^^^^
   = evidence: `src/a.ts` uses `format` from `src/b.ts`
   = evidence: `src/b.ts` uses `PREFIX` from `src/a.ts`
   = fix: break the cycle where `src/a.ts` uses `src/b.ts`: it needs only `format`; move it out of `src/b.ts`, into `src/a.ts` or into a new module that does not depend on `src/a.ts`
   = legit if: the files are one unit that is always loaded and changed together
```

## When it stays silent

- Type-only edges (`import type`, `implements`, type annotations, and property/method access on objects typed via `import type`).
- Dynamic `import()`, unused imports, and barrels that do not create a real cycle once re-exports are resolved.
- Functions of two files that call each other, such as the two halves of a walk over a tree, unless a longer cycle runs through them.
- Directories that import each other through different files: no file is part of a cycle then.
- Generated, vendored, test, and support files. See [`tests/fixtures/module-cycle/variants/`](../../tests/fixtures/module-cycle/variants/).

## Suppressing

```ts
// tsuka-ignore-file[module-cycle]: mutually recursive AST expression and statement parsers
```

Applies to the next code line (`// tsuka-ignore[module-cycle]: <reason>`) or the whole file. Stale suppressions are noted and removed by `tsuka fix`.
