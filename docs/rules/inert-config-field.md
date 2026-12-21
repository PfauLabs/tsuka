# inert-config-field

**Profile:** experimental · **Severity:** warning · **Category:** State & layers · **Precision:** 100% (2/2)

Catches fields on internal configuration types (interfaces, object type aliases, classes, `z.object(...)` schemas including container combinators like `z.array`/`z.record`/`z.union`, and nested config types) that production code loads or parses (`parse`/`safeParse`, `JSON.parse(...) as Config`, `load*Config`/`read*Config`/`parse*Config`, YAML/TOML/env loaders) but never reads.

```text
warning[inert-config-field]: config field `AppConfig.retryBudget` is loaded in production but never read
  --> src/config.ts:5:3
   |
 5 |   retryBudget: number;
   |   ^^^^^^^^^^^
   = evidence: `AppConfig` is loaded in production at src/load.ts:4:15
   = evidence: no production or test code reads `AppConfig.retryBudget`, and `AppConfig` is not read whole or exported from an entry point
   = fix: read `AppConfig.retryBudget` where the setting should take effect, or remove `retryBudget` from `AppConfig` and its config docs
   = legit if: `retryBudget` is accepted only for backwards compatibility with older config files, or read by another process after serialization
```

## When it stays silent

- Fields read in production directly (`cfg.x`), via destructuring (`const { x } = cfg`), via string-literal bracket access (`cfg["x"]`), through structurally compatible production types, or through production whole-object reads (spread, `JSON.stringify`, `Object.keys`/`entries`, opaque calls).
- Non-config DTOs parsed from generic JSON, non-loader generic calls (`React.useMemo<Config>()`), types never loaded in production, and `@deprecated` or `_`/`$`-prefixed fields.
- Zod schemas chained with `.passthrough()`/`.catchall()`, and explicitly typed `z.ZodType<T>` schemas (which check `T`'s fields instead).
- Public entry-point exports, generated, vendored, and support files. See [`tests/fixtures/inert-config-field/variants/`](../../tests/fixtures/inert-config-field/variants/).

## Suppressing

```ts
// tsuka-ignore[inert-config-field]: accepted for backwards compatibility with v1 config files
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[inert-config-field]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
