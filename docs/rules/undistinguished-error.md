# undistinguished-error

**Profile:** optional (off by default) · **Severity:** warning · **Category:** Overwide interfaces · **Worth fixing:** 33% (3/9)

Catches internal `Error` subclasses that no code (tests included) tells apart via `instanceof`, `name` comparisons, type references, or read fields.

```text
warning[undistinguished-error]: nothing tells `NotFoundError` apart from other errors
  --> src/errors.ts:1:14
   |
 1 | export class NotFoundError extends Error {}
   |              ^^^^^^^^^^^^^
   = evidence: constructed at src/main.ts:6:13
   = evidence: no code, tests included, checks it with `instanceof`, compares its `name`, names it in a type or reads a member of its own; `NotFoundError` is not reachable from an entry point
   = fix: throw the base error with a clear message and remove `NotFoundError`, or handle `NotFoundError` where it is caught
   = legit if: code outside the project tells `NotFoundError` apart, for example a client that checks `instanceof`; then export it from an entry point
```

## Turning it on

Its findings are right, but most of them are not worth a change, so the rule runs only when you ask for it in `tsuka.toml`:

```toml
[rules.undistinguished-error]
enabled = true
```

## When it stays silent

- Error classes checked with `instanceof`, compared by `.name` / `['name']`, named by a string in a test (`toThrow`-style matchers, rows of a table) or in an array of production code, named in a type signature, serialized, or distinguished in tests.
- Subclasses with read fields (own fields or inherited from a project base error with read fields), index signatures (`[key: string]: unknown`), or dynamic property copying (`Object.assign(this, ...)`).
- Subclasses whose constructor passes text of its own to `super(...)`, as in `super(cause, "Check the network.")`, when they are thrown from more than one place or extend an abstract project error. The subclass keeps that wording in one place.
- Entry-point exports, generated, vendored, and support files. See [`tests/fixtures/undistinguished-error/variants/`](../../tests/fixtures/undistinguished-error/variants/).

## Suppressing

```ts
// tsuka-ignore[undistinguished-error]: error monitor groups alerts by constructor name
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[undistinguished-error]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
