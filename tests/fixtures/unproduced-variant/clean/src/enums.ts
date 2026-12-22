export enum CompleteState {
  Init = "init",
  Ready = "ready",
  Done = "done",
}

export enum Permissions {
  Read = 1 << 0,
  Write = 1 << 1,
  Admin = 1 << 2,
}

export enum WireStatus {
  Ok = "ok",
  Error = "error",
}

export function makeComplete(step: number): CompleteState {
  if (step === 0) return CompleteState.Init;
  if (step === 1) return CompleteState.Ready;
  return CompleteState.Done;
}

export function renderComplete(state: CompleteState): string {
  switch (state) {
    case CompleteState.Init:
      return "init";
    case CompleteState.Ready:
      return "ready";
    case CompleteState.Done:
      return "done";
  }
}

export function hasAdmin(mask: Permissions): boolean {
  return (mask & Permissions.Admin) !== 0;
}

export function isWireError(status: WireStatus): boolean {
  return status === WireStatus.Error;
}

export function run(step: number, wire: WireStatus): string {
  const state = makeComplete(step);
  const perms = Permissions.Read | Permissions.Write;
  return `${renderComplete(state)}:${hasAdmin(perms)}:${isWireError(wire)}`;
}
