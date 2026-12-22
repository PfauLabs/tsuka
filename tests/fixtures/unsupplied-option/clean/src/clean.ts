export interface RenderOptions {
  compact?: boolean;
  /** @deprecated ignored */
  legacy?: boolean;
  _debug?: boolean;
}

export function render(label: string, opts: RenderOptions): string {
  const flag = opts.compact ? "c" : "f";
  const extra = opts.legacy ? "l" : "";
  const dbg = opts._debug ? "d" : "";
  return `${label}:${flag}${extra}${dbg}`;
}

export function renderCompact(label: string, compact: boolean): string {
  return render(label, { compact });
}
