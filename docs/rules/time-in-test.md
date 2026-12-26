# time-in-test

**Profile:** slop · **Severity:** error · **Category:** Tests · **Worth fixing:** 74% (46 of 62 verdicts on 31 findings)

Catches unit tests that sleep for a fixed time and then check what has happened. A sleep that is too short fails on a slow machine, and one that is long enough makes every run wait.

```text
error[time-in-test]: test/clock.test.ts sleeps for a fixed time before it checks what happened
  --> test/clock.test.ts:9:34
   |
 9 |   await new Promise((resolve) => setTimeout(resolve, 50));
   |                                  ^^^^^^^^^^^^^^^^^^^^^^^
   = evidence: `setTimeout` at test/clock.test.ts:9:34, each with a check right after it
   = evidence: neither this file, a setup file nor the test runner configuration turns on fake timers
   = fix: wait for the effect itself, as `await vi.waitFor(() => expect(...))` or `await screen.findByText(...)` do, or turn on fake timers and advance them; remove the sleep if the effect is there without it
   = legit if: the test measures real time on purpose, such as a timeout of real I/O
```

The sleep may be `new Promise((resolve) => setTimeout(resolve, ms))`, `setTimeout(ms)` of `timers/promises`, one of these in `act(...)`, a helper of the project that ends with one, or a loop that only counts.

The check has to show that something has changed: a mock was called, a flag that starts as `false` is `true`, a counter has grown, or a value has a string that the file does not have before the sleep. A sleep of 100 ms or more right before `await waitFor(...)` is reported too, as `waitFor` waits by itself.

## When it stays silent

- Checks that nothing has happened (`not.toHaveBeenCalled()`, `toBe(false)`, `toEqual([])`), or that something has happened just once. There is no event to wait for.
- Values that may be the ones from before the sleep, and sleeps after a `waitFor` for the same effect.
- Sleeps of up to 20 ms, polling loops, and sleeps in mocks and in the callback of `waitFor`.
- Fake timers in the test file, in a helper that it calls, in a setup file or in the Jest configuration.
- Integration tests: `*.integration.test.*`, `*.servertest.*`, a directory named `integration`, or an import of testcontainers in the test or in a file it uses. Fake timers do not move a real database.
- Skipped tests, helper files without `it` or `test`, performance files (`*.perf.*`, `*.bench.*`), E2E suites (`*.e2e.*`, `e2e.test.*`), generated, vendored, and support files. See [`tests/fixtures/time-in-test/variants/`](../../tests/fixtures/time-in-test/variants/).

Uses of `Date.now()` in tests are not reported. Nearly all of the ones we looked at were test data, or had enough room.

## Suppressing

```ts
// tsuka-ignore[time-in-test]: measures real socket connect timeout against a local listener
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[time-in-test]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
