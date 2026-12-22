export interface Metric {
  name: string;
  value: number;
  /** @deprecated kept for migration */
  legacyLabel?: string;
  _internalTag?: string;
}

export function recordMetric(name: string, value: number, legacyLabel: string, _internalTag: string): Metric {
  return { name, value, legacyLabel, _internalTag };
}

export function formatMetric(metric: Metric): string {
  return `${metric.name}=${metric.value}`;
}
