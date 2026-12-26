# type-clone

**Profile:** experimental · **Severity:** error · **Category:** Duplication · **Worth fixing:** 70% (19/27)

Catches module-level `interface` declarations and object-literal `type` aliases (`>= 5` properties) in different files that declare the exact same property names, optionality, `readonly` modifiers, and resolved types. Keeps a public or exported copy as the canonical home and reports the cross-file duplicates.

```text
error[type-clone]: `OrderInvoice` declares the same 5 fields as `BillingRecord` in src/billing/record.ts
  --> src/orders/invoice.ts:1:18
   |
 1 | export interface OrderInvoice {
   |                  ^^^^^^^^^^^^
   = evidence: all 5 properties match `BillingRecord` at src/billing/record.ts:1:18 in name, optionality, readonly modifier, and resolved type
   = fix: import `BillingRecord` from `src/billing/record.ts` instead, and remove `OrderInvoice`
   = legit if: the two types represent separate domain models or boundary DTOs meant to evolve independently
```

## When it stays silent

- Small shapes with fewer than 5 properties (such as `{ x, y, width, height }` geometry types).
- Wire/IPC boundary mirrors (`*Dto` / `*DTO` types or declarations in `*.protocol.*` / `protocol/` files) paired with domain types.
- Differently named types in separate directories where the duplicate's directory neither shares an ancestor with nor transitively imports the canonical directory.
- Duplicate declarations in the same file, declarations reachable from a package entry point (public API types), generic types, merged interfaces, `ambient` declarations, interfaces with `extends`, and shapes containing methods, accessors, call/construct/index signatures, computed keys, or `any`/unresolved types.
- Shapes differing in any field name, `?` optionality, `readonly` modifier, phantom `unique symbol` brand, or distinct project types with the same name.
- Test, support, generated, and vendored files. See [`tests/fixtures/type-clone/variants/`](../../tests/fixtures/type-clone/variants/).

## Suppressing

```ts
// tsuka-ignore[type-clone]: separate checkout DTO evolving independently from billing
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[type-clone]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
