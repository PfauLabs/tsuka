export type Event<T> = (listener: (value: T) => void, thisArg?: unknown) => void;

export class Emitter<T> {
  private readonly listeners: Array<{ fn: (value: T) => void; thisArg: unknown }> = [];

  readonly event: Event<T> = (listener, thisArg) => {
    this.listeners.push({ fn: listener, thisArg });
  };

  fire(value: T): void {
    for (const entry of this.listeners) {
      entry.fn.call(entry.thisArg, value);
    }
  }

  dispose(): void {
    this.listeners.length = 0;
  }
}
