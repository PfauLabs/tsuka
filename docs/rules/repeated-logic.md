# repeated-logic

**Profile:** experimental · **Severity:** warning · **Category:** Duplication · **Worth fixing:** about 76%

Finds code that was copied and then changed. A bug fixed in one copy stays in the others, and a reader has to compare them line by line to learn what differs. Exact copies of whole functions belong to [`semantic-clone`](semantic-clone.md).

The rule reports four things:

- Functions that are the same but for a few places. It lines up the two bodies and names each difference: a literal, a property, the function that is called, a type, a step that only one has. Three or more such functions are one finding.
- Code that writes out what an existing function does. The finding shows the call that can replace it.
- Statements, an element of JSX, or a large expression such as the mapping of an object, that several functions share. They may differ a little themselves, end with a `return`, return early, or give one variable of the caller a new value; the fix says what the shared function gives back.
- Two files that have at least 80% of their lines of code in common. That is one finding instead of one for each function, and more such pairs in the same two directories join it.

```text
warning[repeated-logic]: `minutes` and `hours` are the same code but for 2 places
  --> src/durations.ts:1:17
   |
 1 | export function minutes(text: string): number | undefined {
   |                 ^^^^^^^
   = evidence: 38 of the 40 nodes of `minutes` are in all of them
   = evidence: src/durations.ts:10:17: `hours` has `/^(\d+)\s*h$/` for `/^(\d+)\s*m$/`, `3600` for `60`
   = fix: write the code once, as a function that takes a value for `/^(\d+)\s*m$/`, a value for `60` in this file, and call it from each
   = legit if: the functions are alike by chance and each will change for reasons of its own
```

Names of locals, quotes, parentheses, braces around a single statement, type annotations, and the order of properties in objects and elements do not matter. Everything else is compared by what it resolves to, so the same text that calls two different functions is different code. Methods, accessors, functions in class fields, and callbacks at the top of a file, such as route handlers, are compared too.

The precision is an estimate from 934 findings in 17 open-source projects. AI reviewers judged them by reading the source, without knowing what reported them, and 681 were worth doing. Doubtful kinds were judged more often than others, so the estimate weighs each kind by how common it is. In the six projects that were judged last and that nothing was tuned on it is about 71%. Most of the others are real copies that a good engineer would leave alone.

In four projects that were not used to tune the rule it finds about two thirds of the copies worth sharing that it or a loose text search turned up.

## When it stays silent

- Functions that only hand values to others, such as a route that checks access and runs one query, or a hook around one request: their logic is in what they call already. From 80 shared nodes on they are reported anyway.
- Expressions that only do arithmetic: a formula is as easy to read as the name of a function.
- Short code, and functions with so many differences that a shared one would be harder to read than the copies. Each difference has a price: a value costs the least, a step that only one copy has costs the most.
- Code whose behavior the fix would change: an argument that would be read before something it depends on, a property of a value that may be missing, a `break` or `continue` that has to leave the shared code, a part of a `?.` chain, a check that tells the code after it which type a value has, assignments to several variables of the caller, a local that later code still uses.
- An async function and its synchronous twin, unless the async one can call the other, type guards that prove different types, methods that call `super` in classes that extend different ones, and deprecated functions.
- `v1/parse.ts` beside `v2/parse.ts`, `toAssetV1` beside `toAssetV2`, `Page.production.tsx` beside `Page.tsx`, `legacy-parse.ts` beside `parse.ts`, and files of different locales.
- Texts of `t("...")` and other translation calls count as a whole, because the tools that collect them need literals.
- Functions in packages that cannot import from each other and have no workspace package in common.
- Different algorithms for the same result: the rule compares code.
- Files whose header says where the code was ported from (`Ported from https://...`), migrations, and functions that code turns into text with `toString()` to run them somewhere else.
- Test, support, generated, and vendored files, and whatever a `describe`, `it` or `test` holds. See [`tests/fixtures/repeated-logic/variants/`](../../tests/fixtures/repeated-logic/variants/).

## Suppressing

```ts
// tsuka-ignore[repeated-logic]: the two importers follow formats that change separately
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[repeated-logic]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
