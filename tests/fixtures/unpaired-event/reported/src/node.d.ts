declare module "node:events" {
  export class EventEmitter {
    on(event: string, listener: (...args: unknown[]) => void): this;
    once(event: string, listener: (...args: unknown[]) => void): this;
    emit(event: string, ...args: unknown[]): boolean;
    eventNames(): string[];
  }
  export function once(emitter: EventEmitter, event: string): Promise<unknown[]>;
}

declare module "node:stream" {
  import { EventEmitter } from "node:events";
  export class Transform extends EventEmitter {
    _transform(chunk: unknown, encoding: string, callback: () => void): void;
  }
}
