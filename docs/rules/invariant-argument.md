# invariant-argument

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces · **Autofix:** yes · **Worth fixing:** 49% (19/39)

Catches parameters on functions and eligible class methods where every production call (`>= 2`) passes the same constant, optional/defaulted parameters no call passes, or defaults overridden by every call. Tests count as call-site variation.

```text
warning[invariant-argument]: every call of `fetchUser` passes `3` as `retries`
  --> src/api.ts:4:39
   |
 4 | export function fetchUser(id: string, retries: number, verbose?: boolean): string {
   |                                       ^^^^^^^^^^^^^^^
   = evidence: production calls: src/page.ts:4:3, src/page.ts:5:3
   = evidence: tests do not vary it; `fetchUser` is not reachable from an entry point and is never used as a value
   = fix: remove `retries` and use `3` inside `fetchUser`
   = legit if: callers outside this project need other values; then export `fetchUser` from an entry point
```

## Fixing automatically

`tsuka fix` strips overridden parameter defaults (`unit: string = "ms"` → `unit: string`) when the parameter has an explicit type annotation and every call passes a non-`undefined` value. Constant and never-passed parameters are left for a person.

## When it stays silent

- Single-call functions, runtime/computed arguments, shared mutable objects, spread calls, and any parameter varied by a test.
- Ambient/DI defaults (`Date.now()`, `process.env`, service singletons), optional `= {}` DI bags with function/module fields, empty `{}`/`[]` options defaults, `T | undefined` arguments that may trigger the default, and `_`-prefixed placeholders.
- Optional parameters that no call passes, when a function beside this one takes the same parameter of the same named type and gets it (`options?: QueryOptions` of a family of hooks).
- Functions exported from an entry point (including namespace exports) or passed around as callback values.
- Generated, vendored, and support files. See [`tests/fixtures/invariant-argument/variants/`](../../tests/fixtures/invariant-argument/variants/).

## Suppressing

```ts
// tsuka-ignore[invariant-argument]: exposed for upcoming multi-region callers
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[invariant-argument]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
