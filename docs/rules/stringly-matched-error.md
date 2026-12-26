# stringly-matched-error

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces · **Worth fixing:** 88% (21/24)

Catches production `catch` / `.catch(...)` branches — and error-object helper functions called from them — that distinguish project-thrown or `new Promise` rejected errors (including custom `Error` constructors with a `message`/`msg` argument and 1-hop executor reject wrappers) by matching `err.message` text (`.includes`, `.startsWith`, `.endsWith`, `===`, `.match`, presence-compared `.indexOf`, plain `/regex/` or `/a|b/` alternations, `??`/`||` fallbacks, including `const` needles and `const` thrown messages) when a reachable project `throw` / `reject` (up to 6 hops across files, including destructured `await import(...)` and bounded multi-implementer interfaces) produces matching text.

```text
warning[stringly-matched-error]: distinguishes errors from `openSession` by matching message text `"rate limited"` with `includes`
  --> src/handler.ts:7:33
   |
 7 |     if (err instanceof Error && err.message.includes("rate limited")) {
   |                                 ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
   = evidence: matches thrown message at src/session.ts:3:5
   = evidence: error messages are prose for humans: rewording the message silently breaks this branch
   = fix: throw a dedicated `Error` subclass (or attach a typed `code` field) from `openSession` and check it instead of matching the message text
   = legit if: the error text originates outside this project and exposes no error class or code to match on
```

## When it stays silent

- Errors originating from external libraries, Node, or databases (no matching project `throw` in the call chain), and project throws with unrelated text.
- Structured checks (`instanceof`, `err.code`, `err.name`) and non-branching logging of `err.message`.
- A thrown message and a check that name the same `const`: a new wording reaches both.
- Test files, generated, vendored, and support files. See [`tests/fixtures/stringly-matched-error/variants/`](../../tests/fixtures/stringly-matched-error/variants/).

## Suppressing

```ts
// tsuka-ignore[stringly-matched-error]: legacy RPC layer forwards message text only
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[stringly-matched-error]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
