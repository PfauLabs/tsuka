# unread-data-field

**Profile:** experimental · **Severity:** warning · **Category:** State & layers

Catches fields on internal data interfaces that production code populates (via object literals, JSX attributes, or property assignments) but no code anywhere—production or tests—ever reads.

```text
warning[unread-data-field]: data field `JobRecord.traceTag` is populated in production but never read
  --> src/types.ts:4:3
   |
 4 |   traceTag: string;
   |   ^^^^^^^^
   = evidence: populated in production at src/jobs.ts:7:5
   = evidence: no production or test code reads `JobRecord.traceTag`, and `JobRecord` never escapes whole or through an entry point
   = fix: remove `traceTag` from `JobRecord` and the sites that populate it
   = legit if: `JobRecord` is serialized or read dynamically outside static TypeScript types
```

## When it stays silent

- Fields read directly (`obj.x`), via destructuring (`const { x } = obj`), via string-literal bracket access (`obj["x"]`), via `"x" in obj`, through structurally compatible types, backed by an object-literal `set` accessor (side-effectful writes), or read in any test or support file.
- Interfaces that escape whole (spread, `for..in`, `JSON.stringify`, opaque external calls, or `as` casts to another type), including transitively when nested inside an outer interface that escapes whole.
- Interfaces implemented by classes (covered by `unused-contract-member`), loaded as configuration types (covered by `inert-config-field`), extending or extended by another interface, callable/indexable interfaces, interfaces inspected with `keyof`/indexed access/non-wrapper mapped types, and `@deprecated`, phantom-brand, or `_`/`$`-prefixed fields.
- Public entry-point exports, generated, vendored, and support files. See [`tests/fixtures/unread-data-field/variants/`](../../tests/fixtures/unread-data-field/variants/).

## Suppressing

```ts
// tsuka-ignore[unread-data-field]: attached for structured log serialization
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[unread-data-field]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
