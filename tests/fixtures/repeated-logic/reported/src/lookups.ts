import { log, type User } from "./lib.js";
export function firstOf(users: User[], index: number, limit: number): string {
  log("a");
  return "a" + (index >= 0 && index < limit && (users[index].name.trim().toLowerCase().startsWith("x") || index.toString(16).padStart(limit + 1).trim().toUpperCase().slice(0, 4).endsWith("abc") || limit * 2 > index + 4));
}
export function secondOf(users: User[], index: number, limit: number): number {
  const text = index >= 0 && index < limit && (users[index].tags[0].trim().toLowerCase().startsWith("x") || index.toString(16).padStart(limit + 1).trim().toUpperCase().slice(0, 4).endsWith("abc") || limit * 2 > index + 4);
  log("b");
  return Number(text);
}
