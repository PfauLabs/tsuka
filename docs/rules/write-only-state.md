# write-only-state

**Profile:** experimental · **Severity:** warning · **Category:** State & layers · **Autofix:** yes · **Worth fixing:** 100% (13/13)

Catches class fields and exported module variables that code assigns and nothing ever reads, tests included. A constructor parameter property (`constructor(readonly hint: string)`) counts as written by every `new`, so one that nothing reads through `this` or an instance is reported too, with the fix to make it a plain parameter.

```text
warning[write-only-state]: `Counter.count` is written but never read
  --> src/counter.ts:2:3
   |
 2 |   count = 0;
   |   ^^^^^
   = evidence: written at src/counter.ts:11:10
   = evidence: no code, tests included, reads it by name or reads the whole object; `Counter` is not reachable from an entry point
   = fix: remove `Counter.count` and the assignments to it
   = legit if: code outside the project reads it, then export `Counter` from an entry point; or a serializer or framework reads it without naming it
```

## Fixing automatically

`tsuka fix` deletes write-only class fields (other than constructor parameter properties) and single-declarator exported `let`/`var` variables along with their write statements when every initializer and assigned value is pure.

## When it stays silent

- Fields read directly, via destructuring, via a namespace import, through a subclass `override`/`declare` redeclaration, in a test, or via a postfix expression whose old value is used (`count++`).
- Fields read by name through an interface, object type, or project-owned `.d.ts` declaration that the class's instances fit, through `any` or a type parameter, or by code outside `tsconfig.json`. A read through the type of the class's own constructor parameter, as in `this.path = details.path`, does not count.
- Objects spread, serialized, handed out to external code (directly or inside an array), or cast with `as` to another type, `private` scalar fields (covered by `tsc`; fresh-owned `private` `Array`/`Map`/`Set` collections are still checked), `WeakMap`/`WeakSet`, caller-aliased collections, collection mutators whose return value is used, and interface-implemented fields.
- Fields of `Error` subclasses, for whoever logs the error whole, and fields named in a test matcher (`toMatchObject({ code: 1 })`).
- Entry-point exports, generated, vendored, and support files. See [`tests/fixtures/write-only-state/variants/`](../../tests/fixtures/write-only-state/variants/).

## Suppressing

```ts
// tsuka-ignore[write-only-state]: inspected by telemetry serializer via Object.values
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[write-only-state]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
