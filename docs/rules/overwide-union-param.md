# overwide-union-param

**Profile:** experimental · **Severity:** error · **Category:** Overwide interfaces

Catches parameters on functions and eligible class methods annotated with an explicit union type (such as `string | number` or `string | Options`) where at least one arm is passed across production calls (`>= 2`) and at least one arm is never passed by any production call, test call, or default initializer.

```text
error[overwide-union-param]: `formatId`'s `input` accepts `number`, which no call passes
  --> src/format.ts:1:26
   |
 1 | export function formatId(input: string | number): string {
   |                          ^^^^^^^^^^^^^^^^^^^^^^
   = evidence: 2 calls (tests included) pass `string`: src/main.ts:3:15, src/main.ts:4:15
   = evidence: never passed: `number`
   = evidence: `formatId` is not passed around as a value and is not reachable from an entry point
   = fix: remove `number` from the type of `input` and simplify the handling in `formatId`
   = legit if: callers outside the project pass `number`; then export `formatId` from an entry point
```

## When it stays silent

- Fewer than two production calls that supply a non-nullish value for the parameter, spread calls before the parameter, and arguments typed as `any`, `unknown`, `never`, or generic type parameters.
- Type-predicate parameters (`param is T` / `asserts param is T`), and functions whose body does not narrow or discriminate on the parameter (such as passthrough wrappers).
- Pure same-family literal unions (such as `"GET" | "POST" | "PUT"` or `0 | 1 | 2`), overlapping union arms (`Sub | Base`), and named type aliases (not expanded).
- Arms exercised by a test call or by the parameter's default initializer, and parameters already reported by `invariant-argument`.
- Variable-annotated functions (`const f: Handler = (x: A | B) => ...`), overloaded functions, functions exported from an entry point or passed around as values, and public, inherited, overridden, or subclassed class methods.
- `Date | string`: JSON turns dates into strings, whatever the types of the callers say.
- Generated, vendored, and support files. See [`tests/fixtures/overwide-union-param/variants/`](../../tests/fixtures/overwide-union-param/variants/).

## Suppressing

```ts
// tsuka-ignore[overwide-union-param]: numeric IDs will be passed once v2 migration lands
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[overwide-union-param]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
