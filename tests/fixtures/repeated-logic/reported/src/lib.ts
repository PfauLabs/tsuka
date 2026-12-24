export interface User {
  id: number;
  name: string;
  tags: string[];
}

export declare function log(...parts: unknown[]): void;
export declare function now(): number;
export declare function send(text: string): Promise<void>;

export function describeTag(value: string, limit: number): string {
  const text = value.trim().toLowerCase();
  log("tag", limit);
  if (text.length > limit) {
    return `${text.slice(0, limit)}...`;
  }
  return text;
}
