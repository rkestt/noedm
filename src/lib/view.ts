import type { GameRow, JobSnapshot, Provenance, JobState } from "./api";

export type Tone = "neutral" | "accent" | "info" | "ok" | "err";

export function stateLabel(s: JobState): string {
  return s.replace(/_/g, " ");
}

export function stateTone(s: JobState): Tone {
  switch (s) {
    case "DOWNLOADING":
    case "PAUSING":
      return "accent";
    case "PAUSED":
    case "RECOVERING":
      return "info";
    case "COMPLETED":
      return "ok";
    case "FAILED":
    case "CANCELLED":
      return "err";
    default:
      return "neutral";
  }
}

export function isIndeterminate(s: JobState): boolean {
  return s === "PREPARING" || s === "ANALYZING" || s === "RECOVERING";
}

export function isTerminal(s: JobState): boolean {
  return s === "COMPLETED" || s === "FAILED" || s === "CANCELLED" || s === "IDLE";
}

export function jobActive(s: JobState): boolean {
  return !isTerminal(s);
}

export function canPause(s: JobState, paused: boolean): boolean {
  if (paused) return false;
  return ["QUEUED", "PREPARING", "ANALYZING", "DOWNLOADING", "PATCHING", "VERIFYING", "RECOVERING"].includes(s);
}

export function canResume(s: JobState, paused: boolean): boolean {
  return paused || s === "PAUSED";
}

export function canCancel(s: JobState): boolean {
  return !isTerminal(s);
}

export const operationLabel: Record<JobSnapshot["operation"], string> = {
  update: "Update",
  verify: "Verify",
  install: "Install",
};

export function updateStateLabel(s: GameRow["updateState"]): string {
  if (s === "available") return "Update available";
  if (s === "upToDate") return "Up to date";
  return "Unknown";
}

export function updateStateTone(s: GameRow["updateState"]): Tone {
  if (s === "available") return "accent";
  if (s === "upToDate") return "ok";
  return "neutral";
}

export const provenanceLabel: Record<Provenance, string> = {
  measured: "MEASURED",
  engineReported: "ENGINE REPORTED",
  approximate: "APPROXIMATE",
  unavailable: "UNAVAILABLE",
};

export const provenanceDot: Record<Provenance, string> = {
  measured: "dot-measured",
  engineReported: "dot-engine",
  approximate: "dot-approx",
  unavailable: "dot-unavail",
};

export const provenanceTip: Record<Provenance, string> = {
  measured: "Measured — proxy counters, exact tunneled bytes.",
  engineReported: "Reported by the engine / parsed from stderr.",
  approximate: "Approximate — derived from /proc process IO.",
  unavailable: "Unavailable — no value is shown. Never a zero or a guess.",
};

/** Never render a numeric value when its provenance is unavailable. */
export function provenanceValue<T>(
  value: T | null,
  prov: Provenance,
  fmt: (v: T) => string,
): string {
  if (prov === "unavailable" || value === null) return "—";
  return fmt(value);
}
