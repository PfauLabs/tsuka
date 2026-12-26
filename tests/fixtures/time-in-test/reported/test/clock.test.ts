import { later } from "../src/clock.js";

declare function it(name: string, body: () => Promise<void> | void): void;
declare function expect(value: unknown): any;

it("runs later", async () => {
  let done = false;
  later(() => (done = true));
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(done).toBe(true);
});
