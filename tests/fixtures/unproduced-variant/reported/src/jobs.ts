export enum JobState {
  Pending = "pending",
  Running = "running",
  Paused = "paused",
}

export enum RetryTier {
  Fast = 0,
  Slow = 1,
  Backoff = 2,
}

export function createJob(startNow: boolean): JobState {
  return startNow ? JobState.Running : JobState.Pending;
}

export function describeJob(state: JobState): string {
  switch (state) {
    case JobState.Pending:
      return "pending";
    case JobState.Running:
      return "running";
    case JobState.Paused:
      return "paused";
  }
}

export function selectTier(urgent: boolean): RetryTier {
  return urgent ? RetryTier.Fast : RetryTier.Slow;
}

export function delayFor(tier: RetryTier): number {
  if (tier === RetryTier.Backoff) {
    return 5000;
  }
  return tier === RetryTier.Fast ? 100 : 1000;
}

export function run(startNow: boolean, urgent: boolean): string {
  const state = createJob(startNow);
  const tier = selectTier(urgent);
  return `${describeJob(state)}:${delayFor(tier)}`;
}
