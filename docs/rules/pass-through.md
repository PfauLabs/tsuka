# pass-through

**Profile:** optional (off by default) · **Severity:** warning · **Category:** Hollow layers · **Autofix:** yes · **Worth fixing:** 47% (15/32)

Catches module-level functions whose body only forwards every parameter unchanged to another function with identical parameter and return types. Chains (`A → B → C`) are reported once at the head.

```text
warning[pass-through]: `loadUser` only passes its arguments on: loadUser → getUser → findUser
  --> src/service.ts:7:14
   |
 7 | export const loadUser = (id: string): User => getUser(id);
   |              ^^^^^^^^
   = evidence: parameter and return types are identical to those of `findUser`
   = evidence: callers: src/main.ts:3:1
   = fix: call `findUser` directly and remove `loadUser`, `getUser`
   = legit if: callers must not depend on `findUser` directly, for example because it belongs to another layer
```

## Fixing automatically

`tsuka fix` turns public wrappers into direct re-exports (`export { target as name };`) and inlines/deletes non-exported internal wrappers whose references all stay in the same file. Exported internal wrappers and cross-file internal wrappers are left for a person.

## Turning it on

Its findings are right, but most of them are not worth a change, so the rule runs only when you ask for it in `tsuka.toml`:

```toml
[rules.pass-through]
enabled = true
```

## When it stays silent

- Wrappers that do extra work, change an argument, add a differing default, narrow or alter the signature (including type predicates `x is T` / `asserts x` or a `const fn: T = ...` type annotation), forward to a mutable `let`/`var` binding, or specialize a generic (`useAppDispatch = () => useDispatch<AppDispatch>()`).
- Nested local closures (event listeners, React `useEffectEvent`), `@deprecated` aliases, `new` factories passed as callback values, mutual forwarding cycles, and `*ForTesting` seams called only in tests.
- Two or more exported names of one private function (`createId` and `updateId` over `idColumn`), and functions of packages that are not installed.
- Chains stop at public intermediate boundaries instead of folding across them.
- `@ts-nocheck`, generated, vendored, and support files. See [`tests/fixtures/pass-through/variants/`](../../tests/fixtures/pass-through/variants/).

## Suppressing

```ts
// tsuka-ignore[pass-through]: hides the internal storage layer behind the service boundary
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[pass-through]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
