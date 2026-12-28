# Changelog

All notable changes to `tsuka` are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.7.0] - 2026-12-28

### Added

- `tsuka check --since origin/main` reports only the findings that a branch adds, also those in files that it did not touch. `--since HEAD` reports what uncommitted changes add. The JSON report has the new number `preexisting`, and the GitHub Action the input `since`.

## [0.6.2] - 2026-12-26

### Changed

- `pass-through` and `undistinguished-error` are off by default. Their findings are right, but fewer than half are worth a change. Turn one on in `tsuka.toml` with `[rules.pass-through]` and `enabled = true`. They are in the new `optional` profile and are warnings now; `--profile all` still runs every rule, `--profile slop` no longer includes them, and `tsuka fix` removes wrappers only when `pass-through` is on.
- Fewer findings that are not worth your time. We had 671 findings of the other 19 rules reviewed in 17 open-source projects and fixed what was behind most of the bad ones. On those projects the rules report 1480 findings instead of 2665. About 5% of them are false, before it was 15%. The README lists how often a finding of each rule is worth fixing.
- What other packages of a workspace import from the project counts as public, also through a deep path such as `@app/lib/server/load` or `../lib/src/load`, and so does what `.vue`, `.svelte`, `.astro` and `.mdx` files import. tsuka cannot see how that code uses it. Entry points in `publishConfig` and in the configuration of tsup and tsdown count too, and the `GET`, `POST` and other methods of a `route.ts`.
- `module-cycle` no longer reports directories that import each other through different files, only cycles of files. It leaves out two functions that call each other from two files, unless a longer cycle runs through them.
- `single-impl-abstraction` reports six or more interfaces that repeat their only class (`IUserStore` of `UserStore`) as one finding. Interfaces that a comment silences do not count.
- `time-in-test` reports only tests that sleep for a fixed time and then check that something has happened, and it is an error now, in the `slop` profile. Before, any use of the real clock in a test was a finding, and most of these were test data, mocks or checks that nothing happens: on our 17 projects 7 of its 441 findings are left. In 20 other projects 74% of what it reports is worth fixing, it was 37%, and none is false. The price is that it misses more, for example a sleep between two actions, and it says nothing about `Date.now()`.
- `overwide-contract` leaves out optional parameters whose type has only optional members, `unsupplied-option` leaves out `className`, `style` and the props of elements passed as values, `overwide-union-param` leaves out `Date | string`, `write-only-state` leaves out the fields of errors, `semantic-clone` leaves out migrations, `pass-through` leaves out several exported names of one private function, and `invariant-argument` leaves out an option that a function beside it takes and gets.

### Fixed

- `overwide-contract` and the unused defaults of `invariant-argument` no longer say that no call passes `null` in projects with `strictNullChecks` off.
- `stringly-matched-error` no longer warns about a message that the `throw` and the check take from one `const`.
- `undistinguished-error` sees names of errors in the rows of a test table and in `expect(error.name).toBe("...")`.
- `write-only-state` and `unread-data-field` count what a test names in `toMatchObject`, `toEqual` or `objectContaining`. `unread-data-field` also counts a spread behind `Readonly<T>`, a rest pattern or a union, and what a decorated method returns.
- `unused-contract-member` no longer advises removing a member from the classes when a subclass or another package uses it.
- `speculative-generic` and `pass-through` say nothing when a type comes from a package that is not installed.
- `semantic-clone` no longer advises calling a function of a migration.
- `*.clienttest.ts` and `*.servertest.ts` count as test files, and `storybook.*` directories as support code.

## [0.6.1] - 2026-12-25

### Changed

- `repeated-logic` finds about twice as many copies worth sharing. It now compares statements that are almost the same, matches properties of objects and JSX elements by name, and accepts statements that end with a `return`, return early, or give one variable of the caller a new value. A type annotation, a destructured property more or an optional argument no longer hides a copy. It also compares large expressions, such as the mapping of an object, and reports smaller copies when they have logic of their own and few differences. vscode gets 1611 warnings instead of 641.
- `repeated-logic` leaves out functions that only hand values to others, such as thin route handlers and query hooks, small JSX with several differences, and files named `legacy` beside the ones that replaced them.
- `repeated-logic` suggests a plain value where it used to suggest a callback for a property that was checked before the shared code, and says what the shared function gives back.

### Fixed

- `*.integration-test.ts` and `*.unit-test.ts` count as test files.
- `repeated-logic` leaves out the code inside `describe(...)`, `it(...)` and `test(...)`, whatever the file is called.

## [0.6.0] - 2026-12-24

### Added

- GitHub Action: `uses: PfauLabs/tsuka@v<version>` runs that version of tsuka and annotates the pull request. It takes `path`, `profile`, `only`, `ignore`, `baseline`, `sarif` and `fail-on-findings`.
- New `experimental` rule **`repeated-logic`**: finds functions that are the same but for a few places, code that writes out what an existing function already does, statements or JSX that several functions share, and files that are mostly the same code. Each finding names the differences and what a shared function would take. It is a warning, and warnings make the exit code 1 too: `ignore = ["repeated-logic"]` in `tsuka.toml` turns it off, a baseline keeps only new findings. On our test projects it adds 642 warnings to vscode, 72 to outline and none to got.

### Changed

- `semantic-clone` finds more copies: type parameters may have other names, strings other quotes, `{ total: total }` counts as `{ total }`, and two files that declare the same type under the same name mean one type by it.
- Files whose header says that they are generated and asks not to edit them (`auto generated ... Do not edit`) are left alone, like those marked `@generated`. `*.testkit.ts` counts as test support.
- `semantic-clone` keeps a copy that other code can call when one of them is declared inside another function, prefers one that is not deprecated among equals, numbers copies of one name in one file in its fingerprints, and no longer advises importing from a package that the copy's package does not depend on or lists as an optional peer.

### Fixed

- `semantic-clone` no longer calls these copies: functions whose text is sent elsewhere with `toString()`, functions that call exports of the same name from different packages (`parse` of `yaml` and of `toml`) or from `./config.js` in different directories, functions that read different properties by destructuring (`const { name } = user` and `const { title } = user`), an `async` function or a generator and a plain function, functions that turn the same `any` into different types (`const user: User = JSON.parse(text)`), generic functions with different constraints, and functions with other overloads or another declared type of the variable that holds them.
- A release reaches npm only once the binaries of all five platforms are there. `0.5.1` became `latest` about 40 minutes before its macOS packages.

## [0.5.1] - 2026-12-23

### Changed

- `tsuka check` and `tsuka fix` use less CPU time and memory and report the same findings. Checking all of `vscode` (4.69M lines) takes 8.7s instead of 20.0s and peaks at 4.9 GB instead of 7.2 GB. Small projects save about 5%, and projects where many files outside `tsconfig.json` import project files save up to a quarter of the CPU time.

## [0.5.0] - 2026-12-22

### Added

- New `experimental` rule **`overwide-union-param`**: catches internal functions and methods whose explicit non-nullish union parameter has runtime narrowing branches for arms that no call site (including tests) ever passes.
- New `experimental` rule **`type-clone`**: catches module-level interfaces and object-literal type aliases with 5+ fields that declare the exact same normalized fields and types across different files (respecting architectural layer direction and ignoring `*Dto`/`*.protocol.ts` boundary mirrors).
- New `experimental` rule **`unread-data-field`**: catches fields on internal data/result interfaces that production code populates but no production or test code ever reads (excluding loaded config types owned by `inert-config-field`, transitive `whole_reads` / serialization escapes, and setter properties).
- New `experimental` rule **`unsupplied-option`**: catches optional properties on internal options interfaces that production code reads directly while no object literal, JSX element, or assignment anywhere in the program ever supplies them.
- New `experimental` rule **`unpaired-event`**: catches orphaned internal events in both reactive `Emitter<T>` event-property pairs (`_onDid*.fire()` with zero subscribers, or subscribed `onDid*` with zero fires) and internal `EventEmitter` string-keyed channels.
- New `experimental` rule **`unproduced-variant`**: catches closed-origin internal `enum` variants that production code branches on (`case`, `===`, `!==`) while nothing in the program (tests included) ever produces them.
- `overwide-contract` now checks `async` function return types (`Promise<T | null>` / `Promise<T | undefined>`, using awaited expression types and autofixing only the inner type argument) as well as private and non-public, non-inherited, non-extended class methods.
- `invariant-argument` now checks private and non-public, non-inherited, non-extended class methods alongside module-level functions.
- `write-only-state` now catches fresh-owned write-only collections (`Array`, `Map`, `Set` — including `private`/`#private` class fields and exported module collections — while excluding `WeakMap`/`WeakSet`, caller-aliased collections, and mutator calls whose return value is used).
- `time-in-test` now detects project wait helpers (`new Promise(r => setTimeout(r, ms))` and `timers/promises` `setTimeout(ms)`) called with positive delays outside long `Promise.race` guards.
- `blocking-in-async` now catches `fs.fsyncSync`, `fs.fdatasyncSync`, `fs.openSync`, `fs.readSync`, `fs.writeSync`, `fs.cpSync`, and `fs.mkdtempSync`, and seeds reachability from `http`/`https`/`http2.createServer` request handlers and `setInterval` callbacks.
- `stringly-matched-error` now extracts error messages from non-first arguments of custom `Error` constructors (matching a `message`/`msg` parameter or non-string arg 0), follows 1-hop local `reject` wrappers inside `new Promise` executors, handles `??`/`||` error text fallbacks, `.match(/.../)`, and presence-compared `.indexOf(...)`.
- `semantic-clone` now ignores erased local variable type annotations and `satisfies` expressions during hashing and size counting, and matches identical cross-class methods accessing same-named, same-typed instance fields (`this.field`).

### Fixed

- `time-in-test` no longer lets `*.test.*`/`*.spec.*` files using conditional or chained test callees (such as `(isLinux ? test : test.skip)(...)` or `it.each(...)`) alongside `useFakeTimers()` trigger the repo-wide setup-file kill-switch.
- Passing a project object or config to a destructured `await import(...)` function, a non-public concrete class method, or a non-public class with an explicit constructor whose declared parameter has the exact same non-nullable type no longer marks the argument as read whole in `inert-config-field` and `write-only-state`.

## [0.4.4] - 2026-12-21

### Fixed

- `overwide-contract` (and `invariant-argument`) now skip overloaded functions, treat property reads on explicit index signatures (`{ [key: string]: T }`, such as `RegExpExecArray["groups"]`) as potentially `undefined` when `noUncheckedIndexedAccess` is off, and skip parameters reassigned to a potentially nullish value inside the function body.
- `pass-through` now compares TypeScript type predicates (`x is T`, `asserts x`) rather than only erased `boolean`/`void` return types, and `tsuka fix` no longer deletes `export`ed wrappers with zero static callers (such as dynamically loaded worker entry points).
- `blocking-in-async` no longer leaks transitive call edges from deferred synchronous callbacks inside `async` functions (such as `process.on("exit", () => cleanup())`), and treats `*.cli.*` files as CLI entry scripts alongside `cli.*`.
- `write-only-state` now recognizes structural reads through project-owned `.d.ts` interfaces and `declare class` declarations (without scanning external `lib.*.d.ts` or `node_modules/@types/*`), checks transitive subclass `override`/`declare` field redeclarations for reads, and withholds autofix on base fields overridden by a subclass.
- `unused-contract-member` now follows transitive sub-interface member narrowing/redeclarations and transitive super-interfaces in `implements` checks, skips `readonly` type-level phantom brand properties (`undefined`, `never`, `unique symbol`), and deduplicates overloaded interface methods without emitting partial-overload deletions.
- `module-cycle` now treats the namespace left-hand side of qualified type names (`Tasks.ITaskDefinition`) as type-only references instead of runtime edges.
- `single-impl-abstraction` now classifies namespace-qualified `implements ns.Foo` as implementations, preserves `extends` edges from declaration-merged `const` + `interface` declarations, and stays silent when a sole base class has two or more transitive concrete subclasses.
- `undistinguished-error` now descends into conditional expressions (`a ? b : c`) when checking whether a subclass constructor passes its own message text to `super(...)`.
- `fake-implementation` no longer matches negated phrases like `"not implement this"`, treats `protected` empty hooks on `abstract` classes and subclass-override notes without `TODO`/`FIXME`/`XXX` as intentional, and recognizes platform-scoped `"not implemented in web/browser/..."` comments.
- `time-in-test` now treats `*.perf.*` and `*.bench.*` files as support benchmarks, and tracks fake-timer wrapper helpers (such as `runWithFakedTimers` or `fakeTimersResource`) per caller instead of letting helper files silence unrelated tests.
- `stringly-matched-error` now resolves `const` string messages at `throw` sites and follows interface methods across up to 8 implementers (including inherited methods).

## [0.4.3] - 2026-12-21

### Fixed

- Sub-project `tsconfig.json` files inside a package subdirectory (such as `packages/vite/src/node/tsconfig.json`) now discover their enclosing `package.json` up to the repository boundary (ignoring workspace roots), resolve wildcard `exports` prefixes instead of marking the whole package public, and avoid falling back to all files when sibling or unmatched subpaths do not map into the sub-project. Packages declaring `"exports"` alongside `"bin"` or depending on `@modelcontextprotocol/sdk` / `@modelcontextprotocol/server` are no longer treated as CLI-only in `blocking-in-async`.
- `overwide-contract` and `invariant-argument` no longer report or autofix making a parameter required when an earlier `?` parameter stays optional (which caused TS1016), and clear autofixes on chained optional or defaulted parameters when an earlier optional parameter cannot be autofixed.
- `pass-through` now compares the explicit type annotation on `const fn: T = (...) => ...` declarations against the callee's signature, skips wrappers around mutable (`let`/`var`) function bindings, and catches wrappers whose static parameter default matches the callee's own default.
- `module-cycle` now treats Vitest type-test files (`*.test-d.*`, `*.spec-d.*`) as test files and treats computed property names inside type-only members (`{ [SYM]: T }`) as type-only references instead of runtime edges.
- `time-in-test` now treats `e2e.*` / `e2e-*` test files as E2E suites, scales the wide-margin `Date.now()` threshold when divided by `1000` (Unix seconds), and follows local `const` bindings for benign `Date.now()` fixtures and `Promise.race(...)` hang-guard timeouts.
- `undistinguished-error` now recognizes bracket `err['name']` checks, test object-matcher `name` assertions (`toMatchObject`, `objectContaining`, `toEqual`, `toStrictEqual`), constructor `const` strings assigned to `this.name`, and `Error` subclasses with index signatures or `Object.assign(this, ...)`.
- `blocking-in-async` now catches blocking calls inside anonymous `async` callbacks (such as MCP tool and IPC handlers), Promise combinators and synchronous iteration callbacks inside `async` functions (while still skipping event listeners such as `process.on("exit", ...)`), destructured `await import(...)` callees, and every reachable transitive blocking helper even when an `async` function also has a direct blocking call.
- `stringly-matched-error` now resolves `const` string and `RegExp` needles, supports plain regex alternations (`/a|b/i`), extracts `reject(new Error(...))` inside `new Promise` executors, follows destructured `await import(...)` callees, and tracks error-object helper functions called from `catch` blocks.
- `inert-config-field` no longer lets test-file whole-object reads or `keyof` uses hide unused config fields, seeds non-generic `load*Config`/`read*Config`/`parse*Config` functions, follows Zod container combinators (`z.array`, `z.record`, `z.optional`, `z.nullable`, `z.union`, `z.discriminatedUnion`, `z.tuple`, `z.intersection`) without marking nested schemas as whole-read, and recognizes structural production reads of config types and Zod schema outputs.
- `semantic-clone` now unifies copy-pasted functions referencing identical top-level primitive `const` literals and normalizes single-statement control-flow `{ ... }` blocks.
- `unused-contract-member` now uses type-fitted structural reads instead of untyped global property-name matching, and checks structural reads on implementing classes before suggesting or applying member removal.

## [0.4.2] - 2026-12-19

### Fixed

- `undistinguished-error` no longer reports an error subclass whose constructor passes text of its own to `super(...)`, as in `super(cause, "Check the network.")`, if it is thrown from more than one place or extends an abstract project error. Throwing the base error would repeat that text at every `throw`, or is impossible when the base is abstract. A subclass with fixed text that is thrown from one place is still reported.
- `write-only-state` no longer lets a read of the same name on an unrelated type hide a field. A read by name through an interface or object type now counts only when the class's instances fit that type, and a read through the class's own constructor parameter (`this.path = details.path`) never counts. Reads through `any`, a type parameter, or code outside `tsconfig.json` still count for every field of that name.
- `write-only-state` now reports constructor parameter properties (`constructor(readonly hint: string)`) that nothing reads, and suggests making them plain parameters.
- `write-only-state` treats a class instance cast with `as` to another type, as in `new Http2Request() as unknown as ClientRequest`, as read whole, and no longer reports its fields.
- `write-only-state` no longer treats passing a class itself to external code, as in `expect(run).toThrow(RciError)`, as reading every field of its instances.
- A class or interface that outside code receives through an entry point's exports, such as the type an exported function returns or an exported interface's property holds, now counts as public like a named export. Its members are no longer reported as if only the project used them. Parameter types do not count, since outside code passes those in.
- `speculative-generic` now checks type parameters of class methods, and treats a defaulted `T = unknown` that no use sets as `unknown` in every use instead of skipping it.

## [0.4.1] - 2026-12-18

### Changed

- `tsuka fix` uses much less memory: it frees each compiler program when it is done with it, so memory no longer grows with every analysis. `tsuka check` also has a slightly lower peak.
- When files outside `tsconfig.json` import the project, `tsuka check` and `tsuka fix` are slower. tsuka reads these files in extra compiler programs, a few hundred files at a time, which keeps the peak memory down.
- `tsrs` lazy `.d.ts` parsing is off, because the memory it took was never given back. tsuka now uses 4 checkers on every machine, so memory does not grow with the core count.

### Fixed

- Files below the project root that `tsconfig.json` leaves out but that import its files, such as tests in an excluded `tests/` directory or scripts, now count as callers. `overwide-contract`, `invariant-argument` and `unused-contract-member` no longer report a parameter or member that such a file uses, and `tsuka fix` rejects edits that break their type checking. Nothing in these files is reported or edited.
- A module loaded with an untyped `require("./module")` or `jest.requireActual("./module")` no longer gets `overwide-contract`, `invariant-argument`, or `speculative-generic` findings on its exports, because calls through the untyped value cannot be counted.
- `overwide-contract` now lists truth tests on object parameters (`!x`, `!!x`, `x && y`, `x ? a : b`, `if (!x)`) among the checks that become dead, and `tsuka fix` removes them. When a listed check has no safe mechanical edit, such as `if (x) { ... }`, or the parameter is reassigned, `tsuka fix` leaves the parameter unchanged instead of leaving a dead check behind.

## [0.4.0] - 2026-12-18

### Changed

- `exclude_paths` entries that name a directory (`src/legacy` or `src/legacy/`) now exclude everything below it, as tsconfig `exclude` does. Globs whose last segment has a wildcard behave as before.
- An empty `only` list (`--only ""`, `only = []`) is now an error (exit 2). Before, tsuka ran no rules and reported success.
- `tsuka fix` refuses to edit files git does not track unless `--allow-dirty` is passed, and writes nothing if a file it is about to edit changed on disk during the run.
- `blocking-in-async` and `semantic-clone` name class methods `Class.method` in keys and messages, so two methods with the same name in one file get separate fingerprints. Baselined method findings of these two rules show up again until you rewrite the baseline.
- `stringly-matched-error` keys now include the function that checks the message and qualify method producers as `Class.method`. Two checks of the same text in one file used to share a fingerprint. Baselined findings of this rule show up again until you rewrite the baseline.
- Members declared with quoted or numeric names (`'foo': string`, `"clear"(): void`) are keyed and named without quotes, so they match reads of `foo` in `unused-contract-member`, `write-only-state` and `undistinguished-error`.
- Findings that tie on location, rule and message are ordered by key.
- `tsuka fix` reports a fix as left unchanged when another fix deletes only some of its lines. Before, such a fix could end up half applied.
- A project without `tsconfig.json` and without TypeScript files now fails with an error that says so, instead of one about `tsconfig.json`.

### Fixed

- `tsuka --help` and `--version` no longer panic on `BrokenPipe`, and CLI parsing accepts non-UTF-8 OS path arguments and `--` end-of-options.
- `tsuka fix` now refuses untracked subdirectories inside a git repository unless `--allow-dirty` is passed, and reports accurate modified-file counts when subsumed edits are dropped.
- Fixed edge cases in `exclude_paths` glob matching (UTF-8 `?` and linear-time `*`/`**`), `baseline` v2 version-mismatch diagnostics, `module-cycle` UTF-8 leading-slash paths, hoisted aliased imports, constructors/accessors inside `async` functions, generic `.parse<Config>()` calls, and scanner-based stub comment extraction.
- `tsuka fix` and repeated in-process analyses now release `tsrs` compiler programs and per-run caches instead of retaining them for the process lifetime.
- Projects at a Windows drive root (`C:\`) no longer fail with "no source files".
- `inert-config-field` no longer reports config fields read through a rest element (`const { a, ...rest } = config`), and no longer takes names like `customLoader` for TOML/YAML loaders.
- `semantic-clone` no longer reports JSX components that differ only in their text.
- `blocking-in-async` follows the implementation of an overloaded async method, and no longer treats instance field initializers inside an async function as async code.
- `time-in-test` recognizes `setTimeout` from `node:timers/promises` wherever that module is declared.
- A `jest` config line ending in a backslash inside a string no longer hides `timers: 'fake'` on that line.
- Suppressions, text snippets and `tsuka fix` count lines as TypeScript does, where CR, U+2028 and U+2029 also end a line. Files with these characters no longer get misplaced suppressions, wrong snippets or edits on the wrong line. A comment such as `// tsuka-ignored …` is no longer read as a suppression.
- Text snippets skip a UTF-8 BOM, tolerate invalid UTF-8 and print control and bidi characters as `�`.
- SARIF `artifactLocation.uri` is percent-encoded, so paths with spaces, `#`, `%` or non-ASCII characters are valid URIs.
- `tsuka fix` no longer drops a deletion that starts where a smaller edit starts, no longer deletes code that sits before a block comment above the declaration it removes, and normalizes CRLF in replacement text.
- tsuka no longer panics (exit 101) when it writes an error message to a closed stderr pipe.
- `tsuka fix` and `--write-baseline` write files atomically, through a temporary file renamed over the target. Symlinks and permissions are kept.
- `tsuka fix` keeps each line's own ending (LF, CRLF or lone CR) instead of rewriting a mixed file to all CRLF or all LF.
- `tsuka fix` no longer stops on a non-UTF-8 file that has a TypeScript error but gets no edit.
- `invariant-argument` treats `= { }` and `= {}` the same, so a spaced empty default is no longer reported as never used and still marks a DI bag.
- `fake-implementation` no longer misses stubs whose parameters are all destructured.
- `blocking-in-async` and `time-in-test` catch lib functions that another module re-exports under a different name.
- `/* tsuka-ignore[…]: … */ code();` silences its own line, and a directive above a multi-line decorator covers the declaration below it. Misspelled forms such as `tsuka-ignore-files[…]` get a note again.
- A malformed `package.json` in a nested package no longer aborts the analysis; a malformed root `package.json` is still an error.
- On case-insensitive file systems, files imported through a differently cased path to the project are analyzed as project files.
- SARIF uses `file://` URIs for files outside the project root.
- `--baseline=<path>` and other `--flag=<value>` forms accept non-UTF-8 paths on Unix.

## [0.3.2] - 2026-12-17

### Changed

- Moved the npm packages from `@onemorelint/tsuka` to `@pfaulabs/tsuka` (`npx @pfaulabs/tsuka check`).

### Fixed

- `tsuka check` no longer fails on a project without `tsconfig.json`: it falls back to an in-memory strict bundler config that includes `**/*.{ts,tsx,mts,cts}` and excludes `node_modules`, `dist`, and `build`. Entry points still come from `package.json`.
- Errors from reading `tsconfig.json`, and type errors, now include the compiler's reason text instead of an empty message.
- `tsuka check --help` and `tsuka fix --help` print usage and exit 0.

## [0.3.1] - 2026-12-16

### Added

- Nix flake (`flake.nix` via `flake-parts` and `oxalica/rust-overlay`) exposing `packages.default`, `apps.default`, `devShells.default`, `overlays.default`, and offline `checks.smoke`, backed by the `pfaulabs.cachix.org` binary cache (`nix run github:PfauLabs/tsuka -- check .`).

### Changed

- Faster `tsuka check` and `tsuka fix` runs with identical output: enables `tsrs` fast mode, lazy `.d.ts` parsing, and `skipLibCheck`, prunes redundant semantic extraction work on non-production files and public API surfaces, evaluates active rules in parallel, and reuses the verification analysis pass in `tsuka fix` instead of re-analyzing the project a third time.

## [0.3.0] - 2026-12-15

### Added

- `tsuka fix` subcommand for deterministic mechanical fixes, with `--dry-run`, `--allow-dirty`, and the same rule-selection and `--baseline` flags as `tsuka check`:
  - `overwide-contract`: removes `?` and strips `null`/`undefined` from explicit parameter and return type unions, and cleans up dead null checks on un-reassigned parameters (`?.`, `??`, `!`, and `if (x == null) ...` guards without `else`).
  - `write-only-state`: deletes write-only class fields (other than constructor parameter properties) and single-declarator exported `let`/`var` variables together with their pure write statements.
  - `unused-contract-member`: removes unused interface members (and unreferenced implementations on classes), and removes unused interfaces referenced only in `implements` clauses along with their `implements` entries, named imports, and emptied files.
  - `invariant-argument`: removes overridden parameter defaults when the parameter carries an explicit type annotation.
  - `pass-through`: replaces public wrappers with direct re-exports (`export { target as name };`) and inlines/deletes internal wrappers whose references stay in the same file.
  - Unused suppressions: removes `tsuka-ignore` and `tsuka-ignore-file` comments that silence nothing when every rule they name ran.
  - Verifies candidate edits in memory with `tsrs` type-checking, bisecting out any fix that introduces a new TypeScript error while preserving CRLF line endings and UTF-8 BOMs on disk.
- `fixable` boolean field on every finding in `--format json` output, and a summary hint line in `tsuka check` text output showing how many findings and unused suppressions `tsuka fix` can handle by itself.
- Five new whole-program rules in the `experimental` profile:
  - `pass-through-layer`: reports concrete, undecorated classes where at least 70% of public instance methods (`>= 3`) forward every argument unchanged to a single internal dependency field.
  - `fake-implementation`: reports reachable production functions and methods whose entire body is empty or returns a trivial constant under a placeholder comment (`TODO`, `FIXME`, `placeholder`, `in a real implementation`, etc.).
  - `inert-config-field`: reports fields on loaded internal configuration types (interfaces, object type aliases, classes, and `z.object(...)` schemas, plus nested config types) that no production code reads directly, via destructuring, via bracket access, or whole.
  - `stringly-matched-error`: reports production `catch` / `.catch(...)` branches that distinguish project-thrown errors by matching `err.message` text (`.includes`, `.startsWith`, `.endsWith`, `===`, `/regex/.test`) when a reachable project `throw` (up to 6 hops) produces matching text.
  - `blocking-in-async`: reports `async` functions calling blocking Node.js/runtime APIs (`fs.readFileSync`, `child_process.execSync`, `crypto.pbkdf2Sync`, `zlib.*Sync`, `Atomics.wait`, etc.) directly, and groups transitive calls through synchronous helpers across files (up to 4 hops) by the blocking leaf helper.

## [0.2.0] - 2026-12-13

### Added

- Inline suppressions with a required reason: `// tsuka-ignore[<rule>]: <reason>` silences the finding on the next line of code (or on its own line after code), and `// tsuka-ignore-file[<rule>]: <reason>` silences the rule in the whole file. A comment without a reason or with an unknown rule is ignored with a note, and so is one that no longer silences anything.
- `--baseline <file>` hides the findings recorded by `--write-baseline <file>`. Findings are matched by a fingerprint of the rule and the declaration, not by line, so edits elsewhere in a file keep them baselined.
- Rule profiles: `--profile slop|architecture|experimental|all` and `--only <rule>,...`. Every rule still runs by default.
- `tsuka.toml` in the project directory sets `profile`, `only`, `ignore`, `exclude_paths` and `[rules.<rule>] enabled`. Unknown keys, profiles and rules are errors.
- `--format sarif` writes SARIF 2.1.0 for GitHub code scanning, with stable fingerprints.
- A documentation page for every rule under `docs/rules/`, linked from JSON and SARIF output.

### Changed

- `--format json` prints a versioned object instead of a bare array: `schema_version`, `tool`, `count`, `suppressed`, `baselined`, `findings` and `notes`. Each finding adds `severity`, `profile`, `category`, `fingerprint`, `suppress` (the comment that silences it) and `docs_url`, and its position moves from `at` to `location`, which now includes `end_line` and `end_column`.
- Rules outside the `slop` profile report as `warning[<rule>]` in the text output. Any finding still exits with `1`.
- The text output ends with a summary line when there are no findings too, with the suppressed and baselined counts.

## [0.1.2] - 2026-12-13

### Fixed

- Windows path matching: normalize `canonicalize()` paths (stripping `\\?\` / `\\?\UNC\` verbatim prefixes and backslashes) and handle `/` roots so `tsuka` finds project sources on Windows.
- Prevent potential stack overflow in nullish-expression tracing (`hidden_nullish`) on self- or mutually-referential local initializers.
- Prevent panics on non-identifier `new` targets (e.g. `export const x = new ns.Client()`), computed `Error` properties (`[Symbol.toStringTag]`), error-recovered zero-length AST spans in `source_text`, and empty `CaseClause` expressions.
- `overwide-contract`: `left ?? right` and `left || right` no longer treat a nullish `left` as making the whole expression nullish when `right` is non-nullish.
- `semantic-clone`: hash prefix/postfix unary operators (`!x` vs `-x`) and delimit child lists (`f(g(a), b)` vs `f(g(a, b))`) so distinct expressions do not collide.
- `pass-through`: stop forwarding chains at public exports and value-used `new` factories rather than suggesting their removal, and ignore mutual forwarding cycles.
- `unused-contract-member`: inspect single-implementation dependency-inversion ports (which `single-impl-abstraction` intentionally keeps) and avoid double-counting getter/setter pairs or method overloads on a single class.
- `speculative-generic`: match generic arrow/function-expression declarations (`const id = <T>(x: T) => x`) and namespace-qualified generic references (`ns.Box<T>`, `extends ns.Base<T>`).
- Resolve overloaded function calls to the implementation declaration rather than the first overload signature.
- `pass-through`: typed specializations of generic functions, such as `useAppDispatch = () => useDispatch<AppDispatch>()` or a `useAppSelector` that pins the state type, are no longer reported as hollow wrappers.
- Functions, classes and variables inside a namespace that an entry point exports now count as public API, so closed-world rules leave them alone.
- `write-only-state`, `unused-contract-member`, `undistinguished-error`: objects handed to code outside the project inside an array, tuple, `Map`, `Set`, promise or union (`res.json(users)` with `users: UserDto[]`) now count as read in full.
- A project that sits inside a `node_modules` directory is no longer rejected as having no source files.
- `tsuka check | head` and other readers that close the pipe early no longer make `tsuka` panic.
- Deeply nested code, such as a generated string built from thousands of `+` terms, no longer crashes `tsuka` with a stack overflow: analysis runs on a thread with the 512 MiB stack that `tsrs` expects.

## [0.1.1] - 2026-12-12

### Fixed

- `field-leak`: writes to a value typed via a mapped type (`{ [K in keyof typeof shape]: ... }`, `z.infer`, `Partial<T>`) or `typeof obj` are no longer reported as mutations of the exported `const` object or class they were derived from.
- `write-only-state`: writes through mapped-type receivers (`Partial<C>`) are no longer counted as writes to the underlying class field.

### Changed

- Keep symbol tables in release binaries (removed `strip = true`) so crash backtraces stay readable.

## [0.1.0] - 2026-12-12

### Added

- Whole-program semantic linter for TypeScript built in Rust on top of `tsrs` (TypeScript 7), with byte-identical deterministic output across single- and multi-threaded runs.
- 12 corpus-validated rules targeting structural and AI-generated slop:
  - Hollow layers: `pass-through`, `single-impl-abstraction`.
  - Overwide interfaces: `invariant-argument`, `overwide-contract`, `speculative-generic`, `unused-contract-member`, `undistinguished-error`.
  - Duplication: `semantic-clone`.
  - State and layers: `field-leak`, `write-only-state`, `module-cycle`.
  - Tests: `time-in-test`.
- Pretty terminal reporter (`--format text`, `--color auto|always|never`, `NO_COLOR`-aware) showing source snippets, caret underlines, `= evidence:`, `= fix:`, and `= legit if:` escape hatches, alongside machine-readable `--format json`.
- Closed-world public-API awareness reading `package.json` entry points (`exports`, `main`, `module`, `types`, `typings`) across single packages and monorepo workspaces.
- Prebuilt native binaries via `@onemorelint/tsuka` on npm (`npx @onemorelint/tsuka check`) and GitHub Releases for macOS (arm64, x64), Linux (x64, arm64 glibc), and Windows (x64).

[unreleased]: https://github.com/OneMoreLint/tsuka/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/OneMoreLint/tsuka/compare/v0.6.2...v0.7.0
[0.6.2]: https://github.com/OneMoreLint/tsuka/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/OneMoreLint/tsuka/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/OneMoreLint/tsuka/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/OneMoreLint/tsuka/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/OneMoreLint/tsuka/compare/v0.4.4...v0.5.0
[0.4.4]: https://github.com/OneMoreLint/tsuka/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/OneMoreLint/tsuka/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/OneMoreLint/tsuka/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/OneMoreLint/tsuka/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/OneMoreLint/tsuka/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/OneMoreLint/tsuka/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/OneMoreLint/tsuka/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/OneMoreLint/tsuka/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/OneMoreLint/tsuka/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/OneMoreLint/tsuka/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/OneMoreLint/tsuka/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/OneMoreLint/tsuka/releases/tag/v0.1.0
