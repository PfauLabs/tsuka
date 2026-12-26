# semantic-clone

**Profile:** slop · **Severity:** error · **Category:** Duplication · **Worth fixing:** 83% (30/36)

Catches functions and methods whose normalized bodies match once local names are alpha-renamed, erased local variable type annotations and `satisfies` expressions are stripped, free names resolve to the same declarations, and `this.<field>` accesses match by field name and type across classes. Keeps the public or exported copy and reports the duplicates.

```text
error[semantic-clone]: `showTotal` repeats the logic of `formatPrice` in src/billing/price.ts
  --> src/cart/total.ts:1:14
   |
 1 | export const showTotal = (value: number, unit: string): string => {
   |              ^^^^^^^^^
   = evidence: with locals renamed, the parameters and body match `formatPrice` at src/billing/price.ts:1:17; both use the same declarations
   = fix: call `formatPrice` from `src/billing/price.ts` instead, and remove `showTotal`
   = legit if: the copies are meant to change apart, for example in features owned by different teams
```

## When it stays silent

- Small bodies below the node threshold, test files, and copies that look alike textually but resolve to different callees or declarations.
- Functions that differ in `async`, in being a generator, in the declared type of an `any` that they return, or in the constraints of their type parameters. Copies with small changes are for [`repeated-logic`](repeated-logic.md).
- Type guards with different predicate target types (`x is A` vs `x is B`) and bodies differing in unary operators (`+x` vs `-x`).
- Copies in a `migrations` directory: a migration stays as it ran.
- Generated, vendored, and support files. See [`tests/fixtures/semantic-clone/variants/`](../../tests/fixtures/semantic-clone/variants/).

## Suppressing

```ts
// tsuka-ignore[semantic-clone]: billing and analytics formulas evolve independently
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[semantic-clone]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
