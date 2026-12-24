import { log, send, type User } from "./lib.js";

export async function mailReport(users: User[], title: string): Promise<void> {
  log("mail", title);
  const lines: string[] = [];
  for (const user of users) {
    if (user.tags.length > 0) {
      lines.push(`${user.name}: ${user.tags.join(", ")}`);
    } else {
      log("no tags", user.id);
    }
  }
  lines.sort((a, b) => a.length - b.length || a.localeCompare(b));
  await send(title + lines.join("\n"));
}

export function countReport(users: User[]): number {
  const rows: string[] = [];
  for (const user of users) {
    if (user.tags.length > 0) {
      rows.push(`${user.name}: ${user.tags.join(", ")}`);
    } else {
      log("no tags", user.id);
    }
  }
  rows.sort((a, b) => a.length - b.length || a.localeCompare(b));
  return rows.length;
}
