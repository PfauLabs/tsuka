export interface JobRecord {
  id: string;
  attempts: number;
  traceTag: string;
}

export interface OuterEnvelope {
  job: JobRecord;
}
