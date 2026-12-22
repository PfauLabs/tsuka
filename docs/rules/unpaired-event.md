# unpaired-event

**Profile:** experimental · **Severity:** warning · **Category:** State & layers

Catches internal events that are fired in production with no subscribers anywhere in the program (tests included), or subscribed to in production with no site anywhere firing them. Supports both typed `Emitter<T>` event-property pairs (`private _onDidFoo = new Emitter<T>(); readonly onDidFoo = this._onDidFoo.event`) and strict string-keyed internal `EventEmitter` (`.on`/`.emit`) buses.

```text
warning[unpaired-event]: event `WorkerPool.onDidStall` is fired but nothing subscribes to it
  --> src/pool.ts:5:12
   |
 5 |   readonly onDidStall = this._onDidStall.event;
   |            ^^^^^^^^^^
   = evidence: fired at src/pool.ts:12:5
   = evidence: no code, tests included, subscribes to `WorkerPool.onDidStall`; `WorkerPool` is not reachable from an entry point
   = fix: remove `WorkerPool.onDidStall` and its backing emitter `_onDidStall`, or wire a subscriber to it
   = legit if: external consumers subscribe to `WorkerPool.onDidStall`, then export `WorkerPool` from an entry point; or subscribers attach dynamically
```

## When it stays silent

- Typed `Emitter<T>` events whose backing emitter escapes the class (e.g. forwarded via `Event.forward` or passed to a helper), whose `.event` is read directly, whose `.fire` is passed as a callback (`other.on(this._onDid.fire, this._onDid)`), or that are inherited from a base class or implemented interface (`override` / interface contracts), decorated, or `@deprecated`.
- Events subscribed to or fired in subclasses, tests, support files, or structurally through a fitting interface/type.
- String-keyed `EventEmitter` hierarchies that extend a non-emitter external class (such as `Transform`, `Readable`, `WebSocket`, or `EventTarget`), have no in-process emit or listener at all, or use Node built-in events (`error`, `newListener`, `removeListener`). Dynamic emits (`emit(name)`, `.emit.bind(...)`) suppress listened-but-never-emitted findings without hiding dead static emits; dynamic listens (`on(name, ...)`) suppress emitted-but-never-listened findings; `eventNames()` suppresses both directions. Ternaries and finite string-literal unions resolve to their static event names.
- Entry-point exports, public inputs, production whole-read objects, generated, vendored, and support files. See [`tests/fixtures/unpaired-event/variants/`](../../tests/fixtures/unpaired-event/variants/).

## Suppressing

```ts
// tsuka-ignore[unpaired-event]: plugins subscribe through the dynamic extension registry
```

Applies to the next code line (or inline after code); use `// tsuka-ignore-file[unpaired-event]: <reason>` for the whole file. Stale suppressions are noted and removed by `tsuka fix`.
