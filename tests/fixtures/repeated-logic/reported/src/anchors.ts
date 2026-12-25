import { log } from "./lib.js";

export function watch(sizes: number[], read: () => number): (sizes: number[]) => void {
  const height = sizes.length * 10;
  const lowest = sizes.filter((size) => size > height / 4).map((size) => Math.max(size, height)).length;
  const highest = sizes.filter((size) => size < height * 4).map((size) => Math.min(size, height)).length;
  log("range", lowest + highest);
  function update(sizes: number[]): void {
    const height = read();
    const lowest = sizes.filter((size) => size > height / 4).map((size) => Math.max(size, height)).length;
    const highest = sizes.filter((size) => size < height * 4).map((size) => Math.min(size, height)).length;
    log("range", lowest + highest);
  }
  return update;
}
