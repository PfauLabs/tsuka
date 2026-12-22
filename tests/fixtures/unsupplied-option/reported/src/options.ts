export interface FetchOptions {
  timeoutMs?: number;
  dryRun?: boolean;
  retries?: number;
}

export function runFetch(url: string, opts: FetchOptions): string {
  const retries = opts.retries ?? 1;
  const mode = opts.dryRun ? "dry" : "live";
  const timeout = opts.timeoutMs ?? 5000;
  return `${url}:${mode}:${retries}:${timeout}`;
}
