export function formatId(input: string | number): string {
  return typeof input === "number" ? `#${input}` : input.trim();
}
