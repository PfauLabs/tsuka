# fake-implementation

**Profile:** experimental · **Severity:** warning · **Category:** Hollow layers · **Precision:** 100% (2/2)

Catches reachable production functions and methods whose entire body is empty or returns a trivial constant (`null`, `undefined`, primitive, empty object/array, `Promise.resolve(...)`) next to a placeholder comment (`TODO`, `FIXME`, `placeholder`, `in a real implementation`, `stub`, `hardcoded`).

```text
warning[fake-implementation]: `chargeCard` ignores `cardId`, `amount` and always returns `{ ok: true }`
  --> src/billing.ts:2:17
   |
 2 | export function chargeCard(cardId: string, amount: number): { ok: boolean } {
   |                 ^^^^^^^^^^
   = evidence: its comment calls it a placeholder: "TODO: call Stripe in a real implementation"
   = evidence: production code reaches it
   = fix: implement `chargeCard` so it uses `cardId`, `amount`; until then, throw an error so the placeholder fails loudly
   = legit if: the constant or empty body is the intended behavior, such as a deliberate no-op; then reword the comment to say so instead of calling it a placeholder
```

## When it stays silent

- Bodies that throw an error, use any parameter, or carry no placeholder comment (or an intentional no-op, platform-scoped `"not implemented in web/browser/..."`, or subclass-override hook note without `TODO`/`FIXME`/`XXX`), as well as `protected` empty hooks on `abstract` classes without a `TODO` marker.
- Stand-in names (`Fake*`, `Mock*`, `Stub*`, `Noop*`, `InMemory*`, etc.) and soft `"for now"` prose when every parameter is explicitly `_`-prefixed.
- Uncalled private stubs and stubs reached only from tests.
- Generated, vendored, test, and support files. See [`tests/fixtures/fake-implementation/variants/`](../../tests/fixtures/fake-implementation/variants/).

## Suppressing

```ts
// tsuka-ignore[fake-implementation]: intentional no-op for the free tier
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[fake-implementation]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
