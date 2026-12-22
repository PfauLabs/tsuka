import { formatId } from "./format.js";

export function render(first: string, second: string): string {
  const a = formatId(first);
  const b = formatId(second);
  return `${a}:${b}`;
}
