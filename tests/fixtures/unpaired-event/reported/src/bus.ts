import { EventEmitter } from "node:events";

export class JobBus extends EventEmitter {
  notify(id: string): void {
    this.emit("started", id);
    this.emit("orphan", id);
  }
}

export function runBus(id: string): void {
  const bus = new JobBus();
  bus.on("started", (value) => console.log(value));
  bus.on("ghost", (value) => console.log(value));
  bus.notify(id);
}
