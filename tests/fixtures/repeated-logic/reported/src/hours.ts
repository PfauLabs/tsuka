export function hours(value: string): number | undefined {
  const found = value.trim().toLowerCase().match(/^(\d+)\s*h$/);
  if (!found) {
    return undefined;
  }
  const count = Number.parseInt(found[1], 10);
  return Number.isFinite(count) && count > 0 ? count * 3600 : undefined;
}
