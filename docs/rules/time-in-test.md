# time-in-test

**Profile:** experimental · **Severity:** warning · **Category:** Tests · **Worth fixing:** 37% (11/30)

Catches unit tests that read the real clock (`Date.now()`, `process.hrtime()`) or sleep with `setTimeout` / `setInterval` or project wait helpers (`new Promise(r => setTimeout(r, ms))`, `timers/promises` `setTimeout`) with delay > 0 without fake timers.

```text
warning[time-in-test]: test/clock.test.ts uses the real clock: `Date.now`, `setTimeout`
  --> test/clock.test.ts:6:18
   |
 6 |   const before = Date.now();
   |                  ^^^^^^^^^^
   = evidence: calls at test/clock.test.ts:6:18, test/clock.test.ts:7:34
   = evidence: neither this file, a setup file nor the test runner configuration turns on fake timers
   = fix: turn on fake timers (`vi.useFakeTimers()`, `jest.useFakeTimers()`) and set the time the test needs; instead of a fixed delay, wait for the event itself
   = legit if: the test measures real time on purpose, such as a benchmark or a timeout of real I/O
```

## When it stays silent

- Fake timers enabled in the test file, via a called fake-timer helper (such as `runWithFakedTimers`), in a setup file, or in Jest config, and `spyOn(Date, "now")` / `setSystemTime`.
- Zero-delay yields, hang timeout guards (`abort`/`kill`/`reject`/`throw` or `Promise.race`, including a local `const` timeout promise), and project functions that happen to share a timer name.
- Fixture dates (`new Date(Date.now() ± ...)`), object-literal timestamp fields (`{ ts: Date.now() }` and shorthand `{ ts }`), unique string IDs, and wide offsets (`>= 10_000` ms, or `>= 10` s after `/ 1000`), in milliseconds or microseconds, including through local `const` bindings.
- Steps of a loop that ends when its condition holds (`while (!ready()) await sleep(5)`), and helpers whose delay is `0` by default.
- Integration tests: `*.integration.test.*`, `*.servertest.*`, a directory named `integration`, or an import of testcontainers in the test or in a file it uses. Fake timers do not move a real database.
- Helper files without `it`/`test`, performance/benchmark files (`*.perf.*`, `*.bench.*`), E2E suites (`*.e2e.*`, `e2e.test.*`), generated, vendored, and support files. See [`tests/fixtures/time-in-test/variants/`](../../tests/fixtures/time-in-test/variants/).

## Suppressing

```ts
// tsuka-ignore[time-in-test]: measures real socket connect timeout against a local listener
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[time-in-test]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
