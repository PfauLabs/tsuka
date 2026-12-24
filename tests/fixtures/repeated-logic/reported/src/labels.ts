import { log, type User } from "./lib.js";

export function printUser(user: User): string {
  log("print", user.id);
  const label = user.name.trim().toLowerCase();
  log("tag", 12);
  if (label.length > 12) {
    return `${label.slice(0, 12)}...`;
  }
  return label;
}
