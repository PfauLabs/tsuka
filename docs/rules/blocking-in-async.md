# blocking-in-async

**Profile:** experimental · **Severity:** warning · **Category:** Async safety

Catches `async` functions, methods, and callbacks (such as MCP tool or IPC handlers, Promise combinators, and synchronous array callbacks inside `async` code) — plus `http`/`https`/`http2.createServer` handlers and `setInterval` callbacks — that call blocking Node.js or runtime APIs (`fs.readFileSync`, `fs.writeFileSync`, `fs.openSync`, `fs.fsyncSync`, `fs.cpSync`, `fs.mkdtempSync`, `child_process.execSync`, `crypto.pbkdf2Sync`, `zlib.*Sync`, `Atomics.wait`), directly or through synchronous helpers across files (up to 4 hops, including destructured `await import(...)`). Transitive findings are grouped on the blocking sync helper so one leaf does not spam every async caller.

```text
warning[blocking-in-async]: sync `loadTemplate` blocks the event loop via `fs.readFileSync` when called from async code
  --> src/templates.ts:3:17
   |
 3 | export function loadTemplate(name: string): string {
   |                 ^^^^^^^^^^^^
   = evidence: reached from async callers: `handleRequest`
   = evidence: call chain: handleRequest → loadTemplate
   = evidence: src/templates.ts:4:10: `fs.readFileSync`
   = fix: make `loadTemplate` async and use the async equivalents (`fs.readFileSync` → `fs/promises.readFile`)
   = legit if: this runs once during startup or in a short-lived CLI script where blocking the event loop is fine
```

## When it stays silent

- Async equivalents (`fs/promises.*`, `spawn`, `Atomics.waitAsync`) and cheap metadata checks like `fs.existsSync`.
- Synchronous functions never called from an `async` function, and project-defined `*Sync` functions not declared in `.d.ts` runtime libs.
- CLI-only packages (`package.json` with `"bin"`, no `"exports"`, and no server or MCP framework dependency such as `@modelcontextprotocol/sdk`), `cli.*` / `*.cli.*` files, `scripts/`/`bin/`/`cli/`/`*.config.*` paths, event listeners (`process.on("exit", ...)`), and `worker_threads` files.
- Generated, vendored, test, and support files. See [`tests/fixtures/blocking-in-async/variants/`](../../tests/fixtures/blocking-in-async/variants/).

## Suppressing

```ts
// tsuka-ignore[blocking-in-async]: runs once during server startup before accepting requests
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[blocking-in-async]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
