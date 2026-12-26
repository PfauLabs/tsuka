# field-leak

**Profile:** architecture · **Severity:** warning · **Category:** State & layers · **Worth fixing:** 40% (4/10)

Catches class fields mutated from another module (directly or through a returned collection) and exported `const` objects, arrays, or collections mutated across modules. Reading is never a leak.

```text
warning[field-leak]: `settings` is changed from other modules
  --> src/config.ts:1:14
   |
 1 | export const settings = { verbose: false, retries: 1 };
   |              ^^^^^^^^
   = evidence: changed at src/main.ts:14:10
   = evidence: `settings` is not reachable from an entry point
   = fix: make the changes through functions that `src/config.ts` exports, or pass the object to the code that changes it
   = legit if: it is a registry that other modules fill in once, at startup
```

## When it stays silent

- Mutations in the same file, in a subclass, on a freshly constructed object, or in tests; `_`-prefixed friend fields written only by sibling modules in the same directory.
- Plain data classes (no methods), fields no method of the class reads, write-only fields (left to `write-only-state`), getters returning copies, and decorated classes or fields.
- Writes through mapped/derived types (`Partial<Queue>`, `typeof settings`), which do not mutate the original instance or export.
- Public exports, generated, vendored, and support files. See [`tests/fixtures/field-leak/variants/`](../../tests/fixtures/field-leak/variants/).

## Suppressing

```ts
// tsuka-ignore[field-leak]: plugin registry populated once at startup
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[field-leak]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
