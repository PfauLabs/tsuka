# unsupplied-option

**Profile:** experimental · **Severity:** warning · **Category:** Overwide interfaces · **Worth fixing:** 55% (16/29)

Catches optional (`?`) properties on internal options interfaces that production code reads directly, while production code constructs the interface without any production or test site ever supplying that property.

```text
warning[unsupplied-option]: optional property `FetchOptions.dryRun` is read in production but never supplied
  --> src/options.ts:3:3
   |
 3 |   dryRun?: boolean;
   |   ^^^^^^
   = evidence: read in production at src/options.ts:9:21
   = evidence: 2 production sites construct `FetchOptions` without supplying `dryRun` (and 0 sites in tests); `FetchOptions` is internal and not dynamically populated
   = fix: remove `dryRun` from `FetchOptions` and simplify the branches or defaults that read it
   = legit if: external callers or a dynamic loader populate `FetchOptions`
```

## When it stays silent

- Properties supplied anywhere (production, tests, support, or outside files), including through `Partial<T>`/`Readonly<T>`/`Required<T>`, JSX attributes or `children`, property writes, or parameter default initializers.
- Interfaces with open or untracked origins: `{ ...spread }`, computed property names, `<Comp {...rest} />`, `as T` and function-type assertions, `Object.assign`/`Object.defineProperty`/`Reflect.set`, `React.createElement`/`cloneElement`, computed bracket writes (`obj[k] = v`), `any`/`unknown`/structural-subtype/ambient/external/container (`Array<T>`, `Promise<T>`, `Event<T>`) inflows, generic deserializers whose callback returns `any`/`unknown`, callback or overriding-method parameters narrowing `any`/`unknown` or external dispatch, or containment inside an outer open-origin interface.
- Interfaces with no non-default production construction (such as only `opts: Opts = {}`), interfaces reachable as public exports or public API inputs, class-implemented interfaces, extended/extending interfaces, callable/indexable interfaces, `keyof`/mapped-key interfaces, and `@deprecated`, phantom-brand, or `_`/`$`-prefixed properties.
- `className` and `style`, and props of an element that is a value of another prop or of an object (`icon={<Icon />}`): whoever gets it may clone it with more props.
- Generated, vendored, and support files. See [`tests/fixtures/unsupplied-option/variants/`](../../tests/fixtures/unsupplied-option/variants/).

## Suppressing

```ts
// tsuka-ignore[unsupplied-option]: populated by plugin options at runtime
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[unsupplied-option]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
