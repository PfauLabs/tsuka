import { Emitter, type Event } from "./emitter.js";

export class WorkerPool {
  private readonly _onDidStart = new Emitter<number>();
  readonly onDidStart: Event<number> = this._onDidStart.event;

  private readonly _onDidStall = new Emitter<string>();
  readonly onDidStall: Event<string> = this._onDidStall.event;

  private readonly _onDidDrain = new Emitter<number>();
  readonly onDidDrain: Event<number> = this._onDidDrain.event;

  start(id: number): void {
    this._onDidStart.fire(id);
  }

  stall(reason: string): void {
    this._onDidStall.fire(reason);
  }

  dispose(): void {
    this._onDidStart.dispose();
    this._onDidStall.dispose();
    this._onDidDrain.dispose();
  }
}

export function runPool(id: number, reason: string): void {
  const pool = new WorkerPool();
  pool.onDidStart((started) => console.log(started));
  pool.onDidDrain((count) => console.log(count));
  pool.start(id);
  pool.stall(reason);
  pool.dispose();
}
