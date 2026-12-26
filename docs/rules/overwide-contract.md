# overwide-contract

**Profile:** slop · **Severity:** error · **Category:** Overwide interfaces · **Autofix:** yes · **Worth fixing:** 74% (25/34)

Catches explicit `?`, `| null`, or `| undefined` parameters that no call (tests included) ever passes nullish — listing the dead null checks that follow — and nullable return types that never return `null` or `undefined`.

```text
error[overwide-contract]: `requireUser` declares `User | undefined`, but never returns `null` or `undefined`
  --> src/users.ts:8:42
   |
 8 | export function requireUser(id: string): User | undefined {
   |                                          ^^^^^^^^^^^^^^^^
   = evidence: every `return` gives a value whose type rules out `null` and `undefined`, and the end of the body is unreachable
   = evidence: `requireUser` is not reachable from an entry point
   = fix: remove `null` and `undefined` from the return type of `requireUser`, and the checks callers make on its result
   = legit if: a missing result is part of the contract and an implementation that returns one is planned
```

## Fixing automatically

`tsuka fix` strips `?`, `| null`, and `| undefined` from explicit parameter and return unions (including `Promise<T | null>` / `Promise<T | undefined>` on `async` functions and eligible class methods), and removes the dead checks that follow on un-reassigned parameters, verifying every batch in memory with `tsrs`:

- `x?.y` becomes `x.y`, and `x ?? y` and `x!` become `x`.
- `if (x == null) ...` and `if (!x) ...` without `else` are deleted.
- `x && y` and `x != null && y` become `y`, `x ? a : b` and `x == null ? b : a` become `a`, and `!!x` used as a value becomes `true`.

Truth tests count as checks only when the parameter's type, without `null` and `undefined`, is an object, so `""` and `0` cannot make them false. When a check has no safe mechanical edit, such as `if (x) { ... }`, the fix leaves the parameter unchanged and the finding stays.

## When it stays silent

- Calls from files that `tsconfig.json` leaves out but that import the function's module, such as tests in an excluded directory.
- Functions whose module is loaded with an untyped `require()`, because calls through the result cannot be counted.
- Calls that omit the argument or pass `null`/`undefined`/`any`/a generic type parameter, or unchecked index reads (`arr[i]`, `map[k]`, explicit `{ [key: string]: T }` property reads, non-tuple array destructuring, `as` assertions) when `noUncheckedIndexedAccess` is off.
- Overloaded functions, generator functions, parameters reassigned to a potentially nullish value inside the body, named aliases like `ReactNode`, reachable function ends, parameters with defaults or identical constants (left to `invariant-argument`), and test-only functions.
- Functions exported from an entry point or passed around as callback values, and public, inherited, overridden, or subclassed class methods.
- Optional parameters whose type has only optional members: a call without options means the same as one with `{}`.
- Projects with `strictNullChecks` off, where no type says whether a value may be `null`.
- Generated, vendored, and support files. See [`tests/fixtures/overwide-contract/variants/`](../../tests/fixtures/overwide-contract/variants/).

## Suppressing

```ts
// tsuka-ignore[overwide-contract]: future provider returns undefined on cache miss
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[overwide-contract]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
