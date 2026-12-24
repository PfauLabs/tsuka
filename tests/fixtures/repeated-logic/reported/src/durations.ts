export function minutes(text: string): number | undefined {
  const match = text.trim().toLowerCase().match(/^(\d+)\s*m$/);
  if (!match) {
    return undefined;
  }
  const amount = Number.parseInt(match[1], 10);
  return Number.isFinite(amount) && amount > 0 ? amount * 60 : undefined;
}
