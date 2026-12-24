export function minutes(text: string): number | undefined {
  const match = text.trim().toLowerCase().match(/^(\d+)\s*m$/);
  if (!match) {
    return undefined;
  }
  const amount = Number.parseInt(match[1], 10);
  return Number.isFinite(amount) && amount > 0 ? amount * 60 : undefined;
}

export function hours(value: string): number | undefined {
  const found = value.trim().toLowerCase().match(/^(\d+)\s*h$/);
  if (!found) {
    return undefined;
  }
  const count = Number.parseInt(found[1], 10);
  return Number.isFinite(count) && count > 0 ? count * 3600 : undefined;
}
