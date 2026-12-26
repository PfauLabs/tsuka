# unused-contract-member

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces · **Autofix:** yes · **Worth fixing:** 43% (6/14)

Catches members on implemented interfaces that no code (tests included) accesses through the interface or a union of its implementers. When no member is used that way, reports the interface itself.

```text
warning[unused-contract-member]: no member of `Plugin` is used through `Plugin`
  --> src/plugins.ts:1:18
   |
 1 | export interface Plugin {
   |                  ^^^^^^
   = evidence: `Analytics`, `Telemetry` implement `Plugin`, but no code, tests included, reaches a member through it or reads one by name from a value of another type
   = evidence: `Plugin` is not reachable from an entry point
   = fix: remove `Plugin` and its `implements` clauses; where it is named as a type, name the classes
   = legit if: code outside the project uses the classes through `Plugin`; then export it from an entry point
```

## Fixing automatically

`tsuka fix` deletes unused interface members (and unreferenced implementations on classes), or removes completely unused `implements`-only interfaces along with their `implements` entries, imports, and emptied files.

## When it stays silent

- Data-only interfaces (no class implements them), `readonly` type-level phantom brand properties (`undefined`, `never`, `unique symbol`), and members used through the interface, through a base or sub-interface, through a union of implementers, or by name on a wider type.
- The fix keeps the member on the classes when a subclass or code outside the project may use it.
- Interfaces inspected via `keyof` or serialized whole.
- Entry-point exports, generated, vendored, and support files. See [`tests/fixtures/unused-contract-member/variants/`](../../tests/fixtures/unused-contract-member/variants/).

## Suppressing

```ts
// tsuka-ignore[unused-contract-member]: dynamically loaded plugins satisfy this contract at runtime
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[unused-contract-member]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
