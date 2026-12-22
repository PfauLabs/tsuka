import { formatId } from "./format.js";

export function render(first: string, count: number): string {
  const a = formatId(first);
  const b = formatId(count);
  return `${a}:${b}`;
}
