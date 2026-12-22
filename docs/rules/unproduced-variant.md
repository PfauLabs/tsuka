# unproduced-variant

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces

Catches variants of internal, closed-origin `enum` declarations that production code branches on (in a typed `switch` `case` or equality comparison) while no code anywhere in the program (tests included) ever produces that variant.

```text
warning[unproduced-variant]: enum variant `JobState.Paused` is branched on in production but never produced
  --> src/jobs.ts:4:3
   |
 4 |   Paused = "paused",
   |   ^^^^^^
   = evidence: branched on in production at src/jobs.ts:15:10
   = evidence: 0 sites (tests included) produce `JobState.Paused` while 2 other variants of `JobState` are produced; `JobState` is internal and closed-origin
   = fix: remove `Paused` from `JobState` and delete the dead branches, or construct it where intended
   = legit if: values of `JobState` arrive from an external API, database, or serialized payload without a typed boundary
```

## When it stays silent

- Enums where no variant at all is produced in the program (typically deserialized wire enums), single-member enums, ambient (`declare enum`) or merged enums, bitflag enums (initialized or combined with bitwise operators `&`, `|`, `^`, `~`, `<<`), and `@deprecated` members.
- Enums populated from open origins: type assertions (`raw as Status`), reverse-mapping or dynamic lookup (`Status[k]`), `Object.values(Status)` / `Object.keys(Status)` / `Object.entries(Status)`, `any`/`unknown`, plain `number`, or foreign/ambient enum inflows (including through `Promise`/`Thenable`), ambient `declare module` / `declare function` returns, type-erased generic containers (`as T`) instantiated with types reaching the enum, `keyof` inspection, or transitive containment inside an open-origin or public-input interface.
- Variants produced anywhere in production or test code, or compared only against wide `string`/`number`/`unknown`/`any` values.
- Entry-point exports, generated, vendored, and support files. See [`tests/fixtures/unproduced-variant/variants/`](../../tests/fixtures/unproduced-variant/variants/).

## Suppressing

```ts
// tsuka-ignore[unproduced-variant]: populated by the legacy worker binary on older nodes
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[unproduced-variant]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
