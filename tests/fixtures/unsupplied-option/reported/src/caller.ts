import { runFetch } from "./options.js";

export function fetchUsers(url: string, timeoutMs: number, retries: number): string {
  return runFetch(url, { timeoutMs, retries });
}

export function fetchOrders(url: string, timeoutMs: number): string {
  return runFetch(url, { timeoutMs });
}
