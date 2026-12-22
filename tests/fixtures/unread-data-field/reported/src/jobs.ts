import type { JobRecord, OuterEnvelope } from "./types.js";

export function createEnvelope(id: string, attempts: number, traceTag: string): OuterEnvelope {
  const job: JobRecord = {
    id,
    attempts,
    traceTag,
  };
  return { job };
}

export function summarize(envelope: OuterEnvelope): string {
  return `${envelope.job.id}:${envelope.job.attempts}`;
}
