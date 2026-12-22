import { EventEmitter } from "node:events";
import { Transform } from "node:stream";
import { Emitter, type Event } from "./emitter.js";

export class PairedService {
  private readonly _onDidTick = new Emitter<number>();
  readonly onDidTick: Event<number> = this._onDidTick.event;

  private readonly _onDidLabel = new Emitter<string>();
  readonly onDidLabel: Event<string> = this._onDidLabel.event;

  tick(n: number, label: string): void {
    this._onDidTick.fire(n);
    this._onDidLabel.fire(label);
  }

  dispose(): void {
    this._onDidTick.dispose();
    this._onDidLabel.dispose();
  }
}

export class PairedBus extends EventEmitter {
  send(msg: string): void {
    this.emit("ready", msg);
  }
}

export class PacketTransform extends Transform {
  override _transform(chunk: unknown, _encoding: string, callback: () => void): void {
    this.emit("packet", chunk);
    callback();
  }
}

export class DynamicBus extends EventEmitter {
  dispatch(name: string, payload: unknown): void {
    this.emit(name, payload);
  }
}

export function runAll(n: number, label: string, name: string): void {
  const svc = new PairedService();
  svc.onDidTick((v) => console.log(v));
  svc.onDidLabel((v) => console.log(v));
  svc.tick(n, label);
  svc.dispose();

  const bus = new PairedBus();
  bus.on("ready", (v) => console.log(v));
  bus.on("error", (err) => console.error(err));
  bus.send(label);

  const tr = new PacketTransform();
  tr.on("data", (d) => console.log(d));
  tr._transform(label, "utf8", () => {});

  const dyn = new DynamicBus();
  dyn.on("fixed", (v) => console.log(v));
  dyn.dispatch(name, label);
}
