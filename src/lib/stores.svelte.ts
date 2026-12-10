import {
  detectEngine,
  listGames,
  jobStatus,
  listQueue,
  getQueuePaused,
  getPrefs,
  setPrefs,
  getQueueAutoStart,
  getCloseBehavior,
  type CloseBehavior,
  type EngineStatus,
  type GameRow,
  type JobSnapshot,
  type Prefs,
  type PrefsUpdate,
  type StartOptions,
} from "./api";

export type Tab = "Downloads" | "Library" | "History" | "Settings";

export interface MetricSample {
  down: number | null;
  disk: number | null;
}

const LS_LIMIT = "edm.defaultBandwidthBytesPerSec";
const LS_WORKERS = "edm.maxWorkers";

function loadNumber(key: string): number | null {
  try {
    const raw = localStorage.getItem(key);
    if (raw === null || raw === "") return null;
    const n = Number(raw);
    return Number.isFinite(n) ? n : null;
  } catch {
    return null;
  }
}

export function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  if (e && typeof e === "object" && "message" in e) {
    const m = (e as { message: unknown }).message;
    if (typeof m === "string") return m;
  }
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}

class EdmState {
  engine = $state<EngineStatus | null>(null);
  engineLoading = $state(true);
  // True once the first full init pass (engine, games, job, queue) finished.
  // Routes render skeletons while false instead of empty/unavailable flashes.
  ready = $state(false);
  games = $state<GameRow[]>([]);
  job = $state<JobSnapshot | null>(null);
  queue = $state<JobSnapshot[]>([]);
  // Seeded from the `queue_paused` getter on init (survives restarts), then
  // kept in sync by the toggle's boolean return.
  queuePaused = $state(false);
  queueAutoStart = $state(true);
  // Seeded from `get_close_behavior` on init; default "ask" until then.
  closeBehavior = $state<CloseBehavior>("ask");
  // Non-null while the close-confirmation dialog is shown (active job snapshot).
  closeRequested = $state<JobSnapshot | null>(null);
  tab = $state<Tab>("Downloads");
  banner = $state<string | null>(null);
  announcement = $state("");
  samples = $state<MetricSample[]>([]);
  // Source of truth is the backend prefs store (seeded in loadPrefs);
  // localStorage is only read once there for legacy migration.
  limitBytesPerSec = $state<number | null>(null);
  maxWorkers = $state<number | null>(null);
  dlTimeoutSec = $state<number | null>(null);
  maxSharedMemoryMib = $state<number | null>(null);
  preferredCdn = $state<string | null>(null);
  skipSdl = $state(true);
  installTags = $state<string[]>([]);
  installDir = $state<string | null>(null);

  readonly capacity = 120;

  applyState(s: JobSnapshot): void {
    const idChanged = s.id !== this.job?.id;
    this.job = s;
    if (idChanged) this.samples = [];
    this.announcement = `Job ${s.state.toLowerCase()}`;
  }

  applyMetrics(s: JobSnapshot): void {
    this.job = s;
    const next = this.samples.slice();
    next.push({ down: s.downBytesPerSec, disk: s.diskWriteBytesPerSec });
    if (next.length > this.capacity) next.splice(0, next.length - this.capacity);
    this.samples = next;
  }

  applyQueue(rows: JobSnapshot[]): void {
    this.queue = Array.isArray(rows) ? rows : [];
  }

  clearSamples(): void {
    this.samples = [];
  }

  fail(e: unknown): void {
    this.banner = errorMessage(e);
  }

  dismiss(): void {
    this.banner = null;
  }

  applyCloseRequested(s: JobSnapshot): void {
    this.closeRequested = s;
  }

  dismissCloseRequest(): void {
    this.closeRequested = null;
  }

  /** Apply a full prefs snapshot from the backend (get_prefs/set_prefs). */
  applyPrefs(p: Prefs): void {
    this.limitBytesPerSec = p.limitBytesPerSec;
    this.maxWorkers = p.maxWorkers;
    this.dlTimeoutSec = p.dlTimeoutSec ?? null;
    this.maxSharedMemoryMib = p.maxSharedMemoryMib ?? null;
    this.preferredCdn = p.preferredCdn ?? null;
    this.skipSdl = p.skipSdl ?? true;
    this.installTags = Array.isArray(p.installTags) ? [...p.installTags] : [];
    this.installDir = p.installDir ?? null;
  }

  /**
   * Seed limit/workers from `get_prefs`. If the backend store is empty and
   * legacy localStorage values exist, migrate them once via `set_prefs`
   * and remove the legacy keys. If the backend already has values, the
   * legacy keys are superseded and removed.
   */
  async loadPrefs(): Promise<void> {
    const legacyLimit = loadNumber(LS_LIMIT);
    const legacyWorkers = loadNumber(LS_WORKERS);
    const hasLegacy = legacyLimit !== null || legacyWorkers !== null;
    const clearLegacy = (): void => {
      try {
        localStorage.removeItem(LS_LIMIT);
        localStorage.removeItem(LS_WORKERS);
      } catch {
        /* storage unavailable — ignore */
      }
    };
    const ok = await attempt(getPrefs().then((p) => this.applyPrefs(p)));
    const hasBackend =
      this.limitBytesPerSec !== null ||
      this.maxWorkers !== null ||
      this.dlTimeoutSec !== null ||
      this.maxSharedMemoryMib !== null ||
      this.preferredCdn !== null ||
      this.installDir !== null ||
      this.skipSdl === false ||
      this.installTags.length > 0;
    if (ok && hasBackend) {
      if (hasLegacy) clearLegacy();
      return;
    }
    if (hasLegacy) {
      const update: PrefsUpdate = {};
      if (legacyLimit !== null) update.limitBytesPerSec = legacyLimit;
      if (legacyWorkers !== null) update.maxWorkers = legacyWorkers;
      if (await attempt(setPrefs(update).then((p) => this.applyPrefs(p)))) clearLegacy();
    }
  }
}

export const edm = new EdmState();

/** Start/enqueue options built from the current persisted prefs. */
export function currentStartOptions(notBefore?: number | null): StartOptions {
  return {
    limitBytesPerSec: edm.limitBytesPerSec,
    maxWorkers: edm.maxWorkers,
    dlTimeoutSec: edm.dlTimeoutSec,
    maxSharedMemoryMib: edm.maxSharedMemoryMib,
    preferredCdn: edm.preferredCdn,
    skipSdl: edm.skipSdl,
    installTags: [...edm.installTags],
    basePath: edm.installDir,
    ...(notBefore !== undefined && notBefore !== null ? { notBefore } : {}),
  };
}

/** Run a command, surface its error in the global banner, report success. */
export async function attempt(p: Promise<unknown>): Promise<boolean> {
  try {
    await p;
    return true;
  } catch (e) {
    edm.fail(e);
    return false;
  }
}

/** One-time bootstrap: engine, library, current job. Best effort per command. */
export async function init(): Promise<void> {
  const okEngine = await attempt(
    detectEngine().then((s) => {
      edm.engine = s;
    }),
  );
  if (!okEngine) {
    edm.engine = {
      ok: false,
      binary: null,
      version: null,
      configDir: null,
      problem: "Engine detection failed",
    };
  }
  edm.engineLoading = false;

  await edm.loadPrefs();

  await attempt(
    listGames().then((rows) => {
      edm.games = Array.isArray(rows) ? rows : [];
    }),
  );

  await attempt(
    jobStatus().then((snap) => {
      edm.job = snap ?? null;
    }),
  );

  await attempt(listQueue().then((rows) => edm.applyQueue(rows)));

  await attempt(getQueuePaused().then((v) => { edm.queuePaused = v; }));

  await attempt(getQueueAutoStart().then((v) => { edm.queueAutoStart = v; }));

  await attempt(getCloseBehavior().then((v) => { edm.closeBehavior = v; }));

  edm.ready = true;
}
